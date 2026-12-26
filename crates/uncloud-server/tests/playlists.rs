mod common;

use axum::http::StatusCode;
use common::TestApp;
use serde_json::{json, Value};

const PASSWORD: &str = "password123!";

async fn create_playlist(app: &TestApp) -> String {
    let res = app
        .server
        .post("/api/playlists")
        .json(&json!({ "name": "Mix" }))
        .await;
    res.assert_status(StatusCode::CREATED);
    res.json::<Value>()["id"].as_str().unwrap().to_string()
}

async fn upload_track(app: &TestApp, name: &str) -> String {
    app.upload(name, name.as_bytes(), "audio/mpeg").await["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn add(app: &TestApp, playlist: &str, tracks: &[&str]) -> StatusCode {
    app.server
        .post(&format!("/api/playlists/{playlist}/tracks"))
        .json(&json!({ "file_ids": tracks }))
        .await
        .status_code()
}

async fn tracks(app: &TestApp, playlist: &str) -> Vec<String> {
    let playlist: Value = app
        .server
        .get(&format!("/api/playlists/{playlist}"))
        .await
        .json();
    playlist["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn reordering_keeps_tracks_the_client_did_not_know_about() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let playlist = create_playlist(&app).await;
    let a = upload_track(&app, "a.mp3").await;
    let b = upload_track(&app, "b.mp3").await;
    let c = upload_track(&app, "c.mp3").await;
    assert_eq!(
        add(&app, &playlist, &[&a, &b, &a, &c]).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(tracks(&app, &playlist).await, [&*a, &*b, &*c]);

    app.server
        .put(&format!("/api/playlists/{playlist}/tracks/reorder"))
        .json(&json!({ "file_ids": [b, a, b] }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(tracks(&app, &playlist).await, [&*b, &*a, &*c]);
    app.cleanup().await;
}

#[tokio::test]
async fn playlists_take_tracks_from_shared_folders_while_they_are_shared() {
    let app = TestApp::new().await;
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let private = upload_track(&app, "private.mp3").await;
    let folder: Value = app
        .server
        .post("/api/folders")
        .json(&json!({ "name": "Music" }))
        .await
        .json();
    let folder = folder["id"].as_str().unwrap();
    let track = app
        .upload_to_folder("song.mp3", b"song", "audio/mpeg", folder)
        .await;
    let track = track["id"].as_str().unwrap();
    let share: Value = app
        .server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": folder,
            "grantee_username": "bob",
            "permission": "read_only",
        }))
        .await
        .json();

    app.login("bob", PASSWORD).await;
    let playlist = create_playlist(&app).await;
    assert_eq!(
        add(&app, &playlist, &[&private]).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(add(&app, &playlist, &[track]).await, StatusCode::NO_CONTENT);
    assert_eq!(tracks(&app, &playlist).await, [track]);

    app.server
        .delete(&format!(
            "/api/folder-shares/{}",
            share["id"].as_str().unwrap()
        ))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert!(tracks(&app, &playlist).await.is_empty());
    app.cleanup().await;
}

#[tokio::test]
async fn deleting_a_shared_folder_removes_its_tracks_from_everybodys_playlists() {
    let app = TestApp::new().await;
    app.register_and_login("bob").await;
    app.register_and_login("alice").await;
    let folder: Value = app
        .server
        .post("/api/folders")
        .json(&json!({ "name": "Music" }))
        .await
        .json();
    let folder = folder["id"].as_str().unwrap();
    let shared = app
        .upload_to_folder("song.mp3", b"song", "audio/mpeg", folder)
        .await;
    app.server
        .post("/api/folder-shares")
        .json(&json!({
            "folder_id": folder,
            "grantee_username": "bob",
            "permission": "read_only",
        }))
        .await
        .assert_status(StatusCode::CREATED);

    app.login("bob", PASSWORD).await;
    let playlist = create_playlist(&app).await;
    let own = upload_track(&app, "own.mp3").await;
    assert_eq!(
        add(&app, &playlist, &[shared["id"].as_str().unwrap(), &own]).await,
        StatusCode::NO_CONTENT
    );

    app.login("alice", PASSWORD).await;
    app.server
        .delete(&format!("/api/folders/{folder}"))
        .await
        .assert_status(StatusCode::NO_CONTENT);

    app.login("bob", PASSWORD).await;
    for query in ["", "?light=true"] {
        let lists: Vec<Value> = app
            .server
            .get(&format!("/api/playlists{query}"))
            .await
            .json();
        assert_eq!(lists[0]["track_count"], 1);
    }
    app.cleanup().await;
}
