//! `backup create` end-to-end pipeline.
//!
//! Steps:
//! 1. Acquire the cross-feature backup lock; refuse if a migration holds the
//!    other lock.
//! 2. For each target:
//!    a. Resolve password + credentials.
//!    b. Open the rustic repository.
//!    c. Stage the semantic DB dump to a per-target tempdir
//!       (`<staging>/database/*.jsonl` + `database/manifest.json`).
//!    d. Walk the `files` collection (and optionally `file_versions`,
//!       `trash`), building `FileEntry`s that point at each blob's
//!       storage backend.
//!    e. Compute a top-level snapshot manifest.
//!    f. Hand the assembled `UncloudSource` to `repo.archive`
//!       inside `tokio::task::spawn_blocking`.
//! 3. Release the lock and report.

use std::path::PathBuf;
use std::sync::Arc;

use bson::doc;
use chrono::Utc;
use futures::stream::TryStreamExt;
use mongodb::Database;
use rustic_core::{BackupOptions, SnapshotOptions};
use tokio::sync::Notify;

use crate::backup::config::{BackupConfig, BackupTarget};
use crate::backup::dump;
use crate::backup::lock;
use crate::backup::repo;
use crate::backup::source::{FileEntry, StaticEntry, UncloudSource};
use crate::backup::CreateArgs;
use crate::config::Config;
use crate::db;
use crate::models::{File, FileVersion, MailAttachment, MailDraftAttachment, MailMessage};
use crate::services::StorageService;

/// Top-level entry point. Resolves which targets to back up to and runs
/// each one in turn under a single backup-lock. Sequential by design —
/// concurrent runs against the same DB cursor would just contend on disk
/// and DB read I/O.
pub async fn run(args: CreateArgs) -> Result<(), Box<dyn std::error::Error>> {
    crate::backup::init_logging();

    let config = Config::load_or_default();
    if config.backup.targets.is_empty() {
        return Err(
            "No backup targets configured. Add at least one entry under `backup.targets:` in config.yaml."
                .into(),
        );
    }

    let targets = pick_targets(&config.backup, args.target.as_deref())?;
    let db = db::connect(&config.database).await?;
    db::setup_indexes(&db).await?;

    if args.force_unlock {
        let cleared = lock::force_unlock(&db).await?;
        if cleared > 0 {
            println!("Cleared {cleared} stale backup-lock row(s).");
        }
    }

    if let Err(msg) = crate::migrate::check_no_active_migration(&db).await {
        return Err(msg.into());
    }

    let mut had_failure = false;
    for target in targets {
        if let Err(e) = run_one(&config, &db, &target, &args).await {
            eprintln!("Target {:?} failed: {e}", target.name);
            had_failure = true;
        }
    }

    if had_failure {
        Err("One or more backup targets failed; see logs above.".into())
    } else {
        Ok(())
    }
}

fn pick_targets(
    cfg: &BackupConfig,
    explicit: Option<&str>,
) -> Result<Vec<BackupTarget>, Box<dyn std::error::Error>> {
    if let Some(name) = explicit {
        let target = cfg
            .target(name)
            .ok_or_else(|| format!("backup target {name:?} is not configured"))?
            .clone();
        Ok(vec![target])
    } else {
        Ok(cfg.targets.clone())
    }
}

async fn run_one(
    config: &Config,
    db: &Database,
    target: &BackupTarget,
    args: &CreateArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "── Target {:?} ({}) ──────────────────────────",
        target.name, target.repo
    );
    let password = target.password.resolve()?;
    if target.password.is_inline() {
        tracing::warn!(
            "target {:?}: password configured inline in config.yaml — prefer password_file / password_env",
            target.name
        );
    }

    // Acquire lock + heartbeat *before* we open the repo so a crash
    // during open still leaves the lock-row for the next run to clear.
    let operation = format!("create:{}", target.name);
    let lock_id = lock::acquire(db, operation).await?;
    let stop_heartbeat = Arc::new(Notify::new());
    let heartbeat = lock::spawn_heartbeat(db.clone(), lock_id, stop_heartbeat.clone());

    let result = run_one_inner(config, db, target, &password, args).await;

    stop_heartbeat.notify_waiters();
    let _ = heartbeat.await;
    lock::release(db, lock_id).await?;

    result
}

async fn run_one_inner(
    config: &Config,
    db: &Database,
    target: &BackupTarget,
    password: &str,
    args: &CreateArgs,
) -> Result<(), Box<dyn std::error::Error>> {
    let target_for_open = target.clone();
    let password_for_open = password.to_string();
    let repo_handle =
        tokio::task::spawn_blocking(move || repo::open(&target_for_open, &password_for_open))
            .await??;

    // Per-run staging dir. The DB dump and run-manifest go here. Cleaned up
    // on drop (or if the process crashes — `tempfile::TempDir::into_path()`
    // would leak, we do not call it).
    let staging_root = config.backup.options.staging_dir.clone();
    let staging = build_staging(staging_root.as_ref()).await?;
    println!("Staging directory: {}", staging.path().display());

    // Step 1 — semantic DB dump. Skip for dry-run; we still want to know
    // counts though, so we'd ideally gather them lazily. v1 keeps this
    // simple: dry-run dumps to /dev/null-equivalent isn't worth the
    // complexity — just report file/version counts and bail.
    if args.dry_run {
        let (files, versions) = count_work(db).await?;
        println!("Dry run — would back up:");
        println!("  Files:        {files}");
        println!("  Versions:     {versions}");
        println!("  Collections:  {}", dump::COLLECTION_ALLOWLIST.len());
        return Ok(());
    }

    let database_dir = staging.path().join("database");
    let collection_counts = dump::dump_all(db, &database_dir).await?;
    println!(
        "Database dumped: {} collection(s), {} row(s) total",
        collection_counts.len(),
        collection_counts.iter().map(|(_, n)| n).sum::<usize>()
    );

    // Step 2 — enumerate file blobs (and versions, if enabled).
    let storage_service = StorageService::new(db, &config.storage).await?;
    let storage_service = Arc::new(storage_service);

    let files = collect_file_entries(db, &storage_service, &config.backup).await?;
    let versions = if config.backup.options.include_versions {
        collect_version_entries(db, &storage_service).await?
    } else {
        Vec::new()
    };
    let mail_blobs = collect_mail_blob_entries(db, &storage_service).await?;
    println!(
        "Blob enumeration: {} file(s), {} version(s), {} mail blob(s)",
        files.len(),
        versions.len(),
        mail_blobs.len(),
    );

    // Step 3 — top-level run manifest. Stats reflect what the run plans to
    // back up, not what was actually committed (we won't know until rustic
    // finishes), but the schema_version + paths are stable and that's the
    // load-bearing part.
    write_run_manifest(
        staging.path(),
        target,
        &config.backup.options,
        &collection_counts,
        files.len(),
        versions.len(),
        mail_blobs.len(),
    )
    .await?;

    // Step 4 — gather all on-disk static entries (DB jsonls, manifests).
    let statics = enumerate_static_entries(staging.path()).await?;

    // Step 5 — hand to rustic on a blocking thread.
    let handle = tokio::runtime::Handle::current();
    let mut all_files = files;
    all_files.extend(versions);
    all_files.extend(mail_blobs);
    let total_blobs = all_files.len();
    let max_concurrent = config
        .backup
        .options
        .max_concurrent_source_reads
        .unwrap_or(8);
    let source = UncloudSource::new(
        handle,
        statics,
        all_files,
        max_concurrent,
        config.backup.options.source_read_retry.clone(),
    );
    let failure_counter = source.failures();
    let progress = source.progress();

    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown".to_string());

    let mut snap_opts = SnapshotOptions::default().host(host);
    snap_opts = snap_opts
        .add_tags("app:uncloud")?
        .add_tags(&format!("uncloud:{}", env!("CARGO_PKG_VERSION")))?;
    if let Some(custom) = &args.tag {
        snap_opts = snap_opts.add_tags(custom)?;
    }
    let snap = snap_opts
        .to_snapshot()
        .map_err(|e| format!("failed to construct snapshot template: {e}"))?;
    let backup_opts = BackupOptions::default();
    let snapshot_path = PathBuf::from("/uncloud");

    // Post-tag on success: only after `archive` returns AND we
    // confirm zero failures, do we add `uncloud:complete`. Crashes between
    // `archive` and this check leave the snapshot untagged, which
    // is the correct state — "we didn't get to verify, so we can't claim
    // it's complete." The cost is a single save+delete dance in the
    // common case (snapshots are content-addressed, so adding a tag
    // requires writing a new snapshot file and deleting the original).
    let progress_stop = Arc::new(Notify::new());
    let progress_task =
        spawn_progress_logger(target.name.clone(), progress.clone(), progress_stop.clone());

    let failure_counter_for_close = failure_counter.clone();
    let backup_join = tokio::task::spawn_blocking(move || -> rustic_core::RusticResult<_> {
        let indexed = repo_handle.to_indexed_ids()?;
        let snap = indexed.archive(&backup_opts, &source, snap, &[snapshot_path])?;
        let failures = failure_counter_for_close.load(std::sync::atomic::Ordering::Relaxed);
        if failures == 0 {
            let old_id = snap.id;
            let mut tagged = snap.clone();
            let tag: rustic_core::StringList = "uncloud:complete".parse().unwrap_or_default();
            tagged.add_tags(vec![tag]);
            indexed.save_snapshots(vec![tagged])?;
            indexed.delete_snapshots(std::slice::from_ref(&old_id))?;
        }
        rustic_core::RusticResult::Ok(snap)
    })
    .await;

    progress_stop.notify_waiters();
    let _ = progress_task.await;

    let backup_result = backup_join?;
    let snap = backup_result.map_err(|e| {
        let p = progress.snapshot();
        format!(
            "rustic backup failed: {e}. Progress before failure: {}/{} blob(s) completed, {} error(s).",
            p.completed_blobs,
            p.total_blobs,
            p.failed_blobs,
        )
    })?;

    let failures = failure_counter.load(std::sync::atomic::Ordering::Relaxed);
    let p = progress.snapshot();
    tracing::info!(
        "backup target `{}` finished source reads: {}/{} blob(s) completed, {} error(s)",
        target.name,
        p.completed_blobs,
        p.total_blobs,
        p.failed_blobs,
    );
    let total_files = snap
        .summary
        .as_ref()
        .map(|s| s.total_files_processed)
        .unwrap_or(0);
    let total_bytes = snap
        .summary
        .as_ref()
        .map(|s| s.total_bytes_processed)
        .unwrap_or(0);
    if failures == 0 {
        // The dance above tagged + replaced; `snap.id` is the now-deleted
        // original. We don't surface it because users would chase a
        // ghost. The new id lives in `backup list`.
        println!("Snapshot written (uncloud:complete): {total_files} files, {total_bytes} bytes",);
        println!(
            "Find the snapshot id with: backup list --target {}",
            target.name,
        );
    } else {
        println!(
            "Snapshot {} written (untagged — partial): {total_files} files, {total_bytes} bytes",
            snap.id,
        );
        println!();
        println!(
            "WARNING: {failures} of {total_blobs} blob(s) failed to read from their \
             storage backend. Their content is NOT in this snapshot — the snapshot is \
             partial. Most common cause: file_versions documents whose archive blob is \
             no longer on the matching storage (e.g. left over from a previous \
             migration that didn't copy version blobs)."
        );
        println!(
            "Per-blob errors are logged at WARN level above; grep the run output for \
             `Failed to open backup blob` or `source read of` (mid-stream failures)."
        );
    }

    Ok(())
}

fn spawn_progress_logger(
    target_name: String,
    progress: crate::backup::source::SourceProgress,
    stop: Arc<Notify>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop.notified() => break,
                _ = interval.tick() => {
                    let p = progress.snapshot();
                    tracing::info!(
                        "backup target `{target_name}` progress: {}/{} blob(s) backed up, {} error(s)",
                        p.completed_blobs,
                        p.total_blobs,
                        p.failed_blobs,
                    );
                }
            }
        }
    })
}

async fn collect_file_entries(
    db: &Database,
    storage: &Arc<StorageService>,
    backup_cfg: &BackupConfig,
) -> Result<Vec<FileEntry>, Box<dyn std::error::Error>> {
    let coll = db.collection::<File>("files");
    let filter = if backup_cfg.options.include_trash {
        doc! {}
    } else {
        doc! { "deleted_at": mongodb::bson::Bson::Null }
    };
    let mut cursor = coll.find(filter).await?;
    let mut out = Vec::new();
    while let Some(f) = cursor.try_next().await? {
        let backend = match storage.get_backend(f.storage_id).await {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    "skipping file {}: backend {} unavailable: {e}",
                    f.id,
                    f.storage_id
                );
                continue;
            }
        };
        let storage_path = match (&f.deleted_at, &f.trash_path) {
            (Some(_), Some(t)) => t.clone(),
            _ => f.storage_path.clone(),
        };
        let snapshot_path = PathBuf::from(format!("/uncloud/blobs/{}", f.id.to_hex()));
        out.push(FileEntry {
            backend,
            storage_path,
            snapshot_path,
            size: f.size_bytes.max(0) as u64,
            modified: f.updated_at,
        });
    }
    Ok(out)
}

async fn collect_version_entries(
    db: &Database,
    storage: &Arc<StorageService>,
) -> Result<Vec<FileEntry>, Box<dyn std::error::Error>> {
    let files = db.collection::<File>("files");
    let versions = db.collection::<FileVersion>("file_versions");
    let mut cursor = versions.find(doc! {}).await?;
    let mut out = Vec::new();
    while let Some(v) = cursor.try_next().await? {
        // Look up the parent File to find the current storage backend.
        let Some(parent) = files.find_one(doc! { "_id": v.file_id }).await? else {
            tracing::warn!(
                "skipping version {} of file {}: parent file document not found",
                v.id,
                v.file_id
            );
            continue;
        };
        let backend = match storage.get_backend(parent.storage_id).await {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!(
                    "skipping version {} of file {}: backend unavailable: {e}",
                    v.id,
                    v.file_id
                );
                continue;
            }
        };
        let snapshot_path = PathBuf::from(format!(
            "/uncloud/versions/{}/{}",
            v.file_id.to_hex(),
            v.id.to_hex()
        ));
        out.push(FileEntry {
            backend,
            storage_path: v.storage_path,
            snapshot_path,
            size: v.size_bytes.max(0) as u64,
            modified: v.created_at,
        });
    }
    Ok(out)
}

async fn collect_mail_blob_entries(
    db: &Database,
    storage: &Arc<StorageService>,
) -> Result<Vec<FileEntry>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    let mut messages = db
        .collection::<MailMessage>("mail_messages")
        .find(doc! {})
        .await?;
    while let Some(message) = messages.try_next().await? {
        let Some(storage_id) = message.mail_storage_id else {
            continue;
        };
        let backend = match storage.get_backend(storage_id).await {
            Ok(backend) => backend,
            Err(e) => {
                tracing::warn!(
                    "skipping mail message {} cached blobs: backend {} unavailable: {e}",
                    message.id,
                    storage_id
                );
                continue;
            }
        };
        push_mail_blob_entry(
            &mut out,
            backend.clone(),
            message.raw_storage_path.clone(),
            message.raw_storage_size_bytes,
            PathBuf::from(format!("/uncloud/mail/{}/raw.eml", message.id.to_hex())),
            &message,
        );
        push_mail_blob_entry(
            &mut out,
            backend.clone(),
            message.text_storage_path.clone(),
            message.text_storage_size_bytes,
            PathBuf::from(format!("/uncloud/mail/{}/body.txt", message.id.to_hex())),
            &message,
        );
        push_mail_blob_entry(
            &mut out,
            backend,
            message.html_storage_path.clone(),
            message.html_storage_size_bytes,
            PathBuf::from(format!("/uncloud/mail/{}/body.html", message.id.to_hex())),
            &message,
        );
    }

    let mut attachments = db
        .collection::<MailAttachment>("mail_attachments")
        .find(doc! {})
        .await?;
    while let Some(attachment) = attachments.try_next().await? {
        let Some(storage_id) = attachment.storage_id else {
            continue;
        };
        let Some(storage_path) = attachment.storage_path else {
            continue;
        };
        let Some(size) = attachment.size_bytes else {
            tracing::warn!(
                "skipping mail attachment {} cached blob: size is unknown",
                attachment.id
            );
            continue;
        };
        let backend = match storage.get_backend(storage_id).await {
            Ok(backend) => backend,
            Err(e) => {
                tracing::warn!(
                    "skipping mail attachment {} cached blob: backend {} unavailable: {e}",
                    attachment.id,
                    storage_id
                );
                continue;
            }
        };
        out.push(FileEntry {
            backend,
            storage_path,
            snapshot_path: PathBuf::from(format!(
                "/uncloud/mail-attachments/{}/blob",
                attachment.id.to_hex()
            )),
            size,
            modified: attachment.created_at,
        });
    }

    let mut draft_attachments = db
        .collection::<MailDraftAttachment>("mail_draft_attachments")
        .find(doc! {})
        .await?;
    while let Some(attachment) = draft_attachments.try_next().await? {
        let backend = match storage.get_backend(attachment.storage_id).await {
            Ok(backend) => backend,
            Err(e) => {
                tracing::warn!(
                    "skipping mail draft attachment {} cached blob: backend {} unavailable: {e}",
                    attachment.id,
                    attachment.storage_id
                );
                continue;
            }
        };
        out.push(FileEntry {
            backend,
            storage_path: attachment.storage_path,
            snapshot_path: PathBuf::from(format!(
                "/uncloud/mail-draft-attachments/{}/blob",
                attachment.id.to_hex()
            )),
            size: attachment.size_bytes,
            modified: attachment.created_at,
        });
    }
    Ok(out)
}

fn push_mail_blob_entry(
    out: &mut Vec<FileEntry>,
    backend: Arc<dyn crate::storage::StorageBackend>,
    storage_path: Option<String>,
    size: Option<u64>,
    snapshot_path: PathBuf,
    message: &MailMessage,
) {
    let Some(storage_path) = storage_path else {
        return;
    };
    let Some(size) = size else {
        tracing::warn!(
            "skipping mail message {} cached blob {}: size is unknown",
            message.id,
            storage_path
        );
        return;
    };
    out.push(FileEntry {
        backend,
        storage_path,
        snapshot_path,
        size,
        modified: message.updated_at,
    });
}

async fn enumerate_static_entries(
    root: &std::path::Path,
) -> Result<Vec<StaticEntry>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    push_dir(root, root, &mut out).await?;
    Ok(out)
}

async fn push_dir(
    root: &std::path::Path,
    dir: &std::path::Path,
    out: &mut Vec<StaticEntry>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut entries = tokio::fs::read_dir(dir).await?;
    while let Some(e) = entries.next_entry().await? {
        let path = e.path();
        let ft = e.file_type().await?;
        if ft.is_dir() {
            Box::pin(push_dir(root, &path, out)).await?;
        } else if ft.is_file() {
            let meta = e.metadata().await?;
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix on staging file: {e}"))?;
            let snapshot_path = PathBuf::from("/uncloud").join(rel);
            out.push(StaticEntry {
                local_path: path,
                snapshot_path,
                size: meta.len(),
                modified: meta.modified()?.into(),
            });
        }
    }
    Ok(())
}

async fn count_work(db: &Database) -> Result<(u64, u64), Box<dyn std::error::Error>> {
    let files: u64 = db
        .collection::<bson::Document>("files")
        .count_documents(doc! {})
        .await?;
    let versions: u64 = db
        .collection::<bson::Document>("file_versions")
        .count_documents(doc! {})
        .await?;
    Ok((files, versions))
}

async fn build_staging(
    configured: Option<&PathBuf>,
) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("uncloud-backup-");
    let dir = match configured {
        Some(parent) => {
            tokio::fs::create_dir_all(parent).await?;
            builder.tempdir_in(parent)?
        }
        None => builder.tempdir()?,
    };
    Ok(dir)
}

async fn write_run_manifest(
    staging: &std::path::Path,
    target: &BackupTarget,
    options: &crate::backup::config::BackupOptions,
    counts: &[(String, usize)],
    files: usize,
    versions: usize,
    mail_blobs: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let collections: Vec<serde_json::Value> = counts
        .iter()
        .map(|(name, rows)| serde_json::json!({ "name": name, "rows": rows }))
        .collect();
    // `options` is the load-bearing field for restore: it tells the restore
    // engine which subset of File / FileVersion documents to expect blobs
    // for, so it doesn't warn about "missing" blobs that were intentionally
    // excluded at create time.
    let body = serde_json::json!({
        "schema_version": dump::SCHEMA_VERSION,
        "uncloud_version": env!("CARGO_PKG_VERSION"),
        "target": target.name,
        "started_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "options": {
            "include_versions": options.include_versions,
            "include_trash": options.include_trash,
            "include_thumbnails": options.include_thumbnails,
        },
        "stats": {
            "files": files,
            "versions": versions,
            "mail_blobs": mail_blobs,
            "db_rows": counts.iter().map(|(_, n)| n).sum::<usize>(),
        },
        "collections": collections,
    });
    let path = staging.join("manifest.json");
    let bytes = serde_json::to_vec_pretty(&body)?;
    tokio::fs::write(&path, bytes).await?;
    Ok(())
}
