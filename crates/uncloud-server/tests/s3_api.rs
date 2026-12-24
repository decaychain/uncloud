//! The S3-compatible endpoint, driven by the official AWS SDK, so requests are
//! signed, encoded and framed the way real clients do it.

mod common;

use aws_sdk_s3::{
    config::{BehaviorVersion, Credentials, Region},
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart, Delete, ObjectIdentifier, Tag, Tagging},
    Client,
};
use common::BoundTestApp;
use serde_json::{json, Value};

const BUCKET: &str = "alice";

struct S3App {
    app: BoundTestApp,
    s3: Client,
    http: reqwest::Client,
}

impl S3App {
    async fn new() -> Self {
        let app = BoundTestApp::new().await;
        app.setup_user(BUCKET).await;
        let http = reqwest::Client::builder()
            .cookie_store(true)
            .build()
            .unwrap();
        let credentials = json!({ "username": BUCKET, "password": "password123!" });
        let base = &app.base_url;
        let login = http.post(format!("{base}/api/auth/login"));
        login.json(&credentials).send().await.unwrap();
        let key: Value = http
            .post(format!("{base}/api/v1/s3/credentials"))
            .json(&json!({ "label": "test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let config = aws_sdk_s3::config::Builder::new()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            // Without the trailing slash the SDK sends `/s3alice/...`.
            .endpoint_url(format!("{base}/s3/"))
            .force_path_style(true)
            .credentials_provider(Credentials::new(
                key["access_key_id"].as_str().unwrap(),
                key["secret_access_key"].as_str().unwrap(),
                None,
                None,
                "test",
            ))
            .build();
        Self {
            app,
            s3: Client::from_conf(config),
            http,
        }
    }

    async fn put(&self, key: &str, body: &[u8]) {
        let request = self.s3.put_object().bucket(BUCKET).key(key);
        let body = ByteStream::from(body.to_vec());
        request.body(body).send().await.expect("put");
    }

    async fn get(&self, key: &str) -> Vec<u8> {
        let request = self.s3.get_object().bucket(BUCKET).key(key);
        let object = request.send().await.expect("get");
        object.body.collect().await.unwrap().to_vec()
    }

    async fn api(&self, path: &str) -> Value {
        let url = format!("{}{path}", self.app.base_url);
        self.http
            .get(url)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn start_multipart(&self, key: &str) -> String {
        let request = self.s3.create_multipart_upload().bucket(BUCKET).key(key);
        request.send().await.unwrap().upload_id.unwrap()
    }

    async fn part(&self, key: &str, upload: &str, number: i32, body: &[u8]) -> CompletedPart {
        let sent = self
            .s3
            .upload_part()
            .bucket(BUCKET)
            .key(key)
            .upload_id(upload)
            .part_number(number)
            .body(ByteStream::from(body.to_vec()))
            .send()
            .await
            .expect("upload part");
        CompletedPart::builder()
            .part_number(number)
            .set_e_tag(sent.e_tag)
            .build()
    }

    async fn complete(&self, key: &str, upload: &str, parts: Vec<CompletedPart>) -> bool {
        self.s3
            .complete_multipart_upload()
            .bucket(BUCKET)
            .key(key)
            .upload_id(upload)
            .multipart_upload(
                CompletedMultipartUpload::builder()
                    .set_parts(Some(parts))
                    .build(),
            )
            .send()
            .await
            .is_ok()
    }

    fn temp_files(&self) -> usize {
        std::fs::read_dir(self.app.storage_path().join(".tmp"))
            .map(|entries| entries.count())
            .unwrap_or(0)
    }
}

#[tokio::test]
async fn keys_with_special_characters_match_the_file_names() {
    let t = S3App::new().await;
    let key = "my dir/\u{fc}ber & a+b 100%.txt";
    t.put(key, b"content").await;
    assert_eq!(t.get(key).await, b"content");
    assert_eq!(t.api("/api/folders").await[0]["name"], "my dir");

    let listing =
        t.s3.list_objects_v2()
            .bucket(BUCKET)
            .prefix("my dir/")
            .send()
            .await
            .unwrap();
    assert_eq!(listing.contents()[0].key(), Some(key));
}

/// Bodies streamed from disk are framed as `aws-chunked` with a trailing
/// checksum, none of which may end up in the file.
#[tokio::test]
async fn streamed_uploads_are_stored_without_their_framing() {
    let t = S3App::new().await;
    // One 64 KiB frame at most: for longer bodies this SDK version announces a
    // Content-Length larger than what it sends, and the request never ends.
    let content: Vec<u8> = (0..50_000_u32).map(|i| (i % 251) as u8).collect();
    let source = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(source.path(), &content).unwrap();
    let body = ByteStream::from_path(source.path()).await.unwrap();
    let request = t.s3.put_object().bucket(BUCKET).key("s.bin").body(body);
    request.send().await.unwrap();
    assert!(t.get("s.bin").await == content);
}

#[tokio::test]
async fn multipart_parts_may_arrive_in_any_order_and_twice() {
    let t = S3App::new().await;
    let upload = t.start_multipart("big.bin").await;
    let third = t.part("big.bin", &upload, 3, b"CCC").await;
    let _ = t.part("big.bin", &upload, 1, b"stale").await;
    let (first, second) = tokio::join!(
        t.part("big.bin", &upload, 1, b"AAA"),
        t.part("big.bin", &upload, 2, b"BBB"),
    );
    let unlisted = t.part("big.bin", &upload, 9, b"unlisted").await;

    let wrong = CompletedPart::builder()
        .part_number(1)
        .e_tag("\"0000\"")
        .build();
    assert!(!t.complete("big.bin", &upload, vec![wrong]).await);
    assert!(
        t.complete("big.bin", &upload, vec![first, second, third])
            .await
    );
    drop(unlisted);

    assert_eq!(t.get("big.bin").await, b"AAABBBCCC");
    assert_eq!(t.temp_files(), 0);
}

#[tokio::test]
async fn disconnected_completion_consumes_the_upload_and_cannot_be_replayed() {
    use tokio::time::{timeout, Duration};

    let t = S3App::new().await;
    let key = "disconnect.bin";
    let upload = t.start_multipart(key).await;
    let bytes = vec![42; 48_000];
    let part = t.part(key, &upload, 1, &bytes).await;
    assert_eq!(t.temp_files(), 1);

    // Drop the SDK request as soon as the server creates the joined temp.
    // The part is still present, so the commit has not completed cleanup.
    timeout(Duration::from_secs(10), async {
        tokio::select! {
            _ = t.complete(key, &upload, vec![part.clone()]) => panic!("missed the commit"),
            _ = async { while t.temp_files() < 2 { tokio::task::yield_now().await; } } => {}
        }
    })
    .await
    .expect("completion never reached concatenation");

    timeout(Duration::from_secs(10), async {
        while t.temp_files() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("completion left temporary parts behind");
    assert_eq!(t.get(key).await, bytes);
    t.put(key, b"later").await;
    assert!(!t.complete(key, &upload, vec![part]).await);
    assert_eq!(t.get(key).await, b"later");
}

#[tokio::test]
async fn failed_multipart_commit_keeps_the_parts_for_retry() {
    use mongodb::bson::{doc, Document};
    let t = S3App::new().await;
    let key = "quota.bin";
    let upload = t.start_multipart(key).await;
    let part = t.part(key, &upload, 1, b"data").await;
    let users = t.app.db.collection::<Document>("users");
    for limit in [1_i64, 100] {
        users
            .update_one(
                doc! { "username": BUCKET },
                doc! { "$set": { "quota_bytes": limit } },
            )
            .await
            .unwrap();
        let completed = t.complete(key, &upload, vec![part.clone()]).await;
        assert_eq!(completed, limit == 100);
        assert_eq!(t.temp_files(), usize::from(!completed));
    }
    assert_eq!(t.get(key).await, b"data");
}

#[tokio::test]
async fn concurrent_completions_only_commit_once() {
    let t = S3App::new().await;
    let key = "retry.bin";
    t.put(key, b"original").await;
    let upload = t.start_multipart(key).await;
    let part = t.part(key, &upload, 1, b"replacement").await;
    let (a, b) = tokio::join!(
        t.complete(key, &upload, vec![part.clone()]),
        t.complete(key, &upload, vec![part]),
    );
    assert_ne!(a, b);
    assert_eq!(t.get(key).await, b"replacement");
    assert_eq!(t.temp_files(), 0);
}

#[tokio::test]
async fn aborted_multipart_upload_leaves_nothing() {
    let t = S3App::new().await;
    let upload = t.start_multipart("x.bin").await;
    t.part("x.bin", &upload, 1, b"data").await;
    t.s3.abort_multipart_upload()
        .bucket(BUCKET)
        .key("x.bin")
        .upload_id(&upload)
        .send()
        .await
        .unwrap();
    assert_eq!(t.temp_files(), 0);
    assert_eq!(t.api("/api/files").await.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn overwriting_keeps_the_previous_content_as_a_version() {
    let t = S3App::new().await;
    t.put("v.txt", b"one").await;
    t.put("v.txt", b"two").await;
    let upload = t.start_multipart("v.txt").await;
    let part = t.part("v.txt", &upload, 1, b"three").await;
    assert!(t.complete("v.txt", &upload, vec![part]).await);
    assert_eq!(t.get("v.txt").await, b"three");

    let files = t.api("/api/files").await;
    assert_eq!(files.as_array().unwrap().len(), 1);
    let versions_url = format!("/api/files/{}/versions", files[0]["id"].as_str().unwrap());
    let mut contents = Vec::new();
    for version in t.api(&versions_url).await.as_array().unwrap() {
        let id = version["id"].as_str().unwrap();
        let url = format!("{}{versions_url}/{id}", t.app.base_url);
        contents.push(t.http.get(url).send().await.unwrap().text().await.unwrap());
    }
    contents.sort();
    assert_eq!(contents, ["one", "two"]);
}

#[tokio::test]
async fn objects_can_be_copied() {
    let t = S3App::new().await;
    t.put("a b/src.txt", b"0123456789").await;
    t.s3.copy_object()
        .bucket(BUCKET)
        .key("dst.txt")
        .copy_source("alice/a%20b/src.txt")
        .send()
        .await
        .unwrap();
    assert_eq!(t.get("dst.txt").await, b"0123456789");

    let upload = t.start_multipart("joined.txt").await;
    let mut parts = Vec::new();
    for (number, range) in [(1, "bytes=5-9"), (2, "bytes=0-4")] {
        let copied =
            t.s3.upload_part_copy()
                .bucket(BUCKET)
                .key("joined.txt")
                .upload_id(&upload)
                .part_number(number)
                .copy_source("alice/a%20b/src.txt")
                .copy_source_range(range)
                .send()
                .await
                .unwrap();
        parts.push(
            CompletedPart::builder()
                .part_number(number)
                .set_e_tag(copied.copy_part_result.unwrap().e_tag)
                .build(),
        );
    }
    assert!(t.complete("joined.txt", &upload, parts).await);
    assert_eq!(t.get("joined.txt").await, b"5678901234");

    let foreign = t.s3.copy_object().bucket(BUCKET).key("stolen.txt");
    assert!(foreign.copy_source("bob/x.txt").send().await.is_err());
}

#[tokio::test]
async fn listing_is_complete_across_pages() {
    let t = S3App::new().await;
    for key in ["a.txt", "b/1.txt", "b/2.txt", "c.txt", "d/1.txt", "e.txt"] {
        t.put(key, b"x").await;
    }

    for delimiter in [None, Some("/")] {
        let mut pages =
            t.s3.list_objects_v2()
                .bucket(BUCKET)
                .set_delimiter(delimiter.map(str::to_string))
                .max_keys(2)
                .into_paginator()
                .send();
        let mut seen = Vec::new();
        while let Some(page) = pages.next().await {
            let page = page.unwrap();
            assert!(page.contents().len() + page.common_prefixes().len() <= 2);
            seen.extend(page.contents().iter().map(|o| o.key().unwrap().to_string()));
            seen.extend(
                page.common_prefixes()
                    .iter()
                    .map(|p| p.prefix().unwrap().to_string()),
            );
        }
        seen.sort();
        let expected: &[&str] = match delimiter {
            None => &["a.txt", "b/1.txt", "b/2.txt", "c.txt", "d/1.txt", "e.txt"],
            Some(_) => &["a.txt", "b/", "c.txt", "d/", "e.txt"],
        };
        assert_eq!(seen, expected);
    }
}

#[tokio::test]
async fn deleting_goes_to_the_trash_and_releases_quota_once() {
    let t = S3App::new().await;
    t.put("keep.txt", b"12345").await;
    t.put("a.txt", b"1234567890").await;
    t.put("b & c.txt", b"1234567890").await;
    let single = t.s3.delete_object().bucket(BUCKET).key("a.txt");
    single.send().await.unwrap();
    let object = ObjectIdentifier::builder()
        .key("b & c.txt")
        .build()
        .unwrap();
    let batch = Delete::builder().objects(object).build().unwrap();
    let result = t.s3.delete_objects().bucket(BUCKET).delete(batch).send();
    assert!(result.await.unwrap().errors().is_empty());

    assert_eq!(t.api("/api/trash").await.as_array().unwrap().len(), 2);
    assert_eq!(t.api("/api/auth/me").await["used_bytes"], 25);
    let trash = format!("{}/api/trash", t.app.base_url);
    t.http.delete(trash).send().await.unwrap();
    assert_eq!(t.api("/api/auth/me").await["used_bytes"], 5);
}

#[tokio::test]
async fn unsupported_requests_leave_objects_untouched() {
    let t = S3App::new().await;
    t.put("a.txt", b"content").await;
    let tag = Tag::builder().key("k").value("v").build().unwrap();
    let tagging = Tagging::builder().tag_set(tag).build().unwrap();
    let request = t.s3.put_object_tagging().bucket(BUCKET).key("a.txt");
    assert!(request.tagging(tagging).send().await.is_err());
    let request = t.s3.delete_object_tagging().bucket(BUCKET).key("a.txt");
    assert!(request.send().await.is_err());
    assert_eq!(t.get("a.txt").await, b"content");
}

#[tokio::test]
async fn keys_cannot_reach_another_users_directory() {
    let t = S3App::new().await;
    let request = t.s3.put_object().bucket(BUCKET).key("x/../../bob/pwn.txt");
    let body = ByteStream::from_static(b"x");
    assert!(request.body(body).send().await.is_err());
    assert!(!t.app.storage_path().join("bob").exists());
}

#[tokio::test]
async fn folder_markers_create_folders() {
    let t = S3App::new().await;
    t.put("new folder/", b"").await;
    assert_eq!(t.api("/api/folders").await[0]["name"], "new folder");
    assert_eq!(t.api("/api/files").await.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn quota_applies_to_growth_only() {
    use mongodb::bson::{doc, Document};
    let t = S3App::new().await;
    t.put("a.bin", &[0; 80]).await;
    let users = t.app.db.collection::<Document>("users");
    let limit = doc! { "$set": { "quota_bytes": 100_i64 } };
    users
        .update_one(doc! { "username": BUCKET }, limit)
        .await
        .unwrap();
    t.put("a.bin", &[1; 90]).await;

    let request = t.s3.put_object().bucket(BUCKET).key("b.bin");
    let body = ByteStream::from(vec![0; 50]);
    assert!(request.body(body).send().await.is_err());
    assert_eq!(t.temp_files(), 0);
}
