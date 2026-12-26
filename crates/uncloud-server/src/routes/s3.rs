//! S3-compatible REST API handlers.
//!
//! Mounted at `/s3`. All routes are authenticated via AWS SigV4.
//! One bucket per user, named after their username.
//! `s3://alice/photos/cat.jpg` maps to alice's file at `photos/cat.jpg`.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use mongodb::bson::{self, doc, oid::ObjectId};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;
use uncloud_common::{SyncEventSource, SyncOperation};
use uuid::Uuid;

use super::audit;
use super::s3_body::AwsChunkedDecoder;
use crate::middleware::sigv4::{s3_error_response, S3User};
use crate::middleware::RequestMeta;
use crate::models::{File, FileVersion, Folder, UploadChunk, UploadPart, User};
use crate::routes::files::{
    check_name_conflict, resolve_storage_path, sanitize_path_component, trash_file, validate_name,
    version_path,
};
use crate::storage::StorageBackend;
use crate::AppState;

type S3Result<T> = Result<T, Response>;

/// Limit of S3 itself for a single PUT, used unless a file size is configured.
const DEFAULT_MAX_OBJECT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
/// Every `append_temp` is an open/write/close on the backend.
const APPEND_BUFFER_BYTES: usize = 4 * 1024 * 1024;

fn internal_error(e: impl std::fmt::Display) -> Response {
    s3_error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalError",
        &e.to_string(),
    )
}

fn invalid_argument(message: &str) -> Response {
    s3_error_response(StatusCode::BAD_REQUEST, "InvalidArgument", message)
}

fn no_such_key() -> Response {
    s3_error_response(
        StatusCode::NOT_FOUND,
        "NoSuchKey",
        "The specified key does not exist",
    )
}

fn no_such_upload() -> Response {
    s3_error_response(
        StatusCode::NOT_FOUND,
        "NoSuchUpload",
        "The specified upload does not exist",
    )
}

fn audit_meta() -> RequestMeta {
    RequestMeta {
        source: SyncEventSource::UserDesktop,
        client_id: Some("S3 API".to_string()),
        client_os: None,
    }
}

fn parse_query(raw_query: &str) -> std::collections::HashMap<String, String> {
    raw_query
        .split('&')
        .filter(|s| !s.is_empty())
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((
                urlencoding::decode(key).ok()?.into_owned(),
                urlencoding::decode(value).ok()?.into_owned(),
            ))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// XML helpers
// ---------------------------------------------------------------------------

fn xml_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/xml".to_string())],
        body,
    )
        .into_response()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Parse `<Delete><Object><Key>...</Key></Object>...</Delete>`.
fn parse_delete_keys(body: &[u8]) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct DeleteRequest {
        #[serde(rename = "Object", default)]
        objects: Vec<DeleteTarget>,
    }
    #[derive(serde::Deserialize)]
    struct DeleteTarget {
        #[serde(rename = "Key")]
        key: String,
    }

    std::str::from_utf8(body)
        .ok()
        .and_then(|xml| quick_xml::de::from_str::<DeleteRequest>(xml).ok())
        .map(|request| request.objects.into_iter().map(|o| o.key).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Bucket / key extraction from path
// ---------------------------------------------------------------------------

fn percent_decode(s: &str) -> String {
    urlencoding::decode(s)
        .map(|decoded| decoded.into_owned())
        .unwrap_or_else(|_| s.to_string())
}

/// Extract bucket and optional key from the URI path under /s3.
/// `/s3` -> (None, None)
/// `/s3/` -> (None, None)
/// `/s3/alice` -> (Some("alice"), None)
/// `/s3/alice/` -> (Some("alice"), None)
/// `/s3/alice/photos/cat.jpg` -> (Some("alice"), Some("photos/cat.jpg"))
fn extract_bucket_key(path: &str) -> (Option<String>, Option<String>) {
    let stripped = path.strip_prefix("/s3").unwrap_or(path);
    let stripped = stripped.strip_prefix('/').unwrap_or(stripped);

    if stripped.is_empty() {
        return (None, None);
    }

    match stripped.split_once('/') {
        None => (Some(percent_decode(stripped)), None),
        Some((bucket, "")) => (Some(percent_decode(bucket)), None),
        Some((bucket, key)) => (Some(percent_decode(bucket)), Some(percent_decode(key))),
    }
}

/// Validate that the bucket matches the authenticated user's username.
fn validate_bucket(user: &User, bucket: &str) -> Result<(), Response> {
    if user.username != bucket {
        return Err(s3_error_response(
            StatusCode::FORBIDDEN,
            "AccessDenied",
            "Access Denied",
        ));
    }
    Ok(())
}

/// Look up a file by its S3 key (= logical path within the user's storage).
async fn find_file_by_key(
    state: &AppState,
    user: &User,
    key: &str,
) -> Result<Option<File>, Response> {
    // The key maps to the file's storage_path minus the username prefix.
    // storage_path = "{username}/{key}"
    let storage_path = format!("{}/{}", sanitize_path_component(&user.username), key);

    let files_coll = state.db.collection::<File>("files");
    files_coll
        .find_one(doc! {
            "owner_id": user.id,
            "storage_path": &storage_path,
            "deleted_at": bson::Bson::Null,
        })
        .await
        .map_err(|e| {
            s3_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                &e.to_string(),
            )
        })
}

/// Ensure all ancestor folders exist for a given key, returning the parent_id
/// for the file itself. Creates folders as needed.
async fn ensure_folders(state: &AppState, user: &User, key: &str) -> S3Result<Option<ObjectId>> {
    let Some((folder_path, _)) = key.rsplit_once('/') else {
        return Ok(None); // file goes to root
    };
    let folders_coll = state.db.collection::<Folder>("folders");
    let mut current_parent: Option<ObjectId> = None;

    for folder_name in folder_path.split('/') {
        let existing = folders_coll
            .find_one(doc! {
                "owner_id": user.id,
                "parent_id": current_parent,
                "name": folder_name,
                "deleted_at": bson::Bson::Null,
            })
            .await
            .map_err(internal_error)?;
        if let Some(folder) = existing {
            current_parent = Some(folder.id);
            continue;
        }

        if check_name_conflict(&state.db, user.id, current_parent, folder_name, None, None)
            .await
            .map_err(internal_error)?
        {
            return Err(s3_error_response(
                StatusCode::CONFLICT,
                "InvalidRequest",
                &format!("`{folder_name}` is a file, not a folder"),
            ));
        }
        let folder = Folder::new(user.id, current_parent, folder_name.to_string());
        folders_coll
            .insert_one(&folder)
            .await
            .map_err(internal_error)?;
        current_parent = Some(folder.id);

        state.events.emit_folder_created(user.id, &folder).await;
        let path = audit::resolve_folder_path(&state.db, user.id, &user.username, &folder).await;
        state
            .sync_log
            .record(audit::folder_event(
                user.id,
                SyncOperation::Created,
                folder.id,
                path,
                None,
                None,
                &audit_meta(),
            ))
            .await;
    }

    Ok(current_parent)
}

/// Keys become folder and file names, so every segment has to be one.
fn validate_key(key: &str) -> S3Result<()> {
    for segment in key.strip_suffix('/').unwrap_or(key).split('/') {
        validate_name(segment)
            .map_err(|_| invalid_argument("The key contains an invalid path segment"))?;
    }
    Ok(())
}

/// Get the filename from an S3 key.
fn key_filename(key: &str) -> &str {
    key.rsplit_once('/').map(|(_, f)| f).unwrap_or(key)
}

// ---------------------------------------------------------------------------
// S3 Operations
// ---------------------------------------------------------------------------

/// Dispatcher: routes S3 requests based on method, presence of bucket/key, and query params.
fn respond(result: S3Result<Response>) -> Response {
    result.unwrap_or_else(|error| error)
}

/// Without this check `PUT key?tagging` would replace the object's content
/// with the tagging XML, and `DELETE key?tagging` would delete the object.
fn names_unsupported_subresource(query: &str) -> bool {
    const SUBRESOURCES: &[&str] = &[
        "acl",
        "attributes",
        "legal-hold",
        "restore",
        "retention",
        "select",
        "tagging",
        "torrent",
    ];
    query
        .split('&')
        .map(|pair| pair.split('=').next().unwrap_or(pair))
        .any(|name| SUBRESOURCES.contains(&name))
}

pub async fn s3_handler(
    State(state): State<Arc<AppState>>,
    s3_user: S3User,
    request: Request,
) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let path = uri.path().to_string();
    let query = uri.query().unwrap_or("").to_string();
    let (bucket, key) = extract_bucket_key(&path);

    if key.is_some() && names_unsupported_subresource(&query) {
        return s3_error_response(
            StatusCode::NOT_IMPLEMENTED,
            "NotImplemented",
            "Object tagging, ACLs and other subresources are not supported",
        );
    }

    match (method.as_str(), bucket.as_deref(), key.as_deref()) {
        // ListBuckets: GET /s3 or GET /s3/
        ("GET", None, None) => list_buckets(&s3_user).await,

        // Bucket-level operations (no key)
        ("GET", Some(bucket), None)
            if query == "location"
                || query.starts_with("location&")
                || query.starts_with("location=") =>
        {
            // GetBucketLocation — validate bucket then return empty LocationConstraint (= us-east-1)
            if bucket != s3_user.username {
                return s3_error_response(StatusCode::FORBIDDEN, "AccessDenied", "Access Denied");
            }
            (
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/xml")],
                r#"<?xml version="1.0" encoding="UTF-8"?><LocationConstraint xmlns="http://s3.amazonaws.com/doc/2006-03-01/"></LocationConstraint>"#,
            ).into_response()
        }
        ("GET", Some(bucket), None) => list_objects_v2(state, &s3_user, bucket, &query).await,
        ("POST", Some(bucket), None) if query.contains("delete") => {
            delete_objects(state, &s3_user, bucket, request).await
        }

        // HeadBucket: validates bucket exists and is accessible
        ("HEAD", Some(bucket), None) => {
            if bucket != s3_user.username {
                return s3_error_response(StatusCode::FORBIDDEN, "AccessDenied", "Access Denied");
            }
            StatusCode::OK.into_response()
        }

        // Object-level operations
        ("HEAD", Some(bucket), Some(key)) => head_object(state, &s3_user, bucket, key).await,
        ("GET", Some(bucket), Some(key)) => {
            get_object(state, &s3_user, bucket, key, request.headers().clone()).await
        }
        ("PUT", Some(bucket), Some(_key))
            if query.contains("partNumber=") && query.contains("uploadId=") =>
        {
            respond(upload_part(state, &s3_user, bucket, &query, request).await)
        }
        ("PUT", Some(bucket), Some(key)) => {
            respond(put_object(state, &s3_user, bucket, key, request).await)
        }
        ("DELETE", Some(bucket), Some(_key)) if query.contains("uploadId=") => {
            respond(abort_multipart_upload(state, &s3_user, bucket, &query).await)
        }
        ("DELETE", Some(bucket), Some(key)) => {
            respond(delete_object(state, &s3_user, bucket, key).await)
        }
        ("POST", Some(bucket), Some(key)) if query.contains("uploads") => {
            respond(create_multipart_upload(state, &s3_user, bucket, key).await)
        }
        ("POST", Some(bucket), Some(key)) if query.contains("uploadId=") => {
            respond(complete_multipart_upload(state, &s3_user, bucket, key, &query, request).await)
        }

        _ => s3_error_response(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            "Unsupported S3 operation",
        ),
    }
}

// ---------------------------------------------------------------------------
// ListBuckets
// ---------------------------------------------------------------------------

async fn list_buckets(user: &S3User) -> Response {
    let now = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult>
  <Owner>
    <ID>{}</ID>
    <DisplayName>{}</DisplayName>
  </Owner>
  <Buckets>
    <Bucket>
      <Name>{}</Name>
      <CreationDate>{}</CreationDate>
    </Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#,
        xml_escape(&user.id.to_hex()),
        xml_escape(&user.username),
        xml_escape(&user.username),
        now,
    );
    xml_response(StatusCode::OK, body)
}

// ---------------------------------------------------------------------------
// ListObjectsV2
// ---------------------------------------------------------------------------

async fn list_objects_v2(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    raw_query: &str,
) -> Response {
    if let Err(resp) = validate_bucket(user, bucket) {
        return resp;
    }

    let params = parse_query(raw_query);
    let is_v2 = params.get("list-type").is_some_and(|v| v == "2");
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let delimiter = params.get("delimiter").filter(|d| !d.is_empty()).cloned();
    let max_keys = params
        .get("max-keys")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1000)
        .min(1000);
    // Last entry of the previous page. V2 clients treat the token as opaque.
    let after = if is_v2 {
        match params.get("continuation-token") {
            Some(token) => match decode_continuation_token(token) {
                Some(entry) => Some(entry),
                None => return invalid_argument("The continuation token is invalid"),
            },
            None => params.get("start-after").cloned(),
        }
    } else {
        params.get("marker").cloned()
    };

    let username_prefix = format!("{}/", sanitize_path_component(&user.username));

    // Query all non-deleted files for this user
    let files_coll = state.db.collection::<File>("files");
    let mut filter = doc! {
        "owner_id": user.id,
        "deleted_at": bson::Bson::Null,
    };

    // If prefix is set, filter by storage_path prefix
    if !prefix.is_empty() {
        let full_prefix = format!("{}{}", username_prefix, prefix);
        filter.insert(
            "storage_path",
            doc! { "$regex": format!("^{}", regex_escape(&full_prefix)) },
        );
    }

    let cursor = files_coll.find(filter).await.map_err(|e| {
        s3_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            &e.to_string(),
        )
    });

    let cursor = match cursor {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let mut all_files: Vec<File> = Vec::new();
    let mut cursor = cursor;
    loop {
        // An incomplete listing must never pass for a complete one: sync tools
        // delete whatever is missing from it.
        match cursor.advance().await {
            Ok(true) => match cursor.deserialize_current() {
                Ok(file) => all_files.push(file),
                Err(e) => return internal_error(e),
            },
            Ok(false) => break,
            Err(e) => return internal_error(e),
        }
    }

    // Objects and common prefixes share one ordering and one page limit.
    // `None` marks a common prefix.
    let mut entries: std::collections::BTreeMap<String, Option<&File>> =
        std::collections::BTreeMap::new();
    for file in &all_files {
        let Some(key) = file.storage_path.strip_prefix(&username_prefix) else {
            continue;
        };
        let folded = delimiter.as_deref().and_then(|delim| {
            let rest = key.strip_prefix(&prefix)?;
            let end = rest.find(delim)? + delim.len();
            Some(format!("{prefix}{}", &rest[..end]))
        });
        match folded {
            Some(common_prefix) => entries.insert(common_prefix, None),
            None => entries.insert(key.to_string(), Some(file)),
        };
    }
    if let Some(after) = &after {
        entries.retain(|entry, _| entry > after);
    }

    let is_truncated = max_keys > 0 && entries.len() > max_keys;
    let page: Vec<(String, Option<&File>)> = entries.into_iter().take(max_keys).collect();

    let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    xml.push_str("\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">");
    xml.push_str(&format!("\n  <Name>{}</Name>", xml_escape(bucket)));
    xml.push_str(&format!("\n  <Prefix>{}</Prefix>", xml_escape(&prefix)));
    xml.push_str(&format!("\n  <MaxKeys>{}</MaxKeys>", max_keys));
    xml.push_str(&format!("\n  <IsTruncated>{}</IsTruncated>", is_truncated));
    if let Some(ref delim) = delimiter {
        xml.push_str(&format!("\n  <Delimiter>{}</Delimiter>", xml_escape(delim)));
    }
    if is_v2 {
        xml.push_str(&format!("\n  <KeyCount>{}</KeyCount>", page.len()));
    }
    if let Some((last, _)) = page.last().filter(|_| is_truncated) {
        xml.push_str(&if is_v2 {
            format!(
                "\n  <NextContinuationToken>{}</NextContinuationToken>",
                hex::encode(last)
            )
        } else {
            format!("\n  <NextMarker>{}</NextMarker>", xml_escape(last))
        });
    }

    for (key, file) in page
        .iter()
        .filter_map(|(key, file)| file.map(|file| (key, file)))
    {
        let last_modified = file.updated_at.format("%Y-%m-%dT%H:%M:%S%.3fZ");
        xml.push_str("\n  <Contents>");
        xml.push_str(&format!("\n    <Key>{}</Key>", xml_escape(key)));
        xml.push_str(&format!(
            "\n    <LastModified>{}</LastModified>",
            last_modified
        ));
        xml.push_str(&format!(
            "\n    <ETag>\"{}\"</ETag>",
            xml_escape(&file.checksum_sha256)
        ));
        xml.push_str(&format!("\n    <Size>{}</Size>", file.size_bytes));
        xml.push_str("\n    <StorageClass>STANDARD</StorageClass>");
        xml.push_str("\n  </Contents>");
    }

    for (common_prefix, _) in page.iter().filter(|(_, file)| file.is_none()) {
        xml.push_str("\n  <CommonPrefixes>");
        xml.push_str(&format!(
            "\n    <Prefix>{}</Prefix>",
            xml_escape(common_prefix)
        ));
        xml.push_str("\n  </CommonPrefixes>");
    }

    xml.push_str("\n</ListBucketResult>");

    xml_response(StatusCode::OK, xml)
}

fn decode_continuation_token(token: &str) -> Option<String> {
    String::from_utf8(hex::decode(token).ok()?).ok()
}

fn regex_escape(s: &str) -> String {
    let special = [
        '.', '^', '$', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\',
    ];
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        if special.contains(&c) {
            result.push('\\');
        }
        result.push(c);
    }
    result
}

// ---------------------------------------------------------------------------
// HeadObject
// ---------------------------------------------------------------------------

async fn head_object(state: Arc<AppState>, user: &S3User, bucket: &str, key: &str) -> Response {
    if let Err(resp) = validate_bucket(user, bucket) {
        return resp;
    }

    let file = match find_file_by_key(&state, user, key).await {
        Ok(Some(f)) => f,
        Ok(None) => {
            return s3_error_response(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                "The specified key does not exist",
            )
        }
        Err(resp) => return resp,
    };

    let last_modified = file
        .updated_at
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &file.mime_type)
        .header(header::CONTENT_LENGTH, file.size_bytes)
        .header(header::LAST_MODIFIED, &last_modified)
        .header("ETag", format!("\"{}\"", file.checksum_sha256))
        .body(Body::empty())
        .unwrap()
}

// ---------------------------------------------------------------------------
// GetObject
// ---------------------------------------------------------------------------

async fn get_object(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    key: &str,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = validate_bucket(user, bucket) {
        return resp;
    }

    let file = match find_file_by_key(&state, user, key).await {
        Ok(Some(f)) => f,
        Ok(None) => {
            return s3_error_response(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                "The specified key does not exist",
            )
        }
        Err(resp) => return resp,
    };

    let backend = match state.storage.get_backend(file.storage_id).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                &e.to_string(),
            )
        }
    };

    let total = file.size_bytes as u64;
    let last_modified = file
        .updated_at
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let etag = format!("\"{}\"", file.checksum_sha256);

    // Check for Range header
    if let Some(range_value) = headers.get(header::RANGE) {
        if let Some(range_str) = range_value.to_str().ok() {
            if let Some((start, end)) = parse_range(range_str, total) {
                let length = end - start + 1;
                let reader = match backend.read_range(&file.storage_path, start, length).await {
                    Ok(r) => r,
                    Err(e) => {
                        return s3_error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "InternalError",
                            &e.to_string(),
                        )
                    }
                };
                let stream = ReaderStream::new(reader);
                let body = Body::from_stream(stream);

                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, &file.mime_type)
                    .header(header::CONTENT_LENGTH, length)
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {}-{}/{}", start, end, total),
                    )
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::LAST_MODIFIED, &last_modified)
                    .header("ETag", &etag)
                    .body(body)
                    .unwrap();
            }
        }
    }

    // Full object
    let reader = match backend.read(&file.storage_path).await {
        Ok(r) => r,
        Err(e) => {
            return s3_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                &e.to_string(),
            )
        }
    };
    let stream = ReaderStream::new(reader);
    let body = Body::from_stream(stream);

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &file.mime_type)
        .header(header::CONTENT_LENGTH, total)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::LAST_MODIFIED, &last_modified)
        .header("ETag", &etag)
        .body(body)
        .unwrap()
}

fn parse_range(range: &str, total: u64) -> Option<(u64, u64)> {
    let range = range.strip_prefix("bytes=")?;
    let range = range.split(',').next()?.trim();
    let (start_str, end_str) = range.split_once('-')?;

    if start_str.is_empty() {
        let suffix_len: u64 = end_str.parse().ok()?;
        if suffix_len == 0 || suffix_len > total {
            return None;
        }
        Some((total - suffix_len, total - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_str.is_empty() {
            total - 1
        } else {
            end_str.parse::<u64>().ok()?.min(total - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

// ---------------------------------------------------------------------------
// Writing objects
// ---------------------------------------------------------------------------

/// Where an object goes: a new file, or new content for an existing one.
struct Target {
    storage_id: ObjectId,
    backend: Arc<dyn StorageBackend>,
    parent_id: Option<ObjectId>,
    filename: String,
    existing: Option<File>,
}

async fn resolve_target(state: &AppState, user: &User, key: &str) -> S3Result<Target> {
    validate_key(key)?;
    let parent_id = ensure_folders(state, user, key).await?;
    let filename = key_filename(key).to_string();

    let existing = state
        .db
        .collection::<File>("files")
        .find_one(doc! {
            "owner_id": user.id,
            "parent_id": parent_id,
            "name": &filename,
            "deleted_at": bson::Bson::Null,
        })
        .await
        .map_err(internal_error)?;

    let storage_id = match &existing {
        // Versions are looked up on the file's storage, so it must not move.
        Some(file) => file.storage_id,
        None => {
            if check_name_conflict(&state.db, user.id, parent_id, &filename, None, None)
                .await
                .map_err(internal_error)?
            {
                return Err(s3_error_response(
                    StatusCode::CONFLICT,
                    "InvalidRequest",
                    "A folder with this name already exists",
                ));
            }
            state
                .storage
                .resolve_storage_for_parent(parent_id)
                .await
                .map_err(internal_error)?
        }
    };
    let backend = state
        .storage
        .get_backend(storage_id)
        .await
        .map_err(internal_error)?;
    Ok(Target {
        storage_id,
        backend,
        parent_id,
        filename,
        existing,
    })
}

/// Content that has fully arrived in a temp file.
struct Staged {
    temp_path: String,
    size: i64,
    checksum: String,
}

/// Hashes and buffers content on its way into a temp file.
struct Stager<'a> {
    backend: &'a dyn StorageBackend,
    temp_path: String,
    pending: Vec<u8>,
    hasher: Sha256,
    size: u64,
    limit: u64,
}

impl<'a> Stager<'a> {
    async fn new(backend: &'a dyn StorageBackend, limit: u64) -> S3Result<Stager<'a>> {
        Ok(Self {
            backend,
            temp_path: backend.create_temp().await.map_err(internal_error)?,
            pending: Vec::new(),
            hasher: Sha256::new(),
            size: 0,
            limit,
        })
    }

    async fn write(&mut self, data: &[u8]) -> S3Result<()> {
        self.size += data.len() as u64;
        if self.size > self.limit {
            return Err(s3_error_response(
                StatusCode::BAD_REQUEST,
                "EntityTooLarge",
                "Request body exceeds maximum allowed size",
            ));
        }
        self.hasher.update(data);
        self.pending.extend_from_slice(data);
        if self.pending.len() >= APPEND_BUFFER_BYTES {
            self.flush().await?;
        }
        Ok(())
    }

    async fn flush(&mut self) -> S3Result<()> {
        if !self.pending.is_empty() {
            self.backend
                .append_temp(&self.temp_path, &self.pending)
                .await
                .map_err(internal_error)?;
            self.pending.clear();
        }
        Ok(())
    }

    /// Finish after `outcome`, removing the temp file if anything went wrong.
    async fn finish(mut self, outcome: S3Result<()>) -> S3Result<Staged> {
        let outcome = match outcome {
            Ok(()) => self.flush().await,
            error => error,
        };
        if let Err(error) = outcome {
            let _ = self.backend.abort_temp(&self.temp_path).await;
            return Err(error);
        }
        Ok(Staged {
            temp_path: self.temp_path,
            size: self.size as i64,
            checksum: hex::encode(self.hasher.finalize()),
        })
    }
}

fn max_object_bytes(state: &AppState) -> u64 {
    match state.config.uploads.max_file_size {
        0 => DEFAULT_MAX_OBJECT_BYTES,
        limit => limit,
    }
}

async fn stage_request_body(
    state: &AppState,
    backend: &dyn StorageBackend,
    request: Request,
) -> S3Result<Staged> {
    let (head, body) = request.into_parts();
    let header = |name: &str| {
        head.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let payload_hash = header("x-amz-content-sha256").unwrap_or_default();
    let decoded_length = header("x-amz-decoded-content-length").and_then(|v| v.parse::<u64>().ok());
    let decoder = (payload_hash.starts_with("STREAMING-")
        || header("content-encoding").is_some_and(|v| v.contains("aws-chunked")))
    .then(AwsChunkedDecoder::new);

    let mut stager = Stager::new(backend, max_object_bytes(state)).await?;
    let received = receive_body(&mut stager, body, decoder, decoded_length).await;
    let staged = stager.finish(received).await?;

    let is_digest = payload_hash.len() == 64 && payload_hash.bytes().all(|b| b.is_ascii_hexdigit());
    if is_digest && !payload_hash.eq_ignore_ascii_case(&staged.checksum) {
        let _ = backend.abort_temp(&staged.temp_path).await;
        return Err(s3_error_response(
            StatusCode::BAD_REQUEST,
            "XAmzContentSHA256Mismatch",
            "The provided x-amz-content-sha256 does not match what was received",
        ));
    }
    Ok(staged)
}

async fn receive_body(
    stager: &mut Stager<'_>,
    mut body: Body,
    mut decoder: Option<AwsChunkedDecoder>,
    decoded_length: Option<u64>,
) -> S3Result<()> {
    use http_body_util::BodyExt;

    let incomplete =
        |message: &str| s3_error_response(StatusCode::BAD_REQUEST, "IncompleteBody", message);
    let mut decoded = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| incomplete(&e.to_string()))?;
        let Some(data) = frame.data_ref() else {
            continue;
        };
        match &mut decoder {
            Some(decoder) => {
                decoded.clear();
                decoder.decode(data, &mut decoded).map_err(incomplete)?;
                stager.write(&decoded).await?;
            }
            None => stager.write(data).await?,
        }
    }
    if let Some(decoder) = &decoder {
        if !decoder.is_finished() || decoded_length.is_some_and(|length| length != stager.size) {
            return Err(incomplete("The body ended before the declared length"));
        }
    }
    Ok(())
}

/// Stage `range` of an existing file (all of it by default).
async fn stage_copy(
    state: &AppState,
    backend: &dyn StorageBackend,
    source: &File,
    range: Option<(u64, u64)>,
) -> S3Result<Staged> {
    let source_backend = state
        .storage
        .get_backend(source.storage_id)
        .await
        .map_err(internal_error)?;
    let (mut offset, end) = match range {
        Some((start, last)) => (start, last + 1),
        None => (0, source.size_bytes as u64),
    };

    let mut stager = Stager::new(backend, u64::MAX).await?;
    let mut outcome = Ok(());
    // Read in separate pieces: SFTP readers hold a pooled connection, and
    // appending while one is open could exhaust the pool.
    while offset < end && outcome.is_ok() {
        let length = (end - offset).min(APPEND_BUFFER_BYTES as u64);
        let mut piece = Vec::with_capacity(length as usize);
        outcome = match source_backend
            .read_range(&source.storage_path, offset, length)
            .await
        {
            Ok(mut reader) => match reader.read_to_end(&mut piece).await {
                Ok(n) if n as u64 == length => {
                    drop(reader);
                    stager.write(&piece).await
                }
                Ok(_) => Err(internal_error("The source ended early")),
                Err(e) => Err(internal_error(e)),
            },
            Err(e) => Err(internal_error(e)),
        };
        offset += length;
    }
    stager.finish(outcome).await
}

/// Resolve `x-amz-copy-source: [/]bucket/key`.
async fn find_copy_source(
    state: &AppState,
    user: &User,
    headers: &HeaderMap,
) -> S3Result<Option<File>> {
    let Some(value) = headers.get("x-amz-copy-source") else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| invalid_argument("Invalid x-amz-copy-source"))?;
    let value = value.split("?versionId=").next().unwrap_or(value);
    let source = percent_decode(value);
    let (bucket, key) = source
        .trim_start_matches('/')
        .split_once('/')
        .ok_or_else(|| invalid_argument("Invalid x-amz-copy-source"))?;
    validate_bucket(user, bucket)?;
    find_file_by_key(state, user, key)
        .await?
        .map(Some)
        .ok_or_else(no_such_key)
}

/// Move staged content into place. An existing file keeps its previous
/// content as a version, archived before anything is overwritten.
async fn commit_object(
    state: &Arc<AppState>,
    user: &User,
    target: Target,
    staged: Staged,
) -> S3Result<File> {
    let backend = target.backend.clone();
    let temp_path = staged.temp_path.clone();
    let result = commit_staged(state, user, target, staged).await;
    if result.is_err() {
        let _ = backend.abort_temp(&temp_path).await;
    }
    result
}

async fn commit_staged(
    state: &Arc<AppState>,
    user: &User,
    mut target: Target,
    staged: Staged,
) -> S3Result<File> {
    let _guard = if let Some(previous) = &target.existing {
        let guard = super::files::lock_content(previous.id).await;
        let current = state
            .db
            .collection::<File>("files")
            .find_one(doc! {
                "_id": previous.id, "storage_id": target.storage_id,
                "storage_path": &previous.storage_path, "deleted_at": bson::Bson::Null,
            })
            .await
            .map_err(internal_error)?
            .ok_or_else(no_such_key)?;
        target.existing = Some(current);
        Some(guard)
    } else {
        None
    };
    let previous_size = target.existing.as_ref().map_or(0, |file| file.size_bytes);
    let size_delta = staged.size - previous_size;
    if size_delta > 0 && !user.has_quota_space(size_delta) {
        return Err(s3_error_response(
            StatusCode::FORBIDDEN,
            "AccessDenied",
            "Storage quota exceeded",
        ));
    }

    let files_coll = state.db.collection::<File>("files");
    let mime_type = mime_guess::from_path(&target.filename)
        .first_or_octet_stream()
        .to_string();

    let (file, operation) = match target.existing {
        Some(existing) => {
            let versions_coll = state.db.collection::<FileVersion>("file_versions");
            let version_number =
                crate::routes::files::next_version_number(&versions_coll, existing.id)
                    .await
                    .map_err(internal_error)?;
            let archived = version_path(&existing.storage_path);
            target
                .backend
                .archive_version(&existing.storage_path, &archived)
                .await
                .map_err(internal_error)?;
            versions_coll
                .insert_one(FileVersion::new(
                    existing.id,
                    version_number,
                    archived,
                    existing.size_bytes,
                    existing.checksum_sha256.clone(),
                ))
                .await
                .map_err(internal_error)?;

            target
                .backend
                .finalize_temp(&staged.temp_path, &existing.storage_path)
                .await
                .map_err(internal_error)?;
            files_coll
                .update_one(
                    doc! { "_id": existing.id },
                    doc! { "$set": {
                        "size_bytes": staged.size,
                        "checksum_sha256": &staged.checksum,
                        "mime_type": &mime_type,
                        "updated_at": bson::DateTime::now(),
                        "processing_tasks": [],
                    }},
                )
                .await
                .map_err(internal_error)?;
            let _ = target
                .backend
                .delete(&format!(".thumbs/{}.jpg", existing.id.to_hex()))
                .await;
            let updated = files_coll
                .find_one(doc! { "_id": existing.id })
                .await
                .map_err(internal_error)?
                .ok_or_else(no_such_key)?;
            (updated, SyncOperation::ContentReplaced)
        }
        None => {
            let storage_path = resolve_storage_path(
                &state.db,
                user.id,
                &user.username,
                target.parent_id,
                &target.filename,
            )
            .await
            .map_err(internal_error)?;
            target
                .backend
                .finalize_temp(&staged.temp_path, &storage_path)
                .await
                .map_err(internal_error)?;
            let file = File::new(
                target.storage_id,
                storage_path,
                user.id,
                target.parent_id,
                target.filename,
                mime_type,
                staged.size,
                staged.checksum,
            );
            files_coll.insert_one(&file).await.map_err(internal_error)?;
            (file, SyncOperation::Created)
        }
    };

    if size_delta != 0 {
        let _ = state.auth.update_user_bytes(user.id, size_delta).await;
    }
    state.events.emit_file_created(user.id, &file).await;
    state
        .sync_log
        .record(audit::file_event(
            user.id,
            operation,
            file.id,
            file.storage_path.clone(),
            None,
            &audit_meta(),
        ))
        .await;
    state.processing.enqueue(&file, state.clone()).await;
    Ok(file)
}

fn etag_response(checksum: &str) -> Response {
    (StatusCode::OK, [(header::ETAG, format!("\"{checksum}\""))]).into_response()
}

fn copy_result(element: &str, checksum: &str) -> Response {
    xml_response(
        StatusCode::OK,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<{element}>
  <LastModified>{}</LastModified>
  <ETag>"{checksum}"</ETag>
</{element}>"#,
            Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ"),
        ),
    )
}

// ---------------------------------------------------------------------------
// PutObject / CopyObject
// ---------------------------------------------------------------------------

async fn put_object(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    key: &str,
    request: Request,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;

    // Clients create "folders" by writing an empty object named `path/`.
    if key.ends_with('/') {
        validate_key(key)?;
        ensure_folders(&state, user, key).await?;
        return Ok(etag_response(&hex::encode(Sha256::digest(b""))));
    }

    let source = find_copy_source(&state, user, request.headers()).await?;
    let target = resolve_target(&state, user, key).await?;
    let is_copy = source.is_some();
    let staged = match &source {
        Some(source) => stage_copy(&state, &*target.backend, source, None).await?,
        None => stage_request_body(&state, &*target.backend, request).await?,
    };
    let user = user.0.clone();
    let file = super::files::finish_after_disconnect(async move {
        commit_object(&state, &user, target, staged).await
    })
    .await
    .map_err(internal_error)??;
    Ok(if is_copy {
        copy_result("CopyObjectResult", &file.checksum_sha256)
    } else {
        etag_response(&file.checksum_sha256)
    })
}

// ---------------------------------------------------------------------------
// DeleteObject
// ---------------------------------------------------------------------------

async fn delete_object(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    key: &str,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;
    // S3 returns 204 even for non-existent keys
    trash_key(&state, user, key).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn trash_key(state: &Arc<AppState>, user: &S3User, key: &str) -> S3Result<()> {
    while let Some(found) = find_file_by_key(state, user, key).await? {
        let guard = super::files::lock_content(found.id).await;
        // While waiting, the file may have moved away from this key.
        let Some(file) = find_file_by_key(state, user, key)
            .await?
            .filter(|file| file.id == found.id)
        else {
            continue;
        };
        let state = state.clone();
        return super::files::finish_after_disconnect(async move {
            let _guard = guard;
            trash_file(&state, &file, &audit_meta()).await
        })
        .await
        .map_err(internal_error)?
        .map_err(|e| {
            tracing::error!("S3 delete of file {} failed: {e}", found.id);
            internal_error(e)
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// DeleteObjects (batch)
// ---------------------------------------------------------------------------

async fn delete_objects(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    request: Request,
) -> Response {
    if let Err(resp) = validate_bucket(user, bucket) {
        return resp;
    }

    let body_bytes = match axum::body::to_bytes(request.into_body(), 10 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error_response(StatusCode::BAD_REQUEST, "MalformedXML", &e.to_string())
        }
    };

    let mut results = String::new();
    for key in &parse_delete_keys(&body_bytes) {
        // S3 considers non-existent keys as successfully deleted
        let deleted = trash_key(&state, user, key).await.is_ok();
        let key = xml_escape(key);
        results.push_str(&if deleted {
            format!("\n  <Deleted>\n    <Key>{key}</Key>\n  </Deleted>")
        } else {
            format!("\n  <Error>\n    <Key>{key}</Key>\n    <Code>InternalError</Code>\n    <Message>Internal error</Message>\n  </Error>")
        });
    }

    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<DeleteResult>{results}</DeleteResult>"#
    );

    xml_response(StatusCode::OK, body)
}

// ---------------------------------------------------------------------------
// Multipart uploads
// ---------------------------------------------------------------------------

/// `chunk_size: 0` tells S3 uploads from the native chunked uploads that share
/// the collection.
async fn find_upload(state: &AppState, user: &User, upload_id: &str) -> S3Result<UploadChunk> {
    state
        .db
        .collection::<UploadChunk>("upload_chunks")
        .find_one(doc! { "upload_id": upload_id, "user_id": user.id, "chunk_size": 0_i64 })
        .await
        .map_err(internal_error)?
        .ok_or_else(no_such_upload)
}

fn upload_id_param(params: &std::collections::HashMap<String, String>) -> S3Result<&str> {
    params
        .get("uploadId")
        .map(String::as_str)
        .ok_or_else(|| invalid_argument("Missing uploadId"))
}

async fn create_multipart_upload(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    key: &str,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;
    if key.ends_with('/') {
        return Err(invalid_argument("The key must name a file"));
    }
    let target = resolve_target(&state, user, key).await?;

    let upload_id = Uuid::new_v4().to_string();
    let upload = UploadChunk::new(
        upload_id.clone(),
        user.id,
        target.filename,
        target.parent_id,
        target.storage_id,
        0,
        0,
        String::new(),
    );
    state
        .db
        .collection::<UploadChunk>("upload_chunks")
        .insert_one(&upload)
        .await
        .map_err(internal_error)?;

    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<InitiateMultipartUploadResult>
  <Bucket>{}</Bucket>
  <Key>{}</Key>
  <UploadId>{}</UploadId>
</InitiateMultipartUploadResult>"#,
        xml_escape(bucket),
        xml_escape(key),
        xml_escape(&upload_id),
    );
    Ok(xml_response(StatusCode::OK, body))
}

/// UploadPart and, with `x-amz-copy-source`, UploadPartCopy.
async fn upload_part(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    raw_query: &str,
    request: Request,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;
    let params = parse_query(raw_query);
    let upload_id = upload_id_param(&params)?;
    let number: i32 = params
        .get("partNumber")
        .and_then(|s| s.parse().ok())
        .filter(|n| (1..=10_000).contains(n))
        .ok_or_else(|| invalid_argument("partNumber must be between 1 and 10000"))?;

    let upload = find_upload(&state, user, upload_id).await?;
    let backend = state
        .storage
        .get_backend(upload.storage_id)
        .await
        .map_err(internal_error)?;

    let source = find_copy_source(&state, user, request.headers()).await?;
    let is_copy = source.is_some();
    let staged = match &source {
        Some(source) => {
            let range = match request.headers().get("x-amz-copy-source-range") {
                Some(value) => Some(
                    value
                        .to_str()
                        .ok()
                        .and_then(|value| parse_range(value, source.size_bytes as u64))
                        .ok_or_else(|| invalid_argument("Invalid x-amz-copy-source-range"))?,
                ),
                None => None,
            };
            stage_copy(&state, &*backend, source, range).await?
        }
        None => stage_request_body(&state, &*backend, request).await?,
    };

    // A part that is sent again replaces the earlier one.
    let collection = state.db.collection::<UploadChunk>("upload_chunks");
    let filter = doc! { "_id": upload.id };
    let part = UploadPart {
        number,
        temp_path: staged.temp_path.clone(),
        size_bytes: staged.size,
        etag: staged.checksum.clone(),
    };
    let part = bson::to_bson(&part).map_err(internal_error)?;
    let recorded = async {
        let before = collection
            .find_one_and_update(
                filter.clone(),
                doc! { "$pull": { "parts": { "number": number } } },
            )
            .await?;
        let pushed = collection
            .update_one(filter.clone(), doc! { "$push": { "parts": part } })
            .await?;
        crate::error::Result::Ok(before.filter(|_| pushed.matched_count == 1))
    }
    .await;
    let before = match recorded {
        Ok(Some(before)) => before,
        other => {
            let _ = backend.abort_temp(&staged.temp_path).await;
            return Err(match other {
                Err(e) => internal_error(e),
                Ok(_) => no_such_upload(),
            });
        }
    };
    for replaced in before.parts.iter().filter(|part| part.number == number) {
        let _ = backend.abort_temp(&replaced.temp_path).await;
    }

    Ok(if is_copy {
        copy_result("CopyPartResult", &staged.checksum)
    } else {
        etag_response(&staged.checksum)
    })
}

/// Parse `<CompleteMultipartUpload><Part><PartNumber/><ETag/></Part>...`.
fn parse_completed_parts(body: &[u8]) -> Option<Vec<(i32, String)>> {
    #[derive(serde::Deserialize)]
    struct CompleteMultipartUpload {
        #[serde(rename = "Part", default)]
        parts: Vec<CompletedPart>,
    }
    #[derive(serde::Deserialize)]
    struct CompletedPart {
        #[serde(rename = "PartNumber")]
        number: i32,
        #[serde(rename = "ETag")]
        etag: String,
    }

    let request: CompleteMultipartUpload =
        quick_xml::de::from_str(std::str::from_utf8(body).ok()?).ok()?;
    Some(
        request
            .parts
            .into_iter()
            .map(|part| (part.number, part.etag.trim_matches('"').to_string()))
            .collect(),
    )
}

/// Pick the parts the client listed, which S3 requires in ascending order.
fn select_parts<'a>(
    uploaded: &'a [UploadPart],
    listed: &[(i32, String)],
) -> Result<Vec<&'a UploadPart>, (&'static str, &'static str)> {
    if listed.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err((
            "InvalidPartOrder",
            "Parts must be listed in ascending order",
        ));
    }
    listed
        .iter()
        .map(|(number, etag)| {
            uploaded
                .iter()
                .rev()
                .find(|part| part.number == *number && part.etag.eq_ignore_ascii_case(etag))
                .ok_or((
                    "InvalidPart",
                    "A listed part was not uploaded or its ETag does not match",
                ))
        })
        .collect()
}

// A retry or abort can arrive while a disconnected completion still runs.
// Serialize the final operations before looking up the upload so only one
// can consume its parts. Keep this separate from the file content locks.
async fn lock_multipart(upload_id: &str) -> tokio::sync::MutexGuard<'static, ()> {
    use tokio::sync::Mutex;
    static LOCKS: [Mutex<()>; 256] = [const { Mutex::const_new(()) }; 256];
    LOCKS[Sha256::digest(upload_id.as_bytes())[0] as usize]
        .lock()
        .await
}

async fn complete_multipart_upload(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    key: &str,
    raw_query: &str,
    request: Request,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;
    let params = parse_query(raw_query);
    let upload_id = upload_id_param(&params)?;

    let malformed = || {
        s3_error_response(
            StatusCode::BAD_REQUEST,
            "MalformedXML",
            "The list of parts is missing or not well-formed",
        )
    };
    let body = axum::body::to_bytes(request.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|_| malformed())?;
    let listed = parse_completed_parts(&body)
        .filter(|parts| !parts.is_empty())
        .ok_or_else(malformed)?;
    let guard = lock_multipart(upload_id).await;
    let upload = find_upload(&state, user, upload_id).await?;
    let parts = select_parts(&upload.parts, &listed)
        .map_err(|(code, message)| s3_error_response(StatusCode::BAD_REQUEST, code, message))?;

    let target = resolve_target(&state, user, key).await?;
    if target.storage_id != upload.storage_id
        || target.parent_id != upload.parent_id
        || target.filename != upload.filename
    {
        return Err(s3_error_response(
            StatusCode::CONFLICT,
            "OperationAborted",
            "The destination changed while the upload was running",
        ));
    }

    let size = parts.iter().map(|part| part.size_bytes).sum::<i64>();
    if state.config.uploads.max_file_size > 0 && size as u64 > state.config.uploads.max_file_size {
        return Err(s3_error_response(
            StatusCode::BAD_REQUEST,
            "EntityTooLarge",
            "The object exceeds the maximum allowed size",
        ));
    }

    let backend = target.backend.clone();
    let temp_paths: Vec<String> = parts.iter().map(|part| part.temp_path.clone()).collect();
    // Keep concatenation, commit and successful cleanup in the same task.
    // On failure the original parts remain available for another attempt.
    let user = user.0.clone();
    let file = super::files::finish_after_disconnect(async move {
        let _guard = guard;
        let (temp_path, checksum) = backend
            .concat_temps(&temp_paths)
            .await
            .map_err(internal_error)?;
        let staged = Staged {
            temp_path,
            size,
            checksum,
        };
        let file = commit_object(&state, &user, target, staged).await?;
        discard_upload(&state, &*backend, &upload).await;
        S3Result::Ok(file)
    })
    .await
    .map_err(internal_error)??;

    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<CompleteMultipartUploadResult>
  <Bucket>{}</Bucket>
  <Key>{}</Key>
  <ETag>"{}"</ETag>
</CompleteMultipartUploadResult>"#,
        xml_escape(bucket),
        xml_escape(key),
        file.checksum_sha256,
    );
    Ok(xml_response(StatusCode::OK, body))
}

async fn abort_multipart_upload(
    state: Arc<AppState>,
    user: &S3User,
    bucket: &str,
    raw_query: &str,
) -> S3Result<Response> {
    validate_bucket(user, bucket)?;
    let params = parse_query(raw_query);
    let upload_id = upload_id_param(&params)?;
    let _guard = lock_multipart(upload_id).await;
    let upload = find_upload(&state, user, upload_id).await?;
    let backend = state
        .storage
        .get_backend(upload.storage_id)
        .await
        .map_err(internal_error)?;
    discard_upload(&state, &*backend, &upload).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Drop an upload and its parts. Re-reads the row on deletion to catch parts
/// that arrived since it was loaded.
async fn discard_upload(state: &AppState, backend: &dyn StorageBackend, upload: &UploadChunk) {
    let removed = state
        .db
        .collection::<UploadChunk>("upload_chunks")
        .find_one_and_delete(doc! { "_id": upload.id })
        .await
        .ok()
        .flatten();
    for part in &removed.as_ref().unwrap_or(upload).parts {
        let _ = backend.abort_temp(&part.temp_path).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(number: i32, etag: &str) -> UploadPart {
        UploadPart {
            number,
            temp_path: format!("{number}-{etag}"),
            size_bytes: 1,
            etag: etag.to_string(),
        }
    }

    #[test]
    fn keys_are_percent_decoded() {
        assert_eq!(
            extract_bucket_key("/s3/alice/my%20dir/a%2Bb%26c.txt"),
            (
                Some("alice".to_string()),
                Some("my dir/a+b&c.txt".to_string())
            )
        );
        assert_eq!(extract_bucket_key("/s3"), (None, None));
        assert_eq!(
            extract_bucket_key("/s3/alice/"),
            (Some("alice".to_string()), None)
        );
    }

    #[test]
    fn keys_cannot_climb_out_of_the_bucket() {
        for key in ["../bob/x", "a/../../bob/x", "a/./b", "a//b", "/a", ".."] {
            assert!(validate_key(key).is_err(), "{key}");
        }
        for key in ["a", "a/b.txt", "folder/", "..a/b..", ".hidden"] {
            assert!(validate_key(key).is_ok(), "{key}");
        }
    }

    #[test]
    fn sanitized_names_cannot_leave_their_directory() {
        assert_eq!(sanitize_path_component(".."), "__");
        assert_eq!(sanitize_path_component("."), "_");
        assert_eq!(sanitize_path_component("a/../b"), "a_.._b");
        assert_eq!(sanitize_path_component(".hidden"), ".hidden");
    }

    #[test]
    fn subresources_are_not_mistaken_for_object_writes() {
        assert!(names_unsupported_subresource("tagging"));
        assert!(names_unsupported_subresource("x-id=PutObjectAcl&acl="));
        assert!(!names_unsupported_subresource(""));
        assert!(!names_unsupported_subresource("x-id=PutObject"));
        assert!(!names_unsupported_subresource("partNumber=1&uploadId=acl"));
    }

    #[test]
    fn completed_parts_are_parsed_and_matched() {
        let xml = br#"<CompleteMultipartUpload xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
            <Part><ETag>&quot;aa&quot;</ETag><PartNumber>1</PartNumber></Part>
            <Part><PartNumber>3</PartNumber><ETag>"cc"</ETag></Part>
        </CompleteMultipartUpload>"#;
        let listed = parse_completed_parts(xml).unwrap();
        assert_eq!(listed, [(1, "aa".to_string()), (3, "cc".to_string())]);

        let uploaded = [part(3, "cc"), part(2, "bb"), part(1, "aa")];
        let picked = select_parts(&uploaded, &listed).unwrap();
        assert_eq!(
            picked.iter().map(|p| p.number).collect::<Vec<_>>(),
            [1, 3],
            "in listed order, without the unlisted part"
        );

        assert!(select_parts(&uploaded, &[(3, "cc".into()), (1, "aa".into())]).is_err());
        assert!(select_parts(&uploaded, &[(1, "zz".into())]).is_err());
        assert!(select_parts(&uploaded, &[(4, "dd".into())]).is_err());
        assert!(parse_completed_parts(b"not xml").is_none());
    }

    #[test]
    fn continuation_token_roundtrip() {
        let key = "dir/\u{fc}ber & more.txt";
        assert_eq!(
            decode_continuation_token(&hex::encode(key)).as_deref(),
            Some(key)
        );
        assert_eq!(decode_continuation_token("not hex"), None);
    }
}
