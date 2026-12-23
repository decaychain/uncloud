//! Loading, saving and locking the password vault, plus the list of recently
//! opened vaults.

use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use uncloud_common::{AddRecentVaultRequest, FileResponse, RecentVaultEntry};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;

use crate::hooks::api;
use crate::state::{AuthState, VaultSaveError, VaultSession, VaultState};
use crate::vault;

/// How long an unlocked vault may sit unused before it is locked.
const IDLE_LOCK_MINUTES: i64 = 5;
const SAVE_TIMEOUT_MS: u32 = 15_000;

/// Encrypting blocks the page, so give it a moment to show the spinner first.
async fn let_page_paint() {
    TimeoutFuture::new(30).await;
}

// ── Files ─────────────────────────────────────────────────────────────────

pub async fn open(
    file_id: String,
    file_name: String,
    password: String,
) -> Result<VaultState, String> {
    let response = api::get(&format!("/files/{file_id}/download"))
        .send()
        .await
        .map_err(|e| format!("The vault could not be downloaded: {e}"))?;
    if response.status() == 404 {
        return Err("The vault file was not found. It may have been deleted.".to_string());
    }
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    let bytes = response
        .binary()
        .await
        .map_err(|e| format!("The vault could not be downloaded: {e}"))?;
    let_page_paint().await;
    let opened = vault::open(&bytes, &password)?;
    let mut state = VaultState::new(
        opened.db,
        file_id,
        file_name,
        password,
        vault::sha256_hex(&bytes),
    );
    state.converted_from = opened.converted_from;
    Ok(state)
}

fn file_form(
    data: &[u8],
    name: &str,
    parent_id: Option<&str>,
) -> Result<web_sys::FormData, String> {
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(data));
    let options = web_sys::BlobPropertyBag::new();
    options.set_type("application/octet-stream");
    let failed = |_| "The browser could not prepare the upload.".to_string();
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(failed)?;
    let form = web_sys::FormData::new().map_err(failed)?;
    // Sent first so the server knows the folder's storage before the bytes come.
    if let Some(parent_id) = parent_id {
        form.append_with_str("parent_id", parent_id)
            .map_err(failed)?;
    }
    form.append_with_blob_and_filename("file", &blob, name)
        .map_err(failed)?;
    Ok(form)
}

pub async fn create(
    name: String,
    password: String,
    parent_id: Option<String>,
) -> Result<VaultState, String> {
    let_page_paint().await;
    let db = vault::new_database(&name);
    let bytes = vault::encrypt(&db, &password)?;
    let file = upload_new(&name, &bytes, parent_id.as_deref()).await?;
    Ok(VaultState::new(
        db,
        file.id,
        file.name,
        password,
        vault::sha256_hex(&bytes),
    ))
}

async fn upload_new(
    name: &str,
    bytes: &[u8],
    parent_id: Option<&str>,
) -> Result<FileResponse, String> {
    let response = api::post("/uploads/simple")
        .body(file_form(bytes, name, parent_id)?)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| format!("The vault could not be uploaded: {e}"))?;
    if response.status() == 409 {
        return Err(format!(
            "There is already a file named \"{name}\" in this folder."
        ));
    }
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    response.json().await.map_err(|e| e.to_string())
}

#[derive(Clone, Copy, PartialEq)]
pub enum SaveMode {
    /// Fail with [`VaultSaveError::Conflict`] when the stored file changed.
    Checked,
    Overwrite,
}

/// Save the open vault. Runs outside the calling component, so leaving the
/// page does not interrupt it.
pub fn save_in_background(session: Signal<VaultSession>, mode: SaveMode) {
    dioxus::core::spawn_forever(async move {
        let _ = save(session, mode).await;
    });
}

pub async fn save(
    mut session: Signal<VaultSession>,
    mode: SaveMode,
) -> Result<(), VaultSaveError> {
    // A lock can arrive during an explicit save. Join it without retrying
    // a timed-out request or a conflict. Only newer edits need another save.
    if session.peek().saving {
        while session.peek().saving {
            TimeoutFuture::new(100).await;
        }
        if let Some(error) = session.peek().save_error.clone() {
            return Err(error);
        }
    }
    if !session.peek().is_dirty() {
        return Ok(());
    }
    {
        let mut session = session.write();
        session.saving = true;
        session.save_error = None;
    }
    let_page_paint().await;

    let result = save_with_timeout(session, mode).await;
    let mut session = session.write();
    session.saving = false;
    session.save_error = result.clone().err();
    if session.locked && !session.is_dirty() {
        session.clear();
    }
    result
}

async fn save_with_timeout(
    session: Signal<VaultSession>,
    mode: SaveMode,
) -> Result<(), VaultSaveError> {
    use futures::future::{select, Either};
    let controller = web_sys::AbortController::new()
        .map_err(|_| VaultSaveError::Failed("Could not start the upload.".into()))?;
    let upload = upload_current(session, mode, controller.signal());
    match select(Box::pin(upload), TimeoutFuture::new(SAVE_TIMEOUT_MS)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => {
            controller.abort();
            Err(VaultSaveError::Failed(
                "Saving timed out. Your changes are still in this browser.".into(),
            ))
        }
    }
}

async fn upload_current(
    mut session: Signal<VaultSession>,
    mode: SaveMode,
    signal: web_sys::AbortSignal,
) -> Result<(), VaultSaveError> {
    let failed = VaultSaveError::Failed;
    let (file_id, file_name, expected, revision, bytes) = {
        let session = session.peek();
        let Some(vault) = session.vault.as_ref() else {
            return Ok(());
        };
        (
            vault.file_id.clone(),
            vault.file_name.clone(),
            vault.checksum.clone(),
            vault.revision(),
            vault::encrypt(&vault.db, &vault.master_password).map_err(failed)?,
        )
    };
    let path = match mode {
        SaveMode::Checked => format!("/files/{file_id}/content?expected_checksum={expected}"),
        SaveMode::Overwrite => format!("/files/{file_id}/content"),
    };
    let response = api::post(&path)
        .abort_signal(Some(&signal))
        .body(file_form(&bytes, &file_name, None).map_err(failed)?)
        .map_err(|e| failed(e.to_string()))?
        .send()
        .await
        .map_err(|_| failed("The server could not be reached.".to_string()))?;
    match response.status() {
        409 => return Err(VaultSaveError::Conflict),
        404 => {
            return Err(failed(
                "The vault file no longer exists. Save it as a copy to keep your changes."
                    .to_string(),
            ))
        }
        _ if !response.ok() => return Err(failed(api::error_text(response).await)),
        _ => {}
    }

    let mut session = session.write();
    if let Some(vault) = session
        .vault
        .as_mut()
        .filter(|vault| vault.file_id == file_id)
    {
        vault.mark_saved(revision, vault::sha256_hex(&bytes));
    }
    Ok(())
}

/// Write the open vault to a new file next to the original and go on with that
/// one.
pub async fn save_copy(mut session: Signal<VaultSession>) -> Result<(), String> {
    let (file_id, file_name, revision, bytes) = {
        let session = session.peek();
        let vault = session.vault.as_ref().ok_or("No vault is open.")?;
        (
            vault.file_id.clone(),
            vault.file_name.clone(),
            vault.revision(),
            vault::encrypt(&vault.db, &vault.master_password)?,
        )
    };
    let parent_id = match api::get(&format!("/files/{file_id}")).send().await {
        Ok(response) if response.ok() => response
            .json::<FileResponse>()
            .await
            .ok()
            .and_then(|file| file.parent_id),
        _ => None,
    };
    let stem = file_name.strip_suffix(".kdbx").unwrap_or(&file_name);
    let stamp = chrono::Local::now().format("%Y-%m-%d %H.%M.%S");
    let name = format!("{stem} (copy {stamp}).kdbx");
    let file = upload_new(&name, &bytes, parent_id.as_deref()).await?;
    let _ = add_recent(&file.id, &file.name, None).await;

    let mut session = session.write();
    if let Some(vault) = session.vault.as_mut() {
        vault.file_id = file.id;
        vault.file_name = file.name;
        vault.mark_saved(revision, vault::sha256_hex(&bytes));
    }
    session.save_error = None;
    Ok(())
}

/// Hide the vault before any network wait. Sign-out needs the current
/// credentials until the bounded save finishes. Idle locking runs at the root.
pub async fn lock_and_save(mut session: Signal<VaultSession>) {
    session.write().lock();
    let _ = save(session, SaveMode::Checked).await;
}

// ── App-wide guard ────────────────────────────────────────────────────────

struct UnloadGuard(Closure<dyn FnMut(web_sys::Event)>);

impl Drop for UnloadGuard {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "beforeunload",
                self.0.as_ref().unchecked_ref(),
            );
        }
    }
}

/// Lock the vault when it is idle or its owner signs out, and warn before the
/// page closes with unsaved changes. Mounted once at the app root, because the
/// vault stays unlocked while other pages are open.
pub fn use_vault_guard(mut session: Signal<VaultSession>, auth: Signal<AuthState>) {
    use_future(move || async move {
        loop {
            TimeoutFuture::new(15_000).await;
            let idle = {
                let session = session.peek();
                session.is_stale(chrono::Duration::minutes(IDLE_LOCK_MINUTES))
            };
            if idle {
                lock_and_save(session).await;
            }
        }
    });

    use_effect(move || {
        let user = {
            let auth = auth.read();
            if auth.loading {
                return;
            }
            auth.user.as_ref().map(|user| user.id.clone())
        };
        let owner = session.peek().owner.clone();
        if session.peek().vault.is_none() || owner == user {
            return;
        }
        match user {
            // The same person may sign in again and get unsaved changes back.
            None => session.write().lock(),
            Some(_) => session.write().clear(),
        }
    });

    use_hook(move || {
        let listener = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            if session.peek().is_dirty() {
                event.prevent_default();
            }
        });
        if let Some(window) = web_sys::window() {
            let _ = window.add_event_listener_with_callback(
                "beforeunload",
                listener.as_ref().unchecked_ref(),
            );
        }
        Rc::new(UnloadGuard(listener))
    });
}

// ── Recently opened vaults ────────────────────────────────────────────────

pub async fn list_recent() -> Result<Vec<RecentVaultEntry>, String> {
    let response = api::get("/vault-recents")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    response.json().await.map_err(|e| e.to_string())
}

pub async fn add_recent(
    file_id: &str,
    file_name: &str,
    folder_path: Option<String>,
) -> Result<(), String> {
    let response = api::post("/vault-recents")
        .json(&AddRecentVaultRequest {
            file_id: file_id.to_string(),
            file_name: file_name.to_string(),
            folder_path,
        })
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    Ok(())
}

pub async fn remove_recent(file_id: &str) -> Result<(), String> {
    let response = api::delete(&format!("/vault-recents/{file_id}"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    Ok(())
}
