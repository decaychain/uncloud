use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use bson::doc;
use chrono::Utc;
use mongodb::bson::oid::ObjectId;
use serde::Deserialize;

use crate::error::{AppError, Result};
use crate::middleware::AuthUser;
use crate::models::{File, Playlist, PlaylistTrack};
use crate::routes::files::file_to_response;
use crate::services::sharing::check_folder_access;
use crate::AppState;
use uncloud_common::{
    AddTracksRequest, AudioMeta, CreatePlaylistRequest, PlaylistResponse, PlaylistSummary,
    RemoveTracksRequest, ReorderTracksRequest, TrackResponse, UpdatePlaylistRequest,
};

/// Convert a File into a TrackResponse (same pattern as routes/music.rs).
fn file_to_track(f: &File) -> TrackResponse {
    let file_resp = file_to_response(f);
    let audio: AudioMeta = file_resp
        .metadata
        .get("audio")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    TrackResponse {
        file: file_resp,
        audio,
    }
}

/// The live files among `ids` the user may read: their own and those in folders
/// shared with them.
async fn readable_files(
    state: &AppState,
    user_id: ObjectId,
    ids: &[ObjectId],
) -> Result<HashMap<ObjectId, File>> {
    let mut readable = HashMap::new();
    let mut shared_folders: HashMap<ObjectId, bool> = HashMap::new();
    let mut cursor = state
        .db
        .collection::<File>("files")
        .find(doc! { "_id": { "$in": ids }, "deleted_at": bson::Bson::Null })
        .await?;
    while cursor.advance().await? {
        let file: File = cursor.deserialize_current()?;
        let allowed = match file.parent_id {
            _ if file.owner_id == user_id => true,
            None => false,
            Some(folder_id) => match shared_folders.get(&folder_id) {
                Some(allowed) => *allowed,
                None => {
                    let allowed = check_folder_access(&state.db, user_id, folder_id)
                        .await?
                        .can_read();
                    shared_folders.insert(folder_id, allowed);
                    allowed
                }
            },
        };
        if allowed {
            readable.insert(file.id, file);
        }
    }
    Ok(readable)
}

/// Build a PlaylistSummary from a Playlist document, looking up cover art info
/// from a pre-fetched map of file_id -> File.
fn playlist_to_summary(
    playlist: &Playlist,
    files_by_id: &HashMap<ObjectId, File>,
) -> PlaylistSummary {
    // Find first track with cover art
    let cover_file_id = playlist.tracks.iter().find_map(|t| {
        let f = files_by_id.get(&t.file_id)?;
        let audio: AudioMeta = file_to_response(f)
            .metadata
            .get("audio")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        if audio.has_cover_art {
            Some(f.id.to_hex())
        } else {
            None
        }
    });

    PlaylistSummary {
        id: playlist.id.to_hex(),
        name: playlist.name.clone(),
        description: playlist.description.clone(),
        track_count: playlist.tracks.len(),
        cover_file_id,
    }
}

#[derive(Debug, Deserialize)]
pub struct ListPlaylistsQuery {
    #[serde(default)]
    pub light: bool,
}

async fn list_playlist_summaries_light(
    coll: &mongodb::Collection<Playlist>,
    owner_id: ObjectId,
) -> Result<Vec<PlaylistSummary>> {
    use futures::StreamExt;

    let pipeline = vec![
        doc! { "$match": { "owner_id": owner_id } },
        doc! { "$sort": { "updated_at": -1 } },
        doc! {
            "$project": {
                "name": 1,
                "description": 1,
                "track_count": { "$size": { "$ifNull": ["$tracks", []] } },
            }
        },
    ];

    let mut cursor = coll.aggregate(pipeline).await?;
    let mut out = Vec::new();

    while let Some(doc) = cursor.next().await {
        let doc = doc?;
        let Ok(id) = doc.get_object_id("_id") else {
            continue;
        };
        let name = doc.get_str("name").unwrap_or("").to_string();
        let description = doc.get_str("description").ok().map(str::to_string);
        let track_count = doc
            .get_i32("track_count")
            .map(|n| n as usize)
            .or_else(|_| doc.get_i64("track_count").map(|n| n as usize))
            .unwrap_or(0);

        out.push(PlaylistSummary {
            id: id.to_hex(),
            name,
            description,
            track_count,
            cover_file_id: None,
        });
    }

    Ok(out)
}

/// `GET /api/playlists`
pub async fn list_playlists(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Query(query): Query<ListPlaylistsQuery>,
) -> Result<Json<Vec<PlaylistSummary>>> {
    let coll = state.db.collection::<Playlist>("playlists");
    if query.light {
        return Ok(Json(list_playlist_summaries_light(&coll, user.id).await?));
    }

    let options = mongodb::options::FindOptions::builder()
        .sort(doc! { "updated_at": -1 })
        .build();
    let mut cursor = coll
        .find(doc! { "owner_id": user.id })
        .with_options(options)
        .await?;

    let mut playlists: Vec<Playlist> = Vec::new();
    while cursor.advance().await? {
        playlists.push(cursor.deserialize_current()?);
    }

    // Collect all unique file IDs referenced by playlists for batch lookup
    let all_file_ids: Vec<ObjectId> = playlists
        .iter()
        .flat_map(|p| p.tracks.iter().map(|t| t.file_id))
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();

    let files_by_id = if all_file_ids.is_empty() {
        HashMap::new()
    } else {
        readable_files(&state, user.id, &all_file_ids).await?
    };

    let summaries: Vec<PlaylistSummary> = playlists
        .iter()
        .map(|p| playlist_to_summary(p, &files_by_id))
        .collect();

    Ok(Json(summaries))
}

/// `POST /api/playlists`
pub async fn create_playlist(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(body): Json<CreatePlaylistRequest>,
) -> Result<(StatusCode, Json<PlaylistSummary>)> {
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(AppError::BadRequest(
            "Playlist name cannot be empty".to_string(),
        ));
    }

    let coll = state.db.collection::<Playlist>("playlists");

    // Check uniqueness by (owner_id, name)
    let existing = coll
        .find_one(doc! { "owner_id": user.id, "name": &name })
        .await?;
    if existing.is_some() {
        return Err(AppError::Conflict(format!(
            "A playlist named \"{}\" already exists",
            name
        )));
    }

    let mut playlist = Playlist::new(user.id, name);
    playlist.description = body.description;

    coll.insert_one(&playlist).await?;

    let summary = PlaylistSummary {
        id: playlist.id.to_hex(),
        name: playlist.name,
        description: playlist.description,
        track_count: 0,
        cover_file_id: None,
    };

    Ok((StatusCode::CREATED, Json(summary)))
}

/// `GET /api/playlists/{id}`
pub async fn get_playlist(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<Json<PlaylistResponse>> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");
    let playlist = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    // Batch-fetch all referenced files
    let file_ids: Vec<ObjectId> = playlist.tracks.iter().map(|t| t.file_id).collect();
    let files_by_id = readable_files(&state, user.id, &file_ids).await?;

    // Build tracks in playlist order, skipping any that no longer exist or
    // whose folder is no longer shared
    let tracks: Vec<TrackResponse> = playlist
        .tracks
        .iter()
        .filter_map(|t| files_by_id.get(&t.file_id).map(file_to_track))
        .collect();

    Ok(Json(PlaylistResponse {
        id: playlist.id.to_hex(),
        name: playlist.name,
        description: playlist.description,
        tracks,
    }))
}

/// `PUT /api/playlists/{id}`
pub async fn update_playlist(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdatePlaylistRequest>,
) -> Result<Json<PlaylistSummary>> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");
    let playlist = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    let mut update_doc = doc! {};
    if let Some(ref name) = body.name {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::BadRequest(
                "Playlist name cannot be empty".to_string(),
            ));
        }
        // Check uniqueness if name is changing
        if name != playlist.name {
            let existing = coll
                .find_one(doc! { "owner_id": user.id, "name": name, "_id": { "$ne": playlist_id } })
                .await?;
            if existing.is_some() {
                return Err(AppError::Conflict(format!(
                    "A playlist named \"{}\" already exists",
                    name
                )));
            }
        }
        update_doc.insert("name", name);
    }
    if let Some(ref desc) = body.description {
        update_doc.insert("description", desc);
    }

    if update_doc.is_empty() {
        // Nothing to update — return current state
        let summary = PlaylistSummary {
            id: playlist.id.to_hex(),
            name: playlist.name,
            description: playlist.description,
            track_count: playlist.tracks.len(),
            cover_file_id: None,
        };
        return Ok(Json(summary));
    }

    update_doc.insert("updated_at", bson::DateTime::from_chrono(Utc::now()));

    coll.update_one(
        doc! { "_id": playlist_id, "owner_id": user.id },
        doc! { "$set": update_doc },
    )
    .await?;

    // Re-fetch for response
    let updated = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    let summary = PlaylistSummary {
        id: updated.id.to_hex(),
        name: updated.name,
        description: updated.description,
        track_count: updated.tracks.len(),
        cover_file_id: None,
    };

    Ok(Json(summary))
}

/// `DELETE /api/playlists/{id}`
pub async fn delete_playlist(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");
    let result = coll
        .delete_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?;

    if result.deleted_count == 0 {
        return Err(AppError::NotFound("Playlist".to_string()));
    }

    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/playlists/{id}/tracks`
pub async fn add_tracks(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<AddTracksRequest>,
) -> Result<StatusCode> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");
    let playlist = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    let file_ids = body
        .file_ids
        .iter()
        .map(|id| {
            ObjectId::parse_str(id)
                .map_err(|_| AppError::BadRequest(format!("Invalid file ID: {id}")))
        })
        .collect::<Result<Vec<_>>>()?;
    let readable = readable_files(&state, user.id, &file_ids).await?;
    let mut present: HashSet<ObjectId> = playlist.tracks.iter().map(|t| t.file_id).collect();
    let mut new_tracks: Vec<PlaylistTrack> = Vec::new();
    let mut next_pos = playlist
        .tracks
        .iter()
        .map(|t| t.position)
        .max()
        .unwrap_or(0);

    let now = Utc::now();

    for file_id in file_ids {
        if !readable.contains_key(&file_id) {
            return Err(AppError::NotFound(format!("File {file_id}")));
        }
        if !present.insert(file_id) {
            continue;
        }

        next_pos += 1;
        new_tracks.push(PlaylistTrack {
            file_id,
            position: next_pos,
            added_at: now,
        });
    }

    if !new_tracks.is_empty() {
        let bson_tracks: Vec<bson::Bson> = new_tracks
            .iter()
            .map(|t| bson::to_bson(t).unwrap())
            .collect();

        coll.update_one(
            doc! { "_id": playlist_id, "owner_id": user.id },
            doc! {
                "$push": { "tracks": { "$each": bson_tracks } },
                "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) }
            },
        )
        .await?;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/playlists/{id}/tracks`
pub async fn remove_tracks(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<RemoveTracksRequest>,
) -> Result<StatusCode> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");

    // Verify playlist belongs to user
    let _playlist = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    // Parse file IDs to remove
    let remove_ids: Vec<ObjectId> = body
        .file_ids
        .iter()
        .filter_map(|s| ObjectId::parse_str(s).ok())
        .collect();

    if remove_ids.is_empty() {
        return Ok(StatusCode::NO_CONTENT);
    }

    let bson_ids: Vec<bson::Bson> = remove_ids
        .iter()
        .map(|id| bson::Bson::ObjectId(*id))
        .collect();

    // Pull matching tracks
    coll.update_one(
        doc! { "_id": playlist_id, "owner_id": user.id },
        doc! {
            "$pull": { "tracks": { "file_id": { "$in": &bson_ids } } },
            "$set": { "updated_at": bson::DateTime::from_chrono(Utc::now()) }
        },
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/playlists/{id}/tracks/reorder`
pub async fn reorder_tracks(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<ReorderTracksRequest>,
) -> Result<StatusCode> {
    let playlist_id = ObjectId::parse_str(&id)
        .map_err(|_| AppError::BadRequest("Invalid playlist ID".to_string()))?;

    let coll = state.db.collection::<Playlist>("playlists");
    let playlist = coll
        .find_one(doc! { "_id": playlist_id, "owner_id": user.id })
        .await?
        .ok_or_else(|| AppError::NotFound("Playlist".to_string()))?;

    let now = Utc::now();
    let mut remaining = playlist.tracks;
    let mut new_tracks: Vec<PlaylistTrack> = Vec::new();
    for fid_str in &body.file_ids {
        let file_id = ObjectId::parse_str(fid_str)
            .map_err(|_| AppError::BadRequest(format!("Invalid file ID: {}", fid_str)))?;
        if let Some(i) = remaining.iter().position(|t| t.file_id == file_id) {
            new_tracks.push(remaining.remove(i));
        }
    }
    // Tracks the client did not mention were added meanwhile, or are hidden
    // because their file is not readable at the moment.
    new_tracks.append(&mut remaining);
    for (i, track) in new_tracks.iter_mut().enumerate() {
        track.position = (i + 1) as u32;
    }

    let bson_tracks: Vec<bson::Bson> = new_tracks
        .iter()
        .map(|t| bson::to_bson(t).unwrap())
        .collect();

    coll.update_one(
        doc! { "_id": playlist_id, "owner_id": user.id },
        doc! {
            "$set": {
                "tracks": bson_tracks,
                "updated_at": bson::DateTime::from_chrono(now)
            }
        },
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}
