use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen::JsCast;

use crate::components::icons::{IconAlertTriangle, IconCheck, IconFolderOpen, IconUpload, IconX};
use crate::hooks::use_uploads::{self, UploadStatus, Uploads};
use crate::state::AuthState;

const FILE_INPUT_ID: &str = "uc-file-upload";

/// Open the browser's file dialog.
pub fn choose_files() {
    if let Some(input) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(FILE_INPUT_ID))
        .and_then(|e| e.dyn_into::<web_sys::HtmlInputElement>().ok())
    {
        input.click();
    }
}

/// Takes files dropped anywhere on `children`.
#[component]
pub fn UploadArea(parent_id: Option<String>, children: Element) -> Element {
    let uploads = use_context::<Signal<Uploads>>();
    let auth = use_context::<Signal<AuthState>>();
    let mut dragging = use_signal(|| false);

    let owner = move || auth.peek().user.as_ref().map(|u| u.id.clone());
    let parent_for_input = parent_id.clone();

    rsx! {
        div {
            class: "relative min-h-[70vh]",
            ondragenter: move |e| {
                if use_uploads::carries_files(&e) {
                    e.prevent_default();
                    dragging.set(true);
                }
            },

            input {
                r#type: "file",
                id: FILE_INPUT_ID,
                multiple: true,
                class: "hidden",
                onchange: move |e| {
                    let files = use_uploads::take_chosen(&e);
                    use_uploads::add(uploads, owner(), parent_for_input.clone(), files);
                },
            }

            {children}

            // Covers the content, so that moving over what is below does not
            // end the drag.
            if dragging() {
                div {
                    class: "absolute inset-0 z-20 flex items-start justify-center pt-24 rounded-box border-2 border-dashed border-primary bg-primary/10",
                    "data-testid": "drop-target",
                    ondragover: move |e| e.prevent_default(),
                    ondragleave: move |_| dragging.set(false),
                    ondrop: move |e| {
                        e.prevent_default();
                        dragging.set(false);
                        let files = use_uploads::dropped_files(&e);
                        use_uploads::add(uploads, owner(), parent_id.clone(), files);
                    },
                    div { class: "pointer-events-none flex items-center gap-2 bg-base-100 shadow rounded-box px-4 py-3",
                        IconUpload { class: "w-5 h-5".to_string() }
                        span { class: "font-medium", "Drop files to upload them here" }
                    }
                }
            }
        }
    }
}

/// What an empty folder shows instead of a list.
#[component]
pub fn EmptyFolder() -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "w-full border-2 border-dashed border-base-300 bg-base-200/50 rounded-box p-8 text-center cursor-pointer hover:border-primary hover:bg-primary/5 transition-all flex flex-col items-center gap-2",
            onclick: move |_| choose_files(),
            IconFolderOpen { class: "w-12 h-12 mb-2 text-base-content/40".to_string() }
            span { class: "text-base-content/60 text-sm", "No files yet" }
            span { class: "text-sm mt-1",
                strong { "Click to upload" }
                " or drag and drop files here"
            }
        }
    }
}

/// Progress of all uploads, on every page.
#[component]
pub fn UploadPanel() -> Element {
    let uploads = use_context::<Signal<Uploads>>();
    let auth = use_context::<Signal<AuthState>>();

    use_effect(move || {
        let current = auth.read().user.as_ref().map(|u| u.id.clone());
        use_uploads::forget_other_accounts(uploads, current.as_deref());
    });

    // Once everything has arrived the panel leaves by itself.
    use_effect(move || {
        let (last, all_done) = {
            let state = uploads.read();
            (
                state.items.last().map(|u| u.id),
                state.items.iter().all(|u| u.status == UploadStatus::Done),
            )
        };
        if last.is_none() || !all_done {
            return;
        }
        spawn(async move {
            TimeoutFuture::new(4_000).await;
            let unchanged = uploads.peek().items.last().map(|u| u.id) == last;
            if unchanged {
                use_uploads::clear(uploads);
            }
        });
    });

    let state = uploads.read();
    if state.items.is_empty() {
        return rsx! {};
    }
    let total = state.items.len();
    let done = state
        .items
        .iter()
        .filter(|u| u.status == UploadStatus::Done)
        .count();
    let failed = state
        .items
        .iter()
        .filter(|u| matches!(u.status, UploadStatus::Failed(_)))
        .count();
    let active = state.is_active();
    let title = if active {
        format!("Uploading {} of {total}", (done + failed + 1).min(total))
    } else if failed > 0 {
        format!("{failed} of {total} not uploaded")
    } else if total == 1 {
        "1 file uploaded".to_string()
    } else {
        format!("{total} files uploaded")
    };

    rsx! {
        div {
            class: "fixed right-2 z-50 w-[calc(100vw-1rem)] sm:w-96 rounded-box border border-base-300 bg-base-100 shadow-2xl",
            style: "bottom: calc(6.5rem + env(safe-area-inset-bottom))",
            role: "status",
            "data-testid": "uploads",
            div { class: "flex items-center gap-2 px-4 pt-3 pb-2",
                if active {
                    span { class: "loading loading-spinner loading-sm" }
                } else if failed > 0 {
                    IconAlertTriangle { class: "w-4 h-4 text-error".to_string() }
                } else {
                    IconCheck { class: "w-4 h-4 text-success".to_string() }
                }
                span { class: "flex-1 text-sm font-medium", "{title}" }
                button {
                    class: "btn btn-ghost btn-xs",
                    title: if active { "Skip the files that have not started yet" } else { "Close" },
                    onclick: move |_| use_uploads::clear(uploads),
                    if active { "Cancel" } else { "Close" }
                }
            }
            if active {
                progress {
                    class: "progress progress-primary w-full h-1 block rounded-none",
                    value: "{done + failed}",
                    max: "{total}",
                }
            }
            ul { class: "max-h-48 overflow-y-auto px-4 py-2 text-sm",
                for upload in state.items.iter().filter(|u| u.status != UploadStatus::Done) {
                    {
                        let id = upload.id;
                        rsx! {
                            li { key: "{id}", class: "flex items-center gap-2 py-1",
                                div { class: "flex-1 min-w-0",
                                    div { class: "truncate", title: "{upload.name}", "{upload.name}" }
                                    if let UploadStatus::Failed(error) = &upload.status {
                                        div { class: "text-xs text-error break-words", "{error}" }
                                    }
                                }
                                match upload.status {
                                    UploadStatus::Uploading => rsx! {
                                        span { class: "text-xs text-base-content/60", "Uploading\u{2026}" }
                                    },
                                    UploadStatus::Failed(_) => rsx! {
                                        button {
                                            class: "btn btn-ghost btn-xs",
                                            onclick: move |_| use_uploads::retry(uploads, id),
                                            "Retry"
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs btn-circle",
                                            title: "Dismiss",
                                            onclick: move |_| use_uploads::dismiss(uploads, id),
                                            IconX { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    },
                                    _ => rsx! {
                                        span { class: "text-xs text-base-content/40", "Waiting" }
                                    },
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
