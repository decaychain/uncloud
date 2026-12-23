//! Signs the native sync engine in on behalf of the web view.
//!
//! The web view is where the user types the password and the TOTP code. Once
//! it is signed in, it asks the server for a second session with a credential
//! of its own and hands that to the native side, which can then renew it
//! without the user. The native side never sees the password.

use uncloud_common::{DeviceTokenRequest, DeviceTokenResponse};

use super::{api, tauri};

/// `password` is a fallback for servers that predate this handover.
pub async fn provision(
    server: &str,
    username: &str,
    password: Option<&str>,
    root_path: &str,
) -> Result<(), String> {
    match request_session().await? {
        Some((session, refresh)) => {
            tauri::adopt_session(server, username, root_path, &session, &refresh).await?
        }
        None => {
            let password = password.ok_or("The server is too old to sign in the sync engine")?;
            tauri::login(server, username, password, root_path).await?
        }
    }

    // On desktop the web view uses the session of the sync engine, so that it
    // is signed in again whenever the app starts. Its own is not needed any
    // more. Android keeps two, because the web view renews its own there.
    if !tauri::is_android() {
        if let Some(token) = tauri::get_auth_status().await.and_then(|s| s.token) {
            let _ = api::post("/auth/logout").send().await;
            api::seed_auth_token(token);
        }
    }
    Ok(())
}

/// `None` when the server does not know how to do this.
async fn request_session() -> Result<Option<(String, String)>, String> {
    let request = DeviceTokenRequest {
        device: tauri::get_device_info().await?,
        new_session: true,
    };
    let response = api::post("/auth/device")
        .json(&request)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if matches!(response.status(), 404 | 405) {
        return Ok(None);
    }
    if !response.ok() {
        return Err(response.text().await.unwrap_or_default());
    }
    let issued = response
        .json::<DeviceTokenResponse>()
        .await
        .map_err(|e| e.to_string())?;
    Ok(issued
        .session_token
        .map(|session| (session, issued.refresh_token)))
}

/// Pass a login in the web view on to the native side.
pub async fn after_login(username: &str, password: &str) {
    if !tauri::is_tauri() {
        return;
    }
    let (server, root_path) = match tauri::get_config().await {
        Some(cfg) => (cfg.server_url, cfg.root_path),
        None if tauri::is_android() => (api::api_base(), String::new()),
        None => return,
    };
    if let Err(e) = provision(&server, username, Some(password), &root_path).await {
        web_sys::console::warn_1(&format!("Sync engine sign-in failed: {e}").into());
    }
}

/// Replace the native credential after something revoked it. Android only: on
/// desktop the web view shares it.
pub async fn renew_android() {
    if !tauri::is_tauri() || !tauri::is_android() || api::auth_token().is_none() {
        return;
    }
    let Some(cfg) = tauri::get_config().await else {
        return;
    };
    if let Err(e) = provision(&cfg.server_url, &cfg.username, None, &cfg.root_path).await {
        web_sys::console::warn_1(&format!("Sync engine sign-in failed: {e}").into());
    }
}

/// On Android the web view can still be signed in when the sync engine is
/// not, for instance after an upgrade from a version that only stored the
/// password of an account that now uses TOTP.
pub async fn repair_android() {
    for _ in 0..20 {
        match tauri::get_auth_status().await {
            Some(status) if status.token.is_some() => return,
            Some(status) if status.pending => {}
            Some(_) => return renew_android().await,
            None => return,
        }
        gloo_timers::future::TimeoutFuture::new(3_000).await;
    }
}
