use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::{file_type_icon, IconTrash};
use crate::hooks::use_files;
use crate::local_time;
use crate::router::Route;
use crate::state::HighlightTarget;
use dioxus::prelude::*;
use uncloud_common::{ServerEvent, SyncOperation, TrashItemResponse};

#[component]
pub fn Trash() -> Element {
    let mut items: Signal<Vec<TrashItemResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);

    // Delete confirm: Some(id)
    let mut delete_target: Signal<Option<String>> = use_signal(|| None);
    // Empty trash confirm
    let mut show_empty_confirm = use_signal(|| false);
    // The item whose name is taken where it was
    let mut conflict_target: Signal<Option<String>> = use_signal(|| None);
    let mut conflict_name: Signal<String> = use_signal(String::new);

    // The item being restored
    let mut restoring: Signal<Option<String>> = use_signal(|| None);
    let mut emptying = use_signal(|| false);
    let mut last_request = use_signal(|| 0u32);

    let sse_event = use_context::<Signal<Option<ServerEvent>>>();
    use_effect(move || {
        let changed = match &*sse_event.read() {
            Some(
                ServerEvent::FileDeleted { .. }
                | ServerEvent::FolderDeleted { .. }
                | ServerEvent::FileRestored { .. },
            ) => true,
            Some(ServerEvent::SyncEventAppended { event }) => matches!(
                event.operation,
                SyncOperation::Deleted
                    | SyncOperation::Restored
                    | SyncOperation::PermanentlyDeleted
            ),
            _ => false,
        };
        if changed {
            let next = *refresh.peek() + 1;
            refresh.set(next);
        }
    });

    use_effect(move || {
        let _ = refresh();
        let request = *last_request.peek() + 1;
        last_request.set(request);
        spawn(async move {
            let result = use_files::list_trash().await;
            if *last_request.peek() != request {
                return;
            }
            match result {
                Ok(t) => items.set(t),
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    let nav = use_navigator();
    let mut highlight = use_context::<Signal<HighlightTarget>>();
    let mut restore = move |id: String, name: Option<String>, parent: Option<String>| {
        if restoring.peek().is_some() {
            return;
        }
        restoring.set(Some(id.clone()));
        error.set(None);
        spawn(async move {
            let result = use_files::restore_from_trash(&id, name.as_deref()).await;
            restoring.set(None);
            match result {
                Ok(()) => {
                    highlight.set(HighlightTarget { file_id: Some(id) });
                    let _ = match parent {
                        Some(id) => nav.push(Route::Folder { id }),
                        None => nav.push(Route::Home {}),
                    };
                }
                Err(e) if e.starts_with("CONFLICT") => {
                    let suggestion = match e.strip_prefix("CONFLICT:") {
                        Some(suggestion) => suggestion.to_string(),
                        None => name.unwrap_or_default(),
                    };
                    conflict_name.set(suggestion);
                    conflict_target.set(Some(id));
                }
                Err(e) => error.set(Some(e)),
            }
        });
    };

    let item_list = items();
    let is_empty = item_list.is_empty();

    rsx! {
        div { class: "p-4",
            // Header
            div { class: "flex items-center justify-between mb-4",
                h2 { class: "text-2xl font-bold", "Trash" }
                if !is_empty {
                    button {
                        class: "btn btn-error btn-sm",
                        disabled: emptying(),
                        onclick: move |_| show_empty_confirm.set(true),
                        if emptying() {
                            span { class: "loading loading-spinner loading-xs" }
                        }
                        "Empty Trash"
                    }
                }
            }

            if let Some(err) = error() {
                div { class: "alert alert-error mb-4",
                    span { class: "flex-1 break-words", "{err}" }
                    button {
                        class: "btn btn-ghost btn-xs",
                        onclick: move |_| {
                            error.set(None);
                            let next = *refresh.peek() + 1;
                            refresh.set(next);
                        },
                        "Reload"
                    }
                }
            }

            if loading() {
                div { class: "flex justify-center py-12",
                    span { class: "loading loading-spinner loading-lg" }
                }
            } else if is_empty && error().is_none() {
                div { class: "card bg-base-100 shadow",
                    div { class: "card-body items-center text-center py-12",
                        IconTrash { class: "w-12 h-12 mb-4 text-base-content/30".to_string() }
                        p { class: "text-base-content/70", "Trash is empty" }
                    }
                }
            } else {
                div { class: "overflow-x-auto",
                    table { class: "table table-zebra w-full",
                        thead {
                            tr {
                                th { "Name" }
                                th { "Type" }
                                th { "Size" }
                                th { "Deleted" }
                                th { class: "text-right", "Actions" }
                            }
                        }
                        tbody {
                            for item in &item_list {
                                {
                                    let id_restore = item.id.clone();
                                    let id_delete = item.id.clone();
                                    let id_conflict_submit = item.id.clone();
                                    let name = item.name.clone();
                                    let is_folder = item.is_folder;
                                    let mime = item.mime_type.clone().unwrap_or_default();
                                    let size = item.size_bytes
                                        .map(|s| uncloud_common::validation::format_bytes(s))
                                        .unwrap_or_else(|| "--".to_string());
                                    let deleted = item.deleted_at.clone();
                                    let parent_for_restore = item.parent_id.clone();
                                    let parent_for_conflict = item.parent_id.clone();

                                    // Check if this item has an active conflict
                                    let has_conflict = conflict_target().as_ref() == Some(&item.id);

                                    let is_restoring = restoring().as_ref() == Some(&item.id);
                                    let mut submit = {
                                        let mut restore = restore.clone();
                                        move || {
                                            let name = conflict_name.peek().trim().to_string();
                                            if !name.is_empty() {
                                                restore(id_conflict_submit.clone(), Some(name), parent_for_conflict.clone());
                                            }
                                        }
                                    };
                                    let mut submit_enter = submit.clone();
                                    rsx! {
                                        tr {
                                            key: "{item.id}",
                                            td {
                                                div { class: "flex items-center gap-2",
                                                    span { class: "text-base-content/60",
                                                        {file_type_icon(if mime.is_empty() { None } else { Some(mime.as_str()) }, is_folder, "w-5 h-5")}
                                                    }
                                                    span { "{name}" }
                                                }
                                            }
                                            td {
                                                if is_folder { "Folder" } else { "{mime}" }
                                            }
                                            td { "{size}" }
                                            td { class: "text-sm opacity-70", "{local_time::date_time(&deleted)}" }
                                            td { class: "text-right",
                                                button {
                                                    class: "btn btn-ghost btn-xs mr-1",
                                                    title: "Restore",
                                                    disabled: restoring().is_some(),
                                                    onclick: move |_| restore(id_restore.clone(), None, parent_for_restore.clone()),
                                                    if is_restoring {
                                                        span { class: "loading loading-spinner loading-xs" }
                                                    }
                                                    "Restore"
                                                }
                                                button {
                                                    class: "btn btn-ghost btn-xs text-error",
                                                    title: "Delete permanently",
                                                    onclick: move |_| {
                                                        delete_target.set(Some(id_delete.clone()));
                                                    },
                                                    "Delete"
                                                }
                                            }
                                        }
                                        // Inline conflict rename row
                                        if has_conflict {
                                            tr { class: "bg-base-200",
                                                td { colspan: "5",
                                                    div { class: "flex items-center gap-2 py-2 px-1",
                                                        span { class: "text-sm text-base-content/70 shrink-0",
                                                            "Name taken — restore as:"
                                                        }
                                                        input {
                                                            class: "input input-bordered input-sm flex-1",
                                                            r#type: "text",
                                                            value: "{conflict_name}",
                                                            oninput: move |e: Event<FormData>| {
                                                                conflict_name.set(e.value());
                                                            },
                                                            onkeydown: move |e| {
                                                                if e.key() == Key::Enter {
                                                                    submit_enter();
                                                                }
                                                            },
                                                        }
                                                        button {
                                                            class: "btn btn-primary btn-sm",
                                                            disabled: restoring().is_some() || conflict_name().trim().is_empty(),
                                                            onclick: move |_| submit(),
                                                            "Restore as..."
                                                        }
                                                        button {
                                                            class: "btn btn-ghost btn-sm",
                                                            onclick: move |_| conflict_target.set(None),
                                                            "Cancel"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(id) = delete_target() {
                ConfirmDialog {
                    title: "Permanently Delete",
                    text: "This item will be permanently deleted. This cannot be undone.",
                    confirm: "Delete Permanently",
                    on_confirm: move |_| {
                        let id = id.clone();
                        error.set(None);
                        spawn(async move {
                            if let Err(e) = use_files::permanently_delete_trash(&id).await {
                                error.set(Some(e));
                            }
                            let next = *refresh.peek() + 1;
                            refresh.set(next);
                        });
                    },
                    on_close: move |_| delete_target.set(None),
                }
            }

            if show_empty_confirm() {
                ConfirmDialog {
                    title: "Empty Trash",
                    text: "All items in the trash will be permanently deleted. This cannot be undone.",
                    confirm: "Empty Trash",
                    on_confirm: move |_| {
                        error.set(None);
                        emptying.set(true);
                        spawn(async move {
                            if let Err(e) = use_files::empty_trash().await {
                                error.set(Some(e));
                            }
                            emptying.set(false);
                            // Some items may be gone even after an error.
                            let next = *refresh.peek() + 1;
                            refresh.set(next);
                        });
                    },
                    on_close: move |_| show_empty_confirm.set(false),
                }
            }
        }
    }
}
