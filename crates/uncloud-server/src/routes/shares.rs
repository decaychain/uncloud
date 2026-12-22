use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use axum_extra::extract::CookieJar;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures::TryStreamExt;
use hmac::{Hmac, Mac};
use mongodb::bson::{doc, oid::ObjectId, Bson};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::sync::Arc;
use tokio_util::io::ReaderStream;
use uncloud_common::{
    PublicShareContentsResponse, PublicShareFileEntry, PublicShareFolderEntry, PublicShareResponse,
};

use crate::error::{AppError, Result};
use crate::middleware::AuthUser;
use crate::models::{File, Folder, Share, ShareResourceType};
use crate::routes::files::content_disposition;
use crate::AppState;

/// How long a successful password check keeps a protected share unlocked.
const SHARE_ACCESS_TTL_SECS: i64 = 3600;
const MAX_EXPIRES_HOURS: u64 = 24 * 365 * 10;
/// Bounds ancestor walks so a corrupt parent chain cannot loop forever.
const MAX_FOLDER_DEPTH: usize = 256;

#[derive(Debug, Deserialize)]
pub struct CreateShareRequest {
    pub resource_type: ShareResourceType,
    pub resource_id: String,
    pub password: Option<String>,
    pub expires_hours: Option<u64>,
    pub max_downloads: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct VerifyPasswordRequest {
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct ShareResponse {
    pub id: String,
    pub token: String,
    pub resource_type: ShareResourceType,
    pub resource_id: String,
    pub resource_name: String,
    pub has_password: bool,
    pub expires_at: Option<String>,
    pub download_count: i64,
    pub max_downloads: Option<i64>,
    pub created_at: String,
}

impl ShareResponse {
    fn from_share(s: &Share, resource_name: String) -> Self {
        Self {
            id: s.id.to_hex(),
            token: s.token.clone(),
            resource_type: s.resource_type,
            resource_id: s.resource_id.to_hex(),
            resource_name,
            has_password: s.password_hash.is_some(),
            expires_at: s.expires_at.map(|dt| dt.to_rfc3339()),
            download_count: s.download_count,
            max_downloads: s.max_downloads,
            created_at: s.created_at.to_rfc3339(),
        }
    }
}

/// Look up the name of a shared resource.
async fn resolve_resource_name(
    db: &mongodb::Database,
    resource_type: ShareResourceType,
    resource_id: ObjectId,
) -> String {
    match resource_type {
        ShareResourceType::File => db
            .collection::<File>("files")
            .find_one(doc! { "_id": resource_id })
            .await
            .ok()
            .flatten()
            .map(|f| f.name)
            .unwrap_or_else(|| "(deleted)".to_string()),
        ShareResourceType::Folder => db
            .collection::<Folder>("folders")
            .find_one(doc! { "_id": resource_id })
            .await
            .ok()
            .flatten()
            .map(|f| f.name)
            .unwrap_or_else(|| "(deleted)".to_string()),
    }
}

fn generate_share_token() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub async fn create_share(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(req): Json<CreateShareRequest>,
) -> Result<(StatusCode, Json<ShareResponse>)> {
    let resource_id = ObjectId::parse_str(&req.resource_id)
        .map_err(|_| AppError::BadRequest("Invalid resource ID".to_string()))?;

    if req.password.as_deref().is_some_and(str::is_empty) {
        return Err(AppError::Validation(
            "Share password must not be empty".to_string(),
        ));
    }
    if req
        .expires_hours
        .is_some_and(|h| h == 0 || h > MAX_EXPIRES_HOURS)
    {
        return Err(AppError::Validation(format!(
            "Expiration must be between 1 and {MAX_EXPIRES_HOURS} hours"
        )));
    }
    if req.max_downloads.is_some_and(|n| n < 1) {
        return Err(AppError::Validation(
            "Max downloads must be at least 1".to_string(),
        ));
    }

    // Verify resource exists and user owns it
    match req.resource_type {
        ShareResourceType::File => {
            let collection = state.db.collection::<File>("files");
            if collection
                .find_one(doc! { "_id": resource_id, "owner_id": user.id, "deleted_at": Bson::Null })
                .await?
                .is_none()
            {
                return Err(AppError::NotFound("File not found".to_string()));
            }
        }
        ShareResourceType::Folder => {
            let collection = state.db.collection::<Folder>("folders");
            if collection
                .find_one(doc! { "_id": resource_id, "owner_id": user.id, "deleted_at": Bson::Null })
                .await?
                .is_none()
            {
                return Err(AppError::NotFound("Folder not found".to_string()));
            }
        }
    }

    let token = generate_share_token();
    let mut share = Share::new(token, req.resource_type, resource_id, user.id);

    // Set password if provided
    if let Some(password) = &req.password {
        let hash = state.auth.hash_password(password)?;
        share.password_hash = Some(hash);
    }

    // Set expiration
    if let Some(hours) = req.expires_hours {
        share.expires_at = Some(chrono::Utc::now() + chrono::Duration::hours(hours as i64));
    }

    // Set max downloads
    share.max_downloads = req.max_downloads;

    let collection = state.db.collection::<Share>("shares");
    collection.insert_one(&share).await?;

    let name = resolve_resource_name(&state.db, req.resource_type, resource_id).await;
    Ok((
        StatusCode::CREATED,
        Json(ShareResponse::from_share(&share, name)),
    ))
}

pub async fn list_shares(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
) -> Result<Json<Vec<ShareResponse>>> {
    let collection = state.db.collection::<Share>("shares");
    let mut cursor = collection.find(doc! { "owner_id": user.id }).await?;

    let mut raw_shares = Vec::new();
    while cursor.advance().await? {
        let share: Share = cursor.deserialize_current()?;
        raw_shares.push(share);
    }

    let mut shares = Vec::with_capacity(raw_shares.len());
    for s in &raw_shares {
        let name = resolve_resource_name(&state.db, s.resource_type, s.resource_id).await;
        shares.push(ShareResponse::from_share(s, name));
    }

    Ok(Json(shares))
}

pub async fn delete_share(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let share_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid share ID".to_string()))?;

    let collection = state.db.collection::<Share>("shares");
    let result = collection
        .delete_one(doc! { "_id": share_id, "owner_id": user.id })
        .await?;

    if result.deleted_count == 0 {
        return Err(AppError::NotFound("Share not found".to_string()));
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Load a share that can still be used. Missing, expired and exhausted shares
/// are deliberately indistinguishable to the visitor.
async fn load_valid_share(state: &AppState, token: &str) -> Result<Share> {
    state
        .db
        .collection::<Share>("shares")
        .find_one(doc! { "token": token })
        .await?
        .filter(Share::is_valid)
        .ok_or_else(|| AppError::NotFound("Share".to_string()))
}

fn access_cookie_name(token: &str) -> String {
    format!("uncloud_share_{token}")
}

/// MAC keyed by the share's stored password hash. That hash never leaves the
/// server, so grants need no storage of their own and stop working as soon as
/// the share is deleted.
fn access_mac(password_hash: &str, token: &str, expires: i64) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(password_hash.as_bytes())
        .expect("HMAC accepts keys of any length");
    mac.update(format!("share-access:{token}:{expires}").as_bytes());
    mac
}

fn issue_access_grant(password_hash: &str, token: &str) -> String {
    let expires = chrono::Utc::now().timestamp() + SHARE_ACCESS_TTL_SECS;
    let mac = access_mac(password_hash, token, expires)
        .finalize()
        .into_bytes();
    format!("{expires}.{}", hex::encode(mac))
}

fn access_grant_is_valid(password_hash: &str, token: &str, grant: &str) -> bool {
    let Some((expires, mac)) = grant.split_once('.') else {
        return false;
    };
    let (Ok(expires), Ok(mac)) = (expires.parse::<i64>(), hex::decode(mac)) else {
        return false;
    };
    expires > chrono::Utc::now().timestamp()
        && access_mac(password_hash, token, expires)
            .verify_slice(&mac)
            .is_ok()
}

fn is_unlocked(share: &Share, jar: &CookieJar) -> bool {
    match &share.password_hash {
        None => true,
        Some(hash) => jar
            .get(&access_cookie_name(&share.token))
            .is_some_and(|c| access_grant_is_valid(hash, &share.token, c.value())),
    }
}

async fn load_unlocked_share(state: &AppState, token: &str, jar: &CookieJar) -> Result<Share> {
    let share = load_valid_share(state, token).await?;
    if !is_unlocked(&share, jar) {
        return Err(AppError::Unauthorized);
    }
    Ok(share)
}

async fn find_shared_file(state: &AppState, share: &Share, file_id: ObjectId) -> Result<File> {
    state
        .db
        .collection::<File>("files")
        .find_one(doc! { "_id": file_id, "owner_id": share.owner_id, "deleted_at": Bson::Null })
        .await?
        .ok_or_else(|| AppError::NotFound("File".to_string()))
}

/// Path from the shared root down to `folder_id`, both included. Fails unless
/// every folder on the way is live and `folder_id` lies inside the share.
async fn shared_folder_path(
    state: &AppState,
    share: &Share,
    folder_id: ObjectId,
) -> Result<Vec<Folder>> {
    let folders = state.db.collection::<Folder>("folders");
    let mut path = Vec::new();
    let mut current = Some(folder_id);

    while let Some(id) = current {
        if path.len() >= MAX_FOLDER_DEPTH {
            break;
        }
        let Some(folder) = folders
            .find_one(doc! { "_id": id, "owner_id": share.owner_id, "deleted_at": Bson::Null })
            .await?
        else {
            break;
        };
        current = folder.parent_id;
        path.push(folder);
        if id == share.resource_id {
            path.reverse();
            return Ok(path);
        }
    }

    Err(AppError::NotFound("Folder".to_string()))
}

pub async fn get_public_share(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Path(token): Path<String>,
) -> Result<Json<PublicShareResponse>> {
    let share = load_valid_share(&state, &token).await?;

    let (name, size_bytes) = match share.resource_type {
        ShareResourceType::File => {
            let file = find_shared_file(&state, &share, share.resource_id).await?;
            (file.name, Some(file.size_bytes))
        }
        ShareResourceType::Folder => {
            let path = shared_folder_path(&state, &share, share.resource_id).await?;
            (path[0].name.clone(), None)
        }
    };

    let unlocked = is_unlocked(&share, &jar);
    Ok(Json(PublicShareResponse {
        resource_type: match share.resource_type {
            ShareResourceType::File => uncloud_common::ShareResourceType::File,
            ShareResourceType::Folder => uncloud_common::ShareResourceType::Folder,
        },
        name: if unlocked { name } else { String::new() },
        size_bytes: size_bytes.filter(|_| unlocked),
        has_password: share.password_hash.is_some(),
        unlocked,
    }))
}

#[derive(Debug, Deserialize)]
pub struct PublicContentsQuery {
    pub folder_id: Option<String>,
}

/// `GET /api/public/{token}/contents` — list one folder of a shared folder.
pub async fn public_share_contents(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Path(token): Path<String>,
    Query(query): Query<PublicContentsQuery>,
) -> Result<Json<PublicShareContentsResponse>> {
    let share = load_unlocked_share(&state, &token, &jar).await?;
    if share.resource_type != ShareResourceType::Folder {
        return Err(AppError::BadRequest("Not a folder share".to_string()));
    }

    let folder_id = match query.folder_id.as_deref().filter(|id| !id.is_empty()) {
        Some(id) => ObjectId::parse_str(id)
            .map_err(|_| AppError::BadRequest("Invalid folder ID".to_string()))?,
        None => share.resource_id,
    };
    let path = shared_folder_path(&state, &share, folder_id).await?;

    let filter = doc! {
        "owner_id": share.owner_id,
        "parent_id": folder_id,
        "deleted_at": Bson::Null,
    };
    let folders: Vec<Folder> = state
        .db
        .collection::<Folder>("folders")
        .find(filter.clone())
        .sort(doc! { "name": 1 })
        .await?
        .try_collect()
        .await?;
    let files: Vec<File> = state
        .db
        .collection::<File>("files")
        .find(filter)
        .sort(doc! { "name": 1 })
        .await?
        .try_collect()
        .await?;

    let folder_entry = |f: &Folder| PublicShareFolderEntry {
        id: f.id.to_hex(),
        name: f.name.clone(),
    };
    Ok(Json(PublicShareContentsResponse {
        path: path.iter().map(folder_entry).collect(),
        folders: folders.iter().map(folder_entry).collect(),
        files: files
            .into_iter()
            .map(|f| PublicShareFileEntry {
                id: f.id.to_hex(),
                name: f.name,
                mime_type: f.mime_type,
                size_bytes: f.size_bytes,
            })
            .collect(),
    }))
}

pub async fn verify_share_password(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Json(req): Json<VerifyPasswordRequest>,
) -> Result<Response> {
    let share = load_valid_share(&state, &token).await?;

    let Some(hash) = &share.password_hash else {
        return Ok(StatusCode::OK.into_response());
    };
    if !state.auth.verify_password(&req.password, hash)? {
        return Err(AppError::Unauthorized);
    }

    let cookie = format!(
        "{}={}; HttpOnly; {}; Path=/api; Max-Age={}",
        access_cookie_name(&share.token),
        issue_access_grant(hash, &share.token),
        super::auth::samesite_for(&headers),
        SHARE_ACCESS_TTL_SECS,
    );
    Ok((StatusCode::OK, [(header::SET_COOKIE, cookie)]).into_response())
}

#[derive(Debug, Deserialize)]
pub struct PublicDownloadQuery {
    /// Required for folder shares: which file inside the folder to download.
    pub file_id: Option<String>,
}

pub async fn download_public(
    State(state): State<Arc<AppState>>,
    jar: CookieJar,
    Path(token): Path<String>,
    Query(query): Query<PublicDownloadQuery>,
) -> Result<Response> {
    let share = load_unlocked_share(&state, &token, &jar).await?;

    let file = match share.resource_type {
        ShareResourceType::File => find_shared_file(&state, &share, share.resource_id).await?,
        ShareResourceType::Folder => {
            let file_id = query
                .file_id
                .as_deref()
                .ok_or_else(|| AppError::BadRequest("file_id is required".to_string()))?;
            let file_id = ObjectId::parse_str(file_id)
                .map_err(|_| AppError::BadRequest("Invalid file ID".to_string()))?;
            let file = find_shared_file(&state, &share, file_id).await?;
            let parent_id = file
                .parent_id
                .ok_or_else(|| AppError::NotFound("File".to_string()))?;
            shared_folder_path(&state, &share, parent_id).await?;
            file
        }
    };

    let backend = state.storage.get_backend(file.storage_id).await?;
    let reader = backend.read(&file.storage_path).await?;

    // The limit is part of the filter so parallel downloads cannot exceed it.
    let counted = state
        .db
        .collection::<Share>("shares")
        .update_one(
            doc! {
                "_id": share.id,
                "$or": [
                    { "max_downloads": Bson::Null },
                    { "$expr": { "$lt": ["$download_count", "$max_downloads"] } },
                ],
            },
            doc! { "$inc": { "download_count": 1 } },
        )
        .await?;
    if counted.matched_count == 0 {
        return Err(AppError::NotFound("Share".to_string()));
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &file.mime_type)
        .header(
            header::CONTENT_DISPOSITION,
            content_disposition("attachment", &file.name),
        )
        .header(header::CONTENT_LENGTH, file.size_bytes)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(ReaderStream::new(reader)))
        .map_err(|e| AppError::Internal(format!("Failed to build response: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$aGFzaA";

    #[test]
    fn access_grant_roundtrip() {
        let grant = issue_access_grant(HASH, "tok");
        assert!(access_grant_is_valid(HASH, "tok", &grant));
    }

    #[test]
    fn access_grant_is_bound_to_share_and_password() {
        let grant = issue_access_grant(HASH, "tok");
        assert!(!access_grant_is_valid(HASH, "other", &grant));
        assert!(!access_grant_is_valid("other-hash", "tok", &grant));
    }

    #[test]
    fn access_grant_expiry_is_enforced_and_authenticated() {
        let past = chrono::Utc::now().timestamp() - 1;
        let mac = hex::encode(access_mac(HASH, "tok", past).finalize().into_bytes());
        assert!(!access_grant_is_valid(HASH, "tok", &format!("{past}.{mac}")));

        let later = past + 10_000;
        assert!(!access_grant_is_valid(HASH, "tok", &format!("{later}.{mac}")));
        assert!(!access_grant_is_valid(HASH, "tok", "garbage"));
    }
}
