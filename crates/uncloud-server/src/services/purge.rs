//! Irreversible removal of files and users: database rows together with the
//! blobs they point to.

use mongodb::bson::{doc, oid::ObjectId, Bson, Document};
use std::collections::HashSet;
use tokio::sync::{Mutex, MutexGuard};

use crate::error::{AppError, Result};
use crate::models::{File, FileVersion, User};
use crate::AppState;

/// Collections holding a user's data, keyed by the field that names the user.
/// `files` and `file_versions` are handled separately because of their blobs.
/// Tasks and shopping lists are left alone: other members may still use them.
const USER_COLLECTIONS: &[(&str, &str)] = &[
    ("folders", "owner_id"),
    ("playlists", "owner_id"),
    ("music_categories", "owner_id"),
    ("sync_events", "owner_id"),
    ("user_preferences", "user_id"),
    ("mail_accounts", "owner_id"),
    ("mail_identities", "owner_id"),
    ("mail_folders", "owner_id"),
    ("mail_messages", "owner_id"),
    ("mail_attachments", "owner_id"),
    ("mail_drafts", "owner_id"),
    ("mail_draft_attachments", "owner_id"),
    ("finance_accounts", "owner_id"),
    ("finance_categories", "owner_id"),
    ("finance_transactions", "owner_id"),
    ("finance_import_schemas", "owner_id"),
    ("finance_import_runs", "owner_id"),
    ("finance_balance_snapshots", "owner_id"),
    ("finance_settlements", "owner_id"),
    ("finance_settlement_entries", "owner_id"),
    ("finance_rules", "owner_id"),
];

const ACCESS_COLLECTIONS: &[(&str, &str)] = &[
    ("shares", "owner_id"),
    ("folder_shares", "owner_id"),
    ("folder_shares", "grantee_id"),
    ("sessions", "user_id"),
    ("device_refresh_tokens", "user_id"),
    ("api_tokens", "user_id"),
    ("s3_credentials", "user_id"),
    ("subsonic_credentials", "owner_id"),
    ("subsonic_ids", "owner_id"),
    ("totp_challenges", "user_id"),
    ("oauth_authorization_codes", "user_id"),
    ("upload_chunks", "user_id"),
];

/// Keep metadata for retries whenever a backend fails.
async fn purge_file_blobs(state: &AppState, file: &File) -> Result<()> {
    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let mut paths = vec![format!(".thumbs/{}.jpg", file.id.to_hex())];
    // A trashed file no longer owns its storage path: a newer file with the
    // same name may be living there.
    if file.deleted_at.is_none() {
        paths.push(file.storage_path.clone());
    }
    paths.extend(file.trash_path.clone());
    let mut cursor = versions_coll.find(doc! { "file_id": file.id }).await?;
    while cursor.advance().await? {
        paths.push(cursor.deserialize_current()?.storage_path);
    }

    let backend = state.storage.get_backend(file.storage_id).await?;
    for path in &paths {
        backend.delete(path).await?;
    }

    versions_coll
        .delete_many(doc! { "file_id": file.id })
        .await?;
    Ok(())
}

#[derive(Debug, Default)]
#[must_use = "files that could not be removed are only reported here"]
pub struct PurgedFiles {
    pub count: u64,
    pub bytes: i64,
    /// Files kept, rows included, because their storage failed.
    pub failed: u64,
    /// Folders those files are in. Restoring a file needs its folder.
    failed_parents: HashSet<ObjectId>,
}

impl PurgedFiles {
    pub fn complete(&self) -> Result<()> {
        if self.failed == 0 {
            return Ok(());
        }
        Err(AppError::Storage(format!(
            "{} file(s) could not be deleted and were kept",
            self.failed
        )))
    }
}

// Serialize destructive operations with restore and retention in this server.
// A bounded set of locks avoids retaining one mutex per expired demo.
async fn lock_owner(id: ObjectId) -> MutexGuard<'static, ()> {
    static LOCKS: [Mutex<()>; 256] = [const { Mutex::const_new(()) }; 256];
    LOCKS[id.bytes()[11] as usize].lock().await
}

pub(crate) async fn lock_trash(state: &AppState, id: ObjectId) -> Result<MutexGuard<'static, ()>> {
    let guard = lock_owner(id).await;
    if state
        .db
        .collection::<Document>("users")
        .find_one(doc! { "_id": id, "deletion_pending": { "$ne": true } })
        .await?
        .is_none()
    {
        return Err(AppError::Forbidden(
            "Account missing or pending deletion".into(),
        ));
    }
    Ok(guard)
}

/// Permanently delete every file matching `filter` and release its quota. A
/// file whose storage fails is kept for a retry and does not stop the others.
pub(crate) async fn purge_files(state: &AppState, filter: Document) -> Result<PurgedFiles> {
    let files_coll = state.db.collection::<File>("files");
    let mut purged = PurgedFiles::default();

    let mut cursor = files_coll.find(filter).await?;
    while cursor.advance().await? {
        let file: File = cursor.deserialize_current()?;
        if let Err(e) = purge_file_blobs(state, &file).await {
            tracing::warn!("Keeping file {}, its storage failed: {e}", file.id);
            purged.failed += 1;
            purged.failed_parents.extend(file.parent_id);
            continue;
        }
        // Two purges can overlap (auto-purge and "empty trash"); only the one
        // that removes the row may release its quota.
        if files_coll
            .delete_one(doc! { "_id": file.id })
            .await?
            .deleted_count
            == 1
        {
            purged.count += 1;
            purged.bytes += file.size_bytes;
            state
                .auth
                .update_user_bytes(file.owner_id, -file.size_bytes)
                .await?;
            if file.deleted_at.is_none() {
                if let Err(e) = state.search.delete_file(&file.id.to_hex()).await {
                    tracing::warn!("Failed to remove file {} from search index: {e}", file.id);
                }
            }
        }
    }

    Ok(purged)
}

/// Permanently delete trashed files and folders matching `extra`.
pub async fn purge_trash(state: &AppState, extra: Document) -> Result<(PurgedFiles, u64)> {
    let mut filter = doc! { "deleted_at": { "$ne": Bson::Null } };
    filter.extend(extra);
    if let Ok(id) = filter.get_object_id("owner_id") {
        let _guard = lock_trash(state, id).await?;
        return purge_trash_for_owner(state, filter).await;
    }
    // Recheck eligibility under the same lock as account deletion. Never
    // remove a retained account's trash, even if expiry started before deletion.
    let mut owners = std::collections::HashSet::new();
    for collection in ["files", "folders"] {
        let ids = state
            .db
            .collection::<Document>(collection)
            .distinct("owner_id", filter.clone())
            .await?;
        owners.extend(ids.into_iter().filter_map(|value| value.as_object_id()));
    }
    let mut total = PurgedFiles::default();
    let mut folders = 0;
    for id in owners {
        let _guard = match lock_trash(state, id).await {
            Ok(guard) => guard,
            Err(AppError::Forbidden(_)) => continue,
            Err(e) => return Err(e),
        };
        filter.insert("owner_id", id);
        let (removed, count) = purge_trash_for_owner(state, filter.clone()).await?;
        total.count += removed.count;
        total.bytes += removed.bytes;
        total.failed += removed.failed;
        folders += count;
    }
    Ok((total, folders))
}

async fn purge_trash_for_owner(
    state: &AppState,
    mut filter: Document,
) -> Result<(PurgedFiles, u64)> {
    let files = purge_files(state, filter.clone()).await?;
    let folders_coll = state.db.collection::<Document>("folders");
    let mut kept = HashSet::new();
    let mut pending: Vec<ObjectId> = files.failed_parents.iter().copied().collect();
    while let Some(id) = pending.pop() {
        if kept.insert(id) {
            let folder = folders_coll.find_one(doc! { "_id": id }).await?;
            pending.extend(folder.and_then(|f| f.get_object_id("parent_id").ok()));
        }
    }
    filter.insert("_id", doc! { "$nin": kept.into_iter().collect::<Vec<_>>() });
    let folders = folders_coll.delete_many(filter).await?.deleted_count;
    Ok((files, folders))
}

async fn remove_rows(
    state: &AppState,
    user_id: ObjectId,
    collections: &[(&str, &str)],
) -> Result<()> {
    for (collection, field) in collections {
        state
            .db
            .collection::<Document>(collection)
            .delete_many(doc! { *field: user_id })
            .await?;
    }
    Ok(())
}

/// Ordinary deletion reserves the username indefinitely, including for demo accounts.
pub async fn retain_user(state: &AppState, user_id: ObjectId) -> Result<()> {
    let _guard = lock_owner(user_id).await;
    let result = state
        .db
        .collection::<User>("users")
        .update_one(
            doc! { "_id": user_id },
            doc! { "$set": { "status": "disabled", "deletion_pending": true,
            "updated_at": mongodb::bson::DateTime::now() } },
        )
        .await?;
    if result.matched_count == 0 {
        return Err(AppError::NotFound("User not found".into()));
    }
    remove_rows(state, user_id, ACCESS_COLLECTIONS).await
}

async fn purge_mail_blobs(state: &AppState, user_id: ObjectId) -> Result<()> {
    for (collection, storage_key, paths) in [
        (
            "mail_messages",
            "mail_storage_id",
            &["raw_storage_path", "text_storage_path", "html_storage_path"][..],
        ),
        ("mail_attachments", "storage_id", &["storage_path"][..]),
        (
            "mail_draft_attachments",
            "storage_id",
            &["storage_path"][..],
        ),
    ] {
        let mut cursor = state
            .db
            .collection::<Document>(collection)
            .find(doc! { "owner_id": user_id })
            .await?;
        while cursor.advance().await? {
            let item = cursor.deserialize_current()?;
            for key in paths {
                if let Ok(path) = item.get_str(key) {
                    let storage_id = item
                        .get_object_id(storage_key)
                        .map_err(|_| AppError::Storage("Missing mail storage ID".into()))?;
                    state
                        .storage
                        .get_backend(storage_id)
                        .await?
                        .delete(path)
                        .await?;
                }
            }
        }
    }
    Ok(())
}

/// Every blob under a user's directory, with its storage.
async fn user_blobs(state: &AppState, prefix: &str) -> Result<Vec<(ObjectId, String)>> {
    let mut blobs = Vec::new();
    for storage in state.storage.list_storages().await? {
        let backend = state.storage.get_backend(storage.id).await?;
        blobs.extend(
            backend
                .scan(prefix)
                .await?
                .into_iter()
                .filter(|entry| !entry.is_dir)
                .map(|entry| (storage.id, entry.path)),
        );
    }
    Ok(blobs)
}

fn untracked_error(path: &str) -> AppError {
    AppError::Conflict(format!(
        "Untracked files remain, for example `{path}`. Rescan the storage or remove them, then retry."
    ))
}

/// Refuse a purge that would run into files the database does not know, or
/// into another account's files, while nothing has been deleted yet.
async fn check_purgeable(
    state: &AppState,
    user: &User,
    prefix: &str,
    internal: &str,
) -> Result<()> {
    use crate::routes::files::sanitize_path_component;

    let mut others = state
        .db
        .collection::<Document>("users")
        .find(doc! { "_id": { "$ne": user.id } })
        .projection(doc! { "username": 1 })
        .await?;
    while others.advance().await? {
        let other = others.deserialize_current()?;
        let name = other.get_str("username").unwrap_or_default();
        if format!("{}/", sanitize_path_component(name)) == prefix {
            return Err(AppError::Conflict(format!(
                "The account `{name}` keeps its files in the same directory"
            )));
        }
    }

    let mut owned = HashSet::new();
    let mut tracked = HashSet::new();
    let mut files = state
        .db
        .collection::<File>("files")
        .find(doc! { "owner_id": user.id })
        .await?;
    while files.advance().await? {
        let file = files.deserialize_current()?;
        owned.insert(file.id);
        // Like `purge_file_blobs`: a trashed file no longer owns this path.
        if file.deleted_at.is_none() {
            tracked.insert((file.storage_id, file.storage_path));
        }
        if let Some(path) = file.trash_path {
            tracked.insert((file.storage_id, path));
        }
    }
    let versions = state.db.collection::<FileVersion>("file_versions");
    for blob in user_blobs(state, prefix).await? {
        if blob.1.starts_with(internal) || tracked.contains(&blob) {
            continue;
        }
        let version = versions.find_one(doc! { "storage_path": &blob.1 }).await?;
        if !version.is_some_and(|v| owned.contains(&v.file_id)) {
            return Err(untracked_error(&blob.1));
        }
    }
    Ok(())
}

/// Only the administrator purge route calls this. Keep the disabled user until
/// every backend confirms cleanup, including any files awaiting a rescan.
pub async fn purge_user(state: &AppState, user_id: ObjectId) -> Result<()> {
    let _guard = lock_owner(user_id).await;
    let users = state.db.collection::<User>("users");
    let filter = doc! { "_id": user_id, "status": "disabled", "deletion_pending": true };
    let user = users
        .find_one(filter.clone())
        .await?
        .ok_or_else(|| AppError::Conflict("Delete the account before purging it".into()))?;
    let prefix = format!(
        "{}/",
        crate::routes::files::sanitize_path_component(&user.username)
    );
    let internal = format!("{prefix}.uncloud/");
    check_purgeable(state, &user, &prefix, &internal).await?;

    remove_rows(state, user_id, ACCESS_COLLECTIONS).await?;
    purge_files(state, doc! { "owner_id": user_id })
        .await?
        .complete()?;
    purge_mail_blobs(state, user_id).await?;
    // What is left in `.uncloud` belongs to nothing, such as the messages of a
    // removed mail account. A rescan skips that directory, so it has to go here.
    for (storage_id, path) in user_blobs(state, &prefix).await? {
        if !path.starts_with(&internal) {
            return Err(untracked_error(&path));
        }
        state
            .storage
            .get_backend(storage_id)
            .await?
            .delete(&path)
            .await?;
    }
    remove_rows(state, user_id, USER_COLLECTIONS).await?;
    users.delete_one(filter).await?;
    Ok(())
}
