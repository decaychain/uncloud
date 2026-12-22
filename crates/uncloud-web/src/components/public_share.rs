use dioxus::prelude::*;
use uncloud_common::{
    validation::format_bytes, PublicShareContentsResponse, PublicShareResponse, ShareResourceType,
};

use crate::components::icons::{
    IconAlertTriangle, IconDownload, IconFile, IconFolder, IconLink, IconLock,
};
use crate::hooks::use_shares;

/// Landing page behind a public share link. Rendered outside the main layout
/// and usable without an account.
#[component]
pub fn PublicSharePage(token: String) -> Element {
    let mut refresh = use_signal(|| 0u32);
    let share = use_resource({
        let token = token.clone();
        move || {
            let _ = refresh();
            let token = token.clone();
            async move { use_shares::public_share(&token).await }
        }
    });

    let body = match &*share.read() {
        None => rsx! {
            div { class: "flex justify-center py-10",
                span { class: "loading loading-spinner loading-lg" }
            }
        },
        Some(Err(message)) => rsx! {
            div { class: "flex flex-col items-center gap-3 py-6 text-center",
                IconAlertTriangle { class: "w-10 h-10 text-warning".to_string() }
                h1 { class: "text-lg font-semibold", "This link is not available" }
                p { class: "text-sm text-base-content/60", "{message}" }
            }
        },
        Some(Ok(share)) if !share.unlocked => rsx! {
            PasswordForm { token: token.clone(), on_unlocked: move |_| refresh += 1 }
        },
        Some(Ok(share)) => match share.resource_type {
            ShareResourceType::File => rsx! {
                SharedFile { token: token.clone(), share: share.clone() }
            },
            ShareResourceType::Folder => rsx! {
                SharedFolder { token: token.clone() }
            },
        },
    };

    rsx! {
        div {
            class: "flex flex-col items-center min-h-screen bg-base-200 px-4",
            style: "padding-top: calc(2rem + env(safe-area-inset-top)); padding-bottom: calc(2rem + env(safe-area-inset-bottom))",
            div { class: "flex items-center gap-2 mb-4 text-base-content/60",
                IconLink { class: "w-5 h-5".to_string() }
                span { class: "font-semibold", "Shared via Uncloud" }
            }
            div { class: "card bg-base-100 shadow-xl w-full max-w-2xl",
                div { class: "card-body", {body} }
            }
        }
    }
}

#[component]
fn PasswordForm(token: String, on_unlocked: EventHandler<()>) -> Element {
    let mut password = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);

    let on_submit = move |evt: Event<FormData>| {
        evt.prevent_default();
        let token = token.clone();
        spawn(async move {
            loading.set(true);
            error.set(None);
            let result = use_shares::unlock_public_share(&token, &password()).await;
            loading.set(false);
            match result {
                Ok(()) => on_unlocked.call(()),
                Err(e) => {
                    password.set(String::new());
                    error.set(Some(e));
                }
            }
        });
    };

    rsx! {
        form { class: "flex flex-col gap-4 w-full max-w-sm mx-auto", onsubmit: on_submit,
            div { class: "flex flex-col items-center gap-2 text-center",
                IconLock { class: "w-10 h-10 text-base-content/40".to_string() }
                h1 { class: "text-lg font-semibold", "Password required" }
                p { class: "text-sm text-base-content/60",
                    "Enter the password you were given with this link."
                }
            }
            if let Some(message) = error() {
                div { class: "alert alert-error text-sm", span { "{message}" } }
            }
            input {
                class: "input input-bordered w-full",
                r#type: "password",
                aria_label: "Share password",
                value: "{password}",
                oninput: move |evt| password.set(evt.value()),
                required: true,
            }
            button {
                class: "btn btn-primary w-full",
                r#type: "submit",
                disabled: loading(),
                if loading() {
                    span { class: "loading loading-spinner loading-sm" }
                }
                "Open"
            }
        }
    }
}

#[component]
fn SharedFile(token: String, share: PublicShareResponse) -> Element {
    let size = share.size_bytes.map(format_bytes).unwrap_or_default();
    rsx! {
        div { class: "flex flex-col items-center gap-4 py-4 text-center",
            IconFile { class: "w-12 h-12 text-base-content/40".to_string() }
            div { class: "w-full min-w-0",
                h1 { class: "text-lg font-semibold break-words", "{share.name}" }
                p { class: "text-sm text-base-content/60", "{size}" }
            }
            a {
                class: "btn btn-primary",
                href: use_shares::public_download_url(&token, None),
                IconDownload {}
                "Download"
            }
        }
    }
}

#[component]
fn SharedFolder(token: String) -> Element {
    let mut folder_id = use_signal(|| None::<String>);
    let contents = use_resource({
        let token = token.clone();
        move || {
            let token = token.clone();
            let folder_id = folder_id();
            async move { use_shares::public_share_contents(&token, folder_id.as_deref()).await }
        }
    });

    let listing = match &*contents.read() {
        None => rsx! {
            div { class: "flex justify-center py-10",
                span { class: "loading loading-spinner loading-lg" }
            }
        },
        Some(Err(message)) => rsx! {
            div { class: "alert alert-error text-sm", span { "{message}" } }
        },
        Some(Ok(contents)) => rsx! {
            FolderListing {
                token,
                contents: contents.clone(),
                on_open: move |id| folder_id.set(Some(id)),
            }
        },
    };
    listing
}

#[component]
fn FolderListing(
    token: String,
    contents: PublicShareContentsResponse,
    on_open: EventHandler<String>,
) -> Element {
    let is_empty = contents.folders.is_empty() && contents.files.is_empty();
    let depth = contents.path.len();

    rsx! {
        div { class: "breadcrumbs text-sm font-semibold",
            ul {
                for (index , folder) in contents.path.into_iter().enumerate() {
                    li { key: "{folder.id}",
                        if index + 1 == depth {
                            span { class: "break-all", "{folder.name}" }
                        } else {
                            button {
                                r#type: "button",
                                class: "link link-hover",
                                onclick: move |_| on_open.call(folder.id.clone()),
                                "{folder.name}"
                            }
                        }
                    }
                }
            }
        }
        if is_empty {
            p { class: "py-6 text-center text-sm text-base-content/60", "This folder is empty." }
        }
        ul { class: "divide-y divide-base-200",
            for folder in contents.folders {
                li { key: "{folder.id}",
                    button {
                        r#type: "button",
                        class: "flex items-center gap-3 w-full min-w-0 py-3 px-2 rounded text-left hover:bg-base-200",
                        onclick: move |_| on_open.call(folder.id.clone()),
                        IconFolder { class: "w-5 h-5 shrink-0 text-base-content/60".to_string() }
                        span { class: "truncate", "{folder.name}" }
                    }
                }
            }
            for file in contents.files {
                li {
                    key: "{file.id}",
                    class: "flex items-center gap-3 min-w-0 py-2 px-2",
                    IconFile { class: "w-5 h-5 shrink-0 text-base-content/60".to_string() }
                    span { class: "flex-1 truncate", "{file.name}" }
                    span { class: "shrink-0 text-xs text-base-content/50",
                        {format_bytes(file.size_bytes)}
                    }
                    a {
                        class: "btn btn-ghost btn-sm btn-circle",
                        aria_label: "Download {file.name}",
                        href: use_shares::public_download_url(&token, Some(&file.id)),
                        IconDownload {}
                    }
                }
            }
        }
    }
}
