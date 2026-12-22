mod common;

use axum::http::StatusCode;
use common::TestApp;
use serde_json::{json, Value};

async fn create_folder(app: &TestApp, name: &str, parent_id: Option<&str>) -> String {
    let folder: Value = app
        .server
        .post("/api/folders")
        .json(&json!({ "name": name, "parent_id": parent_id }))
        .await
        .json();
    folder["id"].as_str().expect("folder id").to_string()
}

/// Share a resource and return `(share_id, token)`.
async fn share(app: &TestApp, kind: &str, id: &str, extra: Value) -> (String, String) {
    let mut body = json!({ "resource_type": kind, "resource_id": id });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let res = app.server.post("/api/shares").json(&body).await;
    res.assert_status(StatusCode::CREATED);
    let share: Value = res.json();
    (
        share["id"].as_str().unwrap().to_string(),
        share["token"].as_str().unwrap().to_string(),
    )
}

/// Make later requests anonymous, as they are for someone opening the link.
async fn become_visitor(app: &TestApp) {
    app.server
        .post("/api/auth/logout")
        .await
        .assert_status(StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn file_share_can_be_viewed_and_downloaded_anonymously() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let file = app
        .upload("r\u{e9}sum\u{e9} v1.txt", b"hello", "text/plain")
        .await;
    let (_, token) = share(&app, "file", file["id"].as_str().unwrap(), json!({})).await;
    become_visitor(&app).await;

    let info: Value = app.server.get(&format!("/api/public/{token}")).await.json();
    assert_eq!(info["name"], file["name"]);
    assert_eq!(info["size_bytes"], 5);
    assert_eq!(info["has_password"], false);
    assert_eq!(info["unlocked"], true);

    let res = app
        .server
        .get(&format!("/api/public/{token}/download"))
        .await;
    res.assert_status_ok();
    assert_eq!(res.as_bytes().as_ref(), b"hello");
    let disposition = res.header("content-disposition");
    let disposition = disposition.to_str().expect("header must be plain ASCII");
    assert!(disposition.starts_with("attachment;"), "{disposition}");
    assert!(
        disposition.contains("filename*=UTF-8''r%C3%A9sum%C3%A9%20v1.txt"),
        "{disposition}"
    );
}

#[tokio::test]
async fn protected_share_reveals_nothing_until_unlocked() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let file = app.upload("secret.txt", b"top secret", "text/plain").await;
    let (_, token) = share(
        &app,
        "file",
        file["id"].as_str().unwrap(),
        json!({ "password": "open sesame" }),
    )
    .await;
    become_visitor(&app).await;

    let info_url = format!("/api/public/{token}");
    let download_url = format!("/api/public/{token}/download");
    let verify_url = format!("/api/public/{token}/verify");

    let info: Value = app.server.get(&info_url).await.json();
    assert_eq!(info["has_password"], true);
    assert_eq!(info["unlocked"], false);
    assert_eq!(info["name"], "");
    assert_eq!(info["size_bytes"], Value::Null);
    app.server
        .get(&download_url)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    app.server
        .post(&verify_url)
        .json(&json!({ "password": "wrong" }))
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    app.server
        .get(&download_url)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    app.server
        .post(&verify_url)
        .json(&json!({ "password": "open sesame" }))
        .await
        .assert_status_ok();
    let info: Value = app.server.get(&info_url).await.json();
    assert_eq!(info["name"], "secret.txt");
    let res = app.server.get(&download_url).await;
    res.assert_status_ok();
    assert_eq!(res.as_bytes().as_ref(), b"top secret");
}

#[tokio::test]
async fn unlocking_one_share_does_not_unlock_another() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let file = app.upload("a.txt", b"a", "text/plain").await;
    let id = file["id"].as_str().unwrap();
    let (_, first) = share(&app, "file", id, json!({ "password": "same" })).await;
    let (_, second) = share(&app, "file", id, json!({ "password": "same" })).await;
    become_visitor(&app).await;

    app.server
        .post(&format!("/api/public/{first}/verify"))
        .json(&json!({ "password": "same" }))
        .await
        .assert_status_ok();
    app.server
        .get(&format!("/api/public/{first}/download"))
        .await
        .assert_status_ok();
    app.server
        .get(&format!("/api/public/{second}/download"))
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn folder_share_browses_subfolders_but_never_leaves_the_folder() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let shared = create_folder(&app, "shared", None).await;
    let nested = create_folder(&app, "nested", Some(&shared)).await;
    let private = create_folder(&app, "private", None).await;
    app.upload_to_folder("top.txt", b"top", "text/plain", &shared)
        .await;
    let deep = app
        .upload_to_folder("deep.txt", b"deep", "text/plain", &nested)
        .await;
    let outside = app
        .upload_to_folder("outside.txt", b"no", "text/plain", &private)
        .await;
    let at_root = app.upload("root.txt", b"no", "text/plain").await;
    let (_, token) = share(&app, "folder", &shared, json!({})).await;
    become_visitor(&app).await;

    let contents_url = format!("/api/public/{token}/contents");
    let download_url = format!("/api/public/{token}/download");

    let root: Value = app.server.get(&contents_url).await.json();
    assert_eq!(root["path"].as_array().unwrap().len(), 1);
    assert_eq!(root["folders"][0]["name"], "nested");
    assert_eq!(root["files"][0]["name"], "top.txt");

    let sub: Value = app
        .server
        .get(&format!("{contents_url}?folder_id={nested}"))
        .await
        .json();
    assert_eq!(sub["path"][0]["name"], "shared");
    assert_eq!(sub["path"][1]["name"], "nested");
    assert_eq!(sub["files"][0]["name"], "deep.txt");

    let deep_id = deep["id"].as_str().unwrap();
    let res = app
        .server
        .get(&format!("{download_url}?file_id={deep_id}"))
        .await;
    res.assert_status_ok();
    assert_eq!(res.as_bytes().as_ref(), b"deep");

    app.server
        .get(&format!("{contents_url}?folder_id={private}"))
        .await
        .assert_status(StatusCode::NOT_FOUND);
    for file in [&outside, &at_root] {
        let id = file["id"].as_str().unwrap();
        app.server
            .get(&format!("{download_url}?file_id={id}"))
            .await
            .assert_status(StatusCode::NOT_FOUND);
    }
    app.server
        .get(&download_url)
        .await
        .assert_status(StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn download_limit_is_enforced() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let file = app.upload("once.txt", b"once", "text/plain").await;
    let (_, token) = share(
        &app,
        "file",
        file["id"].as_str().unwrap(),
        json!({ "max_downloads": 1 }),
    )
    .await;
    become_visitor(&app).await;

    let url = format!("/api/public/{token}/download");
    let (a, b) = tokio::join!(app.server.get(&url), app.server.get(&url));
    let mut statuses = [a.status_code(), b.status_code()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::NOT_FOUND]);
}

#[tokio::test]
async fn trashing_the_resource_or_deleting_the_share_kills_the_link() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let trashed = app.upload("trashed.txt", b"x", "text/plain").await;
    let trashed_id = trashed["id"].as_str().unwrap();
    let kept = app.upload("kept.txt", b"y", "text/plain").await;
    let (_, trashed_token) = share(&app, "file", trashed_id, json!({})).await;
    let (share_id, deleted_token) =
        share(&app, "file", kept["id"].as_str().unwrap(), json!({})).await;

    app.server
        .delete(&format!("/api/files/{trashed_id}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    app.server
        .delete(&format!("/api/shares/{share_id}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    become_visitor(&app).await;

    for token in [trashed_token, deleted_token] {
        for suffix in ["", "/download"] {
            app.server
                .get(&format!("/api/public/{token}{suffix}"))
                .await
                .assert_status(StatusCode::NOT_FOUND);
        }
    }
}

#[tokio::test]
async fn nonsensical_share_options_are_rejected() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let file = app.upload("a.txt", b"a", "text/plain").await;
    for extra in [
        json!({ "password": "" }),
        json!({ "expires_hours": 0 }),
        json!({ "expires_hours": u64::MAX }),
        json!({ "max_downloads": 0 }),
    ] {
        let mut body = json!({ "resource_type": "file", "resource_id": file["id"] });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        app.server
            .post("/api/shares")
            .json(&body)
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
}
