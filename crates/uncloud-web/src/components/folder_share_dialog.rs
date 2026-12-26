use crate::components::icons::IconX;
use crate::components::permission_badge::PermissionBadge;
use crate::hooks::use_folder_shares;
use dioxus::prelude::*;
use uncloud_common::{
    CreateFolderShareRequest, FolderShareResponse, SharePermission, UpdateFolderShareRequest,
};

/// Embeddable sharing panel — used inside FolderSettingsDrawer's "Sharing" tab.
#[component]
pub fn FolderSharePanel(
    folder_id: String,
    /// The owner, when that is somebody else.
    #[props(default)]
    shared_by: Option<String>,
    #[props(default)] on_changed: EventHandler<()>,
) -> Element {
    let mut username = use_signal(String::new);
    let mut permission = use_signal(|| SharePermission::ReadOnly);
    let mut creating = use_signal(|| false);
    let mut create_error: Signal<Option<String>> = use_signal(|| None);

    let mut shares: Signal<Vec<FolderShareResponse>> = use_signal(Vec::new);
    let mut shares_loading = use_signal(|| true);
    // Whether `shares` was ever answered: not knowing is not "nobody".
    let mut shares_known = use_signal(|| false);
    // Grantees may only share a folder further with the Admin permission.
    let mut denied = use_signal(|| false);
    let mut refresh = use_signal(|| 0u32);
    let mut all_usernames: Signal<Vec<String>> = use_signal(Vec::new);

    let folder_id_load = folder_id.clone();
    use_effect(move || {
        let _ = refresh();
        let fid = folder_id_load.clone();
        spawn(async move {
            match use_folder_shares::list_folder_shares(&fid).await {
                Ok(s) => {
                    shares.set(s);
                    shares_known.set(true);
                }
                Err(e) if e == "Access denied" => denied.set(true),
                Err(e) => create_error.set(Some(e)),
            }
            if let Ok(names) = crate::hooks::use_shopping::list_usernames().await {
                all_usernames.set(names);
            }
            shares_loading.set(false);
        });
    });

    let folder_id_create = folder_id.clone();
    let on_create = move |_| {
        let uname = username().trim().to_string();
        if uname.is_empty() {
            create_error.set(Some("Username is required".to_string()));
            return;
        }
        let perm = permission();
        let fid = folder_id_create.clone();
        creating.set(true);
        create_error.set(None);

        spawn(async move {
            let req = CreateFolderShareRequest {
                folder_id: fid,
                grantee_username: uname.clone(),
                permission: perm,
            };
            match use_folder_shares::create_folder_share(&req).await {
                Ok(_) => {
                    username.set(String::new());
                    let next = *refresh.peek() + 1;
                    refresh.set(next);
                    on_changed.call(());
                }
                Err(e) => {
                    if e == "CONFLICT" {
                        create_error.set(Some(format!(
                            "This folder is already shared with \"{}\"",
                            uname
                        )));
                    } else {
                        create_error.set(Some(e));
                    }
                }
            }
            creating.set(false);
        });
    };

    if denied() {
        let owner = shared_by.as_deref().unwrap_or("the owner");
        return rsx! {
            p { class: "text-sm text-base-content/70",
                "Shared with you by {owner}, who decides who else has access."
            }
        };
    }

    rsx! {
        div { class: "flex flex-col gap-3",
            if let Some(err) = create_error() {
                div { class: "alert alert-error text-sm break-words", "{err}" }
            }

            div { class: "form-control",
                label { class: "label",
                    span { class: "label-text", "Username" }
                }
                {
                    // Filter out users who already have a share
                    let shared_names: Vec<String> = shares().iter().map(|s| s.grantee_username.clone()).collect();
                    let available: Vec<String> = all_usernames()
                        .into_iter()
                        .filter(|u| !shared_names.contains(u))
                        .collect();

                    if shares_loading() {
                        rsx! {
                            span { class: "loading loading-spinner loading-sm my-2" }
                        }
                    } else if available.is_empty() {
                        rsx! {
                            p { class: "text-sm text-base-content/50 py-2", "No more users to share with." }
                        }
                    } else {
                        rsx! {
                            select {
                                class: "select select-bordered w-full",
                                value: "{username}",
                                oninput: move |e| username.set(e.value()),
                                option { value: "", disabled: true, "Select a user..." }
                                for uname in available.iter() {
                                    {
                                        let u = uname.clone();
                                        rsx! {
                                            option { value: "{u}", "{u}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "form-control",
                label { class: "label",
                    span { class: "label-text", "Permission" }
                }
                select {
                    class: "select select-bordered w-full",
                    value: match permission() {
                        SharePermission::ReadOnly => "read_only",
                        SharePermission::ReadWrite => "read_write",
                        SharePermission::Admin => "admin",
                    },
                    onchange: move |e| {
                        permission.set(match e.value().as_str() {
                            "read_write" => SharePermission::ReadWrite,
                            "admin" => SharePermission::Admin,
                            _ => SharePermission::ReadOnly,
                        });
                    },
                    option { value: "read_only", "Read Only" }
                    option { value: "read_write", "Read / Write" }
                    option { value: "admin", "Admin" }
                }
            }

            button {
                class: "btn btn-primary",
                disabled: creating() || username().trim().is_empty(),
                onclick: on_create,
                if creating() {
                    span { class: "loading loading-spinner loading-sm" }
                    "Sharing..."
                } else {
                    "Share"
                }
            }

            if !shares_loading() && !shares().is_empty() {
                div { class: "divider my-1", "Current shares" }
                div { class: "flex flex-col gap-2",
                    for share in shares() {
                        {
                            let share_id = share.id.clone();
                            let share_id_perm = share.id.clone();
                            rsx! {
                                div {
                                    key: "{share.id}",
                                    class: "flex items-center justify-between gap-2 p-2 rounded-lg bg-base-200",
                                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                                        span { class: "font-medium text-sm truncate",
                                            "{share.grantee_username}"
                                        }
                                        PermissionBadge { permission: share.permission }
                                    }
                                    div { class: "flex items-center gap-1 flex-shrink-0",
                                        select {
                                            class: "select select-bordered select-xs",
                                            value: match share.permission {
                                                SharePermission::ReadOnly => "read_only",
                                                SharePermission::ReadWrite => "read_write",
                                                SharePermission::Admin => "admin",
                                            },
                                            onchange: move |e| {
                                                let new_perm = match e.value().as_str() {
                                                    "read_write" => SharePermission::ReadWrite,
                                                    "admin" => SharePermission::Admin,
                                                    _ => SharePermission::ReadOnly,
                                                };
                                                let sid = share_id_perm.clone();
                                                spawn(async move {
                                                    let req = UpdateFolderShareRequest {
                                                        permission: Some(new_perm),
                                                        mount_parent_id: None,
                                                        mount_name: None,
                                                        music_include: None,
                                                        gallery_include: None,
                                                    };
                                                    create_error.set(None);
                                                    if let Err(e) = use_folder_shares::update_folder_share(&sid, &req).await {
                                                        create_error.set(Some(e));
                                                        // The list still shows what was picked.
                                                        shares.write().clear();
                                                        shares_known.set(false);
                                                    }
                                                    let next = *refresh.peek() + 1;
                                                    refresh.set(next);
                                                    on_changed.call(());
                                                });
                                            },
                                            option { value: "read_only", "Read Only" }
                                            option { value: "read_write", "Read / Write" }
                                            option { value: "admin", "Admin" }
                                        }
                                        button {
                                            class: "btn btn-ghost btn-xs btn-circle text-error",
                                            title: "Revoke",
                                            onclick: move |_| {
                                                let sid = share_id.clone();
                                                spawn(async move {
                                                    create_error.set(None);
                                                    if let Err(e) = use_folder_shares::delete_folder_share(&sid).await {
                                                        create_error.set(Some(e));
                                                    }
                                                    let next = *refresh.peek() + 1;
                                                    refresh.set(next);
                                                    on_changed.call(());
                                                });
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

            if !shares_loading() && shares_known() && shares().is_empty() {
                p { class: "text-sm text-base-content/50",
                    "This folder is not shared with anyone."
                }
            }
        }
    }
}
