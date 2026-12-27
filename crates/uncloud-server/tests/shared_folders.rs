mod common;

use axum::http::StatusCode;
use bson::doc;
use common::TestApp;
use mongodb::bson::oid::ObjectId;
use serde_json::{json, Value};
use uncloud_common::{GalleryInclude, MusicInclude};
use uncloud_server::models::{File, Folder, UserRole};
use uncloud_server::services::events::Event;

const PASSWORD: &str = "password123!";

async fn create_folder(app: &TestApp, name: &str, parent_id: Option<&str>) -> String {
    let res = app
        .server
        .post("/api/folders")
        .json(&json!({ "name": name, "parent_id": parent_id }))
        .await;
    res.assert_status(StatusCode::CREATED);
    res.json::<Value>()["id"].as_str().unwrap().to_string()
}

async fn share(app: &TestApp, folder_id: &str, grantee: &str, permission: &str) -> String {
    let res = app
        .server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": folder_id,
            "grantee_username": grantee,
            "permission": permission,
        }))
        .await;
    res.assert_status(StatusCode::CREATED);
    res.json::<Value>()["id"].as_str().unwrap().to_string()
}

/// Alice shares "Shared" with Bob. Leaves Alice signed in.
/// Returns `(folder_id, share_id)`.
async fn shared_with_bob(app: &TestApp, permission: &str) -> (String, String) {
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let folder = create_folder(app, "Shared", None).await;
    let share_id = share(app, &folder, "bob", permission).await;
    (folder, share_id)
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("id")
}

async fn user_id(app: &TestApp, username: &str) -> ObjectId {
    app.db
        .collection::<bson::Document>("users")
        .find_one(doc! { "username": username })
        .await
        .unwrap()
        .unwrap()
        .get_object_id("_id")
        .unwrap()
}

#[tokio::test]
async fn library_listings_refuse_other_peoples_folders() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let private = create_folder(&app, "Private", None).await;
    app.upload_to_folder("holiday.jpg", b"not a picture", "image/jpeg", &private)
        .await;
    app.upload_to_folder("memo.mp3", b"not a song", "audio/mpeg", &private)
        .await;

    app.register_and_login("mallory").await;
    for path in ["gallery", "music/tracks"] {
        app.server
            .get(&format!("/api/{path}?folder_id={private}"))
            .await
            .assert_status(StatusCode::NOT_FOUND);
    }

    app.login("alice", PASSWORD).await;
    let gallery: Value = app
        .server
        .get(&format!("/api/gallery?folder_id={private}"))
        .await
        .json();
    assert_eq!(gallery["files"].as_array().unwrap().len(), 1);
    app.cleanup().await;
}

#[tokio::test]
async fn library_listings_open_shared_folders() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_only").await;
    app.upload_to_folder("holiday.jpg", b"not a picture", "image/jpeg", &folder)
        .await;

    app.login("bob", PASSWORD).await;
    let gallery: Value = app
        .server
        .get(&format!("/api/gallery?folder_id={folder}"))
        .await
        .json();
    assert_eq!(gallery["files"].as_array().unwrap().len(), 1);
    app.cleanup().await;
}

#[tokio::test]
async fn paging_keeps_items_that_share_a_timestamp() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let owner = user_id(&app, "alice").await;
    let mut folder = Folder::new(owner, None, "Media".into());
    folder.gallery_include = GalleryInclude::Include;
    folder.music_include = MusicInclude::Include;
    app.db
        .collection::<Folder>("folders")
        .insert_one(&folder)
        .await
        .unwrap();

    let now = chrono::Utc::now();
    for (kind, ext) in [("image/jpeg", "jpg"), ("audio/mpeg", "mp3")] {
        for n in 0..5 {
            let name = format!("{n}.{ext}");
            let mut file = File::new(
                ObjectId::new(),
                format!("alice/{name}"),
                owner,
                Some(folder.id),
                name,
                kind.to_string(),
                1,
                "00".into(),
            );
            file.created_at = now;
            app.db
                .collection::<File>("files")
                .insert_one(&file)
                .await
                .unwrap();
        }
    }

    for (path, list) in [("gallery", "files"), ("music/tracks", "tracks")] {
        let mut names = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let mut request = app
                .server
                .get(&format!("/api/{path}"))
                .add_query_param("limit", 2);
            if let Some(cursor) = &cursor {
                request = request.add_query_param("cursor", cursor);
            }
            let res = request.await;
            res.assert_status_ok();
            let page: Value = res.json();
            for item in page[list].as_array().unwrap() {
                names.push(item["name"].as_str().unwrap().to_string());
            }
            cursor = page["next_cursor"].as_str().map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 5, "{path}: {names:?}");
    }

    app.server
        .get("/api/gallery?limit=0")
        .await
        .assert_status_ok();
    app.cleanup().await;
}

#[tokio::test]
async fn grantee_cannot_move_files_out_of_the_shared_folder() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_write").await;
    let inner = create_folder(&app, "Inner", Some(&folder)).await;
    let private = create_folder(&app, "Private", None).await;
    let file = app
        .upload_to_folder("plan.txt", b"plan", "text/plain", &folder)
        .await;
    let url = format!("/api/files/{}", id(&file));

    app.login("bob", PASSWORD).await;
    let own = create_folder(&app, "Own", None).await;
    for (target, expected) in [
        ("", StatusCode::FORBIDDEN),
        (&own, StatusCode::FORBIDDEN),
        (&private, StatusCode::NOT_FOUND),
    ] {
        app.server
            .put(&url)
            .json(&json!({ "parent_id": target }))
            .await
            .assert_status(expected);
    }
    app.server
        .put(&url)
        .json(&json!({ "parent_id": inner }))
        .await
        .assert_status_ok();
    app.cleanup().await;
}

#[tokio::test]
async fn files_cannot_move_into_missing_trashed_or_foreign_folders() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_write").await;

    app.login("bob", PASSWORD).await;
    let trashed = create_folder(&app, "Old", None).await;
    app.server
        .delete(&format!("/api/folders/{trashed}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    let file = app.upload("mine.txt", b"mine", "text/plain").await;
    let missing = ObjectId::new().to_hex();

    for (target, expected) in [
        (&trashed, StatusCode::NOT_FOUND),
        (&missing, StatusCode::NOT_FOUND),
        (&folder, StatusCode::FORBIDDEN),
    ] {
        app.server
            .put(&format!("/api/files/{}", id(&file)))
            .json(&json!({ "parent_id": target }))
            .await
            .assert_status(expected);
    }
    app.server
        .post(&format!("/api/files/{}/copy", id(&file)))
        .json(&json!({ "parent_id": trashed }))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    app.cleanup().await;
}

#[tokio::test]
async fn copying_into_a_shared_folder_gives_the_copy_to_its_owner() {
    let app = TestApp::new().await;
    let (folder, share_id) = shared_with_bob(&app, "read_write").await;

    app.login("bob", PASSWORD).await;
    let file = app.upload("mine.txt", b"mine", "text/plain").await;
    let copy_url = format!("/api/files/{}/copy", id(&file));
    let res = app
        .server
        .post(&copy_url)
        .json(&json!({ "parent_id": folder, "name": "copy.txt" }))
        .await;
    res.assert_status_ok();
    let copy: Value = res.json();
    let bob: Value = app.server.get("/api/auth/me").await.json();
    assert_eq!(bob["used_bytes"], 4);

    app.login("alice", PASSWORD).await;
    let res = app
        .server
        .get(&format!("/api/files/{}/download", id(&copy)))
        .await;
    assert_eq!(res.as_bytes().as_ref(), b"mine");
    let alice: Value = app.server.get("/api/auth/me").await.json();
    assert_eq!(alice["used_bytes"], 4);

    app.server
        .put(&format!("/api/folder-shares/{share_id}"))
        .json(&json!({ "permission": "read_only" }))
        .await
        .assert_status_ok();
    app.login("bob", PASSWORD).await;
    app.server
        .post(&copy_url)
        .json(&json!({ "parent_id": folder, "name": "second.txt" }))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    app.cleanup().await;
}

#[tokio::test]
async fn grantee_leaves_a_share_instead_of_trashing_the_owners_folder() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_write").await;
    let inner = create_folder(&app, "Inner", Some(&folder)).await;

    app.login("bob", PASSWORD).await;
    app.server
        .delete(&format!("/api/folders/{folder}"))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    app.server
        .delete(&format!("/api/folders/{inner}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.cleanup().await;
}

#[tokio::test]
async fn version_history_works_in_shared_folders() {
    let app = TestApp::new().await;
    let (folder, share_id) = shared_with_bob(&app, "read_only").await;
    let file = app
        .upload_to_folder("notes.txt", b"first", "text/plain", &folder)
        .await;
    let content = |bytes: &'static [u8]| {
        use axum_test::multipart::{MultipartForm, Part};
        MultipartForm::new().add_part(
            "file",
            Part::bytes(bytes)
                .file_name("notes.txt")
                .mime_type("text/plain"),
        )
    };
    app.server
        .post(&format!("/api/files/{}/content", id(&file)))
        .multipart(content(b"second version"))
        .await
        .assert_status_ok();

    let versions_url = format!("/api/files/{}/versions", id(&file));
    app.register_and_login("mallory").await;
    app.server
        .get(&versions_url)
        .await
        .assert_status(StatusCode::NOT_FOUND);

    app.login("bob", PASSWORD).await;
    let res = app.server.get(&versions_url).await;
    res.assert_status_ok();
    let versions: Value = res.json();
    let version_url = format!("{versions_url}/{}", id(&versions[0]));
    let res = app.server.get(&version_url).await;
    assert_eq!(res.as_bytes().as_ref(), b"first");
    let restore_url = format!("{version_url}/restore");
    app.server
        .post(&restore_url)
        .await
        .assert_status(StatusCode::FORBIDDEN);

    app.login("alice", PASSWORD).await;
    app.server
        .put(&format!("/api/folder-shares/{share_id}"))
        .json(&json!({ "permission": "read_write" }))
        .await
        .assert_status_ok();
    app.login("bob", PASSWORD).await;
    app.server.post(&restore_url).await.assert_status_ok();
    let bob: Value = app.server.get("/api/auth/me").await.json();
    assert_eq!(bob["used_bytes"], 0);

    app.login("alice", PASSWORD).await;
    let alice: Value = app.server.get("/api/auth/me").await.json();
    assert_eq!(alice["used_bytes"], 5);
    app.cleanup().await;
}

#[tokio::test]
async fn trashed_folders_leave_the_share_lists() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_only").await;
    app.server
        .delete(&format!("/api/folders/{folder}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": folder,
            "grantee_username": "bob",
            "permission": "read_only",
        }))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    let by_me: Vec<Value> = app.server.get("/api/folder-shares/by-me").await.json();
    assert!(by_me.is_empty());

    app.login("bob", PASSWORD).await;
    let with_me: Vec<Value> = app.server.get("/api/folder-shares/with-me").await.json();
    assert!(with_me.is_empty());

    app.login("alice", PASSWORD).await;
    app.server
        .post(&format!("/api/trash/{folder}/restore"))
        .await
        .assert_status_ok();
    app.login("bob", PASSWORD).await;
    let with_me: Vec<Value> = app.server.get("/api/folder-shares/with-me").await.json();
    assert_eq!(with_me.len(), 1);
    app.cleanup().await;
}

#[tokio::test]
async fn a_folder_cannot_be_shared_with_its_owner() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "admin").await;
    app.login("bob", PASSWORD).await;
    app.server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": folder,
            "grantee_username": "alice",
            "permission": "read_only",
        }))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    app.cleanup().await;
}

#[tokio::test]
async fn folder_and_file_cannot_have_the_same_name() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    app.upload("report", b"text", "text/plain").await;
    app.server
        .post("/api/folders")
        .json(&json!({ "name": "report" }))
        .await
        .assert_status(StatusCode::CONFLICT);
    app.cleanup().await;
}

#[tokio::test]
async fn grantees_hear_about_changes_in_shared_folders() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_only").await;
    let inner = create_folder(&app, "Inner", Some(&folder)).await;
    app.register_and_login("mallory").await;
    app.login("alice", PASSWORD).await;

    let bob = user_id(&app, "bob").await;
    let mallory = user_id(&app, "mallory").await;
    let mut for_bob = app.state.events.subscribe(bob, UserRole::User).await;
    let mut for_mallory = app.state.events.subscribe(mallory, UserRole::User).await;

    app.upload("private.txt", b"private", "text/plain").await;
    let file = app
        .upload_to_folder("plan.txt", b"plan", "text/plain", &inner)
        .await;
    match for_bob.try_recv() {
        Ok(Event::FileCreated { file: event }) => assert_eq!(event.id, id(&file)),
        other => panic!("unexpected event {other:?}"),
    }

    app.server
        .put(&format!("/api/files/{}", id(&file)))
        .json(&json!({ "parent_id": "" }))
        .await
        .assert_status_ok();
    let mut removed = false;
    while let Ok(event) = for_bob.try_recv() {
        match event {
            Event::FileDeleted { file_id } => removed = file_id == id(&file),
            Event::FileUpdated { .. } => panic!("Bob can no longer see this file"),
            _ => {}
        }
    }
    assert!(removed);
    assert!(for_mallory.try_recv().is_err());
    app.cleanup().await;
}

#[tokio::test]
async fn mounted_folders_show_the_grantees_own_name_and_library_settings() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_write").await;
    app.server
        .put(&format!("/api/folders/{folder}"))
        .json(&json!({ "gallery_include": "exclude" }))
        .await
        .assert_status_ok();

    app.login("bob", PASSWORD).await;
    app.server
        .put(&format!("/api/folders/{folder}"))
        .json(&json!({ "name": "From Alice", "gallery_include": "include" }))
        .await
        .assert_status_ok();

    let listed: Vec<Value> = app.server.get("/api/folders").await.json();
    let single: Value = app
        .server
        .get(&format!("/api/folders/{folder}"))
        .await
        .json();
    let crumbs: Vec<Value> = app
        .server
        .get(&format!("/api/folders/{folder}/breadcrumb"))
        .await
        .json();
    for seen in [&listed[0], &single, &crumbs[0]] {
        assert_eq!(seen["name"], "From Alice");
        assert_eq!(seen["gallery_include"], "include");
        assert_eq!(seen["effective_music_include"], "exclude");
    }

    app.login("alice", PASSWORD).await;
    let listed: Vec<Value> = app.server.get("/api/folders").await.json();
    assert_eq!(listed[0]["name"], "Shared");
    assert_eq!(listed[0]["gallery_include"], "exclude");
    app.cleanup().await;
}

#[tokio::test]
async fn library_paths_start_at_the_shared_folder() {
    let app = TestApp::new().await;
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let medical = create_folder(&app, "Medical", None).await;
    let shared = create_folder(&app, "2024", Some(&medical)).await;
    let inner = create_folder(&app, "Scans", Some(&shared)).await;
    share(&app, &shared, "bob", "read_write").await;

    app.login("bob", PASSWORD).await;
    app.server
        .put(&format!("/api/folders/{shared}"))
        .json(&json!({ "gallery_include": "include", "music_include": "include" }))
        .await
        .assert_status_ok();
    for path in [
        "gallery/albums".to_string(),
        "music/folders".to_string(),
        format!("music/folders?folder_ids={shared},{inner}"),
    ] {
        let listed: Vec<Value> = app.server.get(&format!("/api/{path}")).await.json();
        let mut paths: Vec<_> = listed.iter().map(|f| f["path"].as_str().unwrap()).collect();
        paths.sort();
        assert_eq!(paths, ["2024", "2024 / Scans"], "{path}");
    }
    app.cleanup().await;
}

#[tokio::test]
async fn read_only_grantees_arrange_the_share_for_themselves() {
    let app = TestApp::new().await;
    let (folder, _) = shared_with_bob(&app, "read_only").await;
    let inner = create_folder(&app, "Inner", Some(&folder)).await;
    let original: Value = app
        .server
        .get(&format!("/api/folders/{folder}"))
        .await
        .json();

    app.login("bob", PASSWORD).await;
    let own = create_folder(&app, "Bob's", None).await;
    let changed: Value = app
        .server
        .put(&format!("/api/folders/{folder}"))
        .json(&json!({
            "name": "From Alice",
            "parent_id": own,
            "gallery_include": "include",
        }))
        .await
        .json();
    assert_eq!(changed["name"], "From Alice");
    assert_eq!(changed["gallery_include"], "include");
    for change in [
        json!({ "name": "Renamed" }),
        json!({ "gallery_include": "include" }),
    ] {
        app.server
            .put(&format!("/api/folders/{inner}"))
            .json(&change)
            .await
            .assert_status(StatusCode::FORBIDDEN);
    }

    app.login("alice", PASSWORD).await;
    let after: Value = app
        .server
        .get(&format!("/api/folders/{folder}"))
        .await
        .json();
    for field in ["name", "parent_id", "gallery_include"] {
        assert_eq!(after[field], original[field], "{field}");
    }

    app.register_and_login("mallory").await;
    app.server
        .put(&format!("/api/folders/{folder}"))
        .json(&json!({ "name": "Mine" }))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    app.cleanup().await;
}
