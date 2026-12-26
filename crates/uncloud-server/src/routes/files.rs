use axum::{
    body::Body,
    extract::{multipart::Field, Multipart, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
    Json,
};
use mongodb::{
    bson::{doc, oid::ObjectId},
    Database,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::error::{AppError, Result};
use crate::middleware::AuthUser;
use crate::models::{
    File, FileVersion, Folder, FolderShare, ProcessingStatus, TaskType, UploadChunk, User,
};
use crate::routes::apps::{
    deliver_webhooks, EVENT_FILE_CREATED, EVENT_FILE_DELETED, EVENT_FILE_UPDATED,
};
use crate::services::sharing::{
    check_file_access, check_folder_access, owner_for_destination, require_readable_folder,
};
use crate::storage::{StagedUpload, StorageBackend, UploadStaging};
use crate::AppState;
use std::collections::{HashMap, HashSet};
use uncloud_common::{FileResponse, InheritableSetting};

/// Strip characters that are unsafe in filesystem path components. Names made
/// of dots would step out of the user's directory, so those are replaced too.
pub(crate) fn sanitize_path_component(s: &str) -> String {
    if s == "." || s == ".." {
        return "_".repeat(s.len());
    }
    s.chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '_',
            c => c,
        })
        .collect()
}

/// Build a `Content-Disposition` value. Header values cannot carry control
/// characters and browsers disagree on raw UTF-8, so `filename` is an ASCII
/// fallback and `filename*` (RFC 6266) carries the exact name.
pub(crate) fn content_disposition(kind: &str, filename: &str) -> String {
    let fallback: String = filename
        .chars()
        .map(|c| match c {
            '"' | '\\' => '_',
            c if c.is_ascii_graphic() || c == ' ' => c,
            _ => '_',
        })
        .collect();
    format!(
        "{kind}; filename=\"{fallback}\"; filename*=UTF-8''{}",
        urlencoding::encode(filename)
    )
}

/// Whether content of this type may be displayed rather than downloaded. Inline
/// responses run on our origin with the viewer's session, and the bytes may come
/// from a stranger, so types that can carry script (HTML, SVG, XML) stay out.
pub(crate) fn is_safe_inline(mime_type: &str) -> bool {
    let essence = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "image/svg+xml" => false,
        "application/pdf" | "text/plain" => true,
        other => ["audio/", "video/", "image/"]
            .iter()
            .any(|prefix| other.starts_with(prefix)),
    }
}

/// Returns true if any file or folder with this name already exists in the
/// parent location for the given user.  Pass `exclude_file` / `exclude_folder`
/// to skip the item being renamed (so it doesn't conflict with itself).
pub(crate) async fn check_name_conflict(
    db: &Database,
    user_id: ObjectId,
    parent_id: Option<ObjectId>,
    name: &str,
    exclude_file: Option<ObjectId>,
    exclude_folder: Option<ObjectId>,
) -> Result<bool> {
    let parent_bson = parent_id
        .map(mongodb::bson::Bson::ObjectId)
        .unwrap_or(mongodb::bson::Bson::Null);

    // Check existing files
    let files_coll = db.collection::<File>("files");
    let mut filter = doc! { "owner_id": user_id, "parent_id": &parent_bson, "name": name, "deleted_at": mongodb::bson::Bson::Null };
    if let Some(eid) = exclude_file {
        filter.insert("_id", doc! { "$ne": eid });
    }
    if files_coll.find_one(filter).await?.is_some() {
        return Ok(true);
    }

    // Check existing folders
    let folders_coll = db.collection::<Folder>("folders");
    let mut filter = doc! { "owner_id": user_id, "parent_id": &parent_bson, "name": name, "deleted_at": mongodb::bson::Bson::Null };
    if let Some(eid) = exclude_folder {
        filter.insert("_id", doc! { "$ne": eid });
    }
    Ok(folders_coll.find_one(filter).await?.is_some())
}

pub(crate) fn validate_name(name: &str) -> Result<()> {
    uncloud_common::validation::validate_filename(name)
        .map_err(|e| AppError::Validation(e.to_string()))
}

/// Deeper than any real tree; stops a corrupt, self-referential parent chain
/// from looping forever.
const MAX_FOLDER_DEPTH: usize = 256;

/// Whether `folder_id` is `ancestor_id` or lies somewhere below it.
pub(crate) async fn is_same_or_inside(
    db: &Database,
    folder_id: ObjectId,
    ancestor_id: ObjectId,
) -> Result<bool> {
    let folders = db.collection::<Folder>("folders");
    let mut current = Some(folder_id);
    for _ in 0..MAX_FOLDER_DEPTH {
        let Some(id) = current else { return Ok(false) };
        if id == ancestor_id {
            return Ok(true);
        }
        current = folders
            .find_one(doc! { "_id": id })
            .await?
            .and_then(|folder| folder.parent_id);
    }
    Ok(true)
}

/// Broken versions can be pruned by maintenance, so counting the rest could hand
/// out a number twice.
pub(crate) async fn next_version_number(
    versions: &mongodb::Collection<FileVersion>,
    file_id: ObjectId,
) -> Result<i32> {
    let latest = versions
        .find_one(doc! { "file_id": file_id })
        .sort(doc! { "version": -1 })
        .await?;
    Ok(latest.map_or(0, |v| v.version) + 1)
}

/// Build a logical storage path: `{username}/{folder/chain}/{filename}`.
/// Walks the parent folder chain upward through the DB to reconstruct the
/// full path, so that on-disk layout mirrors the user's logical folder tree.
pub(crate) async fn resolve_storage_path(
    db: &Database,
    user_id: ObjectId,
    username: &str,
    parent_id: Option<ObjectId>,
    filename: &str,
) -> Result<String> {
    let mut segments: Vec<String> = Vec::new();
    let collection = db.collection::<Folder>("folders");
    let mut current = parent_id;

    while let Some(id) = current {
        if segments.len() >= MAX_FOLDER_DEPTH {
            return Err(AppError::BadRequest(
                "Folders are nested too deeply".to_string(),
            ));
        }
        let folder = collection
            .find_one(doc! { "_id": id, "owner_id": user_id })
            .await?
            .ok_or_else(|| AppError::NotFound("Parent folder not found".to_string()))?;
        segments.push(sanitize_path_component(&folder.name));
        current = folder.parent_id;
    }

    segments.reverse();
    segments.push(sanitize_path_component(filename));

    Ok(format!(
        "{}/{}",
        sanitize_path_component(username),
        segments.join("/")
    ))
}

#[derive(Debug, Deserialize)]
pub struct ListFilesQuery {
    pub parent_id: Option<String>,
}

pub(crate) fn file_to_response(f: &File) -> FileResponse {
    FileResponse {
        id: f.id.to_hex(),
        name: f.name.clone(),
        mime_type: f.mime_type.clone(),
        size_bytes: f.size_bytes,
        parent_id: f.parent_id.map(|id| id.to_hex()),
        created_at: f.created_at.to_rfc3339(),
        updated_at: f.updated_at.to_rfc3339(),
        checksum_sha256: None,
        captured_at: f.captured_at.map(|dt| dt.to_rfc3339()),
        metadata: f
            .metadata
            .iter()
            .filter_map(|(k, v)| {
                bson::from_bson::<serde_json::Value>(v.clone())
                    .ok()
                    .map(|json| (k.clone(), json))
            })
            .collect(),
        processing_tasks: f
            .processing_tasks
            .iter()
            .map(|t| uncloud_common::ProcessingTaskInfo {
                task_type: match t.task_type {
                    crate::models::TaskType::Thumbnail => "thumbnail",
                    crate::models::TaskType::AudioMetadata => "audio_metadata",
                    crate::models::TaskType::TextExtract => "text_extract",
                    crate::models::TaskType::SearchIndex => "search_index",
                }
                .to_string(),
                status: match t.status {
                    crate::models::ProcessingStatus::Pending => "pending",
                    crate::models::ProcessingStatus::Done => "done",
                    crate::models::ProcessingStatus::Error => "error",
                }
                .to_string(),
                attempts: t.attempts,
                error: t.error.clone(),
                queued_at: t.queued_at.to_rfc3339(),
                completed_at: t.completed_at.map(|dt| dt.to_rfc3339()),
            })
            .collect(),
    }
}

#[derive(Debug, Deserialize)]
pub struct InitUploadRequest {
    pub filename: String,
    pub size: i64,
    pub parent_id: Option<String>,
    pub chunk_size: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct InitUploadResponse {
    pub upload_id: String,
    pub chunk_size: i64,
    pub total_chunks: i32,
}

#[derive(Debug, Deserialize)]
pub struct UpdateFileRequest {
    pub name: Option<String>,
    pub parent_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CopyFileRequest {
    pub parent_id: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ChunkQuery {
    pub index: i32,
}

pub async fn list_files(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<ListFilesQuery>,
) -> Result<Json<Vec<FileResponse>>> {
    let parent_id = match &query.parent_id {
        Some(id) if !id.is_empty() => Some(
            ObjectId::parse_str(id)
                .map_err(|_| AppError::BadRequest("Invalid parent ID".to_string()))?,
        ),
        _ => None,
    };

    // Determine effective owner_id: if parent_id is set and user doesn't own it,
    // check share access and list using the actual owner.
    let effective_owner_id = if let Some(pid) = parent_id {
        let folders_coll = state.db.collection::<Folder>("folders");
        let parent = folders_coll
            .find_one(doc! { "_id": pid, "deleted_at": mongodb::bson::Bson::Null })
            .await?
            .ok_or_else(|| AppError::NotFound("Parent folder not found".to_string()))?;
        if parent.owner_id == user.id {
            user.id
        } else {
            let access = check_folder_access(&state.db, user.id, pid).await?;
            if !access.can_read() {
                return Err(AppError::NotFound("Parent folder not found".to_string()));
            }
            parent.owner_id
        }
    } else {
        user.id
    };

    let filter = match parent_id {
        Some(pid) => {
            doc! { "owner_id": effective_owner_id, "parent_id": pid, "deleted_at": mongodb::bson::Bson::Null }
        }
        None => {
            doc! { "owner_id": user.id, "parent_id": null, "deleted_at": mongodb::bson::Bson::Null }
        }
    };

    let collection = state.db.collection::<File>("files");
    let mut cursor = collection.find(filter).await?;

    let mut files = Vec::new();
    while cursor.advance().await? {
        let file: File = cursor.deserialize_current()?;
        files.push(file_to_response(&file));
    }

    Ok(Json(files))
}

pub async fn get_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<FileResponse>> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("File not found".to_string()));
    }

    Ok(Json(FileResponse {
        checksum_sha256: Some(file.checksum_sha256.clone()),
        ..file_to_response(&file)
    }))
}

/// Parse a `Range: bytes=start-end` header value into (start, optional end).
/// Only supports a single byte range (no multipart ranges).
fn parse_range_header(range: &str, total: u64) -> Option<(u64, u64)> {
    let range = range.strip_prefix("bytes=")?;
    // Only handle the first range (ignore multi-range)
    let range = range.split(',').next()?.trim();
    let (start_str, end_str) = range.split_once('-')?;

    if start_str.is_empty() {
        // Suffix range: bytes=-500 means last 500 bytes
        let suffix_len: u64 = end_str.parse().ok()?;
        if suffix_len == 0 || suffix_len > total {
            return None;
        }
        let start = total - suffix_len;
        Some((start, total - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        if start >= total {
            return None;
        }
        let end = if end_str.is_empty() {
            total - 1
        } else {
            let end: u64 = end_str.parse().ok()?;
            end.min(total - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

pub async fn download_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("File not found".to_string()));
    }

    let backend = state.storage.get_backend(file.storage_id).await?;
    let total = file.size_bytes as u64;

    let is_media = ["audio/", "video/", "image/"]
        .iter()
        .any(|prefix| file.mime_type.starts_with(prefix));
    let disposition_type = if is_media && is_safe_inline(&file.mime_type) {
        "inline"
    } else {
        "attachment"
    };
    let content_disposition = content_disposition(disposition_type, &file.name);

    // Check for Range header
    if let Some(range_value) = headers.get(header::RANGE) {
        let range_str = range_value
            .to_str()
            .map_err(|_| AppError::BadRequest("Invalid Range header".to_string()))?;

        let (start, end) = parse_range_header(range_str, total)
            .ok_or(AppError::RangeNotSatisfiable(file.size_bytes))?;

        let length = end - start + 1;
        let reader = backend
            .read_range(&file.storage_path, start, length)
            .await?;
        let stream = ReaderStream::new(reader);
        let body = Body::from_stream(stream);

        Ok(Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, &file.mime_type)
            .header(header::CONTENT_DISPOSITION, &content_disposition)
            .header(header::CONTENT_LENGTH, length)
            .header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{}", start, end, total),
            )
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(body)
            .unwrap())
    } else {
        let reader = backend.read(&file.storage_path).await?;
        let stream = ReaderStream::new(reader);
        let body = Body::from_stream(stream);

        Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, &file.mime_type)
            .header(header::CONTENT_DISPOSITION, content_disposition)
            .header(header::CONTENT_LENGTH, file.size_bytes)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(body)
            .unwrap())
    }
}

pub async fn update_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(id): Path<String>,
    Json(req): Json<UpdateFileRequest>,
) -> Result<Json<FileResponse>> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    finish_after_disconnect(rename_or_move(state, user, meta, file_id, req))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn rename_or_move(
    state: Arc<AppState>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    file_id: ObjectId,
    req: UpdateFileRequest,
) -> Result<Json<FileResponse>> {
    let _guard = lock_content(file_id).await;
    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_write() {
        return Err(if access.can_read() {
            AppError::Forbidden("Read-only access".into())
        } else {
            AppError::NotFound("File not found".into())
        });
    }

    let owner_id = file.owner_id;
    let owner_username = {
        let users_coll = state.db.collection::<User>("users");
        users_coll
            .find_one(doc! { "_id": owner_id })
            .await?
            .map(|u| u.username)
            .unwrap_or_else(|| user.username.clone())
    };

    // Effective name/parent after this update
    let new_name: &str = req.name.as_deref().unwrap_or(&file.name);
    let new_parent_id: Option<ObjectId> = match req.parent_id.as_deref() {
        Some("") => None, // empty string = move to root
        Some(pid) => Some(
            ObjectId::parse_str(pid)
                .map_err(|_| AppError::BadRequest("Invalid parent ID".to_string()))?,
        ),
        None => file.parent_id, // not supplied → unchanged
    };

    let name_changed = new_name != file.name.as_str();
    let parent_changed = new_parent_id != file.parent_id;
    if name_changed {
        validate_name(new_name)?;
    }
    if parent_changed {
        // A move keeps the owner, whose tree holds the content and whose quota
        // it counts against, so it cannot cross into somebody else's folders.
        let dest_owner = owner_for_destination(&state.db, user.id, new_parent_id).await?;
        if dest_owner != owner_id {
            return Err(AppError::Forbidden(if owner_id == user.id {
                "Your files cannot be moved into a folder that belongs to somebody else. \
                 Copy them there instead"
                    .into()
            } else {
                "Files in a shared folder can only be moved within it. Copy them instead".into()
            }));
        }
    }

    let mut set_doc = doc! { "updated_at": mongodb::bson::DateTime::now() };

    if name_changed || parent_changed {
        // Conflict check
        if check_name_conflict(
            &state.db,
            owner_id,
            new_parent_id,
            new_name,
            Some(file_id),
            None,
        )
        .await?
        {
            return Err(AppError::Conflict(
                "A file with this name already exists at this location".to_string(),
            ));
        }

        // Compute new storage path and rename the blob on disk
        let new_path = resolve_storage_path(
            &state.db,
            owner_id,
            &owner_username,
            new_parent_id,
            new_name,
        )
        .await?;

        if new_path != file.storage_path {
            let backend = state.storage.get_backend(file.storage_id).await?;
            backend.rename(&file.storage_path, &new_path).await?;
        }

        set_doc.insert("storage_path", &new_path);

        if name_changed {
            set_doc.insert("name", new_name);
        }
        if parent_changed {
            set_doc.insert(
                "parent_id",
                new_parent_id
                    .map(mongodb::bson::Bson::ObjectId)
                    .unwrap_or(mongodb::bson::Bson::Null),
            );
        }
    }

    collection
        .update_one(
            doc! { "_id": file_id, "owner_id": owner_id },
            doc! { "$set": set_doc },
        )
        .await?;

    let updated = collection
        .find_one(doc! { "_id": file_id })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    if parent_changed {
        state
            .events
            .emit_file_moved(owner_id, &updated, file.parent_id)
            .await;
    } else {
        state.events.emit_file_updated(owner_id, &updated).await;
    }

    if name_changed || parent_changed {
        let op = if parent_changed {
            uncloud_common::SyncOperation::Moved
        } else {
            uncloud_common::SyncOperation::Renamed
        };
        state
            .sync_log
            .record(super::audit::file_event(
                owner_id,
                op,
                updated.id,
                file.storage_path.clone(),
                Some(updated.storage_path.clone()),
                &meta,
            ))
            .await;
    }

    {
        let state_clone = state.clone();
        let file_id = updated.id.to_hex();
        let owner_id_str = owner_id.to_hex();
        let username = owner_username.clone();
        let name = updated.name.clone();
        tokio::spawn(async move {
            deliver_webhooks(
                &state_clone,
                EVENT_FILE_UPDATED,
                serde_json::json!({
                    "file_id": file_id,
                    "owner_id": owner_id_str,
                    "username": username,
                    "name": name,
                }),
            )
            .await;
        });
    }

    // Best-effort re-index in search after rename/move
    if state.search.is_enabled() {
        let content_text = updated
            .metadata
            .get("content_text")
            .and_then(|b| {
                if let mongodb::bson::Bson::String(s) = b {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        let search_doc = crate::services::search::SearchDocument {
            id: updated.id.to_hex(),
            owner_id: updated.owner_id.to_hex(),
            name: updated.name.clone(),
            mime_type: updated.mime_type.clone(),
            content_text,
            parent_id: updated.parent_id.map(|id| id.to_hex()),
            size_bytes: updated.size_bytes,
            created_at: updated.created_at.to_rfc3339(),
            updated_at: updated.updated_at.to_rfc3339(),
        };
        if let Err(e) = state.search.index_file(search_doc).await {
            tracing::warn!("Failed to re-index file {} in search: {}", updated.id, e);
        }
    }

    Ok(Json(file_to_response(&updated)))
}

/// Recheck the scan against both live files while content replacements are blocked.
pub async fn delete_duplicate(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(id): Path<String>,
    Json(req): Json<uncloud_common::DeleteDuplicate>,
) -> Result<StatusCode> {
    let parse = |s: &str| {
        ObjectId::parse_str(s).map_err(|_| AppError::BadRequest("Invalid duplicate ID".into()))
    };
    let id = parse(&id)?;
    let keep = req.keep_id.as_deref().map(parse).transpose()?;
    let folder = req.folder_id.as_deref().map(parse).transpose()?;
    let keep_folder = req.keep_folder_id.as_deref().map(parse).transpose()?;
    if keep == Some(id)
        || req.checksum.is_empty()
        || folder.is_some() != keep_folder.is_some()
        || (folder.is_some() && keep.is_none())
    {
        return Err(AppError::BadRequest("Invalid duplicate selection".into()));
    }
    // Acquire stripes in a fixed order, only once even if two ids share one.
    let mut ids = vec![id];
    ids.extend(keep);
    ids.sort_by_key(|id| content_stripe(*id));
    ids.dedup_by_key(|id| content_stripe(*id));
    let mut guards = Vec::new();
    for key in ids {
        guards.push(lock_content(key).await);
    }
    let files = state.db.collection::<File>("files");
    let filter = |file_id: ObjectId, parent: Option<ObjectId>| {
        let mut filter = doc! { "_id": file_id, "owner_id": user.id, "deleted_at": null, "checksum_sha256": &req.checksum };
        if let Some(parent) = parent {
            filter.insert("parent_id", parent);
        }
        filter
    };
    let changed =
        || AppError::Conflict("A copy has changed since the scan. Scan again first.".into());
    let file = files
        .find_one(filter(id, folder))
        .await?
        .ok_or_else(changed)?;
    if let Some(keep) = keep {
        files
            .find_one(filter(keep, keep_folder))
            .await?
            .ok_or_else(changed)?;
    }
    finish_after_disconnect(async move {
        let _guards = guards;
        trash_file(&state, &file, &meta).await
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    finish_after_disconnect(delete_one(state, user, meta, file_id))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn delete_one(
    state: Arc<AppState>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    file_id: ObjectId,
) -> Result<StatusCode> {
    let _guard = lock_content(file_id).await;
    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_write() {
        return Err(if access.can_read() {
            AppError::Forbidden("Read-only access".into())
        } else {
            AppError::NotFound("File not found".into())
        });
    }

    trash_file(&state, &file, &meta).await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Move a blob to the trash and return its new path. `None` means there was no
/// blob left to move, which must not make the file impossible to delete.
pub(crate) async fn move_blob_to_trash(state: &AppState, file: &File) -> Result<Option<String>> {
    let backend = state.storage.get_backend(file.storage_id).await?;
    let path = trash_path(&file.storage_path);
    if let Err(e) = backend.move_to_trash(&file.storage_path, &path).await {
        if backend.exists(&file.storage_path).await.unwrap_or(true) {
            return Err(e);
        }
        tracing::warn!("File {} had no blob to move to the trash: {e}", file.id);
        return Ok(None);
    }
    Ok(Some(path))
}

/// Soft-delete one file with everything that goes along with it. The quota
/// stays charged until the file is purged from the trash.
pub(crate) async fn trash_file(
    state: &Arc<AppState>,
    file: &File,
    meta: &crate::middleware::RequestMeta,
) -> Result<()> {
    let trash_path = move_blob_to_trash(state, file).await?;

    // Best-effort thumbnail cleanup (may not exist yet).
    if let Ok(backend) = state.storage.get_backend(file.storage_id).await {
        let _ = backend
            .delete(&format!(".thumbs/{}.jpg", file.id.to_hex()))
            .await;
    }

    state
        .db
        .collection::<File>("files")
        .update_one(
            doc! { "_id": file.id },
            doc! { "$set": {
                "deleted_at": mongodb::bson::DateTime::now(),
                "trash_path": trash_path,
                "batch_delete_id": Uuid::new_v4().to_string(),
            }},
        )
        .await?;

    let _ = state
        .db
        .collection::<bson::Document>("playlists")
        .update_many(
            doc! { "tracks.file_id": file.id },
            doc! {
                "$pull": { "tracks": { "file_id": file.id } },
                "$currentDate": { "updated_at": true },
            },
        )
        .await;

    if let Err(e) = state.search.delete_file(&file.id.to_hex()).await {
        tracing::warn!("Failed to remove file {} from search index: {}", file.id, e);
    }

    state.events.emit_file_deleted(file.owner_id, &file).await;

    state
        .sync_log
        .record(super::audit::file_event(
            file.owner_id,
            uncloud_common::SyncOperation::Deleted,
            file.id,
            file.storage_path.clone(),
            None,
            meta,
        ))
        .await;

    let state_clone = state.clone();
    let payload = serde_json::json!({
        "file_id": file.id.to_hex(),
        "owner_id": file.owner_id.to_hex(),
        "name": file.name,
    });
    tokio::spawn(async move {
        deliver_webhooks(&state_clone, EVENT_FILE_DELETED, payload).await;
    });
    Ok(())
}

/// Last path component of an archived blob. The random part keeps two deletes
/// or edits of the same path within one second from overwriting each other.
fn archive_stamp() -> String {
    let unique = Uuid::new_v4().simple().to_string();
    format!(
        "{}-{}",
        chrono::Utc::now().format("%Y-%m-%dT%H%M%SZ"),
        &unique[..8]
    )
}

/// Derive the trash path from a file's current storage path.
///
/// `alice/photos/cat.jpg` at `2024-01-15T10:30:00Z`
/// -> `alice/.uncloud/trash/photos/cat.jpg/2024-01-15T103000Z-1a2b3c4d`
pub(crate) fn trash_path(storage_path: &str) -> String {
    let timestamp = archive_stamp();
    match storage_path.splitn(2, '/').collect::<Vec<_>>()[..] {
        [username, rel] => format!("{}/.uncloud/trash/{}/{}", username, rel, timestamp),
        _ => format!("{}/.uncloud/trash/{}", storage_path, timestamp),
    }
}

/// Derive the version archive path from the file's current storage path.
///
/// `alice/photos/cat.jpg` at `2024-01-15T10:30:00Z`
/// → `alice/.uncloud/versions/photos/cat.jpg/2024-01-15T103000Z-1a2b3c4d`
pub(crate) fn version_path(storage_path: &str) -> String {
    let timestamp = archive_stamp();
    match storage_path.splitn(2, '/').collect::<Vec<_>>()[..] {
        [username, rel] => format!("{}/.uncloud/versions/{}/{}", username, rel, timestamp),
        _ => format!("{}/.versions/{}", storage_path, timestamp),
    }
}

fn content_stripe(id: ObjectId) -> usize {
    id.bytes()[11] as usize
}

/// Whatever replaces, moves or trashes a file's content must read the current
/// row under this lock and hold it through the blob and metadata writes.
/// Otherwise a save can end up at the path the file has just left. Stripe by
/// id so memory stays bounded even when many different files are edited.
pub(crate) async fn lock_content(id: ObjectId) -> tokio::sync::MutexGuard<'static, ()> {
    use tokio::sync::Mutex;
    static LOCKS: [Mutex<()>; 256] = [const { Mutex::const_new(()) }; 256];
    LOCKS[content_stripe(id)].lock().await
}

/// Run `work` to its end even when the client goes away. The server drops a
/// handler as soon as its connection closes, which could otherwise fall
/// between changing the content and recording its checksum or new path.
pub(crate) async fn finish_after_disconnect<T: Send + 'static>(
    work: impl std::future::Future<Output = T> + Send + 'static,
) -> std::result::Result<T, tokio::task::JoinError> {
    tokio::spawn(work).await
}

#[derive(Debug, Deserialize)]
pub struct UpdateContentQuery {
    /// SHA-256 of the content the client's changes are based on. When the
    /// stored file is a different one by now, the request fails with 409
    /// instead of replacing it.
    pub expected_checksum: Option<String>,
}

fn check_expected_checksum(file: &File, query: &UpdateContentQuery) -> Result<()> {
    match &query.expected_checksum {
        Some(expected) if !expected.eq_ignore_ascii_case(&file.checksum_sha256) => Err(
            AppError::Conflict("The file was changed since it was opened".to_string()),
        ),
        _ => Ok(()),
    }
}

/// Replace a file's content, archiving the current blob as a version first.
///
/// `POST /api/files/{id}/content[?expected_checksum=<sha256>]`
pub async fn update_file_content(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(id): Path<String>,
    Query(query): Query<UpdateContentQuery>,
    mut multipart: Multipart,
) -> Result<Json<FileResponse>> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_write() {
        return Err(if access.can_read() {
            AppError::Forbidden("Read-only access".into())
        } else {
            AppError::NotFound("File not found".to_string())
        });
    }

    check_expected_checksum(&file, &query)?;

    let backend = state.storage.get_backend(file.storage_id).await?;

    // The current blob stays untouched until the whole body has arrived: the
    // new content streams into a temp that only replaces it at step 4.
    let mut staged = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Multipart error: {}", e)))?
    {
        if field.name().unwrap_or("") == "file" {
            staged = Some(stage_field(file.storage_id, backend.clone(), &mut field).await?);
            break;
        }
    }
    let staged = staged.ok_or_else(|| AppError::BadRequest("No file data provided".to_string()))?;

    finish_after_disconnect(replace_content(
        state,
        user,
        meta,
        query,
        file_id,
        file.storage_id,
        backend,
        staged,
    ))
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

#[allow(clippy::too_many_arguments)]
async fn replace_content(
    state: Arc<AppState>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    query: UpdateContentQuery,
    file_id: ObjectId,
    staged_storage: ObjectId,
    backend: Arc<dyn StorageBackend>,
    staged: StagedUpload,
) -> Result<Json<FileResponse>> {
    let collection = state.db.collection::<File>("files");
    // Staged outside the lock so a slow upload does not block other saves.
    let _guard = lock_content(file_id).await;
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;
    if file.storage_id != staged_storage {
        return Err(AppError::Conflict("File moved to another storage".into()));
    }
    check_expected_checksum(&file, &query)?;

    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let version_number = next_version_number(&versions_coll, file_id).await?;

    // 2. Archive the current blob.
    let ver_path = version_path(&file.storage_path);
    backend
        .archive_version(&file.storage_path, &ver_path)
        .await?;

    // 3. Insert a FileVersion record for the old content.
    let file_version = FileVersion::new(
        file_id,
        version_number,
        ver_path,
        file.size_bytes,
        file.checksum_sha256.clone(),
    );
    versions_coll.insert_one(&file_version).await?;

    // 4. Move the new bytes over the existing storage path.
    let new_size = staged.size_bytes();
    let new_checksum = staged.checksum_sha256().to_string();
    let new_mime = mime_guess::from_path(&file.name)
        .first_or_octet_stream()
        .to_string();

    staged
        .commit(file.storage_id, &backend, &file.storage_path)
        .await?;

    // 5. Update the files record.
    let size_delta = new_size - file.size_bytes;
    let now = chrono::Utc::now();
    collection
        .update_one(
            doc! { "_id": file_id },
            doc! { "$set": {
                "size_bytes": new_size,
                "checksum_sha256": &new_checksum,
                "mime_type": &new_mime,
                "updated_at": bson::DateTime::from_chrono(now),
                "processing_tasks": [],
            }},
        )
        .await?;

    if size_delta != 0 {
        state
            .auth
            .update_user_bytes(file.owner_id, size_delta)
            .await?;
    }

    let updated = File {
        id: file.id,
        storage_id: file.storage_id,
        storage_path: file.storage_path,
        owner_id: file.owner_id,
        parent_id: file.parent_id,
        name: file.name,
        mime_type: new_mime,
        size_bytes: new_size,
        checksum_sha256: new_checksum,
        created_at: file.created_at,
        updated_at: now,
        captured_at: None,
        processing_tasks: vec![],
        metadata: std::collections::HashMap::new(),
        deleted_at: None,
        trash_path: None,
        batch_delete_id: None,
    };

    // Also remove any stale thumbnail blob so the new one is generated fresh.
    let _ = backend
        .delete(&format!(".thumbs/{}.jpg", file_id.to_hex()))
        .await;

    state
        .events
        .emit_file_created(updated.owner_id, &updated)
        .await;

    state
        .sync_log
        .record(super::audit::file_event(
            updated.owner_id,
            uncloud_common::SyncOperation::ContentReplaced,
            updated.id,
            updated.storage_path.clone(),
            None,
            &meta,
        ))
        .await;

    {
        let state_clone = state.clone();
        let file_id = updated.id.to_hex();
        let owner_id = updated.owner_id.to_hex();
        let username = user.username.clone();
        let name = updated.name.clone();
        tokio::spawn(async move {
            deliver_webhooks(
                &state_clone,
                EVENT_FILE_UPDATED,
                serde_json::json!({
                    "file_id": file_id,
                    "owner_id": owner_id,
                    "username": username,
                    "name": name,
                }),
            )
            .await;
        });
    }
    state.processing.enqueue(&updated, state.clone()).await;

    // An editor bases its next save on what it has just stored.
    let mut response = file_to_response(&updated);
    response.checksum_sha256 = Some(updated.checksum_sha256);
    Ok(Json(response))
}

/// Stream one multipart part into a temp file on `backend`, hashing as it
/// goes, so the request body is never held in memory whole.
async fn stage_field(
    storage_id: ObjectId,
    backend: Arc<dyn StorageBackend>,
    field: &mut Field<'_>,
) -> Result<StagedUpload> {
    let mut staging = UploadStaging::create(storage_id, backend).await?;
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|e| AppError::BadRequest(format!("Failed to read file: {}", e)))?
    {
        staging.write(&chunk).await?;
    }
    staging.finish().await
}

pub async fn simple_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    mut multipart: Multipart,
) -> Result<Json<FileResponse>> {
    let mut filename = None;
    let mut parent_id: Option<ObjectId> = None;
    let mut staged: Option<StagedUpload> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Multipart error: {}", e)))?
    {
        let name = field.name().unwrap_or("").to_string();

        match name.as_str() {
            "file" => {
                filename = field.file_name().map(|s| s.to_string());
                // Clients send `file` before `parent_id`, so the folder (and
                // any storage pinned on it) is usually unknown here. Stage on
                // the storage implied by what has been seen so far; `commit`
                // moves the bytes if the final answer turns out different.
                let staging_storage_id =
                    state.storage.resolve_storage_for_parent(parent_id).await?;
                let staging_backend = state.storage.get_backend(staging_storage_id).await?;
                staged = Some(stage_field(staging_storage_id, staging_backend, &mut field).await?);
            }
            "parent_id" => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(format!("Failed to read field: {}", e)))?;
                if !text.is_empty() {
                    parent_id = Some(
                        ObjectId::parse_str(&text)
                            .map_err(|_| AppError::BadRequest("Invalid parent ID".to_string()))?,
                    );
                }
            }
            _ => {}
        }
    }

    let (filename, staged) = filename
        .zip(staged)
        .ok_or_else(|| AppError::BadRequest("No file provided".to_string()))?;
    let size = staged.size_bytes();

    // Determine effective owner: if uploading to a shared folder, the file
    // belongs to the folder owner, and quota is charged to them.
    let (effective_owner_id, effective_username) = if let Some(pid) = parent_id {
        let folders_coll = state.db.collection::<Folder>("folders");
        let parent = folders_coll
            .find_one(doc! { "_id": pid, "deleted_at": mongodb::bson::Bson::Null })
            .await?
            .ok_or_else(|| AppError::NotFound("Parent folder not found".to_string()))?;
        if parent.owner_id == user.id {
            (user.id, user.username.clone())
        } else {
            let access = check_folder_access(&state.db, user.id, pid).await?;
            if !access.can_write() {
                return Err(if access.can_read() {
                    AppError::Forbidden("Read-only access".into())
                } else {
                    AppError::NotFound("Parent folder not found".into())
                });
            }
            let owner_username = {
                let users_coll = state.db.collection::<User>("users");
                users_coll
                    .find_one(doc! { "_id": parent.owner_id })
                    .await?
                    .map(|u| u.username)
                    .unwrap_or_else(|| user.username.clone())
            };
            (parent.owner_id, owner_username)
        }
    } else {
        (user.id, user.username.clone())
    };

    // Check quota against the effective owner. The size is only known once
    // the body has streamed, so a rejected upload has already been staged;
    // dropping `staged` on the way out removes the temp.
    {
        let users_coll = state.db.collection::<User>("users");
        if let Some(owner) = users_coll
            .find_one(doc! { "_id": effective_owner_id })
            .await?
        {
            if !owner.has_quota_space(size) {
                return Err(AppError::Forbidden("Quota exceeded".into()));
            }
        }
    }

    // Reject duplicate names before the staged bytes are moved into place.
    // The partial unique index on `files` (owner_id, parent_id, name) where
    // `deleted_at: null` is the authoritative guard, but checking here lets
    // us return a clean 409 and leave the existing file's blob alone for a
    // request that was never going to land in the DB anyway.
    if check_name_conflict(
        &state.db,
        effective_owner_id,
        parent_id,
        &filename,
        None,
        None,
    )
    .await?
    {
        return Err(AppError::Conflict(
            "A file with this name already exists at this location".to_string(),
        ));
    }

    let storage_id = state.storage.resolve_storage_for_parent(parent_id).await?;
    let storage = state.storage.get_storage(storage_id).await?;
    let backend = state.storage.get_backend(storage.id).await?;

    // Build logical storage path: username/folder/chain/filename
    let storage_path = resolve_storage_path(
        &state.db,
        effective_owner_id,
        &effective_username,
        parent_id,
        &filename,
    )
    .await?;

    let checksum = staged.checksum_sha256().to_string();
    staged.commit(storage.id, &backend, &storage_path).await?;

    // Determine MIME type
    let mime_type = mime_guess::from_path(&filename)
        .first_or_octet_stream()
        .to_string();

    // Create file record
    let file = File::new(
        storage.id,
        storage_path,
        effective_owner_id,
        parent_id,
        filename,
        mime_type,
        size,
        checksum,
    );

    let collection = state.db.collection::<File>("files");
    collection.insert_one(&file).await?;

    // Update effective owner's used bytes
    state
        .auth
        .update_user_bytes(effective_owner_id, size)
        .await?;

    state
        .events
        .emit_file_created(effective_owner_id, &file)
        .await;

    state
        .sync_log
        .record(super::audit::file_event(
            effective_owner_id,
            uncloud_common::SyncOperation::Created,
            file.id,
            file.storage_path.clone(),
            None,
            &meta,
        ))
        .await;

    {
        let state_clone = state.clone();
        let file_id = file.id.to_hex();
        let owner_id_str = effective_owner_id.to_hex();
        let username = effective_username.clone();
        let name = file.name.clone();
        tokio::spawn(async move {
            deliver_webhooks(
                &state_clone,
                EVENT_FILE_CREATED,
                serde_json::json!({
                    "file_id": file_id,
                    "owner_id": owner_id_str,
                    "username": username,
                    "name": name,
                }),
            )
            .await;
        });
    }
    state.processing.enqueue(&file, state.clone()).await;

    Ok(Json(file_to_response(&file)))
}

pub async fn init_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(req): Json<InitUploadRequest>,
) -> Result<Json<InitUploadResponse>> {
    let parent_id = match &req.parent_id {
        Some(id) if !id.is_empty() => Some(
            ObjectId::parse_str(id)
                .map_err(|_| AppError::BadRequest("Invalid parent ID".to_string()))?,
        ),
        _ => None,
    };

    // Determine effective owner for shared folder uploads
    let effective_owner_id = if let Some(pid) = parent_id {
        let folders_coll = state.db.collection::<Folder>("folders");
        let parent = folders_coll
            .find_one(doc! { "_id": pid, "deleted_at": mongodb::bson::Bson::Null })
            .await?
            .ok_or_else(|| AppError::NotFound("Parent folder not found".to_string()))?;
        if parent.owner_id == user.id {
            user.id
        } else {
            let access = check_folder_access(&state.db, user.id, pid).await?;
            if !access.can_write() {
                return Err(if access.can_read() {
                    AppError::Forbidden("Read-only access".into())
                } else {
                    AppError::NotFound("Parent folder not found".into())
                });
            }
            parent.owner_id
        }
    } else {
        user.id
    };

    // Check quota against the effective owner
    {
        let users_coll = state.db.collection::<User>("users");
        if let Some(owner) = users_coll
            .find_one(doc! { "_id": effective_owner_id })
            .await?
        {
            if !owner.has_quota_space(req.size) {
                return Err(AppError::Forbidden("Quota exceeded".into()));
            }
        }
    }

    let chunk_size = req
        .chunk_size
        .unwrap_or(state.config.uploads.max_chunk_size as i64);
    let max_chunk_size = state.config.uploads.max_chunk_size as i64;
    if req.size < 0 || !(1..=max_chunk_size).contains(&chunk_size) {
        return Err(AppError::BadRequest(format!(
            "size must not be negative and chunk_size must be between 1 and {max_chunk_size}"
        )));
    }
    validate_name(&req.filename)?;

    let storage_id = state.storage.resolve_storage_for_parent(parent_id).await?;
    let storage = state.storage.get_storage(storage_id).await?;
    let backend = state.storage.get_backend(storage.id).await?;

    // Create temp file
    let temp_path = backend.create_temp().await?;
    let upload_id = Uuid::new_v4().to_string();

    let upload = UploadChunk::new(
        upload_id.clone(),
        user.id, // Store the requesting user's ID for lookup in upload_chunk/complete_upload
        req.filename,
        parent_id,
        storage.id,
        req.size,
        chunk_size,
        temp_path,
    );

    let collection = state.db.collection::<UploadChunk>("upload_chunks");
    collection.insert_one(&upload).await?;

    Ok(Json(InitUploadResponse {
        upload_id,
        chunk_size,
        total_chunks: upload.total_chunks(),
    }))
}

pub async fn upload_chunk(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(upload_id): Path<String>,
    Query(query): Query<ChunkQuery>,
    body: axum::body::Bytes,
) -> Result<StatusCode> {
    let collection = state.db.collection::<UploadChunk>("upload_chunks");

    let upload = collection
        .find_one(doc! { "upload_id": &upload_id, "user_id": user.id, "chunk_size": { "$gt": 0 } })
        .await?
        .ok_or_else(|| AppError::NotFound("Upload not found".to_string()))?;

    let total_chunks = upload.total_chunks();
    if query.index < 0 || query.index >= total_chunks {
        return Err(AppError::BadRequest("Invalid chunk index".to_string()));
    }

    if upload.chunks_received.contains(&query.index) {
        return Ok(StatusCode::OK); // Already received
    }

    let expected = if query.index == total_chunks - 1 {
        upload.total_size - upload.chunk_size * i64::from(total_chunks - 1)
    } else {
        upload.chunk_size
    };
    if body.len() as i64 != expected {
        return Err(AppError::BadRequest(format!(
            "Chunk {} must be {expected} bytes, got {}",
            query.index,
            body.len()
        )));
    }

    // Chunks are appended to one temp file, so they have to arrive in order.
    // Claiming the index in the same filter keeps two parallel requests from
    // both appending.
    let claimed = collection
        .update_one(
            doc! {
                "upload_id": &upload_id,
                "chunks_received": { "$size": query.index },
            },
            doc! { "$push": { "chunks_received": query.index } },
        )
        .await?;
    if claimed.modified_count == 0 {
        return Err(AppError::Conflict(format!(
            "Chunk {} is out of order",
            query.index
        )));
    }

    let backend = state.storage.get_backend(upload.storage_id).await?;
    if let Err(e) = backend.append_temp(&upload.temp_path, &body).await {
        // The temp may hold part of the chunk, so this upload cannot go on.
        let _ = backend.abort_temp(&upload.temp_path).await;
        collection
            .delete_one(doc! { "upload_id": &upload_id })
            .await?;
        return Err(e);
    }

    // Emit progress
    let progress = (upload.chunks_received.len() + 1) as f64 / upload.total_chunks() as f64;
    state
        .events
        .emit_upload_progress(user.id, &upload_id, progress)
        .await;

    Ok(StatusCode::OK)
}

pub async fn complete_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(upload_id): Path<String>,
) -> Result<Json<FileResponse>> {
    let collection = state.db.collection::<UploadChunk>("upload_chunks");

    let upload = collection
        .find_one(doc! { "upload_id": &upload_id, "user_id": user.id, "chunk_size": { "$gt": 0 } })
        .await?
        .ok_or_else(|| AppError::NotFound("Upload not found".to_string()))?;

    if !upload.is_complete() {
        return Err(AppError::BadRequest(format!(
            "Upload incomplete: {}/{} chunks received",
            upload.chunks_received.len(),
            upload.total_chunks()
        )));
    }

    // Resolve effective owner for shared folder uploads. The folder may have
    // been trashed, or the share revoked, since the upload began.
    let (effective_owner_id, effective_username) = match upload.parent_id {
        Some(pid) => {
            let parent = state
                .db
                .collection::<Folder>("folders")
                .find_one(doc! { "_id": pid, "deleted_at": mongodb::bson::Bson::Null })
                .await?
                .ok_or_else(|| AppError::NotFound("Parent folder not found".to_string()))?;
            if !check_folder_access(&state.db, user.id, pid)
                .await?
                .can_write()
            {
                return Err(AppError::Forbidden("Read-only access".into()));
            }
            let owner_username = super::audit::username_of(&state.db, parent.owner_id).await;
            (parent.owner_id, owner_username)
        }
        None => (user.id, user.username.clone()),
    };

    // Reject duplicate names. The partial unique index on `files` is the
    // authoritative guard; this is the same convenience pre-flight check
    // that simple_upload + copy_file do so the client gets a clean 409
    // instead of a generic 500 from a duplicate-key error.
    if check_name_conflict(
        &state.db,
        effective_owner_id,
        upload.parent_id,
        &upload.filename,
        None,
        None,
    )
    .await?
    {
        return Err(AppError::Conflict(
            "A file with this name already exists at this location".to_string(),
        ));
    }

    let backend = state.storage.get_backend(upload.storage_id).await?;

    // Build logical storage path: username/folder/chain/filename
    let storage_path = resolve_storage_path(
        &state.db,
        effective_owner_id,
        &effective_username,
        upload.parent_id,
        &upload.filename,
    )
    .await?;

    // Finalize temp file
    backend
        .finalize_temp(&upload.temp_path, &storage_path)
        .await?;

    // Read file to calculate checksum
    let reader = backend.read(&storage_path).await?;
    let mut hasher = Sha256::new();
    let mut reader = tokio::io::BufReader::new(reader);
    let mut buf = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut buf)
            .await
            .map_err(|e| AppError::Storage(format!("Failed to read for checksum: {}", e)))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let checksum = hex::encode(hasher.finalize());

    // Determine MIME type
    let mime_type = mime_guess::from_path(&upload.filename)
        .first_or_octet_stream()
        .to_string();

    // Create file record — owned by the effective owner (folder owner for shared folders)
    let file = File::new(
        upload.storage_id,
        storage_path,
        effective_owner_id,
        upload.parent_id,
        upload.filename.clone(),
        mime_type,
        upload.total_size,
        checksum,
    );

    let files_collection = state.db.collection::<File>("files");
    files_collection.insert_one(&file).await?;

    // Update effective owner's used bytes
    state
        .auth
        .update_user_bytes(effective_owner_id, upload.total_size)
        .await?;

    // Delete upload record
    collection
        .delete_one(doc! { "upload_id": &upload_id })
        .await?;

    state
        .events
        .emit_file_created(effective_owner_id, &file)
        .await;

    state
        .sync_log
        .record(super::audit::file_event(
            effective_owner_id,
            uncloud_common::SyncOperation::Created,
            file.id,
            file.storage_path.clone(),
            None,
            &meta,
        ))
        .await;

    {
        let state_clone = state.clone();
        let file_id = file.id.to_hex();
        let owner_id_str = effective_owner_id.to_hex();
        let username = effective_username.clone();
        let name = file.name.clone();
        tokio::spawn(async move {
            deliver_webhooks(
                &state_clone,
                EVENT_FILE_CREATED,
                serde_json::json!({
                    "file_id": file_id,
                    "owner_id": owner_id_str,
                    "username": username,
                    "name": name,
                }),
            )
            .await;
        });
    }
    state.processing.enqueue(&file, state.clone()).await;

    Ok(Json(file_to_response(&file)))
}

pub async fn copy_file(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path(id): Path<String>,
    Json(req): Json<CopyFileRequest>,
) -> Result<Json<FileResponse>> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("File not found".to_string()));
    }

    // Destination parent: None (same as source) | Some("") = root | Some(id) = folder
    let dest_parent_id = match req.parent_id.as_deref() {
        Some("") => None,
        Some(pid) => Some(
            ObjectId::parse_str(pid)
                .map_err(|_| AppError::BadRequest("Invalid parent ID".to_string()))?,
        ),
        None => file.parent_id,
    };
    let owner_id = owner_for_destination(&state.db, user.id, dest_parent_id).await?;
    let owner = state
        .db
        .collection::<User>("users")
        .find_one(doc! { "_id": owner_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Owner of the destination folder".to_string()))?;
    if !owner.has_quota_space(file.size_bytes) {
        return Err(AppError::Forbidden("Quota exceeded".into()));
    }

    let dest_name = req
        .name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("Copy of {}", file.name));
    validate_name(&dest_name)?;

    // Conflict check
    if check_name_conflict(&state.db, owner_id, dest_parent_id, &dest_name, None, None).await? {
        return Err(AppError::Conflict(
            "A file with this name already exists at this location".to_string(),
        ));
    }

    let dst_path = resolve_storage_path(
        &state.db,
        owner_id,
        &owner.username,
        dest_parent_id,
        &dest_name,
    )
    .await?;

    let backend = state.storage.get_backend(file.storage_id).await?;
    backend.copy(&file.storage_path, &dst_path).await?;

    let new_file = File::new(
        file.storage_id,
        dst_path,
        owner_id,
        dest_parent_id,
        dest_name,
        file.mime_type.clone(),
        file.size_bytes,
        file.checksum_sha256.clone(),
    );

    collection.insert_one(&new_file).await?;
    state
        .auth
        .update_user_bytes(owner_id, file.size_bytes)
        .await?;
    state.processing.enqueue(&new_file, state.clone()).await;
    state.events.emit_file_created(owner_id, &new_file).await;

    state
        .sync_log
        .record(super::audit::file_event(
            owner_id,
            uncloud_common::SyncOperation::Copied,
            new_file.id,
            // The destination owner's Activity must only describe their own tree.
            if file.owner_id == owner_id {
                file.storage_path.clone()
            } else {
                new_file.storage_path.clone()
            },
            (file.owner_id == owner_id).then(|| new_file.storage_path.clone()),
            &meta,
        ))
        .await;

    {
        let state_clone = state.clone();
        let file_id = new_file.id.to_hex();
        let owner_id = owner_id.to_hex();
        let username = owner.username.clone();
        let name = new_file.name.clone();
        tokio::spawn(async move {
            deliver_webhooks(
                &state_clone,
                EVENT_FILE_CREATED,
                serde_json::json!({
                    "file_id": file_id,
                    "owner_id": owner_id,
                    "username": username,
                    "name": name,
                }),
            )
            .await;
        });
    }

    Ok(Json(file_to_response(&new_file)))
}

pub async fn cancel_upload(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(upload_id): Path<String>,
) -> Result<StatusCode> {
    let collection = state.db.collection::<UploadChunk>("upload_chunks");

    let upload = collection
        .find_one(doc! { "upload_id": &upload_id, "user_id": user.id, "chunk_size": { "$gt": 0 } })
        .await?
        .ok_or_else(|| AppError::NotFound("Upload not found".to_string()))?;

    let backend = state.storage.get_backend(upload.storage_id).await?;
    backend.abort_temp(&upload.temp_path).await?;

    collection
        .delete_one(doc! { "upload_id": &upload_id })
        .await?;

    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------------------
// Gallery
// --------------------------------------------------------------------------

/// Resolve which folder IDs are "included" according to an opt-in field.
///
/// `get_include(folder)` returns `Some(true)` = Include, `Some(false)` = Exclude,
/// `None` = Inherit. Root default for Inherit is Exclude (all library features
/// are opt-in).
pub(crate) fn resolve_included_folder_ids_by(
    folders: &[Folder],
    get_include: impl Fn(&Folder) -> Option<bool>,
) -> HashSet<Option<ObjectId>> {
    let by_id: HashMap<ObjectId, &Folder> = folders.iter().map(|f| (f.id, f)).collect();
    let mut cache: HashMap<ObjectId, bool> = HashMap::new();

    fn resolve_inner(
        folder_id: ObjectId,
        by_id: &HashMap<ObjectId, &Folder>,
        get_include: &dyn Fn(&Folder) -> Option<bool>,
        cache: &mut HashMap<ObjectId, bool>,
    ) -> bool {
        if let Some(&v) = cache.get(&folder_id) {
            return v;
        }
        let result = match by_id.get(&folder_id) {
            None => false,
            Some(folder) => match get_include(folder) {
                Some(v) => v,
                None => folder
                    .parent_id
                    .map(|pid| resolve_inner(pid, by_id, get_include, cache))
                    .unwrap_or(false), // root Inherit → Exclude
            },
        };
        cache.insert(folder_id, result);
        result
    }

    let mut included = HashSet::new();
    for folder in folders {
        if resolve_inner(folder.id, &by_id, &get_include, &mut cache) {
            included.insert(Some(folder.id));
        }
    }
    included
}

/// Build a breadcrumb-style path string for a folder.
pub(crate) fn build_folder_path(folder_id: ObjectId, by_id: &HashMap<ObjectId, &Folder>) -> String {
    build_shared_folder_path(folder_id, by_id, |_| true)
}

/// The path from the topmost folder the reader may see. What lies above a
/// shared folder is private, its name included.
pub(crate) fn build_shared_folder_path(
    folder_id: ObjectId,
    by_id: &HashMap<ObjectId, &Folder>,
    is_shared: impl Fn(ObjectId) -> bool,
) -> String {
    let mut segments = Vec::new();
    let mut current = by_id.get(&folder_id);
    while let Some(f) = current {
        segments.push(f.name.clone());
        current = f
            .parent_id
            .filter(|pid| is_shared(*pid))
            .and_then(|pid| by_id.get(&pid));
    }
    segments.reverse();
    segments.join(" / ")
}

/// Where a page of a newest-first listing ends. Many items can share a
/// timestamp (a burst of photos, a bulk import), so the id breaks the tie.
pub(crate) struct PagePosition {
    date: bson::DateTime,
    id: Option<ObjectId>,
}

impl PagePosition {
    pub(crate) fn of(date: chrono::DateTime<chrono::Utc>, id: ObjectId) -> Self {
        Self {
            date: bson::DateTime::from_chrono(date),
            id: Some(id),
        }
    }

    pub(crate) fn parse(cursor: &str) -> Result<Self> {
        let invalid = || AppError::BadRequest("Invalid cursor".to_string());
        // Cursors used to be a bare date.
        let (date, id) = match cursor.split_once('_') {
            Some((date, id)) => (date, Some(ObjectId::parse_str(id).map_err(|_| invalid())?)),
            None => (cursor, None),
        };
        let date = chrono::DateTime::parse_from_rfc3339(date).map_err(|_| invalid())?;
        Ok(Self {
            date: bson::DateTime::from_chrono(date.with_timezone(&chrono::Utc)),
            id,
        })
    }

    /// Filter for the items following this one when sorting by `field` and
    /// `_id`, both descending.
    pub(crate) fn items_after(&self, field: &str) -> mongodb::bson::Document {
        let older = doc! { field: { "$lt": self.date } };
        match self.id {
            Some(id) => doc! { "$or": [older, { field: self.date, "_id": { "$lt": id } }] },
            None => older,
        }
    }
}

impl std::fmt::Display for PagePosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Without a `+` in the offset, the cursor survives an unescaped URL.
        let date = self
            .date
            .to_chrono()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        match self.id {
            Some(id) => write!(f, "{date}_{id}"),
            None => write!(f, "{date}"),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GalleryQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
    pub folder_id: Option<String>,
    pub file_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GalleryResponse {
    pub files: Vec<FileResponse>,
    pub next_cursor: Option<String>,
}

/// Helper: collect folder IDs from shared folders where the grantee has set
/// `gallery_include` to `Include`. Includes the shared folder and all its
/// non-deleted subfolders recursively.
async fn shared_gallery_folder_ids(
    state: &AppState,
    user_id: ObjectId,
) -> Result<Vec<mongodb::bson::Bson>> {
    use futures::TryStreamExt;

    let shares_coll = state.db.collection::<FolderShare>("folder_shares");
    let shares: Vec<FolderShare> = shares_coll
        .find(doc! { "grantee_id": user_id, "gallery_include": "include" })
        .await?
        .try_collect()
        .await?;

    if shares.is_empty() {
        return Ok(Vec::new());
    }

    let folders_coll = state.db.collection::<Folder>("folders");
    let mut result = Vec::new();

    for share in &shares {
        result.push(mongodb::bson::Bson::ObjectId(share.folder_id));

        let mut cursor = folders_coll
            .find(doc! { "owner_id": share.owner_id, "deleted_at": mongodb::bson::Bson::Null })
            .await?;
        let mut owner_folders: Vec<Folder> = Vec::new();
        while cursor.advance().await? {
            owner_folders.push(cursor.deserialize_current()?);
        }

        let mut children_map: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
        for f in &owner_folders {
            if let Some(pid) = f.parent_id {
                children_map.entry(pid).or_default().push(f.id);
            }
        }

        let mut stack = vec![share.folder_id];
        while let Some(fid) = stack.pop() {
            if let Some(children) = children_map.get(&fid) {
                for &child_id in children {
                    result.push(mongodb::bson::Bson::ObjectId(child_id));
                    stack.push(child_id);
                }
            }
        }
    }

    Ok(result)
}

pub async fn list_gallery(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<GalleryQuery>,
) -> Result<Json<GalleryResponse>> {
    let limit = query.limit.unwrap_or(60).clamp(1, 200) as i64;

    // Gallery sort = coalesce(captured_at, created_at) DESC.
    let mut match_stage = if let Some(ref folder_id_str) = query.folder_id {
        // Album mode — scope to one folder, which may be a shared one
        let folder_id = ObjectId::parse_str(folder_id_str)
            .map_err(|_| AppError::BadRequest("Invalid folder ID".to_string()))?;
        require_readable_folder(&state.db, user.id, folder_id).await?;
        doc! {
            "parent_id": folder_id,
            "mime_type": { "$regex": "^image/" },
            "deleted_at": mongodb::bson::Bson::Null,
        }
    } else {
        // Timeline mode — all included folders (owned + shared)
        let folders_coll = state.db.collection::<Folder>("folders");
        let mut folder_cursor = folders_coll
            .find(doc! { "owner_id": user.id, "deleted_at": mongodb::bson::Bson::Null })
            .await?;
        let mut all_folders = Vec::new();
        while folder_cursor.advance().await? {
            all_folders.push(folder_cursor.deserialize_current()?);
        }

        let included =
            resolve_included_folder_ids_by(&all_folders, |f| f.gallery_include.as_include_flag());

        let mut parent_ids: Vec<mongodb::bson::Bson> = included
            .into_iter()
            .map(|opt| match opt {
                Some(id) => mongodb::bson::Bson::ObjectId(id),
                None => mongodb::bson::Bson::Null,
            })
            .collect();

        let shared = shared_gallery_folder_ids(&state, user.id).await?;
        parent_ids.extend(shared);

        if parent_ids.is_empty() {
            return Ok(Json(GalleryResponse {
                files: Vec::new(),
                next_cursor: None,
            }));
        }

        doc! {
            "parent_id": { "$in": parent_ids },
            "mime_type": { "$regex": "^image/" },
            "deleted_at": mongodb::bson::Bson::Null,
        }
    };

    // A viewer following a re-dated image needs its current position, but
    // only if it still belongs to this album or timeline.
    if let Some(id) = query.file_id {
        let id = ObjectId::parse_str(id)
            .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;
        match_stage.insert("_id", id);
    }

    let mut pipeline = vec![
        doc! { "$match": match_stage },
        doc! { "$addFields": {
            "_sort_date": { "$ifNull": ["$captured_at", "$created_at"] }
        } },
    ];

    if let Some(ref cursor_str) = query.cursor {
        let position = PagePosition::parse(cursor_str)?;
        pipeline.push(doc! { "$match": position.items_after("_sort_date") });
    }

    pipeline.push(doc! { "$sort": { "_sort_date": -1, "_id": -1 } });
    pipeline.push(doc! { "$limit": limit + 1 });

    let files_coll = state.db.collection::<File>("files");
    let mut cursor = files_coll.aggregate(pipeline).with_type::<File>().await?;

    let mut raw: Vec<File> = Vec::new();
    while cursor.advance().await? {
        raw.push(cursor.deserialize_current()?);
    }

    let has_more = raw.len() as i64 > limit;
    if has_more {
        raw.pop();
    }

    let next_cursor = if has_more {
        raw.last()
            .map(|f| PagePosition::of(f.captured_at.unwrap_or(f.created_at), f.id).to_string())
    } else {
        None
    };

    let files: Vec<_> = raw.iter().map(file_to_response).collect();
    Ok(Json(GalleryResponse { files, next_cursor }))
}

#[derive(Debug, Serialize)]
pub struct AlbumResponse {
    pub folder_id: String,
    pub parent_folder_id: Option<String>,
    pub name: String,
    pub path: String,
    pub image_count: i64,
    pub cover_image_id: Option<String>,
}

pub async fn list_gallery_albums(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<Vec<AlbumResponse>>> {
    use futures::TryStreamExt;

    let folders_coll = state.db.collection::<Folder>("folders");
    let files_coll = state.db.collection::<File>("files");

    // --- Owned folders ---
    let mut folder_cursor = folders_coll
        .find(doc! { "owner_id": user.id, "deleted_at": mongodb::bson::Bson::Null })
        .await?;
    let mut all_folders: Vec<Folder> = Vec::new();
    while folder_cursor.advance().await? {
        all_folders.push(folder_cursor.deserialize_current()?);
    }

    let included =
        resolve_included_folder_ids_by(&all_folders, |f| f.gallery_include.as_include_flag());
    let by_id: HashMap<ObjectId, &Folder> = all_folders.iter().map(|f| (f.id, f)).collect();

    // Collect all included IDs (owned + shared) for parent_folder_id resolution
    let mut all_included_ids: HashSet<ObjectId> = included.iter().filter_map(|x| *x).collect();

    let mut albums = Vec::new();
    for opt_id in &included {
        let folder_id = match opt_id {
            Some(id) => *id,
            None => continue, // root is not an album
        };

        let image_count = files_coll
            .count_documents(doc! {
                "parent_id": folder_id,
                "mime_type": { "$regex": "^image/" },
                "deleted_at": mongodb::bson::Bson::Null,
            })
            .await?;

        let cover = files_coll
            .find_one(doc! {
                "parent_id": folder_id,
                "mime_type": { "$regex": "^image/" },
                "deleted_at": mongodb::bson::Bson::Null,
            })
            .sort(doc! { "created_at": -1 })
            .await?;

        let folder = match by_id.get(&folder_id) {
            Some(f) => f,
            None => continue,
        };

        let parent_folder_id = folder
            .parent_id
            .filter(|pid| all_included_ids.contains(pid))
            .map(|pid| pid.to_hex());

        albums.push(AlbumResponse {
            folder_id: folder_id.to_hex(),
            parent_folder_id,
            name: folder.name.clone(),
            path: build_folder_path(folder_id, &by_id),
            image_count: image_count as i64,
            cover_image_id: cover.map(|f| f.id.to_hex()),
        });
    }

    // --- Shared folders marked for gallery inclusion ---
    let shares_coll = state.db.collection::<FolderShare>("folder_shares");
    let shares: Vec<FolderShare> = shares_coll
        .find(doc! { "grantee_id": user.id, "gallery_include": "include" })
        .await?
        .try_collect()
        .await?;

    let mut shared_folder_ids: HashSet<ObjectId> = HashSet::new();
    let mut owner_folders_cache: HashMap<ObjectId, Vec<Folder>> = HashMap::new();

    for share in &shares {
        if !owner_folders_cache.contains_key(&share.owner_id) {
            let mut cursor = folders_coll
                .find(doc! { "owner_id": share.owner_id, "deleted_at": mongodb::bson::Bson::Null })
                .await?;
            let mut owner_folders = Vec::new();
            while cursor.advance().await? {
                owner_folders.push(cursor.deserialize_current()?);
            }
            owner_folders_cache.insert(share.owner_id, owner_folders);
        }

        let owner_folders = owner_folders_cache.get(&share.owner_id).unwrap();
        let mut children_map: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
        for f in owner_folders {
            if let Some(pid) = f.parent_id {
                children_map.entry(pid).or_default().push(f.id);
            }
        }

        shared_folder_ids.insert(share.folder_id);
        let mut stack = vec![share.folder_id];
        while let Some(fid) = stack.pop() {
            if let Some(children) = children_map.get(&fid) {
                for &child_id in children {
                    shared_folder_ids.insert(child_id);
                    stack.push(child_id);
                }
            }
        }
    }

    all_included_ids.extend(&shared_folder_ids);

    for (_, owner_folders) in &owner_folders_cache {
        let shared_by_id: HashMap<ObjectId, &Folder> =
            owner_folders.iter().map(|f| (f.id, f)).collect();
        for folder in owner_folders {
            if !shared_folder_ids.contains(&folder.id) {
                continue;
            }

            let image_count = files_coll
                .count_documents(doc! {
                    "parent_id": folder.id,
                    "mime_type": { "$regex": "^image/" },
                    "deleted_at": mongodb::bson::Bson::Null,
                })
                .await?;

            let cover = files_coll
                .find_one(doc! {
                    "parent_id": folder.id,
                    "mime_type": { "$regex": "^image/" },
                    "deleted_at": mongodb::bson::Bson::Null,
                })
                .sort(doc! { "created_at": -1 })
                .await?;

            let parent_folder_id = folder
                .parent_id
                .filter(|pid| all_included_ids.contains(pid))
                .map(|pid| pid.to_hex());

            albums.push(AlbumResponse {
                folder_id: folder.id.to_hex(),
                parent_folder_id,
                name: folder.name.clone(),
                path: build_shared_folder_path(folder.id, &shared_by_id, |id| {
                    shared_folder_ids.contains(&id)
                }),
                image_count: image_count as i64,
                cover_image_id: cover.map(|f| f.id.to_hex()),
            });
        }
    }

    albums.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));

    Ok(Json(albums))
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::parse_range_header;

    // --- parse_range_header: standard byte range ---

    #[test]
    fn range_first_500_bytes() {
        assert_eq!(parse_range_header("bytes=0-499", 1000), Some((0, 499)));
    }

    #[test]
    fn range_middle_of_file() {
        assert_eq!(parse_range_header("bytes=200-499", 1000), Some((200, 499)));
    }

    #[test]
    fn range_single_byte() {
        assert_eq!(parse_range_header("bytes=0-0", 1000), Some((0, 0)));
    }

    #[test]
    fn range_last_byte_explicit() {
        assert_eq!(parse_range_header("bytes=999-999", 1000), Some((999, 999)));
    }

    // --- parse_range_header: open-ended (bytes=500-) ---

    #[test]
    fn range_open_ended() {
        assert_eq!(parse_range_header("bytes=500-", 1000), Some((500, 999)));
    }

    #[test]
    fn range_open_ended_from_zero() {
        assert_eq!(parse_range_header("bytes=0-", 1000), Some((0, 999)));
    }

    #[test]
    fn range_open_ended_last_byte() {
        assert_eq!(parse_range_header("bytes=999-", 1000), Some((999, 999)));
    }

    // --- parse_range_header: suffix range (bytes=-N) ---

    #[test]
    fn range_suffix_last_200() {
        assert_eq!(parse_range_header("bytes=-200", 1000), Some((800, 999)));
    }

    #[test]
    fn range_suffix_last_1_byte() {
        assert_eq!(parse_range_header("bytes=-1", 1000), Some((999, 999)));
    }

    #[test]
    fn range_suffix_entire_file() {
        assert_eq!(parse_range_header("bytes=-1000", 1000), Some((0, 999)));
    }

    // --- parse_range_header: clamping ---

    #[test]
    fn range_end_clamped_to_file_size() {
        // End beyond file size should be clamped to total - 1
        assert_eq!(parse_range_header("bytes=0-99999", 100), Some((0, 99)));
    }

    #[test]
    fn range_end_clamped_partial() {
        assert_eq!(parse_range_header("bytes=50-200", 100), Some((50, 99)));
    }

    // --- parse_range_header: error cases → None ---

    #[test]
    fn range_start_beyond_file_size() {
        assert_eq!(parse_range_header("bytes=1000-1500", 1000), None);
    }

    #[test]
    fn range_start_equals_file_size() {
        assert_eq!(parse_range_header("bytes=100-", 100), None);
    }

    #[test]
    fn range_start_greater_than_end() {
        assert_eq!(parse_range_header("bytes=200-100", 1000), None);
    }

    #[test]
    fn range_suffix_zero() {
        // bytes=-0 makes no sense
        assert_eq!(parse_range_header("bytes=-0", 1000), None);
    }

    #[test]
    fn range_suffix_exceeds_file_size() {
        // bytes=-2000 on a 1000-byte file
        assert_eq!(parse_range_header("bytes=-2000", 1000), None);
    }

    #[test]
    fn range_missing_prefix() {
        assert_eq!(parse_range_header("0-499", 1000), None);
    }

    #[test]
    fn range_wrong_prefix() {
        assert_eq!(parse_range_header("chars=0-499", 1000), None);
    }

    #[test]
    fn range_garbage_input() {
        assert_eq!(parse_range_header("not-a-range", 1000), None);
    }

    #[test]
    fn range_empty_string() {
        assert_eq!(parse_range_header("", 1000), None);
    }

    #[test]
    fn range_non_numeric_start() {
        assert_eq!(parse_range_header("bytes=abc-499", 1000), None);
    }

    #[test]
    fn range_non_numeric_end() {
        assert_eq!(parse_range_header("bytes=0-xyz", 1000), None);
    }

    #[test]
    fn range_negative_values() {
        // Negative numbers won't parse as u64
        assert_eq!(parse_range_header("bytes=-1--5", 1000), None);
    }

    // --- parse_range_header: multi-range (only first is used) ---

    #[test]
    fn range_multi_range_uses_first() {
        // Implementation takes only the first range
        assert_eq!(
            parse_range_header("bytes=0-499, 600-999", 1000),
            Some((0, 499))
        );
    }

    // --- parse_range_header: edge case file sizes ---

    #[test]
    fn range_zero_size_file() {
        // No valid range on a zero-length file
        assert_eq!(parse_range_header("bytes=0-0", 0), None);
        assert_eq!(parse_range_header("bytes=0-", 0), None);
        assert_eq!(parse_range_header("bytes=-1", 0), None);
    }

    #[test]
    fn range_one_byte_file() {
        assert_eq!(parse_range_header("bytes=0-0", 1), Some((0, 0)));
        assert_eq!(parse_range_header("bytes=0-", 1), Some((0, 0)));
        assert_eq!(parse_range_header("bytes=-1", 1), Some((0, 0)));
        assert_eq!(parse_range_header("bytes=1-", 1), None);
    }
}

pub async fn get_thumbnail(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Response> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    let collection = state.db.collection::<File>("files");
    let file = collection
        .find_one(doc! { "_id": file_id, "deleted_at": mongodb::bson::Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File not found".to_string()))?;

    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("File not found".to_string()));
    }

    // Both ThumbnailProcessor (images) and AudioMetadataProcessor (audio cover art)
    // write to the same .thumbs/{id}.jpg path — check either task type.
    let thumb_task = file
        .processing_tasks
        .iter()
        .find(|t| t.task_type == TaskType::Thumbnail || t.task_type == TaskType::AudioMetadata);

    match thumb_task.map(|t| &t.status) {
        Some(ProcessingStatus::Done) => {
            let backend = state.storage.get_backend(file.storage_id).await?;
            let thumb_path = format!(".thumbs/{}.jpg", file_id.to_hex());
            let reader = backend.read(&thumb_path).await?;
            let stream = ReaderStream::new(reader);
            let body = Body::from_stream(stream);
            Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "image/jpeg")
                .body(body)
                .unwrap())
        }
        Some(ProcessingStatus::Pending) => Ok(Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .unwrap()),
        _ => Err(AppError::NotFound("Thumbnail not available".to_string())),
    }
}

#[cfg(test)]
mod response_header_tests {
    use super::*;

    #[test]
    fn content_disposition_survives_any_filename() {
        assert_eq!(
            content_disposition("attachment", "a \"b\".txt"),
            "attachment; filename=\"a _b_.txt\"; filename*=UTF-8''a%20%22b%22.txt"
        );
        for name in ["line\nbreak", "\u{1f600}", "back\\slash", ""] {
            let value = content_disposition("inline", name);
            assert!(axum::http::HeaderValue::from_str(&value).is_ok(), "{value}");
        }
    }

    #[test]
    fn scriptable_types_are_never_inline() {
        for mime in [
            "text/html",
            "TEXT/HTML; charset=utf-8",
            "image/svg+xml",
            "Image/SVG+XML",
            "application/xhtml+xml",
            "text/xml",
            "application/octet-stream",
            "",
        ] {
            assert!(!is_safe_inline(mime), "{mime}");
        }
        for mime in [
            "image/png",
            "application/pdf",
            "text/plain; charset=utf-8",
            "video/mp4",
        ] {
            assert!(is_safe_inline(mime), "{mime}");
        }
    }
}
