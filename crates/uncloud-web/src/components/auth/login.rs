use crate::components::auth::totp_form::TotpForm;
use crate::hooks::{native_session, use_auth, use_search};
use crate::state::AuthState;
use dioxus::prelude::*;
use uncloud_common::RegistrationMode;

#[component]
pub fn Login() -> Element {
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let nav = use_navigator();
    let mut auth_state = use_context::<Signal<AuthState>>();
    let mut search_enabled = use_context::<Signal<bool>>();

    // TOTP two-step login state
    let mut totp_token = use_signal(|| None::<String>);
    let mut totp_code = use_signal(String::new);

    // Fetch server info to know registration mode
    let mut reg_mode = use_signal(|| None::<RegistrationMode>);
    use_effect(move || {
        spawn(async move {
            if let Ok(info) = use_auth::server_info().await {
                reg_mode.set(Some(info.registration_mode));
            }
        });
    });

    let complete_login = move |user: uncloud_common::UserResponse| {
        auth_state.write().user = Some(user);
        let nav = nav.clone();
        spawn(async move {
            let enabled = use_search::fetch_search_enabled().await;
            search_enabled.set(enabled);

            // Honour ?next=... when present (e.g., from /oauth/authorize
            // bouncing through login). Restricted to same-origin paths so a
            // crafted login URL can't redirect to an attacker-controlled
            // site after auth.
            let next = web_sys::window()
                .and_then(|w| w.location().search().ok())
                .map(|s| s.trim_start_matches('?').to_string())
                .and_then(|qs| {
                    qs.split('&').find_map(|kv| {
                        let mut it = kv.splitn(2, '=');
                        let k = it.next()?;
                        let v = it.next()?;
                        if k == "next" {
                            urlencoding::decode(v).ok().map(|c| c.into_owned())
                        } else {
                            None
                        }
                    })
                })
                .filter(|n| n.starts_with('/') && !n.starts_with("//"));

            if let Some(target) = next {
                // Use a hard navigation so the query string is preserved
                // verbatim — `nav.replace(&str)` strips the query when it
                // matches the path to a known Route variant. The full
                // reload re-bootstraps auth via /auth/me with the cookie
                // we just set.
                if let Some(window) = web_sys::window() {
                    let _ = window.location().set_href(&target);
                }
                return;
            }

            // Mobile (below Tailwind's `lg` breakpoint) lands on the Dashboard;
            // desktop keeps the traditional Files view because the sidebar
            // already exposes everything there.
            let is_mobile = web_sys::window()
                .and_then(|w| w.match_media("(max-width: 1023px)").ok().flatten())
                .map(|mql| mql.matches())
                .unwrap_or(false);
            nav.replace(if is_mobile { "/dashboard" } else { "/" });
        });
    };

    let on_submit = move |evt: Event<FormData>| {
        evt.prevent_default();

        let username_val = username();
        let password_val = password();
        let mut complete = complete_login.clone();

        spawn(async move {
            loading.set(true);
            error.set(None);

            match use_auth::login(&username_val, &password_val).await {
                Ok(resp) => {
                    if resp.totp_required {
                        totp_token.set(resp.totp_token);
                    } else if let Some(user) = resp.user {
                        native_session::after_login(&user.username, &password_val).await;
                        complete(user);
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }

            loading.set(false);
        });
    };

    let on_totp_submit = move |_: ()| {
        let token = totp_token().unwrap_or_default();
        let code = totp_code();
        let password_val = password();
        let mut complete = complete_login.clone();

        spawn(async move {
            loading.set(true);
            error.set(None);

            match use_auth::totp_verify(&token, &code).await {
                Ok(resp) => {
                    if let Some(user) = resp.user {
                        native_session::after_login(&user.username, &password_val).await;
                        complete(user);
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

    let on_demo = move |_| {
        let mut complete = complete_login.clone();
        spawn(async move {
            loading.set(true);
            error.set(None);

            match use_auth::demo_login().await {
                Ok(resp) => {
                    if let Some(user) = resp.user {
                        complete(user);
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }

            loading.set(false);
        });
    };

    let show_register = matches!(
        reg_mode(),
        Some(RegistrationMode::Open) | Some(RegistrationMode::Approval)
    );
    let show_demo = matches!(reg_mode(), Some(RegistrationMode::Demo));

    rsx! {
        div { class: "flex items-center justify-center min-h-screen bg-base-200",
            div { class: "card bg-base-100 shadow-xl w-full max-w-sm",
                div { class: "card-body gap-4",
                    div { class: "text-center",
                        h1 { class: "text-2xl font-bold", "Welcome back" }
                        p { class: "text-base-content/60 text-sm", "Sign in to your account" }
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
                        // Normal login form
                        form { class: "flex flex-col gap-3", onsubmit: on_submit,
                            div { class: "form-control",
                                label { class: "label", r#for: "username",
                                    span { class: "label-text", "Username or Email" }
                                }
                                input {
                                    class: "input input-bordered w-full",
                                    r#type: "text",
                                    id: "username",
                                    placeholder: "Enter your username",
                                    value: "{username}",
                                    oninput: move |evt| username.set(evt.value()),
                                    required: true,
                                }
                            }

                            div { class: "form-control",
                                label { class: "label", r#for: "password",
                                    span { class: "label-text", "Password" }
                                }
                                input {
                                    class: "input input-bordered w-full",
                                    r#type: "password",
                                    id: "password",
                                    placeholder: "Enter your password",
                                    value: "{password}",
                                    oninput: move |evt| password.set(evt.value()),
                                    required: true,
                                }
                            }

                            button {
                                class: "btn btn-primary w-full mt-1",
                                r#type: "submit",
                                disabled: loading(),
                                if loading() {
                                    span { class: "loading loading-spinner loading-sm" }
                                    "Signing in..."
                                } else {
                                    "Sign in"
                                }
                            }
                        }

                        if show_demo {
                            div { class: "divider text-xs", "OR" }
                            button {
                                class: "btn btn-outline btn-accent w-full",
                                disabled: loading(),
                                onclick: on_demo,
                                "Try Demo"
                            }
                        }

                        if show_register {
                            div { class: "text-center text-sm",
                                "Don't have an account? "
                                Link { to: "/register", class: "link link-primary", "Create one" }
                            }
                        }
                    }
                }
            }
        }
    }
}
