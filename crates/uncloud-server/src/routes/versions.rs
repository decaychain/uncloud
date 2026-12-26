use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, StatusCode},
    response::Response,
    Json,
};
use mongodb::bson::{self, doc, oid::ObjectId};
use std::sync::Arc;
use tokio_util::io::ReaderStream;

use crate::error::{AppError, Result};
use crate::middleware::AuthUser;
use crate::models::{File, FileVersion};
use crate::services::sharing::check_file_access;
use crate::AppState;
use uncloud_common::FileVersionResponse;

/// Versions follow the access rules of the file itself.
async fn accessible_file(
    state: &AppState,
    user: &AuthUser,
    file_id: ObjectId,
    write: bool,
) -> Result<File> {
    let missing = || AppError::NotFound("File not found".to_string());
    let file = state
        .db
        .collection::<File>("files")
        .find_one(doc! { "_id": file_id, "deleted_at": bson::Bson::Null })
        .await?
        .ok_or_else(missing)?;
    let access = check_file_access(&state.db, user.id, file.id).await?;
    if !access.can_read() {
        return Err(missing());
    }
    if write && !access.can_write() {
        return Err(AppError::Forbidden("Read-only access".into()));
    }
    Ok(file)
}

/// GET /api/files/{id}/versions — list all versions of a file.
pub async fn list_versions(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<Vec<FileVersionResponse>>> {
    let file_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;

    accessible_file(&state, &user, file_id, false).await?;

    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let options = mongodb::options::FindOptions::builder()
        .sort(doc! { "version": -1 })
        .build();
    let mut cursor = versions_coll
        .find(doc! { "file_id": file_id })
        .with_options(options)
        .await?;

    let mut versions = Vec::new();
    while cursor.advance().await? {
        let ver: FileVersion = cursor.deserialize_current()?;
        versions.push(FileVersionResponse {
            id: ver.id.to_hex(),
            version: ver.version,
            size_bytes: ver.size_bytes,
            checksum_sha256: ver.checksum_sha256,
            created_at: ver.created_at.to_rfc3339(),
        });
    }

    Ok(Json(versions))
}

/// GET /api/files/{file_id}/versions/{version_id} — download a specific version.
pub async fn download_version(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path((file_id_str, version_id_str)): Path<(String, String)>,
) -> Result<Response> {
    let file_id = ObjectId::parse_str(&file_id_str)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;
    let version_id = ObjectId::parse_str(&version_id_str)
        .map_err(|_| AppError::BadRequest("Invalid version ID".to_string()))?;

    let file = accessible_file(&state, &user, file_id, false).await?;

    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let version = versions_coll
        .find_one(doc! { "_id": version_id, "file_id": file_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Version not found".to_string()))?;

    let backend = state.storage.get_backend(file.storage_id).await?;
    let reader = backend.read(&version.storage_path).await?;
    let stream = ReaderStream::new(reader);
    let body = Body::from_stream(stream);

    let content_disposition = crate::routes::files::content_disposition("attachment", &file.name);

    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &file.mime_type)
        .header(header::CONTENT_DISPOSITION, content_disposition)
        .header(header::CONTENT_LENGTH, version.size_bytes)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)
        .unwrap())
}

/// POST /api/files/{file_id}/versions/{version_id}/restore — promote a version to current.
pub async fn restore_version(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    Path((file_id_str, version_id_str)): Path<(String, String)>,
) -> Result<StatusCode> {
    let file_id = ObjectId::parse_str(&file_id_str)
        .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;
    let version_id = ObjectId::parse_str(&version_id_str)
        .map_err(|_| AppError::BadRequest("Invalid version ID".to_string()))?;

    super::files::finish_after_disconnect(restore(state, user, meta, file_id, version_id))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
}

async fn restore(
    state: Arc<AppState>,
    user: AuthUser,
    meta: crate::middleware::RequestMeta,
    file_id: ObjectId,
    version_id: ObjectId,
) -> Result<StatusCode> {
    let _guard = super::files::lock_content(file_id).await;
    let files_coll = state.db.collection::<File>("files");
    let file = accessible_file(&state, &user, file_id, true).await?;

    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let version = versions_coll
        .find_one(doc! { "_id": version_id, "file_id": file_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Version not found".to_string()))?;

    let backend = state.storage.get_backend(file.storage_id).await?;

    // Archive the current content as a new version
    let ver_path = crate::routes::files::version_path(&file.storage_path);
    backend
        .archive_version(&file.storage_path, &ver_path)
        .await?;

    let next_version = crate::routes::files::next_version_number(&versions_coll, file_id).await?;

    let new_version_record = FileVersion::new(
        file_id,
        next_version,
        ver_path,
        file.size_bytes,
        file.checksum_sha256.clone(),
    );
    versions_coll.insert_one(&new_version_record).await?;

    // Copied, not moved: the version stays in the history and can be restored
    // or downloaded again.
    backend
        .copy(&version.storage_path, &file.storage_path)
        .await?;

    // Update file metadata
    let now = chrono::Utc::now();
    let size_delta = version.size_bytes - file.size_bytes;
    files_coll
        .update_one(
            doc! { "_id": file_id },
            doc! { "$set": {
                "size_bytes": version.size_bytes,
                "checksum_sha256": &version.checksum_sha256,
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

    // Re-enqueue processing for the restored content
    if let Some(restored) = files_coll.find_one(doc! { "_id": file_id }).await? {
        // Remove stale thumbnail
        let _ = backend
            .delete(&format!(".thumbs/{}.jpg", file_id.to_hex()))
            .await;
        state.processing.enqueue(&restored, state.clone()).await;
    }

    state.events.emit_file_updated(file.owner_id, &file).await;

    state
        .sync_log
        .record(super::audit::file_event(
            file.owner_id,
            uncloud_common::SyncOperation::ContentReplaced,
            file.id,
            file.storage_path.clone(),
            None,
            &meta,
        ))
        .await;

    Ok(StatusCode::OK)
}
