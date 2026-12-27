//! Trash, versions, moves and purges must neither lose nor overwrite content.

mod common;

use axum::http::StatusCode;
use common::TestApp;
use mongodb::bson::{doc, oid::ObjectId, Document};
use serde_json::{json, Value};

async fn folder(app: &TestApp, name: &str, parent: Option<&str>) -> String {
    let res = app
        .server
        .post("/api/folders")
        .json(&json!({ "name": name, "parent_id": parent }))
        .await;
    res.assert_status(StatusCode::CREATED);
    res.json::<Value>()["id"].as_str().unwrap().to_string()
}

async fn upload(app: &TestApp, name: &str, content: &str, parent: Option<&str>) -> String {
    let file = match parent {
        Some(parent) => {
            app.upload_to_folder(name, content.as_bytes(), "text/plain", parent)
                .await
        }
        None => app.upload(name, content.as_bytes(), "text/plain").await,
    };
    file["id"].as_str().expect("file id").to_string()
}

async fn replace(app: &TestApp, id: &str, content: &str) {
    use axum_test::multipart::{MultipartForm, Part};
    app.server
        .post(&format!("/api/files/{id}/content"))
        .multipart(MultipartForm::new().add_part(
            "file",
            Part::bytes(content.as_bytes().to_vec()).file_name("f"),
        ))
        .await
        .assert_status_ok();
}

async fn content(app: &TestApp, id: &str) -> String {
    let res = app.server.get(&format!("/api/files/{id}/download")).await;
    res.assert_status_ok();
    res.text()
}

async fn delete(app: &TestApp, path: &str) {
    app.server
        .delete(path)
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

async fn restore(app: &TestApp, id: &str, body: Value) -> StatusCode {
    app.server
        .post(&format!("/api/trash/{id}/restore"))
        .json(&body)
        .await
        .status_code()
}

async fn trash_names(app: &TestApp) -> Vec<String> {
    let mut names: Vec<String> = app
        .server
        .get("/api/trash")
        .await
        .json::<Vec<Value>>()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    names
}

async fn used_bytes(app: &TestApp) -> i64 {
    app.server.get("/api/auth/me").await.json::<Value>()["used_bytes"]
        .as_i64()
        .unwrap()
}

fn files_on_disk(dir: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_on_disk(&path));
        } else {
            found.push(path.display().to_string());
        }
    }
    found
}

// ── Restoring ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn restoring_a_renamed_folder_leaves_its_replacement_alone() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let old = folder(&app, "docs", None).await;
    let old_file = upload(&app, "a.txt", "old", Some(&old)).await;
    delete(&app, &format!("/api/folders/{old}")).await;

    let new = folder(&app, "docs", None).await;
    let new_file = upload(&app, "a.txt", "new", Some(&new)).await;

    assert_eq!(restore(&app, &old, json!({})).await, StatusCode::CONFLICT);
    assert_eq!(
        restore(&app, &old, json!({ "name": "docs (1)" })).await,
        StatusCode::OK
    );

    assert_eq!(content(&app, &new_file).await, "new");
    assert_eq!(content(&app, &old_file).await, "old");
}

#[tokio::test]
async fn restoring_a_file_follows_its_renamed_folder() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let first = folder(&app, "first", None).await;
    let trashed = upload(&app, "a.txt", "trashed", Some(&first)).await;
    delete(&app, &format!("/api/files/{trashed}")).await;

    app.server
        .put(&format!("/api/folders/{first}"))
        .json(&json!({ "name": "second" }))
        .await
        .assert_status_ok();
    let other = folder(&app, "first", None).await;
    let live = upload(&app, "a.txt", "live", Some(&other)).await;

    assert_eq!(restore(&app, &trashed, json!({})).await, StatusCode::OK);
    assert_eq!(content(&app, &live).await, "live");
    assert_eq!(content(&app, &trashed).await, "trashed");
}

#[tokio::test]
async fn restoring_a_folder_skips_items_trashed_before_it() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let docs = folder(&app, "docs", None).await;
    let earlier = upload(&app, "a.txt", "earlier", Some(&docs)).await;
    delete(&app, &format!("/api/files/{earlier}")).await;
    let current = upload(&app, "a.txt", "current", Some(&docs)).await;
    delete(&app, &format!("/api/folders/{docs}")).await;

    assert_eq!(restore(&app, &docs, json!({})).await, StatusCode::OK);
    assert_eq!(content(&app, &current).await, "current");
    assert_eq!(trash_names(&app).await, ["a.txt"]);

    assert_eq!(
        restore(&app, &earlier, json!({ "name": "b.txt" })).await,
        StatusCode::OK
    );
    assert_eq!(content(&app, &earlier).await, "earlier");
    assert_eq!(content(&app, &current).await, "current");
}

#[tokio::test]
async fn restoring_a_file_revives_its_folder_next_to_a_namesake() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let old = folder(&app, "docs", None).await;
    let old_file = upload(&app, "a.txt", "old", Some(&old)).await;
    delete(&app, &format!("/api/folders/{old}")).await;
    let new = folder(&app, "docs", None).await;
    let new_file = upload(&app, "a.txt", "new", Some(&new)).await;

    assert_eq!(restore(&app, &old_file, json!({})).await, StatusCode::OK);
    assert_eq!(content(&app, &old_file).await, "old");
    assert_eq!(content(&app, &new_file).await, "new");
}

#[tokio::test]
async fn same_name_deleted_twice_within_a_second_keeps_both() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let mut ids = Vec::new();
    for text in ["one", "two", "three"] {
        let id = upload(&app, "same.txt", text, None).await;
        delete(&app, &format!("/api/files/{id}")).await;
        ids.push((id, text));
    }
    for (index, (id, text)) in ids.iter().enumerate() {
        let name = json!({ "name": format!("{index}.txt") });
        assert_eq!(restore(&app, id, name).await, StatusCode::OK);
        assert_eq!(content(&app, id).await, *text);
    }
}

#[tokio::test]
async fn a_file_without_its_blob_can_be_deleted_and_purged() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "gone.txt", "x", None).await;
    std::fs::remove_file(app.storage_path().join("alice/gone.txt")).unwrap();
    delete(&app, &format!("/api/files/{id}")).await;
    assert_eq!(trash_names(&app).await, ["gone.txt"]);

    let successor = upload(&app, "gone.txt", "new", None).await;
    delete(&app, "/api/trash").await;
    assert_eq!(content(&app, &successor).await, "new");
}

// ── Versions ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_restored_version_stays_available() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "v.txt", "one", None).await;
    // All within the same second: archived paths must still differ.
    replace(&app, &id, "two").await;
    replace(&app, &id, "three").await;

    let versions_url = format!("/api/files/{id}/versions");
    let versions: Vec<Value> = app.server.get(&versions_url).await.json();
    let first = versions
        .iter()
        .find(|v| v["version"] == 1)
        .expect("version 1")["id"]
        .as_str()
        .unwrap()
        .to_string();

    for _ in 0..2 {
        app.server
            .post(&format!("{versions_url}/{first}/restore"))
            .await
            .assert_status_ok();
        assert_eq!(content(&app, &id).await, "one");
    }

    let versions: Vec<Value> = app.server.get(&versions_url).await.json();
    let mut contents = Vec::new();
    for version in &versions {
        let version_id = version["id"].as_str().unwrap();
        let res = app
            .server
            .get(&format!("{versions_url}/{version_id}"))
            .await;
        res.assert_status_ok();
        contents.push(res.text());
    }
    contents.sort();
    assert_eq!(contents, ["one", "one", "three", "two"]);
}

// ── Purging ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn emptying_the_trash_frees_blobs_versions_and_quota() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "v.txt", "one", None).await;
    replace(&app, &id, "three").await;
    assert_eq!(used_bytes(&app).await, 5);
    delete(&app, &format!("/api/files/{id}")).await;
    assert_eq!(used_bytes(&app).await, 5, "trash still counts");

    delete(&app, "/api/trash").await;
    assert_eq!(used_bytes(&app).await, 0);
    assert_eq!(
        files_on_disk(&app.storage_path().join("alice")),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn deleting_a_user_retains_files_until_explicit_admin_purge() {
    let app = TestApp::new().await;
    let user = app.register_and_login("bob").await;
    upload(&app, "private.txt", "secret", None).await;
    app.server
        .post("/api/v1/auth/tokens")
        .json(&json!({ "name": "t" }))
        .await;
    app.create_admin_and_login("boss", "password123!").await;
    upload(&app, "kept.txt", "kept", None).await;

    let id = user["id"].as_str().unwrap();
    let path = format!("/api/admin/users/{id}");
    let purge = format!("{path}/purge");
    app.server
        .delete(&purge)
        .await
        .assert_status(StatusCode::CONFLICT);
    delete(&app, &path).await;
    delete(&app, &path).await;
    let users = app.db.collection::<Document>("users");
    let filter = doc! { "_id": ObjectId::parse_str(id).unwrap() };
    let retained = users.find_one(filter.clone()).await.unwrap().unwrap();
    assert_eq!(retained.get_str("status").unwrap(), "disabled");
    assert!(retained.get_bool("deletion_pending").unwrap());
    assert_eq!(
        std::fs::read(app.storage_path().join("bob/private.txt")).unwrap(),
        b"secret"
    );
    for action in ["enable", "approve"] {
        app.server
            .post(&format!("{path}/{action}"))
            .await
            .assert_status(StatusCode::CONFLICT);
    }
    assert_eq!(
        app.db
            .collection::<Document>("api_tokens")
            .count_documents(doc! { "user_id": ObjectId::parse_str(id).unwrap() })
            .await
            .unwrap(),
        0
    );

    // A storage error must preserve both the owner and the file row for retry.
    let blob = app.storage_path().join("bob/private.txt");
    std::fs::rename(&blob, blob.with_extension("bak")).unwrap();
    std::fs::create_dir(&blob).unwrap();
    assert!(!app.server.delete(&purge).await.status_code().is_success());
    assert!(users.find_one(filter).await.unwrap().is_some());
    std::fs::remove_dir(&blob).unwrap();
    std::fs::rename(blob.with_extension("bak"), &blob).unwrap();
    let orphan = app.storage_path().join("bob/untracked.txt");
    std::fs::write(&orphan, b"untracked").unwrap();
    app.server
        .delete(&purge)
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&orphan).unwrap(), b"untracked");
    assert_eq!(
        std::fs::read(&blob).unwrap(),
        b"secret",
        "a refused purge deletes nothing"
    );
    std::fs::remove_file(orphan).unwrap();
    // Removing a mail account leaves its messages behind, and a rescan skips them.
    let mail = app.storage_path().join("bob/.uncloud/mail/v1/accounts/1");
    std::fs::create_dir_all(&mail).unwrap();
    std::fs::write(mail.join("raw.eml"), b"mail").unwrap();
    delete(&app, &purge).await;

    assert!(files_on_disk(&app.storage_path().join("bob")).is_empty());
    assert_eq!(files_on_disk(&app.storage_path().join("boss")).len(), 1);
    let id = ObjectId::parse_str(id).unwrap();
    for (collection, field) in [
        ("files", "owner_id"),
        ("api_tokens", "user_id"),
        ("users", "_id"),
    ] {
        let left = app
            .db
            .collection::<Document>(collection)
            .count_documents(doc! { field: id })
            .await
            .unwrap();
        assert_eq!(left, 0, "{collection}");
    }
}

#[tokio::test]
async fn purge_spares_an_account_sharing_the_directory() {
    let app = TestApp::new().await;
    let user = app.register_and_login("a_b").await;
    let id = user["id"].as_str().unwrap();
    app.create_admin_and_login("boss", "password123!").await;
    // Usernames like this could be registered in the past.
    app.db
        .collection::<Document>("users")
        .update_one(
            doc! { "username": "boss" },
            doc! { "$set": { "username": "a\\b" } },
        )
        .await
        .unwrap();
    let kept = upload(&app, "kept.txt", "kept", None).await;

    let path = format!("/api/admin/users/{id}");
    delete(&app, &path).await;
    app.server
        .delete(&format!("{path}/purge"))
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(content(&app, &kept).await, "kept");
}

#[tokio::test]
async fn a_failing_storage_does_not_hold_up_other_trash() {
    use uncloud_server::services::purge::purge_trash;
    let app = TestApp::new().await;
    let files = app.db.collection::<Document>("files");
    app.register_and_login("alice").await;
    let outer = folder(&app, "outer", None).await;
    let inner = folder(&app, "inner", Some(&outer)).await;
    let stuck = upload(&app, "stuck.txt", "stuck", Some(&inner)).await;
    delete(&app, &format!("/api/folders/{outer}")).await;
    let loose = upload(&app, "loose.txt", "x", None).await;
    delete(&app, &format!("/api/files/{loose}")).await;
    let empty = folder(&app, "empty", None).await;
    delete(&app, &format!("/api/folders/{empty}")).await;

    let by_id = doc! { "_id": ObjectId::parse_str(&stuck).unwrap() };
    let row = files.find_one(by_id.clone()).await.unwrap().unwrap();
    let storage_id = row.get_object_id("storage_id").unwrap();
    let set_storage =
        |id: ObjectId| files.update_one(by_id.clone(), doc! { "$set": { "storage_id": id } });
    set_storage(ObjectId::new()).await.unwrap();

    app.server
        .delete("/api/trash")
        .await
        .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    let left = trash_names(&app).await;
    assert!(!left.contains(&"loose.txt".to_string()), "{left:?}");
    assert!(!left.contains(&"empty".to_string()), "{left:?}");

    for name in ["user1", "user2", "user3", "user4"] {
        app.register_and_login(name).await;
        let id = upload(&app, "x.txt", "x", None).await;
        delete(&app, &format!("/api/files/{id}")).await;
    }
    let (purged, _) = purge_trash(&app.state, doc! {}).await.unwrap();
    assert_eq!((purged.count, purged.failed), (4, 1));

    set_storage(storage_id).await.unwrap();
    app.login("alice", "password123!").await;
    assert_eq!(restore(&app, &stuck, json!({})).await, StatusCode::OK);
    assert_eq!(content(&app, &stuck).await, "stuck");
}

#[tokio::test]
async fn expired_demo_retains_trash_and_username() {
    use uncloud_server::services::purge::{purge_trash, retain_user};
    let app = TestApp::with_registration(uncloud_server::config::RegistrationMode::Demo).await;
    let demo = app.server.post("/api/auth/demo").await.json::<Value>();
    let id = ObjectId::parse_str(demo["id"].as_str().unwrap()).unwrap();
    let file = upload(&app, "keep.txt", "retained", None).await;
    delete(&app, &format!("/api/files/{file}")).await;
    app.db
        .collection::<Document>("users")
        .update_one(
            doc! { "_id": id },
            doc! { "$set": { "created_at": mongodb::bson::DateTime::from_millis(0) } },
        )
        .await
        .unwrap();
    assert_eq!(
        app.state.auth.expired_demo_accounts().await.unwrap(),
        vec![id]
    );
    retain_user(&app.state, id).await.unwrap();
    assert!(app
        .state
        .auth
        .expired_demo_accounts()
        .await
        .unwrap()
        .is_empty());
    assert_eq!(purge_trash(&app.state, doc! {}).await.unwrap().0.count, 0);
    let row = app
        .db
        .collection::<Document>("files")
        .find_one(doc! { "owner_id": id })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read(app.storage_path().join(row.get_str("trash_path").unwrap())).unwrap(),
        b"retained"
    );
}

// ── Folder tree ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_folder_cannot_be_moved_or_copied_into_itself() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let a = folder(&app, "a", None).await;
    let b = folder(&app, "b", Some(&a)).await;
    let c = folder(&app, "c", Some(&b)).await;

    for target in [&a, &b, &c] {
        app.server
            .put(&format!("/api/folders/{a}"))
            .json(&json!({ "parent_id": target }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
        app.server
            .post(&format!("/api/folders/{a}/copy"))
            .json(&json!({ "parent_id": target, "name": "copy" }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    app.server
        .put(&format!("/api/folders/{c}"))
        .json(&json!({ "parent_id": a }))
        .await
        .assert_status_ok();
}

#[tokio::test]
async fn folder_copy_is_deep_and_respects_the_quota() {
    let app = TestApp::new().await;
    let user = app.register_and_login("alice").await;
    let a = folder(&app, "a", None).await;
    let b = folder(&app, "b", Some(&a)).await;
    upload(&app, "deep.txt", "deep", Some(&b)).await;

    let copy = json!({ "parent_id": "", "name": "copy" });
    app.server
        .post(&format!("/api/folders/{a}/copy"))
        .json(&copy)
        .await
        .assert_status(StatusCode::CREATED);
    assert_eq!(used_bytes(&app).await, 8);
    assert_eq!(
        std::fs::read(app.storage_path().join("alice/copy/b/deep.txt")).unwrap(),
        b"deep"
    );

    let id = ObjectId::parse_str(user["id"].as_str().unwrap()).unwrap();
    app.db
        .collection::<Document>("users")
        .update_one(
            doc! { "_id": id },
            doc! { "$set": { "quota_bytes": 10_i64 } },
        )
        .await
        .unwrap();
    app.server
        .post(&format!("/api/folders/{a}/copy"))
        .json(&json!({ "parent_id": "", "name": "copy 2" }))
        .await
        .assert_status(StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn names_cannot_point_outside_their_folder() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let docs = folder(&app, "docs", None).await;
    let file = upload(&app, "a.txt", "a", None).await;

    for name in ["..", ".", "", "a/b"] {
        app.server
            .post("/api/folders")
            .json(&json!({ "name": name }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
        for url in [format!("/api/folders/{docs}"), format!("/api/files/{file}")] {
            app.server
                .put(&url)
                .json(&json!({ "name": name }))
                .await
                .assert_status(StatusCode::BAD_REQUEST);
        }
    }
}

// ── Shared folders ───────────────────────────────────────────────────────────

#[tokio::test]
async fn editing_a_shared_file_charges_its_owner() {
    let app = TestApp::new().await;
    app.register("bob", "bob@example.com", "password123!").await;
    app.register_and_login("alice").await;
    let shared = folder(&app, "shared", None).await;
    let id = upload(&app, "a.txt", "1", Some(&shared)).await;
    app.server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": shared,
            "grantee_username": "bob",
            "permission": "read_write",
        }))
        .await
        .assert_status_success();

    app.login("bob", "password123!").await;
    replace(&app, &id, "12345").await;
    assert_eq!(used_bytes(&app).await, 0);
    app.login("alice", "password123!").await;
    assert_eq!(used_bytes(&app).await, 5);
}

// ── Chunked uploads ──────────────────────────────────────────────────────────

#[tokio::test]
async fn chunked_upload_enforces_order_and_size() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let init: Value = app
        .server
        .post("/api/uploads/init")
        .json(&json!({ "filename": "c.bin", "size": 10, "chunk_size": 4 }))
        .await
        .json();
    let base = format!("/api/uploads/{}", init["upload_id"].as_str().unwrap());
    let send = |index: i32, body: &'static [u8]| {
        let request = app
            .server
            .post(&format!("{base}/chunk?index={index}"))
            .bytes(body.into());
        async move { request.await.status_code() }
    };

    assert_eq!(send(-1, b"aaaa").await, StatusCode::BAD_REQUEST);
    assert_eq!(send(3, b"aaaa").await, StatusCode::BAD_REQUEST);
    assert_eq!(send(0, b"aaaaaaaaaaaa").await, StatusCode::BAD_REQUEST);
    assert_eq!(send(1, b"bbbb").await, StatusCode::CONFLICT);
    assert_eq!(send(0, b"aaaa").await, StatusCode::OK);
    assert_eq!(send(0, b"aaaa").await, StatusCode::OK, "resend is harmless");
    assert_eq!(send(1, b"bbbb").await, StatusCode::OK);
    assert_eq!(send(2, b"cc").await, StatusCode::OK);

    let file: Value = app.server.post(&format!("{base}/complete")).await.json();
    assert_eq!(
        content(&app, file["id"].as_str().unwrap()).await,
        "aaaabbbbcc"
    );

    for bad in [json!(0), json!(-4), json!(i64::MAX)] {
        app.server
            .post("/api/uploads/init")
            .json(&json!({ "filename": "c2.bin", "size": 10, "chunk_size": bad }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn a_replacement_based_on_outdated_content_is_refused() {
    use axum_test::multipart::{MultipartForm, Part};
    use sha2::{Digest, Sha256};

    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "vault.kdbx", "one", None).await;
    let based_on = |base: &str, new: &str| {
        let checksum = hex::encode(Sha256::digest(base));
        app.server
            .post(&format!(
                "/api/files/{id}/content?expected_checksum={checksum}"
            ))
            .multipart(MultipartForm::new().add_part(
                "file",
                Part::bytes(new.as_bytes().to_vec()).file_name("vault.kdbx"),
            ))
    };

    based_on("one", "two").await.assert_status_ok();
    based_on("one", "three")
        .await
        .assert_status(StatusCode::CONFLICT);
    assert_eq!(content(&app, &id).await, "two");

    // The refused attempt leaves no version behind.
    let versions: Value = app
        .server
        .get(&format!("/api/files/{id}/versions"))
        .await
        .json();
    assert_eq!(versions.as_array().unwrap().len(), 1);

    based_on("two", "three").await.assert_status_ok();
    assert_eq!(content(&app, &id).await, "three");
    app.cleanup().await;
}

#[tokio::test]
async fn reopening_a_recent_vault_keeps_its_folder_path() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "vault.kdbx", "x", None).await;
    let add = |body: Value| app.server.post("/api/vault-recents").json(&body);

    add(json!({ "file_id": id, "file_name": "vault.kdbx", "folder_path": "Private/Keys" }))
        .await
        .assert_status_ok();
    let list: Value = add(json!({ "file_id": id, "file_name": "vault.kdbx" }))
        .await
        .json();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["folder_path"], "Private/Keys");
    app.cleanup().await;
}

#[tokio::test]
async fn concurrent_replacements_of_the_same_revision_have_one_winner() {
    use axum_test::multipart::{MultipartForm, Part};
    use sha2::{Digest, Sha256};

    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "vault.kdbx", "one", None).await;
    let based_on = |base: &str, new: &str| {
        let checksum = hex::encode(Sha256::digest(base));
        app.server
            .post(&format!(
                "/api/files/{id}/content?expected_checksum={checksum}"
            ))
            .multipart(MultipartForm::new().add_part(
                "file",
                Part::bytes(new.as_bytes().to_vec()).file_name("vault.kdbx"),
            ))
    };

    let (a, b) = tokio::join!(async { based_on("one", "two").await }, async {
        based_on("one", "three").await
    });
    let winner = match (a.status_code(), b.status_code()) {
        (StatusCode::OK, StatusCode::CONFLICT) => "two",
        (StatusCode::CONFLICT, StatusCode::OK) => "three",
        statuses => panic!("expected exactly one successful replacement: {statuses:?}"),
    };
    assert_eq!(content(&app, &id).await, winner);
    let versions: Vec<Value> = app
        .server
        .get(&format!("/api/files/{id}/versions"))
        .await
        .json();
    assert_eq!(versions.len(), 1);
    based_on(winner, "four").await.assert_status_ok();
    app.cleanup().await;
}

/// Saves the file over and over while `disturb` moves it around, and checks
/// after every round that a successful save is what the file holds.
async fn save_while<F: std::future::Future<Output = ()>>(
    app: &TestApp,
    id: &str,
    mut disturb: impl FnMut(usize) -> F,
) {
    use axum_test::multipart::{MultipartForm, Part};
    let mut expected = content(app, id).await;
    for round in 0..40 {
        let new = format!("text {round}");
        let save = async {
            // Another moment of the save in every round.
            tokio::time::sleep(std::time::Duration::from_micros(round as u64 * 150)).await;
            app.server
                .post(&format!("/api/files/{id}/content"))
                .multipart(
                    MultipartForm::new()
                        .add_part("file", Part::bytes(new.as_bytes().to_vec()).file_name("f")),
                )
                .await
        };
        let (saved, ()) = tokio::join!(save, disturb(round));
        match saved.status_code() {
            StatusCode::OK => expected = new,
            StatusCode::NOT_FOUND => {}
            other => panic!("round {round}: {other} {}", saved.text()),
        }
        assert_eq!(content(app, id).await, expected, "round {round}");
    }
}

#[tokio::test]
async fn a_save_during_a_rename_is_kept() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let id = upload(&app, "notes.txt", "start", None).await;
    save_while(&app, &id, |round| {
        let request = app
            .server
            .put(&format!("/api/files/{id}"))
            .json(&json!({ "name": format!("notes{round}.txt") }));
        async move {
            request.await.assert_status_ok();
        }
    })
    .await;
    app.cleanup().await;
}

#[tokio::test]
async fn a_save_during_a_folder_rename_is_kept() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let parent = folder(&app, "Notes", None).await;
    let id = upload(&app, "notes.txt", "start", Some(&parent)).await;
    save_while(&app, &id, |round| {
        let request = app
            .server
            .put(&format!("/api/folders/{parent}"))
            .json(&json!({ "name": format!("Notes{round}") }));
        async move {
            request.await.assert_status_ok();
        }
    })
    .await;
    app.cleanup().await;
}

#[tokio::test]
async fn a_save_during_a_folder_deletion_is_kept_in_the_trash() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let parent = folder(&app, "Notes", None).await;
    let id = upload(&app, "notes.txt", "start", Some(&parent)).await;
    save_while(&app, &id, |_| {
        let app = &app;
        let (parent, id) = (&parent, &id);
        async move {
            delete(app, &format!("/api/folders/{parent}")).await;
            // The save may still be waiting for its turn.
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            assert!(restore(app, parent, json!({})).await.is_success());
            app.server
                .get(&format!("/api/files/{id}"))
                .await
                .assert_status_ok();
        }
    })
    .await;
    app.cleanup().await;
}

#[tokio::test]
async fn moving_out_of_a_share_during_upload_prevents_the_save() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let app = TestApp::new().await;
    app.register("bob", "bob@example.com", "password123!").await;
    app.register_and_login("alice").await;
    let shared = folder(&app, "shared", None).await;
    let id = upload(&app, "a.txt", "original", Some(&shared)).await;
    app.server
        .post("/api/folder-shares")
        .json(&json!({"folder_id": shared, "grantee_username": "bob", "permission": "read_write"}))
        .await
        .assert_status_success();

    let bob = app
        .server
        .post("/api/auth/login")
        .json(&json!({"username": "bob", "password": "password123!"}))
        .await;
    app.login("alice", "password123!").await;

    // Multipart reads the body only after the initial permission check.
    let move_file = app
        .server
        .put(&format!("/api/files/{id}"))
        .json(&json!({"parent_id": ""}));
    let body = Body::from_stream(futures::stream::once(async move {
        move_file.await.assert_status_ok();
        Ok::<_, std::io::Error>("--test\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\n\r\nreplacement\r\n--test--\r\n")
    }));
    let request = Request::post(format!("/api/files/{id}/content"))
        .header(
            "Cookie",
            format!("session={}", bob.cookie("session").value()),
        )
        .header("Content-Type", "multipart/form-data; boundary=test")
        .body(body)
        .unwrap();
    let result = uncloud_server::routes::create_router(app.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
    assert_eq!(content(&app, &id).await, "original");
    app.cleanup().await;
}
