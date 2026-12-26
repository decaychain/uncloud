use crate::components::icons::{IconChevronRight, IconX};
use crate::hooks::api;
use crate::hooks::use_window_keydown::use_window_keydown;
use dioxus::prelude::*;
use uncloud_common::FileResponse;

#[component]
pub fn Lightbox(
    images: Vec<FileResponse>,
    initial_index: usize,
    on_navigate: Option<EventHandler<String>>,
    on_close: EventHandler<()>,
) -> Element {
    // The list can change while it is open, so the image counts, not its place.
    let mut place = use_signal(|| {
        let id = images.get(initial_index).map(|f| f.id.clone());
        (initial_index, id.unwrap_or_default())
    });
    // Which image has arrived, and whether it can be shown
    let mut loaded: Signal<Option<(String, bool)>> = use_signal(|| None);
    let total = images.len();
    let current_ids: Vec<String> = images.iter().map(|f| f.id.clone()).collect();
    let mut ids = use_signal(|| current_ids.clone());
    if *ids.peek() != current_ids {
        ids.set(current_ids);
    }
    let position = move || {
        let (index, id) = &*place.read();
        let ids = ids.read();
        ids.iter()
            .position(|other| other == id)
            .unwrap_or((*index).min(ids.len().saturating_sub(1)))
    };
    let mut show = move |index: usize| {
        let id = ids.peek().get(index).cloned();
        if let Some(id) = id {
            place.set((index, id.clone()));
            if let Some(handler) = on_navigate {
                handler.call(id);
            }
        }
    };

    use_window_keydown(move |e| match e.key().as_str() {
        "Escape" => on_close.call(()),
        "ArrowLeft" => {
            if let Some(previous) = position().checked_sub(1) {
                show(previous);
            }
        }
        "ArrowRight" => show(position() + 1),
        _ => {}
    });

    let shown = position();
    let Some(current) = images.get(shown) else {
        return rsx! {};
    };
    let state = loaded()
        .filter(|(id, _)| *id == current.id)
        .map(|(_, ok)| ok);
    let (id_loaded, id_failed) = (current.id.clone(), current.id.clone());
    let download_path = format!("/files/{}/download", current.id);
    let src = api::authenticated_media_url(&download_path);
    let native_download_path = download_path.clone();
    let native_download_name = current.name.clone();
    let native_download_mime = current.mime_type.clone();
    let can_prev = shown > 0;
    let can_next = shown + 1 < total;
    let current_num = shown + 1;

    rsx! {
        div {
            class: "fixed inset-0 z-[60] bg-black/90 flex items-center justify-center",
            onclick: move |_| on_close.call(()),

            // Close button — offset down past the Android status bar.
            button {
                class: "absolute right-4 btn btn-ghost btn-circle text-white z-50",
                style: "top: calc(1rem + env(safe-area-inset-top))",
                onclick: move |e| { e.stop_propagation(); on_close.call(()); },
                IconX { class: "w-6 h-6".to_string() }
            }

            // Prev
            if can_prev {
                button {
                    class: "absolute left-4 btn btn-ghost btn-circle text-white z-50",
                    onclick: move |e| { e.stop_propagation(); show(shown - 1); },
                    IconChevronRight { class: "w-6 h-6 rotate-180".to_string() }
                }
            }

            // Next
            if can_next {
                button {
                    class: "absolute right-4 btn btn-ghost btn-circle text-white z-50",
                    onclick: move |e| { e.stop_propagation(); show(shown + 1); },
                    IconChevronRight { class: "w-6 h-6".to_string() }
                }
            }

            // Loading spinner while image loads
            if state.is_none() {
                div { class: "absolute",
                    span { class: "loading loading-spinner loading-lg text-white" }
                }
            }

            if state == Some(false) {
                p { class: "absolute text-white/70 px-4 text-center", "This image cannot be shown here. Download it to open it elsewhere." }
            }

            // Image
            img {
                class: if state == Some(true) { "max-w-[90vw] max-h-[90vh] object-contain" } else { "max-w-[90vw] max-h-[90vh] object-contain opacity-0" },
                src: "{src}",
                onclick: move |e| e.stop_propagation(),
                onload: move |_| loaded.set(Some((id_loaded.clone(), true))),
                onerror: move |_| loaded.set(Some((id_failed.clone(), false))),
            }

            // Bottom bar
            div {
                class: "absolute bottom-0 left-0 right-0 bg-gradient-to-t from-black/60 to-transparent p-4 flex items-center justify-between gap-2 text-white",
                style: "padding-bottom: calc(1rem + env(safe-area-inset-bottom))",
                onclick: move |e| e.stop_propagation(),
                div {
                    p { class: "font-medium truncate max-w-xs", "{current.name}" }
                    p { class: "text-sm text-white/70", "{current_num} / {total}" }
                }
                a {
                    class: "btn btn-ghost btn-sm text-white",
                    href: "{src}",
                    download: "{current.name}",
                    onclick: move |e| {
                        e.stop_propagation();
                        if api::download_external_file_native(&native_download_path, &native_download_name, &native_download_mime) {
                            e.prevent_default();
                        }
                    },
                    "Download"
                }
            }
        }
    }
}
