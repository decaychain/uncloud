use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dioxus::core::{spawn_forever, use_drop};
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use uncloud_common::{
    MailComposeMode, MailDraftAttachmentResponse, MailDraftResponse, MailIdentityResponse,
    MailSentCopyStatus, SendMailMessageRequest,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::HtmlInputElement;

use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::{IconChevronRight, IconPaperclip, IconSend, IconX};
use crate::hooks::use_mail;
use crate::mail_text::{identity_label, non_empty, parse_addresses, start_body_html, ComposeForm};
use crate::state::MailAccountDirtyTick;

const EDITOR_ID: &str = "mail-compose-editor";
const ATTACHMENT_INPUT_ID: &str = "mail-compose-attachment-input";
const AUTOSAVE_DELAY_MS: u32 = 1_200;

/// What a compose window opens with. It does not change while the window is
/// open; a new message gets a new session and with it a new window.
#[derive(Clone, PartialEq)]
pub struct ComposeStart {
    pub session: u64,
    pub account_id: String,
    pub account_label: String,
    pub form: ComposeForm,
    pub draft: Option<MailDraftResponse>,
    /// The quoted message. The window puts the sender's signature above it.
    pub quote_html: Option<String>,
    pub copy_attachments: bool,
}

/// Saves one draft, one request at a time. It outlives the window, so that
/// leaving the page neither loses the last edits nor stores the draft twice.
struct DraftSaver {
    account_id: String,
    draft_id: RefCell<Option<String>>,
    form: RefCell<ComposeForm>,
    saved: RefCell<ComposeForm>,
    running: Cell<bool>,
    /// Sent or discarded: saving again would bring the draft back.
    finished: Cell<bool>,
    window_open: Cell<bool>,
}

impl DraftSaver {
    fn is_dirty(&self) -> bool {
        !self.finished.get() && *self.form.borrow() != *self.saved.borrow()
    }

    fn draft_id(&self) -> Option<String> {
        self.draft_id.borrow().clone()
    }

    async fn wait_until_idle(&self) {
        while self.running.get() {
            TimeoutFuture::new(50).await;
        }
    }

    /// Saves until the stored draft matches the form, including edits made
    /// while a request was under way. `create` stores an unchanged form too.
    async fn save(&self, create: bool) -> Result<Option<MailDraftResponse>, String> {
        self.wait_until_idle().await;
        self.running.set(true);
        let mut stored = None;
        let mut result = Ok(());
        while self.is_dirty() || (create && self.draft_id().is_none() && !self.finished.get()) {
            let form = self.form.borrow().clone();
            let request = form.to_draft_request();
            let response = match self.draft_id() {
                Some(id) => use_mail::update_draft(&id, &request).await,
                None => use_mail::create_draft(&self.account_id, &request).await,
            };
            match response {
                Ok(draft) => {
                    self.draft_id.replace(Some(draft.id.clone()));
                    self.saved.replace(form);
                    stored = Some(draft);
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        self.running.set(false);
        result.map(|()| stored)
    }
}

struct EditorListener {
    cb: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for EditorListener {
    fn drop(&mut self) {
        if let Some(win) = web_sys::window() {
            let f: &js_sys::Function = self.cb.as_ref().unchecked_ref();
            let _ = win.remove_event_listener_with_callback("uncloud:mail-editor-change", f);
        }
    }
}

fn call_editor(function: &str, argument: Option<&str>) {
    let argument = argument
        .map(|argument| format!(", {}", js_string(argument)))
        .unwrap_or_default();
    let _ = js_sys::eval(&format!(
        "window.UncloudMailEditor && window.UncloudMailEditor.{function}({}{argument});",
        js_string(EDITOR_ID)
    ));
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

fn detail_value(detail: &JsValue, key: &str) -> JsValue {
    js_sys::Reflect::get(detail, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn attachment_input() -> Option<HtmlInputElement> {
    web_sys::window()?
        .document()?
        .get_element_by_id(ATTACHMENT_INPUT_ID)?
        .dyn_into()
        .ok()
}

fn signature_of(identities: &[MailIdentityResponse], id: &str) -> Option<String> {
    identities
        .iter()
        .find(|identity| identity.id == id)?
        .signature
        .clone()
}

fn upsert_draft(mut drafts: Signal<Vec<MailDraftResponse>>, incoming: MailDraftResponse) {
    let mut rows = drafts.peek().clone();
    rows.retain(|draft| draft.id != incoming.id);
    rows.push(incoming);
    rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    drafts.set(rows);
}

/// Shows a message on the mail page, which may be gone by the time a request
/// that outlived it comes back.
fn show(mut target: Signal<Option<String>>, message: String) {
    if let Ok(mut target) = target.try_write() {
        *target = Some(message);
    }
}

fn compose_title(mode: MailComposeMode) -> &'static str {
    match mode {
        MailComposeMode::New => "New message",
        MailComposeMode::Reply => "Reply",
        MailComposeMode::ReplyAll => "Reply all",
        MailComposeMode::Forward => "Forward",
    }
}

fn sent_notice(status: MailSentCopyStatus) -> &'static str {
    match status {
        MailSentCopyStatus::ProviderSaved | MailSentCopyStatus::Appended => "Message sent",
        MailSentCopyStatus::SkippedNoSentFolder => {
            "Message sent. No copy was kept, because this account has no Sent folder."
        }
        MailSentCopyStatus::Failed => {
            "Message sent, but the copy for the Sent folder could not be stored."
        }
    }
}

fn attachment_meta(attachment: &MailDraftAttachmentResponse) -> String {
    let size = uncloud_common::validation::format_bytes(attachment.size_bytes as i64);
    match non_empty(&attachment.content_type) {
        Some(content_type) => format!("{size} | {content_type}"),
        None => size,
    }
}

/// Render it in a list keyed by `start.session`: only then does a new message
/// get a window of its own instead of the state of the previous one.
#[component]
pub fn ComposeWindow(
    start: ComposeStart,
    identities: Vec<MailIdentityResponse>,
    drafts: Signal<Vec<MailDraftResponse>>,
    open_draft_id: Signal<Option<String>>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    on_close: EventHandler<()>,
) -> Element {
    let mut drafts = drafts;
    let mut open_draft_id = open_draft_id;
    let mut dirty_tick = use_context::<Signal<MailAccountDirtyTick>>();
    let start = use_hook(|| start.clone());
    let first_form = use_hook(|| {
        let mut form = start.form.clone();
        if start.draft.is_none() {
            let signature = signature_of(&identities, &form.identity_id);
            form.body_html = start_body_html(signature.as_deref(), start.quote_html.as_deref());
        }
        form
    });
    let mut form = use_signal(|| first_form.clone());
    // The text as the editor renders it before anything is typed.
    let mut untouched_html = use_signal(|| None::<String>);
    let mut attachments = use_signal(|| {
        start
            .draft
            .as_ref()
            .map(|draft| draft.attachments.clone())
            .unwrap_or_default()
    });
    let mut saving = use_signal(|| false);
    let mut attaching = use_signal(|| false);
    let mut sending = use_signal(|| false);
    let mut has_draft = use_signal(|| start.draft.is_some());
    // Shown inside the window: a floating message would cover the send button.
    let mut problem = use_signal(|| None::<String>);
    let mut confirm_discard = use_signal(|| false);
    let mut edits = use_signal(|| 0u64);

    let saver = use_hook(|| {
        Rc::new(DraftSaver {
            account_id: start.account_id.clone(),
            draft_id: RefCell::new(start.draft.as_ref().map(|draft| draft.id.clone())),
            form: RefCell::new(first_form.clone()),
            saved: RefCell::new(first_form.clone()),
            running: Cell::new(false),
            finished: Cell::new(false),
            window_open: Cell::new(true),
        })
    });

    use_hook(|| {
        let saver = saver.clone();
        let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            let Some(event) = event.dyn_ref::<web_sys::CustomEvent>() else {
                return;
            };
            let detail = event.detail();
            let text = |key: &str| detail_value(&detail, key).as_string().unwrap_or_default();
            if text("id") != EDITOR_ID {
                return;
            }
            let (html, plain) = (text("html"), text("text"));
            if detail_value(&detail, "initial").is_truthy() {
                let mut saved = saver.saved.borrow_mut();
                saved.body_html = html.clone();
                saved.body_text = plain.clone();
                drop(saved);
                untouched_html.set(Some(html.clone()));
            }
            if form.peek().body_html != html || form.peek().body_text != plain {
                let mut form = form.write();
                form.body_html = html;
                form.body_text = plain;
            }
        });
        if let Some(win) = web_sys::window() {
            let f: &js_sys::Function = cb.as_ref().unchecked_ref();
            let _ = win.add_event_listener_with_callback("uncloud:mail-editor-change", f);
        }
        Rc::new(EditorListener { cb })
    });
    use_effect({
        let html = first_form.body_html.clone();
        let saver = saver.clone();
        move || {
            open_draft_id.set(saver.draft_id());
            call_editor("mount", Some(&html));
        }
    });

    let save = {
        let saver = saver.clone();
        move |create: bool| {
            let saver = saver.clone();
            saving.set(true);
            spawn_forever(async move {
                let result = saver.save(create).await;
                if !saver.window_open.get() {
                    if let Err(e) = result {
                        show(error, format!("The draft could not be saved. {e}"));
                    }
                    return;
                }
                saving.set(false);
                match result {
                    Ok(Some(draft)) => {
                        problem.set(None);
                        has_draft.set(true);
                        open_draft_id.set(Some(draft.id.clone()));
                        upsert_draft(drafts, draft);
                    }
                    Ok(None) => {}
                    Err(e) => problem.set(Some(format!("The draft could not be saved. {e}"))),
                }
            });
        }
    };

    use_effect({
        let saver = saver.clone();
        let save = save.clone();
        move || {
            saver.form.replace(form());
            let edit = *edits.peek() + 1;
            edits.set(edit);
            if !saver.is_dirty() {
                return;
            }
            let mut save = save.clone();
            spawn(async move {
                TimeoutFuture::new(AUTOSAVE_DELAY_MS).await;
                if *edits.peek() == edit {
                    save(false);
                }
            });
        }
    });

    use_drop({
        let saver = saver.clone();
        move || {
            saver.window_open.set(false);
            call_editor("destroy", None);
            let draft_id = saver.draft_id();
            if let Ok(mut open) = open_draft_id.try_write() {
                if *open == draft_id {
                    *open = None;
                }
            }
            if saver.is_dirty() {
                // The list keeps the old text until it is loaded again, and
                // opening that would undo the last edits.
                if let Ok(mut rows) = drafts.try_write() {
                    rows.retain(|row| Some(&row.id) != draft_id.as_ref());
                }
                spawn_forever(async move {
                    if let Err(e) = saver.save(false).await {
                        show(error, format!("The draft could not be saved. {e}"));
                    }
                    let next = dirty_tick.peek().0 + 1;
                    dirty_tick.set(MailAccountDirtyTick(next));
                });
            }
        }
    });

    // Adding files needs a stored draft to put them on.
    let attach = {
        let saver = saver.clone();
        move |files: Option<Vec<web_sys::File>>| {
            let saver = saver.clone();
            attaching.set(true);
            problem.set(None);
            spawn_forever(async move {
                let result = async {
                    saver.save(true).await?;
                    let draft_id = saver.draft_id().ok_or("The draft is gone.")?;
                    if saver.window_open.get() {
                        has_draft.set(true);
                        open_draft_id.set(Some(draft_id.clone()));
                    }
                    let Some(files) = files else {
                        let copied = use_mail::copy_source_attachments(&draft_id).await?;
                        if saver.window_open.get() {
                            attachments.set(copied);
                        }
                        return Ok(());
                    };
                    for file in files {
                        let added = use_mail::upload_draft_attachment(&draft_id, &file).await?;
                        if saver.window_open.get() {
                            attachments.push(added);
                        }
                    }
                    Ok::<_, String>(())
                }
                .await;
                let rows = use_mail::list_drafts(&saver.account_id).await;
                if !saver.window_open.get() {
                    if let Err(e) = result {
                        show(error, e);
                    }
                    return;
                }
                if let Ok(rows) = rows {
                    // A failed request may have reached the server. Reconcile
                    // the visible selection before enabling Send again.
                    if result.is_err() {
                        let id = saver.draft_id();
                        if let Some(draft) = rows.iter().find(|row| Some(&row.id) == id.as_ref()) {
                            attachments.set(draft.attachments.clone());
                        }
                    }
                    drafts.set(rows);
                }
                if let Err(e) = result {
                    problem.set(Some(e));
                }
                attaching.set(false);
            });
        }
    };
    use_effect({
        let mut attach = attach.clone();
        let copy = start.copy_attachments;
        move || {
            if copy {
                attach(None);
            }
        }
    });

    let remove_attachment = {
        let account_id = start.account_id.clone();
        move |attachment: MailDraftAttachmentResponse| {
            let account_id = account_id.clone();
            spawn(async move {
                attaching.set(true);
                problem.set(None);
                match use_mail::delete_draft_attachment(&attachment.draft_id, &attachment.id).await
                {
                    Ok(()) => {
                        attachments.write().retain(|row| row.id != attachment.id);
                        if let Ok(rows) = use_mail::list_drafts(&account_id).await {
                            drafts.set(rows);
                        }
                    }
                    Err(e) => problem.set(Some(e)),
                }
                attaching.set(false);
            });
        }
    };

    let send = {
        let saver = saver.clone();
        move |_| {
            if let Some(reason) = form.peek().send_problem() {
                problem.set(Some(reason));
                return;
            }
            let saver = saver.clone();
            let form = form.peek().clone();
            let attachment_ids = attachments.peek().iter().map(|a| a.id.clone()).collect();
            sending.set(true);
            problem.set(None);
            spawn_forever(async move {
                saver.finished.set(true);
                saver.wait_until_idle().await;
                let draft_id = saver.draft_id();
                let request = SendMailMessageRequest {
                    identity_id: non_empty(&form.identity_id),
                    draft_id: draft_id.clone(),
                    to: parse_addresses(&form.to),
                    cc: parse_addresses(&form.cc),
                    bcc: parse_addresses(&form.bcc),
                    subject: form.subject,
                    body_text: form.body_text,
                    body_html: non_empty(&form.body_html),
                    in_reply_to: form.in_reply_to,
                    references: form.references,
                    attachment_ids: Some(attachment_ids),
                };
                match use_mail::send_message(&saver.account_id, &request).await {
                    Ok(sent) if saver.window_open.get() => {
                        drafts
                            .write()
                            .retain(|row| Some(&row.id) != draft_id.as_ref());
                        show(notice, sent_notice(sent.sent_copy_status).to_string());
                        on_close.call(());
                    }
                    Ok(sent) => {
                        show(notice, sent_notice(sent.sent_copy_status).to_string());
                        let next = dirty_tick.peek().0 + 1;
                        dirty_tick.set(MailAccountDirtyTick(next));
                    }
                    Err(e) => {
                        saver.finished.set(false);
                        let reason = format!("The message was not sent. {e}");
                        if saver.window_open.get() {
                            problem.set(Some(reason));
                            sending.set(false);
                        } else {
                            show(error, reason);
                            let _ = saver.save(true).await;
                            let next = dirty_tick.peek().0 + 1;
                            dirty_tick.set(MailAccountDirtyTick(next));
                        }
                    }
                }
            });
        }
    };

    let discard = {
        let saver = saver.clone();
        move |_| {
            let saver = saver.clone();
            saver.finished.set(true);
            spawn_forever(async move {
                saver.wait_until_idle().await;
                if let Some(id) = saver.draft_id() {
                    if let Err(e) = use_mail::delete_draft(&id).await {
                        saver.finished.set(false);
                        if saver.window_open.get() {
                            problem.set(Some(e));
                        }
                        return;
                    }
                    if saver.window_open.get() {
                        drafts.write().retain(|row| row.id != id);
                    }
                }
                if saver.window_open.get() {
                    on_close.call(());
                }
            });
        }
    };

    let change_identity = {
        let identities = identities.clone();
        let quote = start.quote_html.clone();
        let is_new = start.draft.is_none();
        move |e: Event<FormData>| {
            let id = e.value();
            // A signature is only swapped as long as nothing was written.
            let untouched = is_new && *untouched_html.peek() == Some(form.peek().body_html.clone());
            form.write().identity_id = id.clone();
            if untouched {
                let signature = signature_of(&identities, &id);
                let html = start_body_html(signature.as_deref(), quote.as_deref());
                call_editor("mount", Some(&html));
            }
        }
    };

    let current = form();
    let busy = sending() || attaching();
    let status = if sending() {
        "Sending"
    } else if attaching() {
        "Updating attachments"
    } else if saving() {
        "Saving draft"
    } else if current != *saver.saved.borrow() {
        "Not saved yet"
    } else if has_draft() {
        "Draft saved"
    } else {
        ""
    };
    let on_attachment_pick = {
        let mut attach = attach.clone();
        move |_| {
            let Some(input) = attachment_input() else {
                return;
            };
            let files: Vec<web_sys::File> = input
                .files()
                .map(|list| (0..list.length()).filter_map(|i| list.get(i)).collect())
                .unwrap_or_default();
            input.set_value("");
            if !files.is_empty() {
                attach(Some(files));
            }
        }
    };
    let mut save_draft = save.clone();

    rsx! {
        div { class: "flex min-h-0 flex-1 flex-col",
            div { class: "flex items-center gap-2 border-b border-base-300 px-4 py-3",
                button {
                    class: "btn btn-ghost btn-sm h-8 min-h-8 px-2 lg:hidden",
                    disabled: sending(),
                    onclick: move |_| on_close.call(()),
                    IconChevronRight { class: "h-4 w-4 rotate-180".to_string() }
                    span { "Messages" }
                }
                div { class: "min-w-0 flex-1 truncate text-lg font-semibold", "{compose_title(current.mode)}" }
                span { class: "text-xs text-base-content/50", "{status}" }
                button {
                    class: "btn btn-ghost btn-sm hidden h-8 min-h-8 lg:inline-flex",
                    disabled: sending(),
                    onclick: move |_| on_close.call(()),
                    "Close"
                }
            }

            fieldset {
                class: if sending() {
                    "pointer-events-none min-h-0 min-w-0 flex-1 overflow-y-auto p-4 opacity-60"
                } else {
                    "min-h-0 min-w-0 flex-1 overflow-y-auto p-4"
                },
                disabled: sending(),
                div { class: "grid gap-3",
                    label { class: "form-control",
                        span { class: "label-text", "From" }
                        select {
                            class: "select select-bordered w-full",
                            onchange: change_identity,
                            if identities.is_empty() {
                                option { value: "", "{start.account_label}" }
                            }
                            for identity in identities.iter() {
                                option {
                                    key: "{identity.id}",
                                    value: "{identity.id}",
                                    selected: identity.id == current.identity_id,
                                    {identity_label(identity)}
                                }
                            }
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text", "To" }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            inputmode: "email",
                            autocapitalize: "none",
                            value: "{current.to}",
                            placeholder: "one@example.com, two@example.com",
                            oninput: move |e| form.write().to = e.value(),
                        }
                    }
                    div { class: "grid gap-3 md:grid-cols-2",
                        label { class: "form-control",
                            span { class: "label-text", "Cc" }
                            input {
                                class: "input input-bordered",
                                r#type: "text",
                                inputmode: "email",
                                autocapitalize: "none",
                                value: "{current.cc}",
                                oninput: move |e| form.write().cc = e.value(),
                            }
                        }
                        label { class: "form-control",
                            span { class: "label-text", "Bcc" }
                            input {
                                class: "input input-bordered",
                                r#type: "text",
                                inputmode: "email",
                                autocapitalize: "none",
                                value: "{current.bcc}",
                                oninput: move |e| form.write().bcc = e.value(),
                            }
                        }
                    }
                    label { class: "form-control",
                        span { class: "label-text", "Subject" }
                        input {
                            class: "input input-bordered",
                            r#type: "text",
                            value: "{current.subject}",
                            oninput: move |e| form.write().subject = e.value(),
                        }
                    }
                    div {
                        span { class: "label-text", "Message" }
                        div { class: "mt-1 overflow-hidden rounded border border-base-300 bg-base-100",
                            input {
                                id: ATTACHMENT_INPUT_ID,
                                class: "hidden",
                                r#type: "file",
                                multiple: true,
                                onchange: on_attachment_pick,
                            }
                            div { class: "flex flex-wrap items-center gap-1 border-b border-base-300 bg-base-200/50 px-2 py-1.5",
                                EditorButton { title: "Bold", command: "bold", span { class: "font-bold", "B" } }
                                EditorButton { title: "Italic", command: "italic", span { class: "italic", "I" } }
                                EditorButton { title: "Underline", command: "underline", span { class: "underline", "U" } }
                                div { class: "mx-1 h-5 w-px bg-base-300" }
                                EditorButton { title: "Bulleted list", command: "bulletList", "UL" }
                                EditorButton { title: "Numbered list", command: "orderedList", "OL" }
                                EditorButton { title: "Quote", command: "blockquote", "Quote" }
                                EditorButton { title: "Link", command: "link", "Link" }
                                div { class: "mx-1 h-5 w-px bg-base-300" }
                                EditorButton { title: "Undo", command: "undo", "Undo" }
                                EditorButton { title: "Redo", command: "redo", "Redo" }
                                div { class: "mx-1 h-5 w-px bg-base-300" }
                                button {
                                    class: "btn btn-ghost btn-xs h-8 min-h-8 w-8 p-0",
                                    r#type: "button",
                                    title: "Attach files",
                                    "aria-label": "Attach files",
                                    disabled: busy,
                                    onclick: move |_| {
                                        if let Some(input) = attachment_input() {
                                            input.click();
                                        }
                                    },
                                    if attaching() {
                                        span { class: "loading loading-spinner loading-xs" }
                                    } else {
                                        IconPaperclip { class: "h-4 w-4".to_string() }
                                    }
                                }
                            }
                            div { id: EDITOR_ID, class: "uc-mail-editor-shell bg-base-100" }
                        }
                    }
                    if !attachments.read().is_empty() {
                        div { class: "rounded border border-base-300 bg-base-200/30 p-2",
                            div { class: "mb-1 text-xs font-semibold uppercase text-base-content/50", "Attachments" }
                            div { class: "grid gap-1",
                                for attachment in attachments() {
                                    div {
                                        key: "{attachment.id}",
                                        class: "flex items-center gap-2 rounded bg-base-100 px-2 py-1.5 text-sm",
                                        IconPaperclip { class: "h-4 w-4 shrink-0 text-base-content/50".to_string() }
                                        div { class: "min-w-0 flex-1",
                                            div { class: "truncate font-medium", "{attachment.filename}" }
                                            div { class: "truncate text-xs text-base-content/50", "{attachment_meta(&attachment)}" }
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs h-7 min-h-7 w-7 p-0",
                                            r#type: "button",
                                            title: "Remove attachment",
                                            "aria-label": "Remove {attachment.filename}",
                                            disabled: busy,
                                            onclick: {
                                                let remove = remove_attachment.clone();
                                                move |_| remove(attachment.clone())
                                            },
                                            IconX { class: "h-4 w-4".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(reason) = problem() {
                div { class: "flex items-start gap-2 border-t border-base-300 bg-error/10 px-4 py-2 text-sm text-error",
                    role: "alert",
                    span { class: "min-w-0 flex-1 break-words", "{reason}" }
                    button {
                        class: "btn btn-ghost btn-xs h-6 min-h-6 w-6 p-0",
                        r#type: "button",
                        title: "Dismiss",
                        "aria-label": "Dismiss",
                        onclick: move |_| problem.set(None),
                        IconX { class: "h-4 w-4".to_string() }
                    }
                }
            }
            div { class: "flex flex-wrap items-center justify-end gap-2 border-t border-base-300 px-4 py-3",
                button {
                    class: "btn btn-ghost text-error",
                    disabled: busy,
                    onclick: {
                        let saver = saver.clone();
                        move |_| {
                            if saver.is_dirty() || has_draft() {
                                confirm_discard.set(true);
                            } else {
                                on_close.call(());
                            }
                        }
                    },
                    "Discard"
                }
                button {
                    class: "btn",
                    disabled: busy || saving(),
                    onclick: move |_| save_draft(true),
                    "Save draft"
                }
                button {
                    class: "btn btn-primary gap-2",
                    disabled: busy,
                    onclick: send,
                    if sending() {
                        span { class: "loading loading-spinner loading-xs" }
                    } else {
                        IconSend { class: "h-4 w-4".to_string() }
                    }
                    span { "Send" }
                }
            }
        }

        if confirm_discard() {
            ConfirmDialog {
                title: "Discard this message?",
                text: "The draft and its attachments are deleted for good.",
                confirm: "Discard",
                on_confirm: discard,
                on_close: move |_| confirm_discard.set(false),
            }
        }
    }
}

#[component]
fn EditorButton(title: String, command: String, children: Element) -> Element {
    rsx! {
        button {
            class: "btn btn-ghost btn-xs h-8 min-h-8 min-w-8 px-2",
            r#type: "button",
            title: "{title}",
            "aria-label": "{title}",
            onclick: move |_| call_editor("command", Some(&command)),
            {children}
        }
    }
}
