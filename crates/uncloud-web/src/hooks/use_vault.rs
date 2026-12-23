//! Loading, saving and locking the password vault, plus the list of recently
//! opened vaults.

use std::rc::Rc;

use dioxus::prelude::*;
use futures::future::{select, AbortHandle, Abortable, Either};
use gloo_timers::future::TimeoutFuture;
use uncloud_common::{AddRecentVaultRequest, FileResponse, RecentVaultEntry};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;

use crate::hooks::api;
use crate::state::{AuthState, VaultSaveError, VaultSession, VaultState};
use crate::vault;

/// How long an unlocked vault may sit unused before it is locked.
const IDLE_LOCK_MINUTES: i64 = 5;
/// Total grace period before continuing account sign-out, regardless of size.
const SIGN_OUT_SAVE_MS: u32 = 5_000;
/// How long the server may take to answer, on top of the time for sending.
const RESPONSE_TIMEOUT_MS: u32 = 15_000;
/// Slowest connection (about 0.5 Mbit/s) a save still has to work on. Browsers
/// do not report upload progress to `fetch`, so the limit goes by size.
const SLOWEST_UPLOAD_BYTES_PER_MS: usize = 64;

fn save_timeout_ms(size: usize) -> u32 {
    let sending = u32::try_from(size / SLOWEST_UPLOAD_BYTES_PER_MS).unwrap_or(u32::MAX);
    // Browsers keep timer delays in a signed 32-bit number.
    RESPONSE_TIMEOUT_MS
        .saturating_add(sending)
        .min(i32::MAX as u32)
}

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
    if session.peek().active_save.is_some() {
        while session.peek().active_save.is_some() {
            TimeoutFuture::new(100).await;
        }
        if let Some(error) = session.peek().save_error.clone() {
            return Err(error);
        }
    }
    if !session.peek().is_dirty() {
        return Ok(());
    }
    let (handle, registration) = AbortHandle::new_pair();
    {
        let mut session = session.write();
        session.active_save = Some(handle);
        session.save_error = None;
    }
    let upload = async {
        let_page_paint().await;
        upload_current(session, mode).await
    };
    // Sign-out already recorded the failure on cancellation. A late task
    // must not write into a session that may now belong to another user.
    let result = Abortable::new(upload, registration)
        .await
        .map_err(|_| sign_out_timeout())?;
    let mut session = session.write();
    session.active_save = None;
    session.save_error = result.clone().err();
    if session.locked && !session.is_dirty() {
        session.clear();
    }
    result
}

// Dropping the Rust future alone does not stop a browser fetch.
struct AbortOnDrop(web_sys::AbortController);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Abort a request both on its own timeout and on cancellation by sign-out.
async fn with_timeout<T, F: std::future::Future<Output = T>>(
    timeout_ms: u32,
    request: impl FnOnce(web_sys::AbortSignal) -> F,
) -> Option<T> {
    let controller = AbortOnDrop(web_sys::AbortController::new().ok()?);
    let request = request(controller.0.signal());
    match select(Box::pin(request), TimeoutFuture::new(timeout_ms)).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

/// Look whether an earlier upload arrived although its answer did not.
async fn adopt_own_upload(mut session: Signal<VaultSession>) -> bool {
    let file_id = match session.peek().vault.as_ref() {
        Some(vault) if vault.has_unconfirmed() => vault.file_id.clone(),
        _ => return false,
    };
    let path = format!("/files/{file_id}");
    let stored = with_timeout(RESPONSE_TIMEOUT_MS, |signal| async move {
        let response = api::get(&path)
            .abort_signal(Some(&signal))
            .send()
            .await
            .ok()?;
        response.json::<FileResponse>().await.ok()?.checksum_sha256
    })
    .await
    .flatten();
    let Some(stored) = stored else { return false };
    session
        .write()
        .vault
        .as_mut()
        .filter(|vault| vault.file_id == file_id)
        .is_some_and(|vault| vault.adopt_upload(&stored))
}

async fn upload_current(
    session: Signal<VaultSession>,
    mode: SaveMode,
) -> Result<(), VaultSaveError> {
    if adopt_own_upload(session).await && !session.peek().is_dirty() {
        return Ok(());
    }
    match replace_stored(session, mode).await {
        // An aborted upload can still reach the file after the first look.
        Err(VaultSaveError::Conflict) if adopt_own_upload(session).await => {}
        result => return result,
    }
    if !session.peek().is_dirty() {
        return Ok(());
    }
    replace_stored(session, mode).await
}

async fn replace_stored(
    mut session: Signal<VaultSession>,
    mode: SaveMode,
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
    let form = file_form(&bytes, &file_name, None).map_err(failed)?;
    let checksum = vault::sha256_hex(&bytes);
    if let Some(vault) = session.write().vault.as_mut() {
        vault.upload_started(revision, checksum.clone());
    }

    with_timeout(save_timeout_ms(bytes.len()), |signal| async move {
        let response = api::post(&path)
            .abort_signal(Some(&signal))
            .body(form)
            .map_err(|e| failed(e.to_string()))?
            .send()
            .await
            .map_err(|_| failed("The server could not be reached.".to_string()))?;
        match response.status() {
            409 => Err(VaultSaveError::Conflict),
            404 => Err(failed(
                "The vault file no longer exists. Save it as a copy to keep your changes."
                    .to_string(),
            )),
            _ if !response.ok() => Err(failed(api::error_text(response).await)),
            _ => Ok(()),
        }
    })
    .await
    .unwrap_or_else(|| {
        Err(failed(
            "Saving timed out. Your changes are still in this browser.".into(),
        ))
    })?;

    let mut session = session.write();
    if let Some(vault) = session
        .vault
        .as_mut()
        .filter(|vault| vault.file_id == file_id)
    {
        vault.mark_saved(revision, checksum);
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

fn sign_out_timeout() -> VaultSaveError {
    VaultSaveError::Failed(
        "Saving timed out during sign-out. Your changes are still in this tab.".into(),
    )
}

/// Bound the entire operation, including joining another save, checking an
/// unconfirmed upload and any retry. Keep the locked vault for recovery.
pub async fn lock_for_sign_out(mut session: Signal<VaultSession>) {
    let save = Box::pin(lock_and_save(session));
    if let Either::Right((_, pending)) = select(save, TimeoutFuture::new(SIGN_OUT_SAVE_MS)).await {
        drop(pending);
        let mut session = session.write();
        if let Some(handle) = session.active_save.take() {
            handle.abort();
        }
        if session.is_dirty() {
            session.save_error = Some(sign_out_timeout());
        }
    }
}

async fn lock_and_save(mut session: Signal<VaultSession>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_vaults_get_more_time_to_upload() {
        assert_eq!(save_timeout_ms(2_000), 15_031);
        assert_eq!(save_timeout_ms(6_400_000), 115_000);
        assert_eq!(save_timeout_ms(usize::MAX), i32::MAX as u32);
    }
}
