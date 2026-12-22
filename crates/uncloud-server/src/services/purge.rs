//! Irreversible removal of files and users: database rows together with the
//! blobs they point to.

use mongodb::bson::{doc, oid::ObjectId, Bson, Document};
use std::collections::HashMap;

use crate::error::Result;
use crate::models::{File, FileVersion};
use crate::AppState;

/// Collections holding a user's data, keyed by the field that names the user.
/// `files` and `file_versions` are handled separately because of their blobs.
/// Tasks and shopping lists are left alone: other members may still use them.
const USER_COLLECTIONS: &[(&str, &str)] = &[
    ("folders", "owner_id"),
    ("shares", "owner_id"),
    ("folder_shares", "owner_id"),
    ("folder_shares", "grantee_id"),
    ("playlists", "owner_id"),
    ("music_categories", "owner_id"),
    ("sync_events", "owner_id"),
    ("sessions", "user_id"),
    ("device_refresh_tokens", "user_id"),
    ("api_tokens", "user_id"),
    ("s3_credentials", "user_id"),
    ("subsonic_credentials", "owner_id"),
    ("subsonic_ids", "owner_id"),
    ("totp_challenges", "user_id"),
    ("oauth_authorization_codes", "user_id"),
    ("upload_chunks", "user_id"),
    ("user_preferences", "user_id"),
    ("mail_accounts", "owner_id"),
    ("mail_identities", "owner_id"),
    ("mail_folders", "owner_id"),
    ("mail_messages", "owner_id"),
    ("mail_attachments", "owner_id"),
    ("mail_drafts", "owner_id"),
    ("mail_draft_attachments", "owner_id"),
    ("finance_accounts", "owner_id"),
    ("finance_categories", "owner_id"),
    ("finance_transactions", "owner_id"),
    ("finance_import_schemas", "owner_id"),
    ("finance_import_runs", "owner_id"),
    ("finance_balance_snapshots", "owner_id"),
    ("finance_settlements", "owner_id"),
    ("finance_settlement_entries", "owner_id"),
    ("finance_rules", "owner_id"),
];

/// Remove everything a file occupies on storage, and its version rows. Blob
/// failures are logged and skipped: the caller is dropping the file either
/// way, and one unreachable blob must not block emptying the trash.
async fn purge_file_blobs(state: &AppState, file: &File) -> Result<()> {
    let versions_coll = state.db.collection::<FileVersion>("file_versions");
    let mut paths = vec![format!(".thumbs/{}.jpg", file.id.to_hex())];
    // A trashed file no longer owns its storage path: a newer file with the
    // same name may be living there.
    if file.deleted_at.is_none() {
        paths.push(file.storage_path.clone());
    }
    paths.extend(file.trash_path.clone());
    let mut cursor = versions_coll.find(doc! { "file_id": file.id }).await?;
    while cursor.advance().await? {
        paths.push(cursor.deserialize_current()?.storage_path);
    }

    match state.storage.get_backend(file.storage_id).await {
        Ok(backend) => {
            for path in &paths {
                if let Err(e) = backend.delete(path).await {
                    tracing::warn!("Failed to delete blob `{path}` of file {}: {e}", file.id);
                }
            }
        }
        Err(e) => tracing::warn!("Leaving blobs of file {} behind: {e}", file.id),
    }

    versions_coll
        .delete_many(doc! { "file_id": file.id })
        .await?;
    Ok(())
}

#[derive(Debug, Default)]
pub struct PurgedFiles {
    pub count: u64,
    pub bytes: i64,
}

/// Permanently delete every file matching `filter` and release its quota.
pub async fn purge_files(state: &AppState, filter: Document) -> Result<PurgedFiles> {
    let files_coll = state.db.collection::<File>("files");
    let mut purged = PurgedFiles::default();
    let mut released: HashMap<ObjectId, i64> = HashMap::new();

    let mut cursor = files_coll.find(filter).await?;
    while cursor.advance().await? {
        let file: File = cursor.deserialize_current()?;
        purge_file_blobs(state, &file).await?;
        // Two purges can overlap (auto-purge and "empty trash"); only the one
        // that removes the row may release its quota.
        if files_coll
            .delete_one(doc! { "_id": file.id })
            .await?
            .deleted_count
            == 1
        {
            purged.count += 1;
            purged.bytes += file.size_bytes;
            *released.entry(file.owner_id).or_default() += file.size_bytes;
            if file.deleted_at.is_none() {
                if let Err(e) = state.search.delete_file(&file.id.to_hex()).await {
                    tracing::warn!("Failed to remove file {} from search index: {e}", file.id);
                }
            }
        }
    }

    for (owner_id, bytes) in released {
        state.auth.update_user_bytes(owner_id, -bytes).await?;
    }
    Ok(purged)
}

/// Permanently delete trashed files and folders matching `extra`.
pub async fn purge_trash(state: &AppState, extra: Document) -> Result<(PurgedFiles, u64)> {
    let mut filter = doc! { "deleted_at": { "$ne": Bson::Null } };
    filter.extend(extra);
    let files = purge_files(state, filter.clone()).await?;
    let folders = state
        .db
        .collection::<Document>("folders")
        .delete_many(filter)
        .await?
        .deleted_count;
    Ok((files, folders))
}

/// Delete a user with their files and credentials. Leaving blobs behind would
/// hand them to whoever registers the same username next, because storage
/// paths start with it.
pub async fn purge_user(state: &AppState, user_id: ObjectId) -> Result<()> {
    // Credentials go first, so nothing can add files while they are removed.
    for (collection, field) in USER_COLLECTIONS {
        state
            .db
            .collection::<Document>(collection)
            .delete_many(doc! { *field: user_id })
            .await?;
    }
    purge_files(state, doc! { "owner_id": user_id }).await?;
    state
        .db
        .collection::<Document>("users")
        .delete_one(doc! { "_id": user_id })
        .await?;
    Ok(())
}
