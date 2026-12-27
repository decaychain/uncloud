use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::IconX;
use crate::hooks::api::{self, api_url};
use crate::hooks::use_files;
use crate::hooks::use_text_drafts::{TextDraft, TextDrafts};
use crate::hooks::use_window_keydown::use_window_keydown;
use crate::state::AuthState;
use dioxus::prelude::*;
use uncloud_common::FileResponse;

fn is_markdown(file: &FileResponse) -> bool {
    file.mime_type == "text/markdown"
        || file.mime_type == "text/x-markdown"
        || file.name.ends_with(".md")
        || file.name.ends_with(".markdown")
}

/// Whether a link from a document may be followed. Anything but these schemes
/// could run as a script with the user's session.
fn is_safe_url(url: &str) -> bool {
    let end = url.find(['/', '?', '#']).unwrap_or(url.len());
    match url[..end].split_once(':') {
        Some((scheme, _)) => ["http", "https", "mailto"]
            .iter()
            .any(|allowed| scheme.eq_ignore_ascii_case(allowed)),
        None => true,
    }
}

/// Documents may come from other people, so HTML in them is shown as text.
fn render_markdown(source: &str) -> String {
    use pulldown_cmark::{html, CowStr, Event, Options, Parser, Tag};
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    let checked = |url: CowStr<'_>| {
        if is_safe_url(&url) {
            url.into_string().into()
        } else {
            CowStr::Borrowed("")
        }
    };
    let events = Parser::new_ext(source, opts).map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        Event::Start(Tag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Link {
            link_type,
            dest_url: checked(dest_url),
            title,
            id,
        }),
        Event::Start(Tag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => Event::Start(Tag::Image {
            link_type,
            dest_url: checked(dest_url),
            title,
            id,
        }),
        other => other,
    });
    let mut html_output = String::new();
    html::push_html(&mut html_output, events);
    // All text is escaped, so this only finds links made from Markdown.
    html_output.replace(
        "<a href=",
        "<a target=\"_blank\" rel=\"noopener noreferrer\" href=",
    )
}

/// Longer files are only shown in part.
const MAX_BYTES: i64 = 1_000_000;

#[derive(Clone, PartialEq)]
struct Document {
    text: String,
    /// Names the stored content this text comes from.
    checksum: Option<String>,
    /// A text area only knows line feeds.
    crlf: bool,
    /// Why this cannot be edited.
    read_only: Option<&'static str>,
}

impl Document {
    fn from_bytes(mut bytes: Vec<u8>, partial: bool, checksum: Option<String>) -> Self {
        if partial {
            bytes.truncate(MAX_BYTES as usize);
        }
        let (text, valid) = match String::from_utf8(bytes) {
            Ok(text) => (text, true),
            Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), false),
        };
        let line_feeds = text.matches('\n').count();
        let crlf = line_feeds > 0 && text.matches("\r\n").count() == line_feeds;
        Self {
            text: text.replace("\r\n", "\n"),
            checksum,
            crlf,
            read_only: if partial {
                Some(
                    "Only the first megabyte is shown. Download the file to see or edit all of it.",
                )
            } else if !valid {
                Some("This file is not UTF-8 text, so it can only be viewed.")
            } else {
                None
            },
        }
    }

    fn to_stored(&self, text: &str) -> String {
        if self.crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_string()
        }
    }
}

async fn load(file_id: &str) -> Result<Document, String> {
    // The checksum comes first: if the file changes in between, saving reports
    // a conflict instead of replacing the newer content.
    let info = use_files::get_file(file_id).await?;
    let partial = info.size_bytes > MAX_BYTES;
    let mut request = api::get_raw(&api_url(&format!("/files/{file_id}/download")));
    if partial {
        request = request.header("Range", &format!("bytes=0-{}", MAX_BYTES - 1));
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    if !response.ok() {
        return Err(api::error_text(response).await);
    }
    let bytes = response
        .binary()
        .await
        .map_err(|e| format!("Network error: {e}"))?;
    Ok(Document::from_bytes(bytes, partial, info.checksum_sha256))
}

enum SaveError {
    /// The stored file is not the one the text is based on.
    Changed,
    Other(String),
}

async fn save(
    file: &FileResponse,
    text: &str,
    based_on: Option<&str>,
) -> Result<FileResponse, SaveError> {
    let failed = |what: &str| SaveError::Other(what.to_string());
    let parts = js_sys::Array::new();
    parts.push(&wasm_bindgen::JsValue::from_str(text));
    let opts = web_sys::BlobPropertyBag::new();
    opts.set_type(&file.mime_type);
    let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &opts)
        .map_err(|_| failed("The text could not be prepared for saving"))?;
    let form = web_sys::FormData::new()
        .map_err(|_| failed("The text could not be prepared for saving"))?;
    form.append_with_blob_and_filename("file", &blob, &file.name)
        .map_err(|_| failed("The text could not be prepared for saving"))?;

    let mut url = api_url(&format!("/files/{}/content", file.id));
    if let Some(checksum) = based_on {
        url.push_str(&format!("?expected_checksum={checksum}"));
    }
    let response = api::post_raw(&url)
        .body(form)
        .map_err(|e| SaveError::Other(e.to_string()))?
        .send()
        .await
        .map_err(|e| SaveError::Other(format!("Network error: {e}")))?;
    if response.ok() {
        response
            .json()
            .await
            .map_err(|e| SaveError::Other(e.to_string()))
    } else if response.status() == 409 {
        Err(SaveError::Changed)
    } else {
        Err(SaveError::Other(api::error_text(response).await))
    }
}

// ── TextViewer ──────────────────────────────────────────────────────────────

#[component]
pub fn TextViewer(
    file: FileResponse,
    #[props(default = false)] start_editing: bool,
    on_close: EventHandler<()>,
) -> Element {
    let mut content: Signal<Option<Result<Document, String>>> = use_signal(|| None);
    let mut editing = use_signal(|| false);
    let mut draft = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut save_error: Signal<Option<String>> = use_signal(|| None);
    let mut save_ok = use_signal(|| false);
    let mut conflict = use_signal(|| false);
    // Asks before dropping changes; true when the viewer then closes as well.
    let mut discard: Signal<Option<bool>> = use_signal(|| None);
    let file_name = file.name.clone();
    let markdown = is_markdown(&file);

    let mut drafts = use_context::<Signal<TextDrafts>>();
    // The text comes from an editor that was left without saving.
    let mut restored = use_signal(|| false);
    let file_id = use_hook(|| CopyValue::new(file.id.clone()));
    use_hook(|| drafts.write().opened(&file_id.read()));
    let closing_id = file.id.clone();
    use_drop(move || drafts.write().closed(&closing_id));

    let load_id = file.id.clone();
    let reload = use_callback(move |edit: bool| {
        let id = load_id.clone();
        content.set(None);
        conflict.set(false);
        save_error.set(None);
        restored.set(false);
        spawn(async move {
            let mut result = load(&id).await;
            let kept = drafts.peek().get(&id).cloned();
            let editable = result
                .as_mut()
                .ok()
                .filter(|document| document.read_only.is_none());
            if let Some(kept) =
                kept.filter(|kept| editable.as_ref().is_none_or(|s| s.text != kept.text))
            {
                draft.set(kept.text);
                restored.set(true);
                editing.set(true);
                if let Some(document) = editable {
                    conflict.set(document.checksum != kept.checksum);
                    document.checksum = kept.checksum;
                    document.crlf = kept.crlf;
                } else {
                    // A preview or failed load is never a baseline, even for an empty draft.
                    save_error.set(result.as_ref().err().cloned());
                }
                content.set(Some(result));
                return;
            }
            // Any draft left here is what the file already holds.
            if drafts.peek().get(&id).is_some() {
                drafts.write().remove(&id);
            }
            if let Some(document) = editable.filter(|_| edit) {
                draft.set(document.text.clone());
                editing.set(true);
            } else {
                editing.set(false);
            }
            content.set(Some(result));
        });
    });
    use_hook(|| reload.call(start_editing));

    let auth = use_context::<Signal<AuthState>>();
    let draft_file = file.clone();
    use_effect(move || {
        let text = draft.read();
        let content = content.read();
        let Some(Ok(document)) = content.as_ref().filter(|_| editing()) else {
            return;
        };
        if document.read_only.is_some() {
            return;
        }
        if document.text != *text {
            let auth = auth.peek();
            let Some(user) = &auth.user else { return };
            drafts.write().put(TextDraft {
                owner: user.id.clone(),
                file: draft_file.clone(),
                text: text.clone(),
                checksum: document.checksum.clone(),
                crlf: document.crlf,
            });
        } else if drafts.peek().get(&draft_file.id).is_some() {
            drafts.write().remove(&draft_file.id);
        }
    });

    let editable = matches!(&*content.read(), Some(Ok(document)) if document.read_only.is_none());
    let copy_only = restored() && !editable;
    let changed = move || {
        editing()
            && (copy_only
                || matches!(&*content.read(), Some(Ok(document)) if document.text != *draft.read()))
    };
    let mut leave = move |close: bool| {
        if saving() {
            return;
        }
        if changed() {
            discard.set(Some(close || copy_only));
        } else if close {
            on_close.call(());
        } else {
            editing.set(false);
            save_ok.set(false);
            save_error.set(None);
        }
    };

    use_window_keydown(move |e| {
        if e.key() == "Escape" && !*editing.peek() {
            on_close.call(());
        }
    });

    let download_path = format!("/files/{}/download", file.id);
    let download_url = api::authenticated_media_url(&download_path);
    let native_download_path = download_path.clone();
    let native_download_name = file.name.clone();
    let native_download_mime = file.mime_type.clone();

    let file_to_save = file.clone();
    let start_save = use_callback(move |overwrite: bool| {
        let Some(Ok(document)) = content.peek().clone() else {
            return;
        };
        if document.read_only.is_some() || *saving.peek() {
            return;
        }
        let file = file_to_save.clone();
        saving.set(true);
        save_error.set(None);
        save_ok.set(false);
        conflict.set(false);
        spawn(async move {
            let text = draft.peek().clone();
            let based_on = document.checksum.as_deref().filter(|_| !overwrite);
            match save(&file, &document.to_stored(&text), based_on).await {
                Ok(stored) => {
                    // What was typed since then still counts as a change.
                    content.set(Some(Ok(Document {
                        text,
                        checksum: stored.checksum_sha256,
                        ..document
                    })));
                    save_ok.set(true);
                    restored.set(false);
                }
                Err(SaveError::Changed) => conflict.set(true),
                Err(SaveError::Other(e)) => save_error.set(Some(e)),
            }
            saving.set(false);
        });
    });
    let (modal_width, modal_height) = if editing() {
        ("max-w-7xl", "h-[100dvh] sm:h-[85vh]")
    } else {
        ("max-w-4xl", "max-h-[85vh]")
    };

    rsx! {
        // Backdrop
        div {
            class: if editing() {
                "fixed inset-0 z-[60] bg-black/60 flex items-center justify-center p-0 sm:p-4"
            } else {
                "fixed inset-0 z-[60] bg-black/60 flex items-center justify-center p-4"
            },
            onclick: move |_| {
                if !editing() { on_close.call(()); }
            },

            // Modal box — when editing (full-bleed on mobile) add safe-area
            // padding so header/footer clear the Android system bars.
            div {
                class: "modal-box w-full {modal_width} {modal_height} flex flex-col rounded-none sm:rounded-2xl",
                style: if editing() {
                    "padding-top: calc(1.5rem + env(safe-area-inset-top)); padding-bottom: calc(1.5rem + env(safe-area-inset-bottom))"
                } else {
                    ""
                },
                onclick: move |e| e.stop_propagation(),

                // Header
                div { class: "flex items-center justify-between mb-4",
                    h3 { class: "font-bold text-lg truncate", "{file_name}" }
                    div { class: "flex items-center gap-2",
                        if markdown && editing() && !copy_only {
                            span { class: "badge badge-info badge-sm", "Editing" }
                        }
                        button {
                            class: if editing() { "btn btn-ghost btn-sm" } else { "btn btn-ghost btn-circle btn-sm" },
                            title: if editing() { "Stop editing" } else { "Close" },
                            disabled: saving(),
                            onclick: move |_| {
                                let close = !editing();
                                leave(close);
                            },
                            if editing() {
                                "Back"
                            } else {
                                IconX {}
                            }
                        }
                    }
                }

                // Body
                crate::components::unsaved_text::DraftStorageWarning {}
                match content() {
                    _ if copy_only => rsx! {
                        textarea {
                            class: "textarea textarea-bordered w-full flex-1 font-mono text-sm resize-none",
                            readonly: true,
                            value: "{draft}",
                        }
                        div { class: "alert alert-info text-sm",
                            "This is your unsaved text. You can copy it, but the file cannot be edited right now."
                            button { class: "btn btn-sm", onclick: move |_| reload.call(true), "Retry" }
                        }
                    },
                    None => rsx! {
                        div { class: "flex items-center justify-center flex-1 py-20",
                            span { class: "loading loading-spinner loading-lg" }
                        }
                    },
                    Some(Err(err)) => rsx! {
                        div { class: "alert alert-error",
                            span { class: "flex-1 break-words", "{err}" }
                            button {
                                class: "btn btn-sm",
                                onclick: move |_| reload.call(start_editing),
                                "Retry"
                            }
                        }
                    },
                    Some(Ok(Document { text, .. })) => {
                        if editing() && markdown {
                            // Split editor: textarea + live preview
                            let preview_html = render_markdown(&draft());
                            rsx! {
                                div { class: "flex flex-col sm:flex-row gap-4 flex-1 overflow-hidden min-h-0",
                                    // Editor pane
                                    div { class: "flex-1 flex flex-col min-w-0 min-h-0",
                                        div { class: "text-xs font-semibold text-base-content/60 mb-1", "Source" }
                                        textarea {
                                            class: "textarea textarea-bordered w-full flex-1 font-mono text-sm resize-none",
                                            value: "{draft}",
                                            oninput: move |e| {
                                                draft.set(e.value());
                                                save_ok.set(false);
                                            },
                                        }
                                    }
                                    // Preview pane
                                    div { class: "flex-1 flex flex-col min-w-0 min-h-0",
                                        div { class: "text-xs font-semibold text-base-content/60 mb-1", "Preview" }
                                        div {
                                            class: "prose prose-sm max-w-none overflow-auto flex-1 bg-base-200 rounded p-4",
                                            dangerous_inner_html: "{preview_html}",
                                        }
                                    }
                                }
                            }
                        } else if editing() {
                            // Plain text editor (full width)
                            rsx! {
                                div { class: "flex-1 flex flex-col overflow-hidden min-h-0",
                                    textarea {
                                        class: "textarea textarea-bordered w-full flex-1 font-mono text-sm resize-none",
                                        value: "{draft}",
                                        oninput: move |e| {
                                            draft.set(e.value());
                                            save_ok.set(false);
                                        },
                                    }
                                }
                            }
                        } else if markdown {
                            // Read-only rendered markdown
                            let rendered = render_markdown(&text);
                            rsx! {
                                div {
                                    class: "prose prose-sm max-w-none overflow-auto flex-1 bg-base-200 rounded p-4",
                                    dangerous_inner_html: "{rendered}",
                                }
                            }
                        } else {
                            // Plain text read-only
                            rsx! {
                                pre {
                                    class: "bg-base-200 rounded p-4 text-sm overflow-auto flex-1 font-mono whitespace-pre-wrap break-all",
                                    "{text}"
                                }
                            }
                        }
                    },
                }

                if let Some(Ok(Document { read_only: Some(reason), .. })) = &*content.read() {
                    p { class: "text-sm text-base-content/60 mt-2", "{reason}" }
                }

                // Footer
                div { class: "modal-action flex-wrap gap-2",
                    if let Some(err) = save_error() {
                        div { class: "alert alert-error alert-sm text-sm flex-1 break-words", "{err}" }
                    }
                    if conflict() {
                        div { class: "alert alert-warning text-sm flex-1",
                            span { class: "flex-1", "Somebody changed this file since you opened it. The version history keeps whatever you replace." }
                            button {
                                class: "btn btn-sm",
                                onclick: move |_| {
                                    drafts.write().remove(&file_id.read());
                                    reload.call(true);
                                },
                                "Discard mine"
                            }
                            button {
                                class: "btn btn-sm",
                                onclick: move |_| start_save.call(true),
                                "Replace theirs"
                            }
                        }
                    }
                    if restored() && editable && !conflict() && save_error().is_none() {
                        div { class: "alert alert-info alert-sm text-sm", "This is your text from before. It is not saved yet." }
                    }
                    if save_ok() && !changed() {
                        div { class: "alert alert-success alert-sm text-sm", "Saved" }
                    }

                    if editing() && editable {
                        button {
                            class: "btn btn-primary",
                            disabled: saving() || !changed(),
                            onclick: move |_| start_save.call(false),
                            if saving() {
                                span { class: "loading loading-spinner loading-sm" }
                            }
                            "Save"
                        }
                    } else if editable {
                        button {
                            class: "btn btn-primary",
                            onclick: move |_| {
                                if let Some(Ok(document)) = &*content.peek() {
                                    draft.set(document.text.clone());
                                }
                                editing.set(true);
                                save_ok.set(false);
                            },
                            "Edit"
                        }
                    }

                    a {
                        class: "btn btn-ghost",
                        href: "{download_url}",
                        download: "{file.name}",
                        onclick: move |e| {
                            if api::download_external_file_native(&native_download_path, &native_download_name, &native_download_mime) {
                                e.prevent_default();
                            }
                        },
                        "Download"
                    }
                    button {
                        class: "btn",
                        disabled: saving(),
                        onclick: move |_| leave(true),
                        "Close"
                    }
                }
            }
        }

        if let Some(close) = discard() {
            ConfirmDialog {
                title: "Discard your changes?",
                text: "What you changed since the last save will be lost.",
                confirm: "Discard",
                on_confirm: move |_| {
                    drafts.write().remove(&file_id.read());
                    editing.set(false);
                    restored.set(false);
                    save_ok.set(false);
                    save_error.set(None);
                    conflict.set(false);
                    if close {
                        on_close.call(());
                    }
                },
                on_close: move |_| discard.set(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{is_safe_url, render_markdown, Document};

    #[test]
    fn documents_cannot_run_scripts() {
        let html = render_markdown("<script>alert(1)</script>\n\na <img src=x onerror=alert(1)> b");
        assert!(!html.contains("<script"));
        assert!(!html.contains("<img"));
        let html = render_markdown("[a](javascript:alert(1)) [b](https://example.org)");
        assert!(!html.contains("javascript"));
        assert!(html.contains("href=\"https://example.org\""));
    }

    #[test]
    fn only_harmless_links_are_followed() {
        for url in [
            "https://a.b",
            "HTTP://a.b",
            "mailto:a@b.c",
            "#x",
            "a/b:c",
            "notes.md",
        ] {
            assert!(is_safe_url(url), "{url}");
        }
        for url in [
            "javascript:x",
            "java\tscript:x",
            " javascript:x",
            "data:text/html,x",
        ] {
            assert!(!is_safe_url(url), "{url}");
        }
    }

    #[test]
    fn line_endings_survive_editing() {
        let windows = Document::from_bytes(b"a\r\nb\r\n".to_vec(), false, None);
        assert_eq!(windows.text, "a\nb\n");
        assert_eq!(windows.to_stored("a\nc\n"), "a\r\nc\r\n");
        let unix = Document::from_bytes(b"a\nb".to_vec(), false, None);
        assert_eq!(unix.to_stored(&unix.text), "a\nb");
    }

    #[test]
    fn only_whole_utf8_files_can_be_edited() {
        assert!(Document::from_bytes(b"a".to_vec(), false, None)
            .read_only
            .is_none());
        assert!(Document::from_bytes(vec![0xe9], false, None)
            .read_only
            .is_some());
        assert!(Document::from_bytes(b"a".to_vec(), true, None)
            .read_only
            .is_some());
    }
}
