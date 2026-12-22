use dioxus::prelude::*;

use crate::components::auth::totp_form::TotpForm;
use crate::hooks::{api, native_session, tauri, use_auth, use_search};
use crate::state::AuthState;

/// First-run onboarding screen for the desktop app.
///
/// Shown when running inside Tauri and no saved config is found.
/// Collects server URL, credentials, and local sync folder path.
/// Signs the web view in, with a TOTP code if the account needs one, passes
/// a session on to the sync engine, then navigates to `/`.
#[component]
pub fn Setup() -> Element {
    let mut server_url = use_signal(String::new);
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut root_path = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let nav = use_navigator();
    let mut auth_state = use_context::<Signal<AuthState>>();
    let mut search_enabled = use_context::<Signal<bool>>();
    let mut totp_token = use_signal(|| None::<String>);
    let mut totp_code = use_signal(String::new);
    let is_android = tauri::is_android();

    // Pre-fill the sync folder with a platform-appropriate default (desktop only).
    use_effect(move || {
        if !is_android {
            spawn(async move {
                if let Some(default) = tauri::default_sync_folder().await {
                    if root_path.peek().is_empty() {
                        root_path.set(default);
                    }
                }
            });
        }
    });

    let finish = move |user: uncloud_common::UserResponse| async move {
        // On Android the sync folder is empty: there is no global sync root,
        // per-folder SAF picks stand alone.
        let provisioned = native_session::provision(
            &server_url(),
            &user.username,
            Some(&password()),
            &root_path(),
        )
        .await;
        if let Err(e) = provisioned {
            let _ = use_auth::logout().await;
            totp_token.set(None);
            error.set(Some(format!("Could not set up file sync: {e}")));
            return;
        }
        auth_state.write().user = Some(user);
        let enabled = use_search::fetch_search_enabled().await;
        search_enabled.set(enabled);
        tauri::mark_setup_complete();
        nav.replace("/");
    };

    let on_submit = move |evt: Event<FormData>| {
        evt.prevent_default();
        spawn(async move {
            error.set(None);
            if !is_android && root_path().is_empty() {
                error.set(Some("Please select a sync folder".to_string()));
                return;
            }
            // Seed the API base so web requests go to the right server.
            api::seed_api_base(server_url());
            if api::api_base().is_empty() {
                error.set(Some(
                    "The server URL must start with http:// or https://".to_string(),
                ));
                return;
            }

            loading.set(true);
            match use_auth::login(&username(), &password()).await {
                Ok(resp) if resp.totp_required => {
                    totp_code.set(String::new());
                    totp_token.set(resp.totp_token);
                }
                Ok(resp) => {
                    if let Some(user) = resp.user {
                        finish(user).await;
                    }
                }
                Err(e) => error.set(Some(format!("Login failed: {e}"))),
            }
            loading.set(false);
        });
    };

    let on_totp_submit = move |_: ()| {
        spawn(async move {
            loading.set(true);
            error.set(None);
            let token = totp_token().unwrap_or_default();
            match use_auth::totp_verify(&token, &totp_code()).await {
                Ok(resp) => {
                    if let Some(user) = resp.user {
                        finish(user).await;
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                    totp_code.set(String::new());
                }
            }
            loading.set(false);
        });
    };

    rsx! {
        div { class: "flex items-center justify-center min-h-screen bg-base-200",
            div { class: "card bg-base-100 shadow-xl w-full max-w-md",
                div { class: "card-body gap-4",
                    div { class: "text-center",
                        div { class: "text-5xl mb-2", "\u{2601}" }
                        h1 { class: "text-2xl font-bold", "Welcome to Uncloud" }
                        p { class: "text-base-content/60 text-sm",
                            "Connect to your server to get started."
                        }
                    }

                    if let Some(err) = error() {
                        div { class: "alert alert-error text-sm",
                            span { "{err}" }
                        }
                    }

                    if totp_token().is_some() {
                        TotpForm {
                            code: totp_code,
                            loading: loading(),
                            on_submit: on_totp_submit,
                            on_back: move |_| {
                                totp_token.set(None);
                                totp_code.set(String::new());
                            },
                        }
                    } else {
                        form { class: "flex flex-col gap-3", onsubmit: on_submit,
                            div { class: "form-control",
                                label { class: "label", r#for: "server-url",
                                    span { class: "label-text", "Server URL" }
                                }
                                input {
                                    class: "input input-bordered w-full",
                                    r#type: "url",
                                    id: "server-url",
                                    placeholder: "http://localhost:8080",
                                    value: "{server_url}",
                                    oninput: move |evt| server_url.set(evt.value()),
                                    required: true,
                                }
                            }

                            div { class: "form-control",
                                label { class: "label", r#for: "setup-username",
                                    span { class: "label-text", "Username" }
                                }
                                input {
                                    class: "input input-bordered w-full",
                                    r#type: "text",
                                    id: "setup-username",
                                    placeholder: "Enter your username",
                                    value: "{username}",
                                    oninput: move |evt| username.set(evt.value()),
                                    required: true,
                                }
                            }

                            div { class: "form-control",
                                label { class: "label", r#for: "setup-password",
                                    span { class: "label-text", "Password" }
                                }
                                input {
                                    class: "input input-bordered w-full",
                                    r#type: "password",
                                    id: "setup-password",
                                    placeholder: "Enter your password",
                                    value: "{password}",
                                    oninput: move |evt| password.set(evt.value()),
                                    required: true,
                                }
                            }

                            if !is_android {
                                div { class: "divider text-xs opacity-50", "Sync" }

                                div { class: "form-control",
                                    label { class: "label", r#for: "root-path",
                                        span { class: "label-text", "Local sync folder" }
                                    }
                                    div { class: "join w-full",
                                        input {
                                            class: "input input-bordered join-item flex-1",
                                            r#type: "text",
                                            id: "root-path",
                                            readonly: true,
                                            value: "{root_path}",
                                            placeholder: "Select a folder\u{2026}",
                                        }
                                        button {
                                            class: "btn btn-neutral join-item",
                                            r#type: "button",
                                            onclick: move |_| {
                                                spawn(async move {
                                                    if let Some(path) = tauri::pick_folder().await {
                                                        root_path.set(path);
                                                    }
                                                });
                                            },
                                            "Browse\u{2026}"
                                        }
                                    }
                                    label { class: "label",
                                        span { class: "label-text-alt text-base-content/50",
                                            "Files will be synced to and from this folder."
                                        }
                                    }
                                }
                            }

                            button {
                                class: "btn btn-primary w-full mt-1",
                                r#type: "submit",
                                disabled: loading(),
                                if loading() {
                                    span { class: "loading loading-spinner loading-sm" }
                                    "Connecting\u{2026}"
                                } else {
                                    "Connect"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
