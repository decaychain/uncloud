use dioxus::prelude::*;

/// Second step of a login for accounts with two-factor authentication.
#[component]
pub fn TotpForm(
    code: Signal<String>,
    loading: bool,
    on_submit: EventHandler<()>,
    on_back: EventHandler<()>,
) -> Element {
    rsx! {
        form {
            class: "flex flex-col gap-3",
            onsubmit: move |evt| {
                evt.prevent_default();
                on_submit.call(());
            },
            div { class: "text-center text-sm text-base-content/70 mb-2",
                "Enter the 6-digit code from your authenticator app"
            }

            div { class: "form-control",
                input {
                    class: "input input-bordered w-full text-center text-2xl tracking-widest",
                    r#type: "text",
                    id: "totp-code",
                    inputmode: "numeric",
                    autocomplete: "one-time-code",
                    maxlength: "10",
                    placeholder: "000000",
                    value: "{code}",
                    oninput: move |evt| code.set(evt.value()),
                    required: true,
                }
            }

            button {
                class: "btn btn-primary w-full mt-1",
                r#type: "submit",
                disabled: loading,
                if loading {
                    span { class: "loading loading-spinner loading-sm" }
                    "Verifying..."
                } else {
                    "Verify"
                }
            }

            div { class: "text-center text-xs text-base-content/50 mt-1",
                "You can also enter a recovery code"
            }

            button {
                class: "btn btn-ghost btn-sm w-full",
                r#type: "button",
                onclick: move |_| on_back.call(()),
                "Back to login"
            }
        }
    }
}
