use dioxus::prelude::*;
use uncloud_common::SharePermission;

#[component]
pub fn PermissionBadge(permission: SharePermission) -> Element {
    let (label, class) = match permission {
        SharePermission::ReadOnly => ("Read Only", "badge badge-outline badge-sm"),
        SharePermission::ReadWrite => ("Read / Write", "badge badge-primary badge-sm"),
        SharePermission::Admin => ("Admin", "badge badge-secondary badge-sm"),
    };

    rsx! {
        span { class: "{class}", "{label}" }
    }
}
