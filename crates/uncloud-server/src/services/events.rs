use mongodb::bson::doc;
use mongodb::bson::oid::ObjectId;
use mongodb::Database;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};

// (EventService derives Clone; its inner state is already Arc-wrapped.)

use crate::models::{File, Folder, TaskProject, TaskType, UserRole};
use crate::services::rescan::{RescanConflict, RescanJob, RescanStatus};
use crate::services::sharing;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    FileCreated {
        file: FileEvent,
    },
    FileUpdated {
        file: FileEvent,
    },
    FileDeleted {
        file_id: String,
    },
    FolderCreated {
        folder: FolderEvent,
    },
    FolderUpdated {
        folder: FolderEvent,
    },
    FolderDeleted {
        folder_id: String,
    },
    UploadProgress {
        upload_id: String,
        progress: f64,
    },
    ProcessingCompleted {
        file_id: String,
        task_type: String,
        success: bool,
    },
    FileRestored {
        file_id: String,
    },
    FolderShared {
        folder_id: String,
        share_id: String,
    },
    FolderShareRevoked {
        folder_id: String,
        share_id: String,
    },
    RescanProgress {
        job_id: String,
        storage_id: String,
        status: String,
        processed_entries: u64,
        total_entries: Option<u64>,
        imported_folders: u64,
        imported_files: u64,
        skipped_existing: u64,
        conflicts_count: u64,
    },
    RescanFinished {
        job_id: String,
        storage_id: String,
        status: String,
        processed_entries: u64,
        total_entries: Option<u64>,
        imported_folders: u64,
        imported_files: u64,
        skipped_existing: u64,
        conflicts: Vec<RescanConflictData>,
        error: Option<String>,
    },
    SyncEventAppended {
        event: uncloud_common::SyncEventResponse,
    },
    /// Hint that something changed in a task project. Frontend re-fetches the
    /// affected views. `task_id` is `Some` when a single task was the target
    /// (create/update/delete/status); `None` for bulk changes (reorder, or
    /// section/label CRUD).
    ShoppingChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        list_id: Option<String>,
    },
    TaskChanged {
        project_id: String,
        task_id: Option<String>,
    },
    MailChanged {
        account_id: Option<String>,
        folder_id: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct RescanConflictData {
    pub path: String,
    pub reason: String,
}

impl From<&RescanConflict> for RescanConflictData {
    fn from(c: &RescanConflict) -> Self {
        Self {
            path: c.path.clone(),
            reason: c.reason.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEvent {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub parent_id: Option<String>,
}

impl From<&File> for FileEvent {
    fn from(f: &File) -> Self {
        Self {
            id: f.id.to_hex(),
            name: f.name.clone(),
            mime_type: f.mime_type.clone(),
            size_bytes: f.size_bytes,
            parent_id: f.parent_id.map(|id| id.to_hex()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderEvent {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
}

impl From<&Folder> for FolderEvent {
    fn from(f: &Folder) -> Self {
        Self {
            id: f.id.to_hex(),
            name: f.name.clone(),
            parent_id: f.parent_id.map(|id| id.to_hex()),
        }
    }
}

struct Channel {
    role: UserRole,
    sender: broadcast::Sender<Event>,
}

#[derive(Clone)]
pub struct EventService {
    // Per-user broadcast channels, tagged with the subscriber's role so we can
    // fan out admin-scoped events without a DB lookup per emit.
    channels: Arc<RwLock<HashMap<ObjectId, Channel>>>,
    db: Database,
}

impl EventService {
    pub fn new(db: &Database) -> Self {
        Self {
            channels: Arc::new(RwLock::new(HashMap::new())),
            db: db.clone(),
        }
    }

    pub async fn subscribe(&self, user_id: ObjectId, role: UserRole) -> broadcast::Receiver<Event> {
        let mut channels = self.channels.write().await;

        match channels.get_mut(&user_id) {
            Some(channel) => {
                // Refresh role in case it changed since last subscribe.
                channel.role = role;
                channel.sender.subscribe()
            }
            None => {
                let (sender, receiver) = broadcast::channel(100);
                channels.insert(user_id, Channel { role, sender });
                receiver
            }
        }
    }

    pub async fn emit(&self, user_id: ObjectId, event: Event) {
        let channels = self.channels.read().await;
        if let Some(channel) = channels.get(&user_id) {
            // Ignore send errors (no active subscribers)
            let _ = channel.sender.send(event);
        }
    }

    /// Fan out to every subscriber whose role is `Admin`. Used for events that
    /// any admin may observe (e.g. storage rescan progress), not tied to a
    /// single initiator.
    pub async fn emit_to_admins(&self, event: Event) {
        let channels = self.channels.read().await;
        for channel in channels.values() {
            if channel.role == UserRole::Admin {
                let _ = channel.sender.send(event.clone());
            }
        }
    }

    /// People other than the owner who are connected and can see `folder_id`.
    async fn connected_viewers(
        &self,
        owner_id: ObjectId,
        folder_id: Option<ObjectId>,
    ) -> Vec<ObjectId> {
        // Bulk changes call this per item; most of the time nobody else is
        // connected and the share lookup can be skipped.
        let others: Vec<ObjectId> = {
            let channels = self.channels.read().await;
            channels
                .iter()
                .filter(|(id, channel)| **id != owner_id && channel.sender.receiver_count() > 0)
                .map(|(id, _)| *id)
                .collect()
        };
        if others.is_empty() {
            return others;
        }
        let mut viewers = sharing::folder_viewers(&self.db, owner_id, folder_id)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("Could not look up who sees a shared folder: {e}");
                Vec::new()
            });
        viewers.retain(|id| others.contains(id));
        viewers
    }

    /// Tell the owner, and everybody `folder_id` is shared with.
    async fn emit_in_folder(&self, owner_id: ObjectId, folder_id: Option<ObjectId>, event: Event) {
        for viewer in self.connected_viewers(owner_id, folder_id).await {
            self.emit(viewer, event.clone()).await;
        }
        self.emit(owner_id, event).await;
    }

    /// After a move out of `old_folder`: for people who could see the item
    /// there and cannot at its new place it is gone.
    async fn emit_moved_away(
        &self,
        owner_id: ObjectId,
        old_folder: Option<ObjectId>,
        new_folder: Option<ObjectId>,
        event: Event,
    ) {
        let before = self.connected_viewers(owner_id, old_folder).await;
        if before.is_empty() {
            return;
        }
        let now = self.connected_viewers(owner_id, new_folder).await;
        for viewer in before.iter().filter(|id| !now.contains(id)) {
            self.emit(*viewer, event.clone()).await;
        }
    }

    pub async fn emit_file_created(&self, owner_id: ObjectId, file: &File) {
        self.emit_in_folder(
            owner_id,
            file.parent_id,
            Event::FileCreated {
                file: FileEvent::from(file),
            },
        )
        .await;
    }

    pub async fn emit_file_updated(&self, owner_id: ObjectId, file: &File) {
        self.emit_in_folder(
            owner_id,
            file.parent_id,
            Event::FileUpdated {
                file: FileEvent::from(file),
            },
        )
        .await;
    }

    pub async fn emit_file_moved(
        &self,
        owner_id: ObjectId,
        file: &File,
        old_parent: Option<ObjectId>,
    ) {
        self.emit_file_updated(owner_id, file).await;
        let file_id = file.id.to_hex();
        self.emit_moved_away(
            owner_id,
            old_parent,
            file.parent_id,
            Event::FileDeleted { file_id },
        )
        .await;
    }

    pub async fn emit_file_deleted(&self, owner_id: ObjectId, file: &File) {
        self.emit_in_folder(
            owner_id,
            file.parent_id,
            Event::FileDeleted {
                file_id: file.id.to_hex(),
            },
        )
        .await;
    }

    pub async fn emit_folder_created(&self, owner_id: ObjectId, folder: &Folder) {
        self.emit_in_folder(
            owner_id,
            Some(folder.id),
            Event::FolderCreated {
                folder: FolderEvent::from(folder),
            },
        )
        .await;
    }

    pub async fn emit_folder_updated(&self, owner_id: ObjectId, folder: &Folder) {
        self.emit_in_folder(
            owner_id,
            Some(folder.id),
            Event::FolderUpdated {
                folder: FolderEvent::from(folder),
            },
        )
        .await;
    }

    pub async fn emit_folder_moved(
        &self,
        owner_id: ObjectId,
        folder: &Folder,
        old_parent: Option<ObjectId>,
    ) {
        self.emit_folder_updated(owner_id, folder).await;
        let folder_id = folder.id.to_hex();
        self.emit_moved_away(
            owner_id,
            old_parent,
            Some(folder.id),
            Event::FolderDeleted { folder_id },
        )
        .await;
    }

    pub async fn emit_folder_deleted(&self, owner_id: ObjectId, folder_id: ObjectId) {
        self.emit_in_folder(
            owner_id,
            Some(folder_id),
            Event::FolderDeleted {
                folder_id: folder_id.to_hex(),
            },
        )
        .await;
    }

    pub async fn emit_upload_progress(&self, user_id: ObjectId, upload_id: &str, progress: f64) {
        self.emit(
            user_id,
            Event::UploadProgress {
                upload_id: upload_id.to_string(),
                progress,
            },
        )
        .await;
    }

    pub async fn emit_processing_completed(&self, file: &File, task_type: TaskType, success: bool) {
        let task_type_str = match task_type {
            TaskType::Thumbnail => "thumbnail",
            TaskType::AudioMetadata => "audio_metadata",
            TaskType::TextExtract => "text_extract",
            TaskType::SearchIndex => "search_index",
        };
        self.emit_in_folder(
            file.owner_id,
            file.parent_id,
            Event::ProcessingCompleted {
                file_id: file.id.to_hex(),
                task_type: task_type_str.to_string(),
                success,
            },
        )
        .await;
    }

    pub async fn emit_restored(
        &self,
        owner_id: ObjectId,
        file_id: ObjectId,
        folder_id: Option<ObjectId>,
    ) {
        self.emit_in_folder(
            owner_id,
            folder_id,
            Event::FileRestored {
                file_id: file_id.to_hex(),
            },
        )
        .await;
    }

    pub async fn emit_folder_shared(
        &self,
        user_id: ObjectId,
        folder_id: ObjectId,
        share_id: ObjectId,
    ) {
        self.emit(
            user_id,
            Event::FolderShared {
                folder_id: folder_id.to_hex(),
                share_id: share_id.to_hex(),
            },
        )
        .await;
    }

    pub async fn emit_folder_share_revoked(
        &self,
        user_id: ObjectId,
        folder_id: ObjectId,
        share_id: ObjectId,
    ) {
        self.emit(
            user_id,
            Event::FolderShareRevoked {
                folder_id: folder_id.to_hex(),
                share_id: share_id.to_hex(),
            },
        )
        .await;
    }

    /// Fan out a `TaskChanged` to a project's owner and every member. The
    /// project doc is loaded fresh so callers don't have to thread it
    /// through; if the lookup fails we silently drop the event (the worst
    /// case is a stale UI on another device, which the next manual refresh
    /// recovers from).
    pub async fn emit_task_changed(
        &self,
        db: &Database,
        project_id: ObjectId,
        task_id: Option<ObjectId>,
    ) {
        let coll = db.collection::<TaskProject>("task_projects");
        if let Ok(Some(project)) = coll.find_one(doc! { "_id": project_id }).await {
            self.emit_project_changed(&project, task_id).await;
        }
    }

    /// Like [`Self::emit_task_changed`] for a project the caller has loaded.
    /// After a removal, pass the project as it was before, so that the people
    /// who lost it hear about it too.
    pub async fn emit_project_changed(&self, project: &TaskProject, task_id: Option<ObjectId>) {
        let event = Event::TaskChanged {
            project_id: project.id.to_hex(),
            task_id: task_id.map(|id| id.to_hex()),
        };

        // Owner first, then every distinct member.
        self.emit(project.owner_id, event.clone()).await;
        for m in &project.members {
            if m.user_id != project.owner_id {
                self.emit(m.user_id, event.clone()).await;
            }
        }
    }

    pub async fn emit_shopping_changed(
        &self,
        user_ids: impl IntoIterator<Item = ObjectId>,
        list_id: Option<ObjectId>,
    ) {
        let user_ids: std::collections::HashSet<ObjectId> = user_ids.into_iter().collect();
        for user_id in user_ids {
            self.emit(
                user_id,
                Event::ShoppingChanged {
                    list_id: list_id.map(|id| id.to_hex()),
                },
            )
            .await;
        }
    }

    pub async fn emit_mail_changed(
        &self,
        user_id: ObjectId,
        account_id: Option<ObjectId>,
        folder_id: Option<ObjectId>,
    ) {
        self.emit(
            user_id,
            Event::MailChanged {
                account_id: account_id.map(|id| id.to_hex()),
                folder_id: folder_id.map(|id| id.to_hex()),
            },
        )
        .await;
    }

    pub async fn emit_rescan_progress(&self, job: &RescanJob) {
        self.emit_to_admins(Event::RescanProgress {
            job_id: job.id.clone(),
            storage_id: job.storage_id.clone(),
            status: rescan_status_str(&job.status).to_string(),
            processed_entries: job.processed_entries,
            total_entries: job.total_entries,
            imported_folders: job.imported_folders,
            imported_files: job.imported_files,
            skipped_existing: job.skipped_existing,
            conflicts_count: job.conflicts.len() as u64,
        })
        .await;
    }

    pub async fn emit_rescan_finished(&self, job: &RescanJob) {
        self.emit_to_admins(Event::RescanFinished {
            job_id: job.id.clone(),
            storage_id: job.storage_id.clone(),
            status: rescan_status_str(&job.status).to_string(),
            processed_entries: job.processed_entries,
            total_entries: job.total_entries,
            imported_folders: job.imported_folders,
            imported_files: job.imported_files,
            skipped_existing: job.skipped_existing,
            conflicts: job.conflicts.iter().map(RescanConflictData::from).collect(),
            error: job.error.clone(),
        })
        .await;
    }

    pub async fn cleanup_user(&self, user_id: ObjectId) {
        self.channels.write().await.remove(&user_id);
    }
}

fn rescan_status_str(status: &RescanStatus) -> &'static str {
    match status {
        RescanStatus::Running => "running",
        RescanStatus::Completed => "completed",
        RescanStatus::Failed => "failed",
        RescanStatus::Cancelled => "cancelled",
    }
}
