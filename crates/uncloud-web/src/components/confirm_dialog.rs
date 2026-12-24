use dioxus::prelude::*;

#[component]
pub fn ConfirmDialog(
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
