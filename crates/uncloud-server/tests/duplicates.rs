mod common;

use common::TestApp;
use serde_json::{json, Value};

/// Folders with copies of one file count as duplicates of each other even when
/// they hold other files as well, so the report has to say which files are
/// safe to delete.
#[tokio::test]
async fn duplicate_folders_name_only_the_files_with_copies() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let mut copies = Vec::new();
    for name in ["Project", "Project copy"] {
        let folder: Value = app
            .server
            .post("/api/folders")
            .json(&json!({ "name": name }))
            .await
            .json();
        let folder = folder["id"].as_str().unwrap().to_string();
        let copy = app
            .upload_to_folder("LICENSE", b"the same text", "text/plain", &folder)
            .await;
        let only_here = format!("only in {name}");
        app.upload_to_folder("own.txt", only_here.as_bytes(), "text/plain", &folder)
            .await;
        copies.push((folder, copy["id"].as_str().unwrap().to_string()));
    }

    let report: Value = app.server.get("/api/duplicates").await.json();
    let folders = report["mirror_clusters"][0]["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 2);
    for folder in folders {
        let (_, copy) = copies
            .iter()
            .find(|(id, _)| folder["id"] == id.as_str())
            .unwrap();
        assert_eq!(folder["file_ids"], json!([copy]));
        assert_eq!(folder["file_count"], 1);
    }
    app.cleanup().await;
}
