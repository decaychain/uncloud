use std::collections::HashMap;

use crate::components::icons::{
    IconChevronLeft, IconChevronRight, IconFingerprint, IconFolder, IconLock, IconLockOpen,
    IconShield, IconX,
};
use crate::hooks::use_vault::{self, SaveMode};
use crate::hooks::{biometric, clipboard, use_files};
use crate::state::{AuthState, VaultOpenTarget, VaultSaveError, VaultSession, VaultState};
use crate::vault::{self, CustomField, Deletion, EntryFilter, EntryForm, GroupView, TotpConfig};
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use keepass::db::{EntryId, GroupId};
use keepass::Database;
use uncloud_common::{FileResponse, FolderResponse, RecentVaultEntry};

fn now_unix_secs() -> u64 {
    (js_sys::Date::now() / 1000.0).floor() as u64
}

/// Change the open vault and mark it unsaved.
fn edit_vault<T>(
    mut session: Signal<VaultSession>,
    edit: impl FnOnce(&mut Database) -> Result<T, String>,
) -> Result<T, String> {
    let mut session = session.write();
    let vault = session
        .vault
        .as_mut()
        .ok_or_else(|| "The vault is locked.".to_string())?;
    let value = edit(&mut vault.db)?;
    vault.mark_changed();
    Ok(value)
}

/// Put the vault on top of the recent list. The page that asks for this is
/// about to go away, so the request must not belong to it.
fn remember_vault(vault: &VaultState, folder_path: Option<String>) {
    let (id, name) = (vault.file_id.clone(), vault.file_name.clone());
    dioxus::core::spawn_forever(async move {
        let _ = use_vault::add_recent(&id, &name, folder_path).await;
    });
}

// ── Biometric enrolment prompt state ──────────────────────────────────────

/// Set when a manual unlock succeeds and the user is a candidate for
/// biometric enrolment. PasswordsPage shows `BiometricEnrolPrompt` when
/// this is `Some`.
#[derive(Clone)]
struct EnrolPromptState {
    user_id: String,
    vault_id: String,
    vault_name: String,
    master_password: String,
}

/// localStorage key for the per-vault "user said no" flag. Format
/// `uncloud:bio-skip:{user_id}.{vault_id}` so it never collides across
/// accounts on the same device.
fn skip_flag_key(user_id: &str, vault_id: &str) -> String {
    format!("uncloud:bio-skip:{user_id}.{vault_id}")
}

fn skip_flag_get(user_id: &str, vault_id: &str) -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|s| s.get_item(&skip_flag_key(user_id, vault_id)).ok().flatten())
        .is_some()
}

fn skip_flag_set(user_id: &str, vault_id: &str) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.set_item(&skip_flag_key(user_id, vault_id), "1");
    }
}

fn skip_flag_clear(user_id: &str, vault_id: &str) {
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let _ = s.remove_item(&skip_flag_key(user_id, vault_id));
    }
}

// ── Top-level page ─────────────────────────────────────────────────────────

#[component]
pub fn PasswordsPage() -> Element {
    let session = use_context::<Signal<VaultSession>>();
    let is_open = use_memo(move || session.read().is_open());
    let has_unsaved = use_memo(move || session.read().vault.is_some() && !session.read().is_open());
    let pending_enrol: Signal<Option<EnrolPromptState>> = use_signal(|| None);
    let enrolled_map: Signal<HashMap<String, bool>> = use_signal(HashMap::new);

    if is_open() {
        return rsx! {
            VaultBrowser {}
            if pending_enrol().is_some() {
                BiometricEnrolPrompt { state: pending_enrol, enrolled_map }
            }
        };
    }

    rsx! {
        div { class: "max-w-lg mx-auto mt-2 sm:mt-8",
            div { class: "card bg-base-100 shadow-xl",
                div { class: "card-body p-4 sm:p-8",
                    h2 { class: "card-title text-2xl mb-2", "Password Vault" }
                    if has_unsaved() {
                        UnsavedVault {}
                    } else {
                        VaultPicker { pending_enrol, enrolled_map }
                    }
                }
            }
        }
    }
}

/// Shown after the vault was locked while its changes could not be saved.
#[component]
fn UnsavedVault() -> Element {
    let mut session = use_context::<Signal<VaultSession>>();
    let mut password = use_signal(String::new);
    let mut wrong = use_signal(|| false);
    let mut confirm_discard = use_signal(|| false);

    let (file_name, reason) = {
        let session = session.read();
        (
            session
                .vault
                .as_ref()
                .map(|vault| vault.file_name.clone())
                .unwrap_or_default(),
            match &session.save_error {
                Some(VaultSaveError::Conflict) => {
                    "The file was changed somewhere else in the meantime.".to_string()
                }
                Some(VaultSaveError::Failed(message)) => message.clone(),
                None => String::new(),
            },
        )
    };
    let mut unlock = move || {
        let matches = session
            .peek()
            .vault
            .as_ref()
            .is_some_and(|vault| vault.master_password == password());
        if matches {
            session.write().unlock();
        } else {
            wrong.set(true);
        }
    };

    rsx! {
        div { class: "flex items-center gap-2",
            IconLock { class: "w-5 h-5 shrink-0".to_string() }
            span { class: "font-medium truncate", "{file_name}" }
        }
        div { class: "alert alert-warning text-sm",
            div {
                p { "This vault is locked, but its last changes are not saved yet. {reason}" }
                p { "Enter the master password to go on." }
            }
        }
        if wrong() {
            div { class: "alert alert-error text-sm", "Wrong master password." }
        }
        input {
            class: "input input-bordered w-full",
            r#type: "password",
            autocomplete: "off",
            placeholder: "Master password",
            value: "{password}",
            oninput: move |e| {
                password.set(e.value());
                wrong.set(false);
            },
            onkeydown: move |e| {
                if e.key() == Key::Enter {
                    unlock();
                }
            },
        }
        button {
            class: "btn btn-primary w-full",
            disabled: password().is_empty(),
            onclick: move |_| unlock(),
            "Unlock"
        }
        button {
            class: "btn btn-ghost btn-sm w-full text-error",
            onclick: move |_| confirm_discard.set(true),
            "Discard the changes"
        }
        if confirm_discard() {
            ConfirmDialog {
                title: "Discard changes?",
                text: "The unsaved changes to \"{file_name}\" are lost for good.",
                confirm: "Discard",
                on_confirm: move |_| session.write().clear(),
                on_close: move |_| confirm_discard.set(false),
            }
        }
    }
}

#[component]
fn ConfirmDialog(
    title: String,
    text: String,
    confirm: String,
    on_confirm: EventHandler<()>,
    on_close: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box",
                h3 { class: "font-bold text-lg mb-2", "{title}" }
                p { class: "text-base-content/70 break-words", "{text}" }
                div { class: "modal-action",
                    button { class: "btn", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-error",
                        onclick: move |_| {
                            on_confirm.call(());
                            on_close.call(());
                        },
                        "{confirm}"
                    }
                }
            }
            div { class: "modal-backdrop", onclick: move |_| on_close.call(()) }
        }
    }
}

// ── Vault picker (recent vaults, open, create) ─────────────────────────────

#[component]
fn VaultPicker(
    pending_enrol: Signal<Option<EnrolPromptState>>,
    enrolled_map: Signal<HashMap<String, bool>>,
) -> Element {
    let session = use_context::<Signal<VaultSession>>();
    let auth_state = use_context::<Signal<AuthState>>();
    let mut open_target = use_context::<Signal<VaultOpenTarget>>();
    let mut enrolled_map = enrolled_map;
    let mut recents: Signal<Option<Vec<RecentVaultEntry>>> = use_signal(|| None);
    let mut load_error: Signal<Option<String>> = use_signal(|| None);
    let mut show_file_picker = use_signal(|| false);
    let mut show_new_vault = use_signal(|| false);

    let reload = move || async move {
        match use_vault::list_recent().await {
            Ok(list) => {
                recents.set(Some(list));
                load_error.set(None);
            }
            Err(e) => {
                recents.set(Some(Vec::new()));
                load_error.set(Some(e));
            }
        }
    };

    use_future(move || async move {
        // Opening a vault in the file browser leads here.
        let target = open_target.peek().clone();
        if let (Some(id), Some(name)) = (target.file_id, target.file_name) {
            open_target.set(VaultOpenTarget::default());
            let _ = use_vault::add_recent(&id, &name, None).await;
        }
        reload().await;
    });

    // Always empty outside Android, where fingerprint unlock is available.
    use_effect(move || {
        let list = recents().unwrap_or_default();
        let user_id = auth_state().user.as_ref().map(|u| u.id.clone());
        spawn(async move {
            let Some(uid) = user_id else { return };
            let mut next = HashMap::with_capacity(list.len());
            for entry in &list {
                let enrolled = biometric::is_enrolled(&uid, &entry.file_id).await;
                next.insert(entry.file_id.clone(), enrolled);
            }
            enrolled_map.set(next);
        });
    });

    let user_id = auth_state()
        .user
        .as_ref()
        .map(|u| u.id.clone())
        .unwrap_or_default();
    let Some(list) = recents() else {
        return rsx! {
            div { class: "flex items-center justify-center py-8",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    };

    rsx! {
        if let Some(error) = load_error() {
            div { class: "alert alert-error text-sm", "The recent vaults could not be loaded. {error}" }
        } else if list.is_empty() {
            p { class: "text-base-content/70 mb-4",
                "No recent vaults. Open a .kdbx file from the file browser or create a new vault."
            }
        } else {
            p { class: "text-base-content/70 mb-2", "Recent vaults:" }
            for entry in list {
                VaultUnlockCard {
                    key: "{entry.file_id}",
                    file_id: entry.file_id.clone(),
                    file_name: entry.file_name.clone(),
                    folder_path: entry.folder_path.clone(),
                    user_id: user_id.clone(),
                    session,
                    pending_enrol,
                    enrolled_map,
                    on_removed: move |_| { spawn(reload()); },
                }
            }
            div { class: "divider", "OR" }
        }

        div { class: "flex flex-col gap-2",
            button {
                class: "btn btn-outline w-full",
                onclick: move |_| show_file_picker.set(true),
                "Open Vault from Folder..."
            }
            button {
                class: "btn btn-primary w-full",
                onclick: move |_| show_new_vault.set(true),
                "Create New Vault"
            }
        }

        if show_file_picker() {
            VaultFilePicker {
                on_select: move |file: KdbxFile| {
                    show_file_picker.set(false);
                    spawn(async move {
                        if let Err(e) = use_vault::add_recent(&file.id, &file.name, file.folder_path).await {
                            load_error.set(Some(e));
                            return;
                        }
                        reload().await;
                    });
                },
                on_close: move |_| show_file_picker.set(false),
            }
        }
        if show_new_vault() {
            NewVaultModal { on_close: move |_| show_new_vault.set(false) }
        }
    }
}

// ── Vault file picker (browse folders for .kdbx files) ─────────────────────

#[derive(Clone)]
struct KdbxFile {
    id: String,
    name: String,
    folder_path: Option<String>,
}

#[component]
fn VaultFilePicker(on_select: EventHandler<KdbxFile>, on_close: EventHandler<()>) -> Element {
    let mut current_parent: Signal<Option<String>> = use_signal(|| None);
    let mut folders: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut kdbx_files: Signal<Vec<FileResponse>> = use_signal(Vec::new);
    let mut breadcrumb: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| false);

    // Load contents whenever current_parent changes
    use_effect(move || {
        let parent = current_parent();
        spawn(async move {
            loading.set(true);
            if let Ok(flds) = use_files::list_folders(parent.as_deref()).await {
                folders.set(flds);
            }
            if let Ok(files) = use_files::list_files(parent.as_deref()).await {
                let kdbx: Vec<FileResponse> = files
                    .into_iter()
                    .filter(|f| vault::is_vault_file(&f.name))
                    .collect();
                kdbx_files.set(kdbx);
            }
            match &parent {
                Some(pid) => {
                    if let Ok(crumbs) = use_files::get_breadcrumb(pid).await {
                        breadcrumb.set(crumbs);
                    }
                }
                None => breadcrumb.set(Vec::new()),
            }
            loading.set(false);
        });
    });

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-3", "Open Vault File" }

                // Breadcrumb
                div { class: "text-sm breadcrumbs px-0 mb-1",
                    ul {
                        li {
                            a {
                                class: "cursor-pointer",
                                onclick: move |_| current_parent.set(None),
                                "Files"
                            }
                        }
                        for folder in breadcrumb() {
                            {
                                let id = folder.id.clone();
                                rsx! {
                                    li {
                                        a {
                                            class: "cursor-pointer",
                                            onclick: move |_| current_parent.set(Some(id.clone())),
                                            "{folder.name}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "min-h-40 border border-base-300 rounded-box overflow-y-auto max-h-72",
                    if loading() {
                        div { class: "flex justify-center items-center h-28",
                            span { class: "loading loading-spinner loading-md" }
                        }
                    } else if folders().is_empty() && kdbx_files().is_empty() {
                        div { class: "flex justify-center items-center h-28 text-base-content/40 text-sm",
                            "No folders or .kdbx files here"
                        }
                    } else {
                        ul { class: "menu menu-sm p-1",
                            // Folders
                            for folder in folders() {
                                {
                                    let id = folder.id.clone();
                                    rsx! {
                                        li {
                                            a {
                                                onclick: move |_| current_parent.set(Some(id.clone())),
                                                IconFolder { class: "w-4 h-4".to_string() }
                                                span { "{folder.name}" }
                                                IconChevronRight { class: "w-4 h-4 ml-auto opacity-40".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                            // .kdbx files
                            for file in kdbx_files() {
                                {
                                    let fid = file.id.clone();
                                    let fname = file.name.clone();
                                    let fpath = breadcrumb().iter().map(|f| f.name.clone()).collect::<Vec<_>>().join("/");
                                    let folder_path = if fpath.is_empty() { None } else { Some(fpath) };
                                    rsx! {
                                        li {
                                            a {
                                                onclick: move |_| {
                                                    on_select.call(KdbxFile {
                                                        id: fid.clone(),
                                                        name: fname.clone(),
                                                        folder_path: folder_path.clone(),
                                                    });
                                                },
                                                IconLock { class: "w-4 h-4".to_string() }
                                                span { class: "font-medium", "{file.name}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "modal-action",
                    button {
                        class: "btn",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                }
            }
            div { class: "modal-backdrop", onclick: move |_| on_close.call(()) }
        }
    }
}

// ── New vault modal (with folder picker) ───────────────────────────────────

#[component]
fn NewVaultModal(on_close: EventHandler<()>) -> Element {
    let mut session = use_context::<Signal<VaultSession>>();
    let auth_state = use_context::<Signal<AuthState>>();
    let mut name = use_signal(|| "passwords.kdbx".to_string());
    let mut password = use_signal(String::new);
    let mut confirm = use_signal(String::new);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut creating = use_signal(|| false);

    // Folder picker state
    let mut selected_folder: Signal<Option<String>> = use_signal(|| None);
    let mut selected_path: Signal<Option<String>> = use_signal(|| None);
    let mut picker_parent: Signal<Option<String>> = use_signal(|| None);
    let mut picker_folders: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut picker_breadcrumb: Signal<Vec<FolderResponse>> = use_signal(Vec::new);
    let mut picker_loading = use_signal(|| false);
    let mut show_folder_picker = use_signal(|| false);

    // Load folders for the picker
    use_effect(move || {
        if !show_folder_picker() {
            return;
        }
        let parent = picker_parent();
        spawn(async move {
            picker_loading.set(true);
            if let Ok(flds) = use_files::list_folders(parent.as_deref()).await {
                picker_folders.set(flds);
            }
            match &parent {
                Some(pid) => {
                    if let Ok(crumbs) = use_files::get_breadcrumb(pid).await {
                        picker_breadcrumb.set(crumbs);
                    }
                }
                None => picker_breadcrumb.set(Vec::new()),
            }
            picker_loading.set(false);
        });
    });

    let folder_label = selected_path().unwrap_or_else(|| "Root (Files)".to_string());
    let mismatch = !confirm().is_empty() && password() != confirm();

    let on_create = move |_| {
        let mut file_name = name().trim().to_string();
        if file_name.is_empty() {
            error.set(Some("Enter a file name.".to_string()));
            return;
        }
        if !vault::is_vault_file(&file_name) {
            file_name.push_str(".kdbx");
        }
        creating.set(true);
        error.set(None);
        let master_password = password();
        let folder = selected_folder();
        let folder_path = selected_path();
        let owner = auth_state.peek().user.as_ref().map(|u| u.id.clone());
        spawn(async move {
            match use_vault::create(file_name, master_password, folder).await {
                Ok(vault) => {
                    remember_vault(&vault, folder_path);
                    on_close.call(());
                    session.write().open(vault, owner);
                }
                Err(e) => {
                    creating.set(false);
                    error.set(Some(e));
                }
            }
        });
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box",
                h3 { class: "font-bold text-lg mb-4", "Create New Vault" }

                if let Some(err) = error() {
                    div { class: "alert alert-error mb-3 text-sm", "{err}" }
                }

                div { class: "form-control mb-3",
                    label { class: "label", span { class: "label-text", "File name" } }
                    input {
                        class: "input input-bordered w-full",
                        r#type: "text",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                    }
                }

                div { class: "form-control mb-3",
                    label { class: "label", span { class: "label-text", "Location" } }
                    div { class: "flex items-center gap-2",
                        span { class: "text-sm flex-1 truncate flex items-center gap-1",
                            IconFolder { class: "w-4 h-4 inline-block".to_string() }
                            "{folder_label}"
                        }
                        button {
                            class: "btn btn-outline btn-sm",
                            onclick: move |_| {
                                picker_parent.set(selected_folder());
                                show_folder_picker.set(true);
                            },
                            "Browse..."
                        }
                    }
                }

                // Inline folder picker
                if show_folder_picker() {
                    div { class: "border border-base-300 rounded-box mb-3",
                        // Breadcrumb
                        div { class: "text-xs breadcrumbs px-2 pt-1",
                            ul {
                                li {
                                    a {
                                        class: "cursor-pointer",
                                        onclick: move |_| picker_parent.set(None),
                                        "Files"
                                    }
                                }
                                for folder in picker_breadcrumb() {
                                    {
                                        let id = folder.id.clone();
                                        rsx! {
                                            li {
                                                a {
                                                    class: "cursor-pointer",
                                                    onclick: move |_| picker_parent.set(Some(id.clone())),
                                                    "{folder.name}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "overflow-y-auto max-h-40",
                            if picker_loading() {
                                div { class: "flex justify-center items-center h-16",
                                    span { class: "loading loading-spinner loading-sm" }
                                }
                            } else if picker_folders().is_empty() {
                                div { class: "flex justify-center items-center h-16 text-base-content/40 text-xs",
                                    "No subfolders"
                                }
                            } else {
                                ul { class: "menu menu-xs p-1",
                                    for folder in picker_folders() {
                                        {
                                            let id = folder.id.clone();
                                            rsx! {
                                                li {
                                                    a {
                                                        onclick: move |_| picker_parent.set(Some(id.clone())),
                                                        IconFolder { class: "w-4 h-4".to_string() }
                                                        span { "{folder.name}" }
                                                        IconChevronRight { class: "w-4 h-4 ml-auto opacity-40".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex justify-end gap-2 p-2 border-t border-base-300",
                            button {
                                class: "btn btn-ghost btn-xs",
                                onclick: move |_| show_folder_picker.set(false),
                                "Cancel"
                            }
                            button {
                                class: "btn btn-primary btn-xs",
                                disabled: picker_loading(),
                                onclick: move |_| {
                                    let path = picker_breadcrumb()
                                        .iter()
                                        .map(|f| f.name.clone())
                                        .collect::<Vec<_>>()
                                        .join("/");
                                    selected_path.set((!path.is_empty()).then_some(path));
                                    selected_folder.set(picker_parent());
                                    show_folder_picker.set(false);
                                },
                                "Select This Folder"
                            }
                        }
                    }
                }

                div { class: "form-control mb-3",
                    label { class: "label", span { class: "label-text", "Master password" } }
                    input {
                        class: "input input-bordered w-full",
                        r#type: "password",
                        placeholder: "Enter master password",
                        autocomplete: "new-password",
                        value: "{password}",
                        oninput: move |e| password.set(e.value()),
                    }
                }
                div { class: "form-control mb-3",
                    label { class: "label", span { class: "label-text", "Confirm password" } }
                    input {
                        class: "input input-bordered w-full",
                        r#type: "password",
                        placeholder: "Confirm master password",
                        autocomplete: "new-password",
                        value: "{confirm}",
                        oninput: move |e| confirm.set(e.value()),
                    }
                    if mismatch {
                        span { class: "label-text-alt text-error mt-1", "The passwords do not match." }
                    }
                }
                p { class: "text-xs text-base-content/60",
                    "The master password cannot be recovered. Without it, the vault cannot be opened."
                }

                div { class: "modal-action",
                    button {
                        class: "btn",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        class: "btn btn-primary",
                        disabled: creating() || password().is_empty() || password() != confirm(),
                        onclick: on_create,
                        if creating() {
                            span { class: "loading loading-spinner loading-xs" }
                        }
                        "Create"
                    }
                }
            }
            div { class: "modal-backdrop", onclick: move |_| on_close.call(()) }
        }
    }
}

// ── Unlock card for a single vault file ────────────────────────────────────

#[component]
fn VaultUnlockCard(
    file_id: String,
    file_name: String,
    folder_path: Option<String>,
    user_id: String,
    session: Signal<VaultSession>,
    pending_enrol: Signal<Option<EnrolPromptState>>,
    enrolled_map: Signal<HashMap<String, bool>>,
    on_removed: EventHandler<()>,
) -> Element {
    let mut session = session;
    let mut pending_enrol = pending_enrol;
    let mut enrolled_map = enrolled_map;
    let mut password = use_signal(String::new);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut unlocking = use_signal(|| false);
    let vault_ref = use_signal(|| (file_id.clone(), file_name.clone(), user_id.clone()));
    let bio_enrolled = enrolled_map().get(&file_id).copied().unwrap_or(false);

    let finish_unlock = move |secret: String, by_fingerprint: bool| async move {
        let (file_id, file_name, user_id) = vault_ref();
        match use_vault::open(file_id.clone(), file_name.clone(), secret.clone()).await {
            Ok(vault) => {
                if !by_fingerprint
                    && !skip_flag_get(&user_id, &file_id)
                    && !biometric::is_enrolled(&user_id, &file_id).await
                    && biometric::status().await.available
                {
                    pending_enrol.set(Some(EnrolPromptState {
                        user_id: user_id.clone(),
                        vault_id: file_id,
                        vault_name: file_name,
                        master_password: secret,
                    }));
                }
                remember_vault(&vault, None);
                session.write().open(vault, Some(user_id));
            }
            Err(e) => {
                error.set(Some(e));
                unlocking.set(false);
            }
        }
    };

    let mut unlock_with_password = move || {
        if password.peek().is_empty() || unlocking() {
            return;
        }
        unlocking.set(true);
        error.set(None);
        let secret = password();
        spawn(finish_unlock(secret, false));
    };

    let unlock_with_fingerprint = move |_| {
        unlocking.set(true);
        error.set(None);
        spawn(async move {
            let (file_id, _, user_id) = vault_ref();
            match biometric::unlock(&user_id, &file_id).await {
                Ok(secret) => finish_unlock(secret, true).await,
                Err(e) => {
                    unlocking.set(false);
                    if e == "biometric_invalidated" {
                        error.set(Some(
                            "The fingerprints on this device changed. Enter the master password to set up fingerprint unlock again.".into(),
                        ));
                        // The plugin has dropped the stored password already.
                        enrolled_map.write().insert(file_id, false);
                    } else if !e.contains("error 13") && !e.contains("error 10") {
                        // Codes 10 and 13 mean the user cancelled.
                        error.set(Some(format!("Fingerprint unlock failed: {e}")));
                    }
                }
            }
        });
    };

    rsx! {
        div { class: "card bg-base-200 mb-1",
            div { class: "card-body p-4",
                div { class: "flex items-center gap-2 mb-2",
                    IconLock { class: "w-5 h-5 shrink-0".to_string() }
                    div { class: "flex flex-col min-w-0 flex-1",
                        span { class: "font-medium truncate", "{file_name}" }
                        if let Some(path) = folder_path {
                            span { class: "text-xs text-base-content/50 truncate", "{path}" }
                        }
                    }
                    if bio_enrolled {
                        button {
                            class: "btn btn-ghost btn-sm btn-square text-primary",
                            title: "Forget fingerprint for this vault",
                            "aria-label": "Forget fingerprint for this vault",
                            onclick: move |_| {
                                spawn(async move {
                                    let (file_id, _, user_id) = vault_ref();
                                    match biometric::clear(&user_id, &file_id).await {
                                        Ok(()) => {
                                            skip_flag_clear(&user_id, &file_id);
                                            enrolled_map.write().insert(file_id, false);
                                        }
                                        Err(e) => error.set(Some(e)),
                                    }
                                });
                            },
                            IconFingerprint { class: "w-4 h-4".to_string() }
                        }
                    }
                    button {
                        class: "btn btn-ghost btn-sm btn-square text-base-content/50",
                        title: "Remove from recent list",
                        "aria-label": "Remove from recent list",
                        onclick: move |_| {
                            spawn(async move {
                                match use_vault::remove_recent(&vault_ref().0).await {
                                    Ok(()) => on_removed.call(()),
                                    Err(e) => error.set(Some(e)),
                                }
                            });
                        },
                        IconX { class: "w-4 h-4".to_string() }
                    }
                }
                if let Some(err) = error() {
                    div { class: "alert alert-error text-sm mb-2", "{err}" }
                }
                div { class: "flex flex-col gap-2",
                    if bio_enrolled {
                        button {
                            class: "btn btn-primary btn-sm w-full gap-2",
                            disabled: unlocking(),
                            onclick: unlock_with_fingerprint,
                            IconFingerprint { class: "w-4 h-4".to_string() }
                            "Unlock with fingerprint"
                        }
                        div { class: "divider text-xs my-0 text-base-content/50",
                            "or use master password"
                        }
                    }
                    input {
                        class: "input input-bordered input-sm w-full",
                        r#type: "password",
                        autocomplete: "off",
                        placeholder: "Master password",
                        "aria-label": "Master password for {file_name}",
                        value: "{password}",
                        disabled: unlocking(),
                        oninput: move |e| password.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter {
                                unlock_with_password();
                            }
                        },
                    }
                    button {
                        class: "btn btn-primary btn-sm w-full",
                        disabled: unlocking() || password().is_empty(),
                        onclick: move |_| unlock_with_password(),
                        if unlocking() {
                            span { class: "loading loading-spinner loading-xs" }
                        } else {
                            "Unlock"
                        }
                    }
                }
            }
        }
    }
}

// ── Biometric enrolment prompt (one-time per vault) ───────────────────────

#[component]
fn BiometricEnrolPrompt(
    state: Signal<Option<EnrolPromptState>>,
    enrolled_map: Signal<HashMap<String, bool>>,
) -> Element {
    let snapshot = state();
    let Some(s) = snapshot else { return rsx! {} };
    let mut state_w = state;
    let mut enrolled_map_w = enrolled_map;
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut working = use_signal(|| false);

    let vault_name = s.vault_name.clone();
    let user_id = s.user_id.clone();
    let vault_id = s.vault_id.clone();
    let secret = s.master_password.clone();

    let user_id_yes = user_id.clone();
    let vault_id_yes = vault_id.clone();
    let user_id_no = user_id.clone();
    let vault_id_no = vault_id.clone();

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-md",
                h3 { class: "font-bold text-lg mb-2", "Enable biometric unlock?" }
                p { class: "text-sm text-base-content/70 mb-3",
                    "Use your fingerprint to unlock "
                    span { class: "font-medium", "{vault_name}" }
                    " on this device. The master password is stored in the device's secure keystore and only released after biometric authentication."
                }
                if let Some(err) = error() {
                    div { class: "alert alert-error text-sm mb-2", "{err}" }
                }
                div { class: "modal-action",
                    button {
                        class: "btn btn-ghost",
                        disabled: working(),
                        onclick: move |_| {
                            skip_flag_set(&user_id_no, &vault_id_no);
                            state_w.set(None);
                        },
                        "Not now"
                    }
                    button {
                        class: "btn btn-primary",
                        disabled: working(),
                        onclick: move |_| {
                            let uid = user_id_yes.clone();
                            let vid = vault_id_yes.clone();
                            let pw = secret.clone();
                            working.set(true);
                            error.set(None);
                            spawn(async move {
                                match biometric::enroll(&uid, &vid, &pw).await {
                                    Ok(()) => {
                                        let mut next = enrolled_map_w();
                                        next.insert(vid.clone(), true);
                                        enrolled_map_w.set(next);
                                        skip_flag_clear(&uid, &vid);
                                        state_w.set(None);
                                    }
                                    Err(e) => {
                                        working.set(false);
                                        error.set(Some(format!("Failed to enable: {e}")));
                                    }
                                }
                            });
                        },
                        if working() {
                            span { class: "loading loading-spinner loading-xs" }
                        } else {
                            "Enable"
                        }
                    }
                }
            }
            div { class: "modal-backdrop" }
        }
    }
}

// ── Vault browser (main UI after unlock) ───────────────────────────────────

/// Something that would close the entry form that is being filled in.
#[derive(Clone, PartialEq)]
enum LeaveForm {
    Select(Option<EntryId>),
    Group(Option<GroupId>),
    CloseForm,
    Lock,
}

#[component]
fn VaultBrowser() -> Element {
    let mut session = use_context::<Signal<VaultSession>>();
    let mut open_target = use_context::<Signal<VaultOpenTarget>>();
    let mut selected_group: Signal<Option<GroupId>> = use_signal(|| None);
    let mut selected_entry: Signal<Option<EntryId>> = use_signal(|| None);
    let mut search_query: Signal<String> = use_signal(String::new);
    let mut editing = use_signal(|| false);
    let mut form_changed = use_signal(|| false);
    let mut show_new_entry = use_signal(|| false);
    let mut show_new_group = use_signal(|| false);
    let mut show_lock_dialog = use_signal(|| false);
    let mut confirm_delete: Signal<Option<EntryId>> = use_signal(|| None);
    let mut pending_leave: Signal<Option<LeaveForm>> = use_signal(|| None);
    let mut action_error: Signal<Option<String>> = use_signal(|| None);

    let groups = use_memo(move || {
        session
            .read()
            .vault
            .as_ref()
            .map(|vault| vault::groups(&vault.db))
            .unwrap_or_default()
    });
    let entries = use_memo(move || {
        let query = search_query();
        let filter = if !query.trim().is_empty() {
            EntryFilter::Search(query)
        } else if let Some(group) = selected_group() {
            EntryFilter::Group(group)
        } else {
            EntryFilter::All
        };
        session
            .read()
            .vault
            .as_ref()
            .map(|vault| vault::entries(&vault.db, &filter))
            .unwrap_or_default()
    });

    let mut leave = move |target: LeaveForm| {
        editing.set(false);
        form_changed.set(false);
        match target {
            LeaveForm::Select(entry) => selected_entry.set(entry),
            LeaveForm::Group(group) => {
                selected_group.set(group);
                selected_entry.set(None);
                search_query.set(String::new());
            }
            LeaveForm::CloseForm => {}
            LeaveForm::Lock => {
                if session.peek().is_dirty() {
                    show_lock_dialog.set(true);
                } else {
                    session.write().lock();
                }
            }
        }
    };
    let mut request_leave = move |target: LeaveForm| {
        // Peeked, because an effect calls this too and must not rerun when
        // `leave` resets these.
        if *editing.peek() && *form_changed.peek() {
            pending_leave.set(Some(target));
        } else {
            leave(target);
        }
    };

    // Another vault was opened in the file browser: this one makes way for it,
    // and the vault picker takes over from there.
    use_effect(move || {
        let Some(wanted) = open_target.read().file_id.clone() else {
            return;
        };
        let is_this_one = session
            .peek()
            .vault
            .as_ref()
            .is_some_and(|vault| vault.file_id == wanted);
        if is_this_one {
            open_target.set(VaultOpenTarget::default());
        } else {
            request_leave(LeaveForm::Lock);
        }
    });
    let mut cancel_lock = move || {
        show_lock_dialog.set(false);
        open_target.set(VaultOpenTarget::default());
    };

    let current = session.read();
    let Some(open_vault) = current.vault.as_ref() else {
        return rsx! {};
    };
    let file_name = open_vault.file_name.clone();
    let dirty = open_vault.is_dirty();
    let converted_from = open_vault.converted_from.clone();
    let saving = current.saving;
    let save_error = current.save_error.clone();
    // The entry may be gone after a deletion.
    let shown_entry = selected_entry().filter(|id| open_vault.db.entry(*id).is_some());
    let deleting = confirm_delete().and_then(|id| {
        let entry = open_vault.db.entry(id)?;
        let title = entry.get_title().unwrap_or("Untitled").to_string();
        Some((id, title, vault::deletion_kind(&open_vault.db, id)))
    });
    drop(current);

    let save = move |mode: SaveMode| {
        action_error.set(None);
        use_vault::save_in_background(session, mode);
    };
    let mut save_checked = save;
    let mut save_overwrite = save;
    let save_copy = move |_| {
        action_error.set(None);
        spawn(async move {
            if let Err(e) = use_vault::save_copy(session).await {
                action_error.set(Some(e));
            }
        });
    };

    let beside_detail = if shown_entry.is_some() {
        "hidden lg:block"
    } else {
        ""
    };
    let group_value = selected_group()
        .and_then(|id| groups().iter().position(|group| group.id == id))
        .map(|index| index.to_string())
        .unwrap_or_default();

    rsx! {
        div { class: "flex flex-col h-full",
            onpointerdown: move |_| session.peek().bump(),
            onkeydown: move |_| session.peek().bump(),
            onwheel: move |_| session.peek().bump(),
            // Toolbar
            div { class: "flex items-center gap-2 mb-4",
                h2 { class: "text-xl font-bold flex-1 min-w-0 flex items-center gap-2",
                    IconLockOpen { class: "w-5 h-5 shrink-0".to_string() }
                    span { class: "truncate", "{file_name}" }
                    if dirty {
                        span { class: "badge badge-warning badge-sm shrink-0", "unsaved" }
                    }
                }
                button {
                    class: "btn btn-primary btn-sm",
                    disabled: saving || !dirty,
                    onclick: move |_| save_checked(SaveMode::Checked),
                    if saving {
                        span { class: "loading loading-spinner loading-xs" }
                    }
                    if dirty || saving { "Save" } else { "Saved" }
                }
                button {
                    class: "btn btn-ghost btn-sm",
                    disabled: saving,
                    onclick: move |_| request_leave(LeaveForm::Lock),
                    "Lock"
                }
            }

            match save_error {
                Some(VaultSaveError::Conflict) => rsx! {
                    div { class: "alert alert-warning mb-3 text-sm flex-col sm:flex-row items-start sm:items-center",
                        div { class: "flex-1",
                            p { class: "font-medium", "The vault file was changed somewhere else since you opened it." }
                            p { "Overwriting replaces those changes, but the replaced file stays in its version history. Your changes are safe here until you decide." }
                        }
                        div { class: "flex gap-2 shrink-0",
                            button { class: "btn btn-sm", disabled: saving, onclick: save_copy, "Save as a copy" }
                            button {
                                class: "btn btn-sm btn-error",
                                disabled: saving,
                                onclick: move |_| save_overwrite(SaveMode::Overwrite),
                                "Overwrite"
                            }
                        }
                    }
                },
                Some(VaultSaveError::Failed(message)) => rsx! {
                    div { class: "alert alert-error mb-3 text-sm flex-col sm:flex-row items-start sm:items-center",
                        span { class: "flex-1", "The vault was not saved. {message}" }
                        button { class: "btn btn-sm", disabled: saving, onclick: save_copy, "Save as a copy" }
                    }
                },
                None => rsx! {},
            }
            if let Some(message) = action_error() {
                div { class: "alert alert-error mb-3 text-sm", "{message}" }
            }
            if let Some(format) = converted_from {
                div { class: "alert alert-info mb-3 text-sm",
                    "This vault uses the older {format} format. Saving converts it to KDBX 4, which needs KeePass 2.35, KeePassXC or a newer app."
                }
            }

            input {
                class: "input input-bordered w-full mb-4 {beside_detail}",
                r#type: "search",
                placeholder: "Search entries...",
                "aria-label": "Search entries",
                value: "{search_query}",
                oninput: move |e| search_query.set(e.value()),
            }

            // Main content: groups sidebar + entry list + entry detail
            div { class: "flex flex-col lg:flex-row gap-4 flex-1 min-h-0",
                // Groups: a list on wide screens, a select on phones
                div { class: "lg:w-48 shrink-0 {beside_detail}",
                    div { class: "hidden lg:flex items-center justify-between mb-2",
                        span { class: "text-sm font-semibold text-base-content/60", "Groups" }
                        button {
                            class: "btn btn-ghost btn-xs",
                            title: "New group",
                            "aria-label": "New group",
                            onclick: move |_| show_new_group.set(true),
                            "+"
                        }
                    }
                    div { class: "flex gap-2 lg:hidden",
                        select {
                            class: "select select-bordered select-sm flex-1 min-w-0",
                            "aria-label": "Group",
                            onchange: move |e| {
                                let group = e.value().parse::<usize>().ok()
                                    .and_then(|index| groups().get(index).map(|group| group.id));
                                request_leave(LeaveForm::Group(group));
                            },
                            option { value: "", selected: group_value.is_empty(), "All entries" }
                            for (index, group) in groups().into_iter().enumerate() {
                                option {
                                    key: "{index}",
                                    value: "{index}",
                                    selected: group_value == index.to_string(),
                                    {format!("{}{} ({})", "\u{2003}".repeat(group.depth), group.name, group.entry_count)}
                                }
                            }
                        }
                        button {
                            class: "btn btn-outline btn-sm",
                            onclick: move |_| show_new_group.set(true),
                            "New group"
                        }
                    }
                    ul { class: "menu menu-sm bg-base-200 rounded-box w-full hidden lg:flex",
                        li {
                            a {
                                class: if selected_group().is_none() && search_query().is_empty() { "active" } else { "" },
                                onclick: move |_| request_leave(LeaveForm::Group(None)),
                                "All entries"
                            }
                        }
                        for (index, group) in groups().into_iter().enumerate() {
                            li { key: "{index}",
                                a {
                                    class: if selected_group() == Some(group.id) && search_query().is_empty() { "active" } else { "" },
                                    style: "padding-left: calc(0.75rem + {group.depth * 12}px)",
                                    onclick: move |_| request_leave(LeaveForm::Group(Some(group.id))),
                                    span { class: "truncate", "{group.name}" }
                                    span { class: "badge badge-sm badge-ghost", "{group.entry_count}" }
                                }
                            }
                        }
                    }
                }

                // Entry list
                div { class: "flex-1 min-w-0 {beside_detail}",
                    div { class: "flex items-center justify-between mb-2",
                        span { class: "text-sm font-semibold text-base-content/60",
                            if entries().len() == 1 { "1 entry" } else { "{entries().len()} entries" }
                        }
                        button {
                            class: "btn btn-primary btn-sm lg:btn-xs",
                            onclick: move |_| show_new_entry.set(true),
                            "+ New Entry"
                        }
                    }
                    if entries().is_empty() {
                        div { class: "text-center py-8 text-base-content/50",
                            if search_query().trim().is_empty() { "No entries here yet" } else { "No entries found" }
                        }
                    } else {
                        div { class: "flex flex-col gap-1",
                            for entry in entries() {
                                button {
                                    key: "{entry.id.uuid()}",
                                    r#type: "button",
                                    class: if shown_entry == Some(entry.id) {
                                        "p-3 rounded-lg bg-primary/10 border border-primary text-left"
                                    } else {
                                        "p-3 rounded-lg hover:bg-base-200 border border-transparent text-left"
                                    },
                                    onclick: move |_| request_leave(LeaveForm::Select(Some(entry.id))),
                                    div { class: "flex items-center gap-2",
                                        div { class: "font-medium truncate", "{entry.title}" }
                                        if entry.has_totp {
                                            span { class: "badge badge-xs badge-primary gap-1 shrink-0",
                                                IconShield { class: "w-3 h-3".to_string() }
                                                "TOTP"
                                            }
                                        }
                                    }
                                    div { class: "text-sm text-base-content/60 flex items-center gap-2 min-w-0",
                                        if !entry.username.is_empty() {
                                            span { class: "truncate", "{entry.username}" }
                                        }
                                        if !entry.url.is_empty() {
                                            span { class: "truncate", "{entry.url}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // A list of one: only list items are created anew when their
                // key changes, and no state may carry over between entries.
                for id in shown_entry {
                    div { key: "{id.uuid()}-{editing}", class: "lg:w-96 shrink-0 bg-base-200 rounded-lg p-4 self-start w-full",
                        if editing() {
                            EntryEditor {
                                id,
                                groups: groups(),
                                changed: form_changed,
                                on_cancel: move |_| request_leave(LeaveForm::CloseForm),
                                on_done: move |_| leave(LeaveForm::CloseForm),
                            }
                        } else {
                            EntryDetail {
                                id,
                                on_back: move |_| selected_entry.set(None),
                                on_edit: move |_| editing.set(true),
                                on_delete: move |_| confirm_delete.set(Some(id)),
                            }
                        }
                    }
                }
            }
        }

        if show_new_entry() {
            NewEntryModal {
                group: selected_group(),
                groups: groups(),
                on_close: move |_| show_new_entry.set(false),
                on_created: move |id| {
                    show_new_entry.set(false);
                    request_leave(LeaveForm::Select(Some(id)));
                },
            }
        }
        if show_new_group() {
            NewGroupModal {
                parent: selected_group(),
                groups: groups(),
                on_close: move |_| show_new_group.set(false),
            }
        }
        if let Some((id, title, kind)) = deleting {
            ConfirmDialog {
                title: "Delete entry?",
                text: match kind {
                    Deletion::Recycled => format!("\"{title}\" moves to the vault's recycle bin."),
                    Deletion::Permanent => format!("\"{title}\" is deleted for good. This cannot be undone."),
                },
                confirm: "Delete",
                on_confirm: move |_| {
                    match edit_vault(session, |db| vault::delete_entry(db, id)) {
                        Ok(_) => selected_entry.set(None),
                        Err(e) => action_error.set(Some(e)),
                    }
                },
                on_close: move |_| confirm_delete.set(None),
            }
        }
        if let Some(target) = pending_leave() {
            ConfirmDialog {
                title: "Discard changes?",
                text: "The changes to this entry are not applied yet.",
                confirm: "Discard",
                on_confirm: move |_| leave(target.clone()),
                on_close: move |_| pending_leave.set(None),
            }
        }
        if show_lock_dialog() {
            div { class: "modal modal-open",
                div { class: "modal-box",
                    h3 { class: "font-bold text-lg mb-2", "Save before locking?" }
                    p { class: "text-base-content/70", "This vault has unsaved changes." }
                    div { class: "modal-action flex-wrap",
                        button { class: "btn", onclick: move |_| cancel_lock(), "Cancel" }
                        button {
                            class: "btn btn-ghost text-error",
                            onclick: move |_| session.write().clear(),
                            "Discard changes"
                        }
                        button {
                            class: "btn btn-primary",
                            onclick: move |_| {
                                show_lock_dialog.set(false);
                                dioxus::core::spawn_forever(async move {
                                    // On failure the vault stays open and shows why.
                                    if use_vault::save(session, SaveMode::Checked).await.is_ok() {
                                        session.write().lock();
                                    }
                                });
                            },
                            "Save and lock"
                        }
                    }
                }
                div { class: "modal-backdrop", onclick: move |_| cancel_lock() }
            }
        }
    }
}

// ── Entry detail (read-only view) ──────────────────────────────────────────

#[component]
fn CopyButton(value: String, label: String) -> Element {
    let mut result: Signal<Option<bool>> = use_signal(|| None);
    rsx! {
        button {
            class: if result() == Some(false) { "btn btn-ghost btn-xs text-error" } else { "btn btn-ghost btn-xs" },
            "aria-label": "Copy {label}",
            onclick: move |_| {
                let value = value.clone();
                spawn(async move {
                    result.set(Some(clipboard::copy_text(&value).await));
                    TimeoutFuture::new(2000).await;
                    result.set(None);
                });
            },
            match result() {
                None => "Copy",
                Some(true) => "Copied",
                Some(false) => "Failed",
            }
        }
    }
}

#[component]
fn FieldRow(label: String, value: String, #[props(default)] secret: bool) -> Element {
    let mut revealed = use_signal(|| false);
    rsx! {
        div { class: "flex flex-col gap-1",
            span { class: "text-xs font-semibold text-base-content/60", "{label}" }
            div { class: "flex items-start gap-1",
                if secret {
                    code { class: "flex-1 min-w-0 text-sm bg-base-300 px-2 py-1 rounded break-all whitespace-pre-wrap font-mono",
                        if revealed() { "{value}" } else { "••••••••" }
                    }
                    button {
                        class: "btn btn-ghost btn-xs",
                        "aria-label": if revealed() { "Hide {label}" } else { "Show {label}" },
                        onclick: move |_| revealed.toggle(),
                        if revealed() { "Hide" } else { "Show" }
                    }
                } else {
                    span { class: "flex-1 min-w-0 text-sm break-words whitespace-pre-wrap", "{value}" }
                }
                CopyButton { value, label }
            }
        }
    }
}

#[component]
fn TotpRow(config: Result<TotpConfig, String>) -> Element {
    let mut now = use_signal(now_unix_secs);
    use_future(move || async move {
        loop {
            TimeoutFuture::new(1000).await;
            now.set(now_unix_secs());
        }
    });

    let generated = config
        .and_then(|config| vault::generate_totp_code(&config, now()).map(|code| (config, code)));
    rsx! {
        div { class: "flex flex-col gap-1",
            span { class: "text-xs font-semibold text-base-content/60", "One-time password (TOTP)" }
            match generated {
                Ok((config, code)) => {
                    let remaining = vault::totp_remaining_secs(&config, now());
                    rsx! {
                        div { class: "flex items-center gap-1",
                            code { class: "flex-1 text-lg bg-base-300 px-2 py-1 rounded font-mono tracking-wider",
                                "{code}"
                            }
                            span { class: "text-xs text-base-content/50 w-10 text-right", "{remaining}s" }
                            CopyButton { value: code, label: "one-time password" }
                        }
                        progress {
                            class: "progress progress-primary w-full h-1",
                            value: "{remaining}",
                            max: "{config.period}",
                        }
                    }
                }
                Err(message) => rsx! {
                    div { class: "text-sm text-error bg-error/10 px-2 py-1 rounded", "{message}" }
                },
            }
        }
    }
}

#[component]
fn EntryDetail(
    id: EntryId,
    on_back: EventHandler<()>,
    on_edit: EventHandler<()>,
    on_delete: EventHandler<()>,
) -> Element {
    let session = use_context::<Signal<VaultSession>>();
    let mut error: Signal<Option<String>> = use_signal(|| None);

    let (entry, totp, recycled) = {
        let session = session.read();
        let Some(db) = session.vault.as_ref().map(|vault| &vault.db) else {
            return rsx! {};
        };
        let Some(form) = EntryForm::from_entry(db, id) else {
            return rsx! {};
        };
        (
            form,
            db.entry(id).and_then(|entry| vault::totp_config(&entry)),
            vault::is_recycled(db, id),
        )
    };
    let title = if entry.title.is_empty() { "Untitled".to_string() } else { entry.title };
    let link = vault::link_target(&entry.url);

    rsx! {
        div { class: "flex items-center gap-1 mb-4",
            button {
                class: "btn btn-ghost btn-sm btn-square lg:hidden",
                "aria-label": "Back to the list",
                onclick: move |_| on_back.call(()),
                IconChevronLeft { class: "w-5 h-5".to_string() }
            }
            h3 { class: "font-bold text-lg flex-1 min-w-0 break-words", "{title}" }
            button {
                class: "btn btn-ghost btn-sm lg:btn-xs",
                onclick: move |_| on_edit.call(()),
                "Edit"
            }
            button {
                class: "btn btn-ghost btn-sm lg:btn-xs text-error",
                onclick: move |_| on_delete.call(()),
                "Delete"
            }
        }
        if recycled {
            div { class: "alert alert-warning text-sm mb-3 py-2",
                span { class: "flex-1", "This entry is in the recycle bin." }
                button {
                    class: "btn btn-sm",
                    onclick: move |_| {
                        if let Err(e) = edit_vault(session, |db| vault::restore_entry(db, id)) {
                            error.set(Some(e));
                        }
                    },
                    "Restore"
                }
            }
        }
        if let Some(message) = error() {
            div { class: "alert alert-error text-sm mb-3", "{message}" }
        }

        div { class: "flex flex-col gap-3",
            if !entry.username.is_empty() {
                FieldRow { label: "Username", value: entry.username }
            }
            if !entry.password.is_empty() {
                FieldRow { label: "Password", value: entry.password, secret: true }
            }
            if let Some(config) = totp {
                TotpRow { config }
            }
            if !entry.url.is_empty() {
                if let Some(href) = link {
                    div { class: "flex flex-col gap-1",
                        span { class: "text-xs font-semibold text-base-content/60", "URL" }
                        div { class: "flex items-center gap-1",
                            a {
                                class: "link link-primary text-sm break-all flex-1",
                                href,
                                target: "_blank",
                                rel: "noopener noreferrer",
                                "{entry.url}"
                            }
                            CopyButton { value: entry.url.clone(), label: "URL" }
                        }
                    }
                } else {
                    FieldRow { label: "URL", value: entry.url.clone() }
                }
            }
            if !entry.notes.is_empty() {
                div { class: "flex flex-col gap-1",
                    span { class: "text-xs font-semibold text-base-content/60", "Notes" }
                    pre { class: "text-sm bg-base-300 px-2 py-1 rounded whitespace-pre-wrap break-words font-sans",
                        "{entry.notes}"
                    }
                }
            }
            for field in entry.custom.into_iter().filter(|field| !field.value.is_empty()) {
                FieldRow {
                    key: "{field.name}",
                    label: field.name.clone(),
                    value: field.value.clone(),
                    secret: field.protected,
                }
            }
        }
    }
}

// ── Entry form (new and existing entries) ──────────────────────────────────

#[component]
fn PasswordGenerator(on_generated: EventHandler<String>) -> Element {
    let mut options = use_signal(vault::GeneratorOptions::default);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let current = options();

    rsx! {
        div { class: "mt-2 p-3 bg-base-300 rounded-lg",
            div { class: "flex items-center gap-2 mb-2",
                label { class: "text-sm flex items-center gap-2",
                    "Length:"
                    input {
                        class: "input input-bordered input-xs w-16",
                        r#type: "number",
                        min: "4",
                        max: "128",
                        initial_value: "{current.length}",
                        // Clamping while typing would turn "1" into "4"
                        // before the second digit of "16" arrives.
                        oninput: move |e| {
                            if let Ok(length) = e.value().parse::<usize>() {
                                options.write().length = length;
                            }
                        },
                    }
                }
            }
            div { class: "flex flex-wrap gap-3 mb-2",
                label { class: "flex items-center gap-1 text-sm cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "checkbox checkbox-xs",
                        checked: current.uppercase,
                        onchange: move |e| options.write().uppercase = e.checked(),
                    }
                    "A-Z"
                }
                label { class: "flex items-center gap-1 text-sm cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "checkbox checkbox-xs",
                        checked: current.lowercase,
                        onchange: move |e| options.write().lowercase = e.checked(),
                    }
                    "a-z"
                }
                label { class: "flex items-center gap-1 text-sm cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "checkbox checkbox-xs",
                        checked: current.digits,
                        onchange: move |e| options.write().digits = e.checked(),
                    }
                    "0-9"
                }
                label { class: "flex items-center gap-1 text-sm cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "checkbox checkbox-xs",
                        checked: current.symbols,
                        onchange: move |e| options.write().symbols = e.checked(),
                    }
                    "!@#$"
                }
            }
            if let Some(message) = error() {
                p { class: "text-sm text-error mb-2", "{message}" }
            }
            button {
                class: "btn btn-sm btn-primary",
                onclick: move |_| {
                    let mut options = options();
                    options.length = options.length.clamp(4, 128);
                    match vault::generate_password(&options) {
                        Ok(password) => {
                            error.set(None);
                            on_generated.call(password);
                        }
                        Err(e) => error.set(Some(e)),
                    }
                },
                "Generate Password"
            }
        }
    }
}

#[component]
fn EntryFields(form: Signal<EntryForm>, groups: Vec<GroupView>) -> Element {
    let mut form = form;
    let mut show_generator = use_signal(|| false);
    let mut show_totp = use_signal(|| false);
    let current = form();

    rsx! {
        div { class: "flex flex-col gap-3",
            label { class: "form-control",
                span { class: "label-text mb-1", "Title" }
                input {
                    class: "input input-bordered input-sm w-full",
                    r#type: "text",
                    value: "{current.title}",
                    oninput: move |e| form.write().title = e.value(),
                }
            }
            if groups.len() > 1 {
                label { class: "form-control",
                    span { class: "label-text mb-1", "Group" }
                    select {
                        class: "select select-bordered select-sm w-full",
                        onchange: {
                            let groups = groups.clone();
                            move |e: Event<FormData>| {
                                if let Some(group) = e.value().parse::<usize>().ok().and_then(|index| groups.get(index)) {
                                    form.write().group = Some(group.id);
                                }
                            }
                        },
                        for (index, group) in groups.iter().enumerate() {
                            option {
                                key: "{index}",
                                value: "{index}",
                                selected: current.group == Some(group.id),
                                {format!("{}{}", "\u{2003}".repeat(group.depth), group.name)}
                            }
                        }
                    }
                }
            }
            label { class: "form-control",
                span { class: "label-text mb-1", "Username" }
                input {
                    class: "input input-bordered input-sm w-full",
                    r#type: "text",
                    autocomplete: "off",
                    autocapitalize: "none",
                    value: "{current.username}",
                    oninput: move |e| form.write().username = e.value(),
                }
            }
            div { class: "form-control",
                label { class: "label-text mb-1", r#for: "vault-entry-password", "Password" }
                div { class: "flex gap-2 items-center",
                    input {
                        id: "vault-entry-password",
                        class: "input input-bordered input-sm flex-1 min-w-0 font-mono",
                        r#type: "text",
                        autocomplete: "off",
                        autocapitalize: "none",
                        spellcheck: "false",
                        value: "{current.password}",
                        oninput: move |e| form.write().password = e.value(),
                    }
                    button {
                        class: "btn btn-outline btn-sm",
                        onclick: move |_| show_generator.toggle(),
                        "Generate"
                    }
                }
                if show_generator() {
                    PasswordGenerator { on_generated: move |password| form.write().password = password }
                }
            }
            div { class: "form-control",
                label { class: "label-text mb-1", r#for: "vault-entry-totp", "One-time password (TOTP)" }
                div { class: "flex gap-2 items-center",
                    input {
                        id: "vault-entry-totp",
                        class: "input input-bordered input-sm flex-1 min-w-0 font-mono",
                        r#type: if show_totp() { "text" } else { "password" },
                        autocomplete: "off",
                        placeholder: "Base32 secret or otpauth:// address",
                        value: "{current.totp}",
                        oninput: move |e| form.write().totp = e.value(),
                    }
                    button {
                        class: "btn btn-ghost btn-sm",
                        onclick: move |_| show_totp.toggle(),
                        if show_totp() { "Hide" } else { "Show" }
                    }
                }
            }
            label { class: "form-control",
                span { class: "label-text mb-1", "URL" }
                input {
                    class: "input input-bordered input-sm w-full",
                    r#type: "text",
                    inputmode: "url",
                    autocapitalize: "none",
                    value: "{current.url}",
                    oninput: move |e| form.write().url = e.value(),
                }
            }
            label { class: "form-control",
                span { class: "label-text mb-1", "Notes" }
                textarea {
                    class: "textarea textarea-bordered textarea-sm w-full",
                    rows: "3",
                    value: "{current.notes}",
                    oninput: move |e| form.write().notes = e.value(),
                }
            }

            div { class: "divider text-xs text-base-content/50 my-1", "Custom Fields" }
            for (idx, field) in current.custom.into_iter().enumerate() {
                div { key: "{idx}", class: "flex flex-col gap-1 bg-base-300 rounded p-2",
                    div { class: "flex items-center gap-1",
                        input {
                            class: "input input-bordered input-xs flex-1 min-w-0",
                            r#type: "text",
                            placeholder: "Field name",
                            "aria-label": "Field name",
                            value: "{field.name}",
                            oninput: move |e| form.write().custom[idx].name = e.value(),
                        }
                        label { class: "flex items-center gap-1 text-xs cursor-pointer whitespace-nowrap",
                            input {
                                r#type: "checkbox",
                                class: "checkbox checkbox-xs",
                                checked: field.protected,
                                onchange: move |e| form.write().custom[idx].protected = e.checked(),
                            }
                            "Protected"
                        }
                        button {
                            class: "btn btn-ghost btn-xs text-error",
                            "aria-label": "Remove field",
                            onclick: move |_| { form.write().custom.remove(idx); },
                            IconX { class: "w-3 h-3".to_string() }
                        }
                    }
                    textarea {
                        class: "textarea textarea-bordered textarea-xs w-full",
                        rows: "1",
                        placeholder: "Value",
                        "aria-label": "Field value",
                        value: "{field.value}",
                        oninput: move |e| form.write().custom[idx].value = e.value(),
                    }
                }
            }
            button {
                class: "btn btn-outline btn-xs self-start",
                onclick: move |_| form.write().custom.push(CustomField::default()),
                "+ Add Field"
            }
        }
    }
}

#[component]
fn NewEntryModal(
    group: Option<GroupId>,
    groups: Vec<GroupView>,
    on_close: EventHandler<()>,
    on_created: EventHandler<EntryId>,
) -> Element {
    let session = use_context::<Signal<VaultSession>>();
    let initial_group = usable_parent(session, &groups, group);
    let form = use_signal(|| EntryForm {
        group: initial_group,
        ..Default::default()
    });
    let mut error: Signal<Option<String>> = use_signal(|| None);

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box max-w-lg",
                h3 { class: "font-bold text-lg mb-4", "New Entry" }
                EntryFields { form, groups }
                if let Some(message) = error() {
                    div { class: "alert alert-error text-sm mt-3", "{message}" }
                }
                div { class: "modal-action",
                    button { class: "btn", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: form().title.trim().is_empty(),
                        onclick: move |_| {
                            match edit_vault(session, |db| vault::create_entry(db, &form())) {
                                Ok(id) => on_created.call(id),
                                Err(e) => error.set(Some(e)),
                            }
                        },
                        "Create"
                    }
                }
            }
            // No closing on an outside click: it would drop a filled-in form.
            div { class: "modal-backdrop" }
        }
    }
}

/// The group new things go into: the selected one, or the top group when
/// nothing or something in the recycle bin is selected.
fn usable_parent(
    session: Signal<VaultSession>,
    groups: &[GroupView],
    selected: Option<GroupId>,
) -> Option<GroupId> {
    let session = session.peek();
    let db = &session.vault.as_ref()?.db;
    selected
        .filter(|id| !vault::is_group_recycled(db, *id))
        .or_else(|| groups.first().map(|group| group.id))
}

#[component]
fn NewGroupModal(
    parent: Option<GroupId>,
    groups: Vec<GroupView>,
    on_close: EventHandler<()>,
) -> Element {
    let session = use_context::<Signal<VaultSession>>();
    let mut name = use_signal(String::new);
    let parent = usable_parent(session, &groups, parent);
    let parent_name = groups
        .iter()
        .find(|group| Some(group.id) == parent)
        .map(|group| group.name.clone())
        .unwrap_or_default();
    let create = move || {
        if name.peek().trim().is_empty() {
            return;
        }
        let _ = edit_vault(session, |db| {
            Ok(vault::create_group(db, parent, &name.peek()))
        });
        on_close.call(());
    };

    rsx! {
        div { class: "modal modal-open",
            div { class: "modal-box",
                h3 { class: "font-bold text-lg mb-4", "New Group" }
                label { class: "form-control",
                    span { class: "label-text mb-1", "Group name" }
                    input {
                        class: "input input-bordered w-full",
                        r#type: "text",
                        value: "{name}",
                        oninput: move |e| name.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter {
                                create();
                            }
                        },
                    }
                    if !parent_name.is_empty() {
                        span { class: "label-text-alt text-base-content/60 mt-1", "Inside \"{parent_name}\"" }
                    }
                }
                div { class: "modal-action",
                    button { class: "btn", onclick: move |_| on_close.call(()), "Cancel" }
                    button {
                        class: "btn btn-primary",
                        disabled: name().trim().is_empty(),
                        onclick: move |_| create(),
                        "Create"
                    }
                }
            }
            div { class: "modal-backdrop", onclick: move |_| on_close.call(()) }
        }
    }
}

#[component]
fn EntryEditor(
    id: EntryId,
    groups: Vec<GroupView>,
    changed: Signal<bool>,
    on_cancel: EventHandler<()>,
    on_done: EventHandler<()>,
) -> Element {
    let mut session = use_context::<Signal<VaultSession>>();
    let mut changed = changed;
    let initial = use_signal(|| {
        session
            .peek()
            .vault
            .as_ref()
            .and_then(|vault| EntryForm::from_entry(&vault.db, id))
            .unwrap_or_default()
    });
    let form = use_signal(|| initial.peek().clone());
    let mut error: Signal<Option<String>> = use_signal(|| None);

    use_effect(move || {
        let is_changed = form() != initial();
        if *changed.peek() != is_changed {
            changed.set(is_changed);
        }
    });

    let mut apply = move || -> Result<(), String> {
        let mut session = session.write();
        let vault = session.vault.as_mut().ok_or("The vault is locked.")?;
        if vault::update_entry(&mut vault.db, id, &form())? {
            vault.mark_changed();
        }
        Ok(())
    };

    rsx! {
        h3 { class: "font-bold text-lg mb-4", "Edit Entry" }
        EntryFields { form, groups }
        if let Some(message) = error() {
            div { class: "alert alert-error text-sm mt-3", "{message}" }
        }
        div { class: "flex gap-2 mt-4",
            button { class: "btn btn-sm", onclick: move |_| on_cancel.call(()), "Cancel" }
            button {
                class: "btn btn-primary btn-sm",
                onclick: move |_| {
                    match apply() {
                        Ok(()) => on_done.call(()),
                        Err(e) => error.set(Some(e)),
                    }
                },
                "Apply"
            }
        }
    }
}
