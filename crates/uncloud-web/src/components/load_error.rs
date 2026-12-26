use dioxus::prelude::*;

use crate::components::icons::IconAlertTriangle;

/// Shown in place of content that could not be loaded.
#[component]
pub fn LoadError(title: String, message: String, on_retry: EventHandler<()>) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-20 gap-3",
            IconAlertTriangle { class: "w-12 h-12 text-warning".to_string() }
            h3 { class: "text-lg font-semibold", "{title}" }
            p { class: "text-base-content/60 break-words", "{message}" }
            button { class: "btn btn-sm", onclick: move |_| on_retry.call(()), "Retry" }
        }
    }
}
