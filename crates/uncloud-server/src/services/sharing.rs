use mongodb::bson::{doc, oid::ObjectId};
use mongodb::Database;

use crate::error::{AppError, Result};
use crate::models::{FolderShare, SharePermissionModel};

/// The resolved access level a user has on a folder or file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessLevel {
    /// The user owns the resource.
    Owner,
    /// The user has been granted access (directly or via an ancestor folder).
    Shared(SharePermissionModel),
    /// The user has no access.
    None,
}

impl AccessLevel {
    /// Returns `true` if the user has at least read access.
    pub fn can_read(&self) -> bool {
        !matches!(self, AccessLevel::None)
    }

    /// Returns `true` if the user can write (Owner, ReadWrite, or Admin share).
    pub fn can_write(&self) -> bool {
        matches!(
            self,
            AccessLevel::Owner
                | AccessLevel::Shared(SharePermissionModel::ReadWrite)
                | AccessLevel::Shared(SharePermissionModel::Admin)
        )
    }

    /// Returns `true` if the user can manage shares (Owner or Admin share).
    pub fn can_admin(&self) -> bool {
        matches!(
            self,
            AccessLevel::Owner | AccessLevel::Shared(SharePermissionModel::Admin)
        )
    }
}

/// Maximum folder depth we'll walk when resolving inherited shares.
const MAX_DEPTH: usize = 50;

/// Check if `user_id` can access `folder_id`.
///
/// Returns `Owner` if they own the folder, `Shared(perm)` if they have a share
/// on this folder or any ancestor, `None` otherwise.
pub async fn check_folder_access(
    db: &Database,
    user_id: ObjectId,
    folder_id: ObjectId,
) -> Result<AccessLevel> {
    let folders_coll = db.collection::<crate::models::Folder>("folders");
    let shares_coll = db.collection::<FolderShare>("folder_shares");

    let mut current_id = folder_id;

    for _ in 0..MAX_DEPTH {
        // Load the folder
        let folder = folders_coll
            .find_one(doc! { "_id": current_id })
            .await?
            .ok_or_else(|| AppError::NotFound("Folder".to_string()))?;

        // Check ownership
        if folder.owner_id == user_id {
            return Ok(AccessLevel::Owner);
        }

        // What is in the owner's trash is no longer shared
        if folder.deleted_at.is_some() {
            return Ok(AccessLevel::None);
        }

        // Check for a direct share on this folder
        if let Some(share) = shares_coll
            .find_one(doc! {
                "folder_id": current_id,
                "grantee_id": user_id,
            })
            .await?
        {
            return Ok(AccessLevel::Shared(share.permission));
        }

        // Walk up to parent
        match folder.parent_id {
            Some(parent_id) => current_id = parent_id,
            None => return Ok(AccessLevel::None),
        }
    }

    // Depth limit reached — treat as no access
    Ok(AccessLevel::None)
}

/// Check if `user_id` can read the live folder `folder_id`.
pub async fn require_readable_folder(
    db: &Database,
    user_id: ObjectId,
    folder_id: ObjectId,
) -> Result<()> {
    let missing = || AppError::NotFound("Folder".to_string());
    db.collection::<crate::models::Folder>("folders")
        .find_one(doc! { "_id": folder_id, "deleted_at": null })
        .await?
        .ok_or_else(missing)?;
    if !check_folder_access(db, user_id, folder_id)
        .await?
        .can_read()
    {
        return Err(missing());
    }
    Ok(())
}

/// Find out who will own something placed into `parent_id`: items in a shared
/// folder belong to that folder's owner. Fails unless the folder is live and
/// `user_id` may write to it.
pub async fn owner_for_destination(
    db: &Database,
    user_id: ObjectId,
    parent_id: Option<ObjectId>,
) -> Result<ObjectId> {
    let Some(parent_id) = parent_id else {
        return Ok(user_id);
    };
    let missing = || AppError::NotFound("Destination folder".to_string());
    let parent = db
        .collection::<crate::models::Folder>("folders")
        .find_one(doc! { "_id": parent_id, "deleted_at": null })
        .await?
        .ok_or_else(missing)?;
    let access = check_folder_access(db, user_id, parent_id).await?;
    if !access.can_read() {
        return Err(missing());
    }
    if !access.can_write() {
        return Err(AppError::Forbidden(
            "The destination folder is shared with you as read-only".to_string(),
        ));
    }
    Ok(parent.owner_id)
}

/// Users other than the owner who can see `folder_id`, through a share of the
/// folder itself or of one above it.
pub async fn folder_viewers(
    db: &Database,
    owner_id: ObjectId,
    folder_id: Option<ObjectId>,
) -> Result<Vec<ObjectId>> {
    let mut viewers = Vec::new();
    if folder_id.is_none() {
        return Ok(viewers);
    }
    let mut shares = Vec::new();
    let mut cursor = db
        .collection::<FolderShare>("folder_shares")
        .find(doc! { "owner_id": owner_id })
        .await?;
    while cursor.advance().await? {
        shares.push(cursor.deserialize_current()?);
    }
    if shares.is_empty() {
        return Ok(viewers);
    }

    let folders = db.collection::<crate::models::Folder>("folders");
    let mut current = folder_id;
    for _ in 0..MAX_DEPTH {
        let Some(id) = current else { break };
        for share in shares.iter().filter(|share| share.folder_id == id) {
            if !viewers.contains(&share.grantee_id) {
                viewers.push(share.grantee_id);
            }
        }
        current = folders
            .find_one(doc! { "_id": id })
            .await?
            .and_then(|folder| folder.parent_id);
    }
    Ok(viewers)
}

/// Check if `user_id` can access a file.
///
/// Loads the file, checks if owner, then delegates to `check_folder_access`
/// on its parent folder. Files at root (no parent) are only accessible by the owner.
pub async fn check_file_access(
    db: &Database,
    user_id: ObjectId,
    file_id: ObjectId,
) -> Result<AccessLevel> {
    let files_coll = db.collection::<crate::models::File>("files");

    let file = files_coll
        .find_one(doc! { "_id": file_id, "deleted_at": null })
        .await?
        .ok_or_else(|| AppError::NotFound("File".to_string()))?;

    // Owner always has full access
    if file.owner_id == user_id {
        return Ok(AccessLevel::Owner);
    }

    // For shared access, check the file's parent folder
    match file.parent_id {
        Some(parent_id) => check_folder_access(db, user_id, parent_id).await,
        // File at root with no parent — only the owner can access it
        None => Ok(AccessLevel::None),
    }
}
