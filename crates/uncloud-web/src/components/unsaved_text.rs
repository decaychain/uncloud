use dioxus::prelude::*;
use uncloud_common::FileResponse;

use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::file_viewer::TextViewer;
use crate::hooks::use_text_drafts::{DraftStorageFailed, TextDrafts};
use crate::router::Route;

#[component]
pub fn DraftStorageWarning() -> Element {
    let DraftStorageFailed(failed) = use_context();
    rsx! {
        if failed() {
            div { class: "alert alert-warning text-sm", role: "alert",
                "Draft storage failed. Save or copy your text before leaving. Retrying automatically."
            }
        }
    }
}

/// Offers text that was left in the file editor without saving it.
#[component]
pub fn UnsavedText() -> Element {
    let mut drafts = use_context::<Signal<TextDrafts>>();
    let waiting = use_memo(move || drafts.read().waiting());
    let mut editing: Signal<Option<FileResponse>> = use_signal(|| None);
    let mut discard: Signal<Option<FileResponse>> = use_signal(|| None);

    let route = use_route::<Route>();
    let mut shown_on = use_signal(|| route.clone());
    if *shown_on.peek() != route {
        shown_on.set(route);
        editing.set(None);
    }

    rsx! {
        if !waiting().is_empty() {
            div { class: "mx-4 mt-4 empty:hidden", DraftStorageWarning {} }
        }
        for file in waiting() {
            div {
                key: "{file.id}",
                class: "alert alert-warning mx-4 mt-4 w-auto flex flex-wrap",
                role: "status",
                "data-testid": "unsaved-text",
                span { class: "flex-1 min-w-48 text-left break-words", "Your changes to \"{file.name}\" are not saved." }
                div { class: "flex gap-2 ml-auto",
                    button {
                        class: "btn btn-sm",
                        onclick: {
                            let file = file.clone();
                            move |_| discard.set(Some(file.clone()))
                        },
                        "Discard"
                    }
                    button {
                        class: "btn btn-sm btn-primary",
                        onclick: {
                            let file = file.clone();
                            move |_| editing.set(Some(file.clone()))
                        },
                        "Continue editing"
                    }
                }
            }
        }
        if let Some(file) = editing() {
            TextViewer { file, start_editing: true, on_close: move |_| editing.set(None) }
        }
        if let Some(file) = discard() {
            ConfirmDialog {
                title: "Discard your changes?",
                text: "What you changed in \"{file.name}\" since the last save will be lost.",
                confirm: "Discard",
                on_confirm: move |_| drafts.write().remove(&file.id),
                on_close: move |_| discard.set(None),
            }
        }
    }
}
