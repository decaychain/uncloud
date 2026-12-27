//! Integration tests for the backup pipeline.
//!
//! The document-level dump tests are marked `#[ignore]`:
//!
//!     cargo test -p uncloud-server --test backup -- --ignored
//!
//! The end-to-end test drives the real `uncloud-server backup` commands
//! against a repository on local disk.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use mongodb::bson::{doc, oid::ObjectId, Document};
use testcontainers::core::WaitFor;
use testcontainers::{runners::AsyncRunner, GenericImage, ImageExt};

use common::TestApp;
use uncloud_server::backup::dump;
use uncloud_server::services::StorageService;

static MONGO_PORT: OnceLock<u16> = OnceLock::new();

fn mongo_port() -> u16 {
    *MONGO_PORT.get_or_init(|| {
        std::thread::spawn(|| {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let rt: &'static tokio::runtime::Runtime = Box::leak(Box::new(rt));
            rt.block_on(async {
                let container = GenericImage::new("mongo", "7")
                    .with_exposed_port(27017.into())
                    .with_wait_for(WaitFor::message_on_stdout("Waiting for connections"))
                    .with_cmd(vec!["mongod", "--wiredTigerCacheSizeGB", "0.25"])
                    .start()
                    .await
                    .expect("start mongo");
                let port = container
                    .get_host_port_ipv4(27017)
                    .await
                    .expect("mongo port");
                Box::leak(Box::new(container));
                port
            })
        })
        .join()
        .expect("mongo thread")
    })
}

async fn fresh_db(name: &str) -> mongodb::Database {
    let uri = format!("mongodb://127.0.0.1:{}", mongo_port());
    let client = mongodb::Client::with_uri_str(&uri).await.expect("connect");
    let db = client.database(name);
    db.drop().await.ok();
    db
}

/// Round-trip a real BSON document through `dump_collection` and
/// `json_to_document` and assert structural equivalence. This is the most
/// load-bearing test for restore correctness — if EJSON round-trip is
/// lossless on our domain types, restore can rely on it.
#[tokio::test]
#[ignore]
async fn dump_roundtrips_real_documents_via_ejson() {
    let db = fresh_db("uncloud_backup_dump_roundtrip").await;

    let doc1 = doc! {
        "_id": ObjectId::new(),
        "username": "alice",
        "created_at": bson::DateTime::from_millis(1_730_000_000_000),
        "tags": ["a", "b", "c"],
        "metadata": {
            "active": true,
            "score": 42i64,
            "pi": 3.14,
        },
    };
    let doc2 = doc! {
        "_id": ObjectId::new(),
        "username": "bob",
        "created_at": bson::DateTime::from_millis(1_731_500_000_500),
        "tags": [],
        "metadata": { "active": false, "score": -7i64 },
    };
    let coll = db.collection::<Document>("users");
    coll.insert_many([&doc1, &doc2]).await.unwrap();

    let mut buf: Vec<u8> = Vec::new();
    let rows = dump::dump_collection(&db, "users", &mut buf).await.unwrap();
    assert_eq!(rows, 2);

    let text = String::from_utf8(buf).expect("ndjson is utf-8");
    let parsed: Vec<Document> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            dump::json_to_document(v).unwrap()
        })
        .collect();
    assert_eq!(parsed.len(), 2);

    // Order-insensitive comparison — Mongo's insert order is not guaranteed
    // across cursor reads.
    let by_id = |d: &Document| d.get_object_id("_id").unwrap();
    let originals: std::collections::HashMap<ObjectId, &Document> =
        [&doc1, &doc2].iter().map(|d| (by_id(d), *d)).collect();
    for got in &parsed {
        let id = by_id(got);
        let original = originals
            .get(&id)
            .unwrap_or_else(|| panic!("got unexpected id {id}"));
        assert_eq!(got, *original, "round-trip mismatch on id {id}");
    }
}

/// Verify the manifest written alongside the dumped collections has the
/// fields restore relies on (schema_version, per-collection counts).
#[tokio::test]
#[ignore]
async fn dump_all_writes_manifest_with_counts() {
    let db = fresh_db("uncloud_backup_manifest").await;
    db.collection::<Document>("users")
        .insert_one(doc! { "_id": ObjectId::new(), "username": "carol" })
        .await
        .unwrap();
    db.collection::<Document>("folders")
        .insert_many([
            doc! { "_id": ObjectId::new(), "owner_id": ObjectId::new(), "name": "a" },
            doc! { "_id": ObjectId::new(), "owner_id": ObjectId::new(), "name": "b" },
        ])
        .await
        .unwrap();

    let dir = tempfile::TempDir::new().unwrap();
    let counts = dump::dump_all(&db, dir.path()).await.unwrap();

    // Verify manifest.json present with expected shape.
    let manifest_bytes = tokio::fs::read(dir.path().join("manifest.json"))
        .await
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();
    assert_eq!(manifest["schema_version"], dump::SCHEMA_VERSION);
    let collections = manifest["collections"].as_array().unwrap();
    assert!(collections
        .iter()
        .any(|c| c["name"] == "users" && c["rows"] == 1));
    assert!(collections
        .iter()
        .any(|c| c["name"] == "folders" && c["rows"] == 2));

    // And a per-collection jsonl exists for at least the seeded ones.
    let users_path = dir.path().join("users.jsonl");
    assert!(tokio::fs::metadata(&users_path).await.is_ok());
    let users_bytes = tokio::fs::read(&users_path).await.unwrap();
    let users_text = String::from_utf8(users_bytes).unwrap();
    let lines: Vec<&str> = users_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1);

    // And the returned counts match.
    let users_count = counts.iter().find(|(n, _)| n == "users").unwrap().1;
    assert_eq!(users_count, 1);
    let folders_count = counts.iter().find(|(n, _)| n == "folders").unwrap().1;
    assert_eq!(folders_count, 2);
}

/// Regression guard for "forgot to add a new collection to the backup
/// allowlist". Without an assertion like this, a new feature (Finance,
/// Tasks, …) can ship its collection and a backup will silently drop
/// it on restore. We dump into an empty database — `dump_all` is
/// expected to still produce a manifest entry + an empty `.jsonl` file
/// for every name in `COLLECTION_ALLOWLIST`.
#[tokio::test]
#[ignore]
async fn dump_all_produces_jsonl_and_manifest_for_every_allowlisted_collection() {
    let db = fresh_db("uncloud_backup_allowlist_coverage").await;
    let dir = tempfile::TempDir::new().unwrap();
    let counts = dump::dump_all(&db, dir.path()).await.unwrap();

    let manifest_bytes = tokio::fs::read(dir.path().join("manifest.json"))
        .await
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes).unwrap();
    let manifest_names: std::collections::HashSet<&str> = manifest["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    let counts_names: std::collections::HashSet<&str> =
        counts.iter().map(|(n, _)| n.as_str()).collect();

    for &name in dump::COLLECTION_ALLOWLIST {
        assert!(
            manifest_names.contains(name),
            "manifest is missing allowlisted collection `{name}` \
             — new collection added without updating dump::COLLECTION_ALLOWLIST?"
        );
        assert!(
            counts_names.contains(name),
            "dump_all returned no count entry for `{name}`"
        );
        let path = dir.path().join(format!("{name}.jsonl"));
        assert!(
            tokio::fs::metadata(&path).await.is_ok(),
            "missing per-collection jsonl for `{name}` at {path:?}"
        );
    }
}

struct BackupCli {
    dir: PathBuf,
    config: PathBuf,
}

impl BackupCli {
    fn new(dir: &Path, name: &str, app: &TestApp, db: &str, files: &Path) -> Self {
        let config = dir.join(format!("{name}.yaml"));
        let yaml = serde_json::json!({
            "server": { "host": "127.0.0.1", "port": 0 },
            "database": { "uri": app.state.config.database.uri, "name": db },
            "storage": { "default_path": files },
            "auth": { "session_duration_hours": 24, "registration": "open" },
            "uploads": {
                "max_chunk_size": 1_000_000,
                "max_file_size": 0,
                "temp_cleanup_hours": 24,
            },
            "backup": { "targets": [{
                "name": "local",
                "repo": dir.join("repo"),
                "password": "test-password",
            }]},
        });
        std::fs::write(&config, serde_yaml::to_string(&yaml).unwrap()).unwrap();
        Self {
            dir: dir.to_path_buf(),
            config,
        }
    }

    /// Returns the output on success and on failure.
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new(env!("CARGO_BIN_EXE_uncloud-server"))
            .arg("backup")
            .args(args)
            .current_dir(&self.dir)
            .env("CONFIG_PATH", &self.config)
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("HOSTNAME", "test")
            .env("RUST_LOG", "uncloud_server=info")
            .output()
            .expect("run uncloud-server");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() {
            Ok(text)
        } else {
            Err(text)
        }
    }
}

fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files_below(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The second snapshot reuses unchanged entries from the first. A new text
/// and a move that both leave the sizes as they were must still be in it.
#[tokio::test]
async fn second_snapshot_has_changes_of_the_same_size() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let mut folders = Vec::new();
    for name in ["one", "two"] {
        let res = app
            .server
            .post("/api/folders")
            .json(&serde_json::json!({ "name": name }))
            .await;
        folders.push(
            res.json::<serde_json::Value>()["id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    let edited = app.upload("edited.txt", b"first text", "text/plain").await;
    let moved = app
        .upload_to_folder("moved.txt", b"stays", "text/plain", &folders[0])
        .await;
    let edited_id = edited["id"].as_str().unwrap();
    let moved_id = moved["id"].as_str().unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let source = BackupCli::new(
        tmp.path(),
        "source",
        &app,
        app.db.name(),
        app.storage_path(),
    );
    source.run(&["init", "--target", "local"]).unwrap();
    source.run(&["create", "--target", "local"]).unwrap();

    use axum_test::multipart::{MultipartForm, Part};
    app.server
        .post(&format!("/api/files/{edited_id}/content"))
        .multipart(MultipartForm::new().add_part(
            "file",
            Part::bytes(b"other text".to_vec()).file_name("edited.txt"),
        ))
        .await
        .assert_status_ok();
    app.server
        .put(&format!("/api/files/{moved_id}"))
        .json(&serde_json::json!({ "parent_id": folders[1] }))
        .await
        .assert_status_ok();
    source.run(&["create", "--target", "local"]).unwrap();
    source
        .run(&["check", "--target", "local", "--read-data"])
        .unwrap();

    let restored_files = tempfile::tempdir().unwrap();
    let restored_name = format!("{}_restored", app.db.name());
    let restored = app.db.client().database(&restored_name);
    let mut storage = app.state.config.storage.clone();
    storage.default_path = Some(restored_files.path().to_path_buf());
    StorageService::new(&restored, &storage).await.unwrap();
    let target = BackupCli::new(
        tmp.path(),
        "restored",
        &app,
        &restored_name,
        restored_files.path(),
    );
    target
        .run(&["restore", "--target", "local", "--yes"])
        .unwrap();

    let files = restored.collection::<Document>("files");
    let id = |s: &str| ObjectId::parse_str(s).unwrap();
    let doc = files
        .find_one(doc! { "_id": id(moved_id) })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(doc.get_object_id("parent_id").unwrap(), id(&folders[1]));
    let doc = files
        .find_one(doc! { "_id": id(edited_id) })
        .await
        .unwrap()
        .unwrap();
    let path = restored_files
        .path()
        .join(doc.get_str("storage_path").unwrap());
    assert_eq!(std::fs::read(path).unwrap(), b"other text");

    for pack in files_below(&tmp.path().join("repo/data")) {
        let mut bytes = std::fs::read(&pack).unwrap();
        bytes[0] ^= 0xff;
        #[cfg(unix)]
        std::fs::set_permissions(&pack, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        #[cfg(windows)]
        {
            let mut permissions = pack.metadata().unwrap().permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(&pack, permissions).unwrap();
        }
        std::fs::write(&pack, bytes).unwrap();
    }
    let output = source
        .run(&["check", "--target", "local", "--read-data"])
        .expect_err("check must fail on a damaged repository");
    assert!(output.contains("the repository has errors"), "{output}");
    assert!(output.contains("error checking pack"), "{output}");

    restored.drop().await.ok();
    app.cleanup().await;
}
