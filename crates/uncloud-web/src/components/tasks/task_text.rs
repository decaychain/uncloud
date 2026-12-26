use dioxus::prelude::*;
use uncloud_common::{TaskResponse, UpdateTaskRequest};

use crate::hooks::use_tasks;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum TextField {
    Title,
    Description,
    Note,
}

impl TextField {
    fn value(self, task: &TaskResponse) -> &str {
        match self {
            Self::Title => &task.title,
            Self::Description => task.description.as_deref().unwrap_or_default(),
            Self::Note => task.status_note.as_deref().unwrap_or_default(),
        }
    }

    /// The text as it is saved. Only descriptions keep surrounding space.
    fn normalize(self, text: &str) -> &str {
        match self {
            Self::Description => text,
            Self::Title | Self::Note => text.trim(),
        }
    }

    fn request(self, text: String, expected: String) -> UpdateTaskRequest {
        let mut req = UpdateTaskRequest::default();
        match self {
            Self::Title => {
                req.title = Some(text);
                req.expected_title = Some(expected);
            }
            Self::Description => {
                req.description = Some(text);
                req.expected_description = Some(expected);
            }
            Self::Note => {
                req.status_note = Some(text);
                req.expected_status_note = Some(expected);
            }
        }
        req
    }
}

#[derive(Clone)]
pub(super) struct Draft {
    original: String,
    text: String,
}

impl Draft {
    pub(super) fn changed_text(&self, field: TextField) -> Option<&str> {
        (field.normalize(&self.text) != field.normalize(&self.original)).then_some(&self.text)
    }
}

/// Idle fields render directly from the task. An edit owns its original value
/// through failed attempts, even if a refresh arrives while focus is elsewhere.
#[component]
pub(super) fn TaskText(
    field: TextField,
    mut task: Signal<Option<TaskResponse>>,
    mut draft: Signal<Option<Draft>>,
    can_edit: bool,
    on_unavailable: EventHandler<()>,
    on_updated: EventHandler<()>,
) -> Element {
    let mut editing = use_signal(|| false);
    let mut saving = use_signal(|| false);
    let mut failure = use_signal(|| None::<String>);

    let begin = use_callback(move |()| {
        if !can_edit || saving() {
            return;
        }
        if draft.peek().is_none() {
            let Some(t) = task.peek().as_ref().cloned() else {
                return;
            };
            let original = field.value(&t).to_owned();
            draft.set(Some(Draft {
                text: original.clone(),
                original,
            }));
        }
        editing.set(true);
    });
    let discard = use_callback(move |()| {
        editing.set(false);
        draft.set(None);
        failure.set(None);
    });
    // An explicit overwrite is conditional on the exact version displayed
    // in the conflict message, in case another edit arrives before the click.
    let submit = use_callback(move |overwrite: Option<String>| {
        if !can_edit || saving() || (!editing() && overwrite.is_none()) {
            return;
        }
        editing.set(false);
        let Some(mut pending) = draft.peek().clone() else {
            return;
        };
        let Some(current) = task.peek().as_ref().cloned() else {
            return;
        };
        let saved = field.value(&current);
        pending.text = field.normalize(&pending.text).to_owned();
        if pending.text == field.normalize(&pending.original)
            || pending.text == saved
            || (field == TextField::Title && pending.text.is_empty())
        {
            discard.call(());
            return;
        }
        if let Some(expected) = overwrite {
            pending.original = expected;
            draft.set(Some(pending.clone()));
        }
        if pending.original != saved {
            failure.set(Some("This field changed elsewhere.".into()));
            return;
        }
        let req = field.request(pending.text.clone(), pending.original);
        saving.set(true);
        spawn(async move {
            match use_tasks::update_task(&current.id, &req).await {
                Ok(updated) => {
                    task.set(Some(updated));
                    discard.call(());
                    on_updated.call(());
                }
                Err(message) => {
                    // A missed event can leave the panel behind the server.
                    // Keep the draft even when the network is still down.
                    let arrived = match use_tasks::get_task(&current.id).await {
                        Ok(Some(latest)) => {
                            let matches = field.value(&latest) == pending.text;
                            task.set(Some(latest));
                            matches
                        }
                        Ok(None) => {
                            on_unavailable.call(());
                            return;
                        }
                        Err(_) => false,
                    };
                    if arrived {
                        discard.call(());
                        on_updated.call(());
                    } else {
                        failure.set(Some(message));
                    }
                }
            }
            saving.set(false);
        });
    });

    // The answer to a save can get lost on the way back. A later refresh then
    // brings the text in, and there is nothing left to retry.
    use_effect(move || {
        let arrived = failure.read().is_some()
            && !editing()
            && !saving()
            && match (draft.read().as_ref(), task.read().as_ref()) {
                (Some(d), Some(t)) => field.normalize(&d.text) == field.value(t),
                _ => false,
            };
        if arrived {
            discard.call(());
        }
    });

    // A field that gets locked never loses focus, so the edit is ended here.
    use_effect(use_reactive!(|can_edit| {
        if can_edit || !*editing.peek() {
            return;
        }
        let changed = draft
            .peek()
            .as_ref()
            .is_some_and(|d| d.changed_text(field).is_some());
        if changed {
            editing.set(false);
            failure.set(Some("Your permission to edit was removed.".into()));
        } else {
            discard.call(());
        }
    }));

    let Some(current) = task.read().as_ref().cloned() else {
        return rsx! {};
    };
    let saved = field.value(&current).to_owned();
    let local = draft();
    let value = local
        .as_ref()
        .filter(|_| can_edit)
        .map_or(&saved, |d| &d.text);
    let input = move |e: FormEvent| {
        if let Some(d) = draft.write().as_mut() {
            d.text = e.value();
        }
    };
    // Browsers honour `autofocus` only once per page.
    let focus = move |e: MountedEvent| async move {
        let _ = e.set_focus(true).await;
    };
    rsx! {
        match field {
            TextField::Title => rsx! {
                if editing() && can_edit {
                    input {
                        class: "input input-bordered input-sm w-full text-lg font-bold",
                        value: "{value}",
                        onmounted: focus,
                        oninput: input,
                        onkeydown: move |e| match e.key() {
                            Key::Enter => submit.call(None),
                            Key::Escape => discard.call(()),
                            _ => (),
                        },
                        onblur: move |_| submit.call(None),
                    }
                } else {
                    h2 {
                        class: "text-lg font-bold cursor-pointer hover:text-primary",
                        onclick: move |_| begin.call(()),
                        "{saved}"
                    }
                }
            },
            TextField::Description => rsx! {
                if editing() && can_edit {
                    textarea {
                        class: "textarea textarea-bordered w-full min-h-[6rem]",
                        value: "{value}",
                        onmounted: focus,
                        oninput: input,
                        onblur: move |_| submit.call(None),
                        onkeydown: move |e| {
                            if e.key() == Key::Escape { discard.call(()); }
                        },
                    }
                } else {
                    div {
                        class: "min-h-[3rem] p-2 rounded cursor-pointer hover:bg-base-200 text-sm whitespace-pre-wrap",
                        onclick: move |_| begin.call(()),
                        if saved.is_empty() {
                            span { class: "text-base-content/40 italic", "Add a description..." }
                        } else {
                            "{saved}"
                        }
                    }
                }
            },
            TextField::Note => rsx! {
                input {
                    class: "input input-bordered input-sm w-full",
                    r#type: "text",
                    placeholder: "e.g. waiting for delivery...",
                    disabled: saving() || !can_edit,
                    value: "{value}",
                    onfocus: move |_| begin.call(()),
                    oninput: input,
                    onblur: move |_| submit.call(None),
                }
            },
        }
        if let (Some(message), Some(d)) = (failure(), local.as_ref()) {
            if !editing() && !saving() {
                div { class: "alert alert-error mt-2 text-sm flex flex-col items-start break-words",
                    if d.original != saved {
                        p { "This field changed elsewhere." }
                        p { class: "whitespace-pre-wrap", "Saved version: {saved}" }
                    } else {
                        p { "Could not save. {message}" }
                    }
                    p { class: "whitespace-pre-wrap", "Your draft: {d.text}" }
                    div { class: "flex flex-wrap gap-2",
                        button { class: "btn btn-sm", onclick: move |_| discard.call(()), "Discard draft" }
                        if can_edit {
                            button {
                                class: "btn btn-sm",
                                onclick: {
                                    let expected = saved.clone();
                                    move |_| submit.call(Some(expected.clone()))
                                },
                                if d.original != saved { "Use my version" } else { "Retry" }
                            }
                        }
                    }
                }
            }
        }
    }
}
