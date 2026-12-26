use crate::components::confirm_dialog::ConfirmDialog;
use crate::components::icons::{
    IconCheck, IconClipboard, IconFile, IconFolder, IconLink, IconLock, IconUsers, IconX,
};
use crate::components::load_error::LoadError;
use crate::components::permission_badge::PermissionBadge;
use crate::hooks::{clipboard, use_folder_shares, use_shares};
use crate::local_time;
use crate::router::Route;
use dioxus::prelude::*;
use uncloud_common::{FolderShareResponse, ServerEvent, ShareResourceType, ShareResponse};

#[derive(Debug, Clone, Copy, PartialEq)]
enum ShareTab {
    Links,
    SharedByMe,
    SharedWithMe,
}

#[component]
pub fn SharesPage() -> Element {
    let mut active_tab = use_signal(|| ShareTab::Links);

    rsx! {
        div { class: "max-w-4xl mx-auto",
            // Tabs
            div { role: "tablist", class: "tabs tabs-bordered mb-6",
                button {
                    role: "tab",
                    class: if active_tab() == ShareTab::Links { "tab tab-active" } else { "tab" },
                    onclick: move |_| active_tab.set(ShareTab::Links),
                    "Share Links"
                }
                button {
                    role: "tab",
                    class: if active_tab() == ShareTab::SharedByMe { "tab tab-active" } else { "tab" },
                    onclick: move |_| active_tab.set(ShareTab::SharedByMe),
                    "Shared by me"
                }
                button {
                    role: "tab",
                    class: if active_tab() == ShareTab::SharedWithMe { "tab tab-active" } else { "tab" },
                    onclick: move |_| active_tab.set(ShareTab::SharedWithMe),
                    "Shared with me"
                }
            }

            match active_tab() {
                ShareTab::Links => rsx! { ShareLinksPanel {} },
                // Without a key the panel would stay and keep the other list,
                // where leaving a share revokes one's own.
                tab => rsx! {
                    for by_me in [tab == ShareTab::SharedByMe] {
                        FolderSharesPanel { key: "{by_me}", by_me }
                    }
                },
            }
        }
    }
}

/// A failed load without anything to show, or a problem above the list.
#[component]
fn Problem(message: String, whole_page: bool, on_retry: EventHandler<()>) -> Element {
    if whole_page {
        return rsx! { LoadError { title: "Error loading shares", message, on_retry } };
    }
    rsx! {
        div { class: "alert alert-error text-sm mb-3",
            span { class: "flex-1 break-words", "{message}" }
            button { class: "btn btn-ghost btn-xs", onclick: move |_| on_retry.call(()), "Reload" }
        }
    }
}

/// Why visitors cannot use this link any more.
fn ended(share: &ShareResponse) -> Option<&'static str> {
    let expired = share
        .expires_at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| at <= chrono::Utc::now());
    if expired {
        Some("Expired")
    } else if share
        .max_downloads
        .is_some_and(|max| share.download_count >= max)
    {
        Some("Used up")
    } else {
        None
    }
}

#[component]
fn ShareLinksPanel() -> Element {
    let mut shares: Signal<Vec<ShareResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut loaded = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let mut delete_target: Signal<Option<(String, String)>> = use_signal(|| None);
    let mut copied_id: Signal<Option<String>> = use_signal(|| None);

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            match use_shares::list_shares().await {
                Ok(s) => {
                    shares.set(s);
                    loaded.set(true);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    if loading() {
        return rsx! {
            div { class: "flex items-center justify-center py-20",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    }

    let mut retry = move || {
        error.set(None);
        let next = *refresh.peek() + 1;
        refresh.set(next);
    };
    if !loaded() {
        return rsx! {
            Problem {
                message: error().unwrap_or_default(),
                whole_page: true,
                on_retry: move |_| {
                    loading.set(true);
                    retry();
                },
            }
        };
    }

    let share_list = shares();

    rsx! {
        if let Some(message) = error() {
            Problem { message, whole_page: false, on_retry: move |_| retry() }
        }
        if share_list.is_empty() {
            div { class: "flex flex-col items-center justify-center py-20 gap-3",
                IconLink { class: "w-12 h-12 text-base-content/30".to_string() }
                h3 { class: "text-lg font-semibold", "No share links" }
                p { class: "text-base-content/60", "Share links you create will appear here." }
            }
        } else {
            div { class: "flex flex-col gap-3",
                for share in share_list {
                    {
                        let share_id = share.id.clone();
                        let share_id_del = share.id.clone();
                        let share_name = share.resource_name.clone();
                        let ended = ended(&share);
                        let share_token_copy = share.token.clone();
                        let share_id_copy = share.id.clone();
                        let is_copied = copied_id() == Some(share_id.clone());

                        let is_folder_share = matches!(share.resource_type, ShareResourceType::Folder);
                        let resource_name = share.resource_name.clone();

                        rsx! {
                            div { key: "{share.id}", class: "card bg-base-100 shadow-sm border border-base-300",
                                div { class: "card-body p-4",
                                    div { class: "flex items-start justify-between gap-3",
                                        div { class: "flex-1 min-w-0",
                                            // Name + type row
                                            div { class: "flex items-center gap-2 mb-2",
                                                span { class: "text-base-content/60",
                                                    if is_folder_share {
                                                        IconFolder { class: "w-5 h-5".to_string() }
                                                    } else {
                                                        IconFile { class: "w-5 h-5".to_string() }
                                                    }
                                                }
                                                span { class: "font-medium truncate", "{resource_name}" }
                                                if let Some(reason) = ended {
                                                    span { class: "badge badge-warning badge-sm", "{reason}" }
                                                }
                                                if share.has_password {
                                                    span { class: "badge badge-outline badge-sm gap-1",
                                                        IconLock { class: "w-3 h-3".to_string() }
                                                    }
                                                }
                                            }

                                            // Link
                                            div { class: "flex items-center gap-2 mb-2",
                                                code { class: "text-sm text-base-content/50 truncate block flex-1 min-w-0",
                                                    "/share/{share.token}"
                                                }
                                                button {
                                                    class: if is_copied { "btn btn-ghost btn-xs text-success" } else { "btn btn-ghost btn-xs" },
                                                    title: "Copy link",
                                                    onclick: move |_| {
                                                        let token = share_token_copy.clone();
                                                        let id = share_id_copy.clone();
                                                        spawn(async move {
                                                            let url = use_shares::share_link(&token);
                                                            if clipboard::copy_text(&url).await {
                                                                copied_id.set(Some(id));
                                                                gloo_timers::future::TimeoutFuture::new(2000).await;
                                                                copied_id.set(None);
                                                            } else {
                                                                error.set(Some("The link could not be copied. Select it and copy it by hand.".to_string()));
                                                            }
                                                        });
                                                    },
                                                    if is_copied {
                                                        IconCheck {}
                                                    } else {
                                                        IconClipboard {}
                                                    }
                                                }
                                            }

                                            // Details row
                                            div { class: "flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-base-content/50",
                                                if let Some(ref expires) = share.expires_at {
                                                    span { "Expires: {local_time::date_time(expires)}" }
                                                }
                                                {
                                                    let dl_text = if let Some(max) = share.max_downloads {
                                                        format!("Downloads: {} / {}", share.download_count, max)
                                                    } else {
                                                        format!("Downloads: {}", share.download_count)
                                                    };
                                                    rsx! { span { "{dl_text}" } }
                                                }
                                                span { "Created: {local_time::date_time(&share.created_at)}" }
                                            }
                                        }

                                        // Delete button
                                        button {
                                            class: "btn btn-ghost btn-xs btn-circle text-error flex-shrink-0",
                                            title: "Delete share link",
                                            onclick: move |_| {
                                                delete_target.set(Some((share_id_del.clone(), share_name.clone())));
                                            },
                                            IconX {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some((id, name)) = delete_target() {
            ConfirmDialog {
                title: "Delete share link?",
                text: format!("The link to \"{name}\" stops working for everybody who has it."),
                confirm: "Delete",
                on_confirm: move |_| {
                    let id = id.clone();
                    error.set(None);
                    spawn(async move {
                        if let Err(e) = use_shares::delete_share(&id).await {
                            error.set(Some(e));
                        }
                        let next = *refresh.peek() + 1;
                        refresh.set(next);
                    });
                },
                on_close: move |_| delete_target.set(None),
            }
        }
    }
}

#[component]
fn FolderSharesPanel(by_me: bool) -> Element {
    let mut shares: Signal<Vec<FolderShareResponse>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut loaded = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut refresh = use_signal(|| 0u32);
    let nav = use_navigator();

    let mut revoke_target: Signal<Option<(String, String, String)>> = use_signal(|| None);

    let sse_event = use_context::<Signal<Option<ServerEvent>>>();
    use_effect(move || {
        if let Some(event) = sse_event() {
            match event {
                ServerEvent::FolderShared { .. } | ServerEvent::FolderShareRevoked { .. } => {
                    let next = *refresh.peek() + 1;
                    refresh.set(next);
                }
                _ => {}
            }
        }
    });

    use_effect(move || {
        let _ = refresh();
        spawn(async move {
            let result = if by_me {
                use_folder_shares::list_shares_by_me().await
            } else {
                use_folder_shares::list_shares_with_me().await
            };
            match result {
                Ok(s) => {
                    shares.set(s);
                    loaded.set(true);
                }
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });

    if loading() {
        return rsx! {
            div { class: "flex items-center justify-center py-20",
                span { class: "loading loading-spinner loading-lg" }
            }
        };
    }

    let mut retry = move || {
        error.set(None);
        let next = *refresh.peek() + 1;
        refresh.set(next);
    };
    if !loaded() {
        return rsx! {
            Problem {
                message: error().unwrap_or_default(),
                whole_page: true,
                on_retry: move |_| {
                    loading.set(true);
                    retry();
                },
            }
        };
    }

    let share_list = shares();

    rsx! {
        if let Some(message) = error() {
            Problem { message, whole_page: false, on_retry: move |_| retry() }
        }
        if share_list.is_empty() {
            div { class: "flex flex-col items-center justify-center py-20 gap-3",
                IconUsers { class: "w-12 h-12 text-base-content/30".to_string() }
                h3 { class: "text-lg font-semibold", "No shared folders" }
                p { class: "text-base-content/60",
                    if by_me {
                        "You haven't shared any folders with other users yet."
                    } else {
                        "No folders have been shared with you yet."
                    }
                 }
            }
        } else {
            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                for share in share_list {
                    {
                        let folder_id = share.folder_id.clone();
                        let share_id_revoke = share.id.clone();
                        let folder_name = share
                            .mount_name
                            .clone()
                            .filter(|_| !by_me)
                            .unwrap_or_else(|| share.folder_name.clone());
                        let other = if by_me { &share.grantee_username } else { &share.owner_username };
                        let folder_name_revoke = folder_name.clone();
                        let other_revoke = other.clone();
                        rsx! {
                            div {
                                key: "{share.id}",
                                class: "card bg-base-100 shadow-sm border border-base-300 hover:shadow-md transition-all cursor-pointer group",
                                onclick: move |_| {
                                    let _ = nav.push(Route::Folder { id: folder_id.clone() });
                                },
                                div { class: "card-body p-4 gap-2",
                                    div { class: "flex items-start justify-between",
                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                            IconFolder { class: "w-6 h-6 flex-shrink-0 text-base-content/60".to_string() }
                                            div { class: "min-w-0",
                                                div { class: "font-medium truncate", "{folder_name}" }
                                                div { class: "text-xs text-base-content/50",
                                                    if by_me { "Shared with {other}" } else { "Shared by {other}" }
                                                }
                                            }
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs btn-circle uc-reveal flex-shrink-0",
                                            title: if by_me { "Revoke share" } else { "Leave share" },
                                            onclick: move |e| {
                                                e.stop_propagation();
                                                revoke_target.set(Some((share_id_revoke.clone(), folder_name_revoke.clone(), other_revoke.clone())));
                                            },
                                            IconX {}
                                        }
                                    }
                                    div {
                                        PermissionBadge { permission: share.permission }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some((id, name, other)) = revoke_target() {
            ConfirmDialog {
                title: if by_me { "Revoke share?" } else { "Leave shared folder?" },
                text: if by_me {
                    format!("\"{name}\" will no longer be shared with {other}.")
                } else {
                    format!("You will no longer have access to \"{name}\".")
                },
                confirm: if by_me { "Revoke" } else { "Leave" },
                on_confirm: move |_| {
                    let id = id.clone();
                    error.set(None);
                    spawn(async move {
                        if let Err(e) = use_folder_shares::delete_folder_share(&id).await {
                            error.set(Some(e));
                        }
                        let next = *refresh.peek() + 1;
                        refresh.set(next);
                    });
                },
                on_close: move |_| revoke_target.set(None),
            }
        }
    }
}
