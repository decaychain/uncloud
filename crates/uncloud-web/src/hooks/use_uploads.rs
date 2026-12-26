//! Uploads belong to the app rather than to the folder on screen, so they go on
//! while the user looks elsewhere.

use dioxus::core::spawn_forever;
use dioxus::prelude::*;
use wasm_bindgen::JsCast;

use super::use_files;

#[derive(Clone, PartialEq)]
pub enum UploadStatus {
    Waiting,
    Uploading,
    Done,
    Failed(String),
}

#[derive(Clone, PartialEq)]
pub struct Upload {
    pub id: u32,
    pub name: String,
    pub status: UploadStatus,
    file: web_sys::File,
    parent_id: Option<String>,
}

#[derive(Default)]
pub struct Uploads {
    pub items: Vec<Upload>,
    /// Counts finished uploads, for lists that want to reload.
    pub finished: u32,
    /// The account that chose the files.
    owner: Option<String>,
    next_id: u32,
    running: bool,
}

impl Uploads {
    pub fn is_active(&self) -> bool {
        self.items
            .iter()
            .any(|u| matches!(u.status, UploadStatus::Waiting | UploadStatus::Uploading))
    }

    fn set_status(&mut self, id: u32, status: UploadStatus) {
        if let Some(upload) = self.items.iter_mut().find(|u| u.id == id) {
            upload.status = status;
        }
    }
}

/// Queue `files` for `parent_id` and start uploading unless that is under way.
pub fn add(
    mut uploads: Signal<Uploads>,
    owner: Option<String>,
    parent_id: Option<String>,
    files: Vec<web_sys::File>,
) {
    if files.is_empty() {
        return;
    }
    {
        let mut state = uploads.write();
        if state.owner != owner {
            state.items.clear();
            state.owner = owner;
        }
        if !state.is_active() {
            state.items.retain(|u| u.status != UploadStatus::Done);
        }
        for file in files {
            let id = state.next_id;
            state.next_id += 1;
            state.items.push(Upload {
                id,
                name: file.name(),
                status: UploadStatus::Waiting,
                file,
                parent_id: parent_id.clone(),
            });
        }
    }
    run(uploads);
}

pub fn retry(mut uploads: Signal<Uploads>, id: u32) {
    uploads.write().set_status(id, UploadStatus::Waiting);
    run(uploads);
}

pub fn dismiss(mut uploads: Signal<Uploads>, id: u32) {
    uploads.write().items.retain(|u| u.id != id);
}

/// Forget everything that has not started yet and hide the rest.
pub fn clear(mut uploads: Signal<Uploads>) {
    uploads.write().items.clear();
}

/// Drop the list when somebody else signs in.
pub fn forget_other_accounts(mut uploads: Signal<Uploads>, current: Option<&str>) {
    let stale = {
        let state = uploads.peek();
        !state.items.is_empty() && state.owner.as_deref() != current
    };
    if stale {
        uploads.write().items.clear();
    }
}

fn run(mut uploads: Signal<Uploads>) {
    if uploads.peek().running {
        return;
    }
    uploads.write().running = true;
    spawn_forever(async move {
        loop {
            let next = uploads
                .peek()
                .items
                .iter()
                .find(|u| u.status == UploadStatus::Waiting)
                .cloned();
            let Some(upload) = next else { break };
            uploads
                .write()
                .set_status(upload.id, UploadStatus::Uploading);
            let status = match send(&upload).await {
                Ok(()) => UploadStatus::Done,
                Err(e) => UploadStatus::Failed(e),
            };
            let mut state = uploads.write();
            if status == UploadStatus::Done {
                state.finished += 1;
            }
            state.set_status(upload.id, status);
        }
        uploads.write().running = false;
    });
}

async fn send(upload: &Upload) -> Result<(), String> {
    // A dropped folder looks like a file, but there is nothing in it to read.
    let start = upload
        .file
        .slice_with_i32_and_i32(0, 1)
        .map_err(|_| "This file cannot be read".to_string())?;
    if wasm_bindgen_futures::JsFuture::from(start.array_buffer())
        .await
        .is_err()
    {
        return Err("This cannot be read. Folders cannot be uploaded here".to_string());
    }
    use_files::upload_file(&upload.file, upload.parent_id.as_deref())
        .await
        .map(|_| ())
}

fn files_of(list: Option<web_sys::FileList>) -> Vec<web_sys::File> {
    list.map(|list| (0..list.length()).filter_map(|i| list.item(i)).collect())
        .unwrap_or_default()
}

/// The files chosen in a file input. The input is emptied, or choosing the same
/// file again would not count as a change.
pub fn take_chosen(event: &Event<FormData>) -> Vec<web_sys::File> {
    let input = event
        .data()
        .downcast::<web_sys::Event>()
        .and_then(|e| e.target())
        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok());
    let Some(input) = input else {
        return Vec::new();
    };
    let files = files_of(input.files());
    input.set_value("");
    files
}

/// Whether files, and not some text or element of a page, are being dragged.
/// Browsers offer a dragged image as a file too, but along with its HTML.
pub fn carries_files(event: &Event<DragData>) -> bool {
    event
        .data()
        .downcast::<web_sys::DragEvent>()
        .and_then(|e| e.data_transfer())
        .is_some_and(|data| {
            let types = data.types();
            types.includes(&"Files".into(), 0) && !types.includes(&"text/html".into(), 0)
        })
}

pub fn dropped_files(event: &Event<DragData>) -> Vec<web_sys::File> {
    files_of(
        event
            .data()
            .downcast::<web_sys::DragEvent>()
            .and_then(|e| e.data_transfer())
            .and_then(|data| data.files()),
    )
}
