use uncloud_common::{
    CreateShareRequest, PublicShareContentsResponse, PublicShareResponse, ShareResourceType,
    ShareResponse, VerifyPasswordRequest,
};

use super::api;

/// Address a visitor opens. The desktop and Android shells run on their own
/// `tauri://` origin, so there the link has to use the configured server.
pub fn share_link(token: &str) -> String {
    let base = match api::api_base() {
        base if base.is_empty() => web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default(),
        base => base,
    };
    format!("{}/share/{}", base.trim_end_matches('/'), token)
}

fn public_share_error(status: u16) -> String {
    match status {
        401 => "The password for this link has to be entered again. Please reload the page.",
        404 => "It may have expired, reached its download limit, or been removed.",
        _ => "Something went wrong. Please try again later.",
    }
    .to_string()
}

pub async fn public_share(token: &str) -> Result<PublicShareResponse, String> {
    let response = api::get(&format!("/public/{}", urlencoding::encode(token)))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(public_share_error(response.status()));
    }
    response.json().await.map_err(|e| e.to_string())
}

pub async fn unlock_public_share(token: &str, password: &str) -> Result<(), String> {
    let response = api::post(&format!("/public/{}/verify", urlencoding::encode(token)))
        .json(&VerifyPasswordRequest {
            password: password.to_string(),
        })
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match response.status() {
        200..=299 => Ok(()),
        401 => Err("Wrong password.".to_string()),
        status => Err(public_share_error(status)),
    }
}

pub async fn public_share_contents(
    token: &str,
    folder_id: Option<&str>,
) -> Result<PublicShareContentsResponse, String> {
    let mut path = format!("/public/{}/contents", urlencoding::encode(token));
    if let Some(id) = folder_id {
        path.push_str(&format!("?folder_id={id}"));
    }
    let response = api::get(&path).send().await.map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(public_share_error(response.status()));
    }
    response.json().await.map_err(|e| e.to_string())
}

pub fn public_download_url(token: &str, file_id: Option<&str>) -> String {
    let mut path = format!("/public/{}/download", urlencoding::encode(token));
    if let Some(id) = file_id {
        path.push_str(&format!("?file_id={id}"));
    }
    api::api_url(&path)
}

pub async fn create_share(
    resource_id: &str,
    resource_type: &str,
    password: Option<&str>,
    expires_hours: Option<u64>,
    max_downloads: Option<i64>,
) -> Result<ShareResponse, String> {
    let resource_type = match resource_type {
        "folder" => ShareResourceType::Folder,
        _ => ShareResourceType::File,
    };

    let req = CreateShareRequest {
        resource_type,
        resource_id: resource_id.to_string(),
        password: password.map(|s| s.to_string()),
        expires_hours,
        max_downloads,
    };

    let response = api::post("/shares")
        .json(&req)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if response.ok() {
        response
            .json::<ShareResponse>()
            .await
            .map_err(|e| e.to_string())
    } else {
        Err("Failed to create share".to_string())
    }
}

pub async fn list_shares() -> Result<Vec<ShareResponse>, String> {
    let response = api::get("/shares")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if response.ok() {
        response
            .json::<Vec<ShareResponse>>()
            .await
            .map_err(|e| e.to_string())
    } else {
        Err("Failed to load shares".to_string())
    }
}

pub async fn delete_share(id: &str) -> Result<(), String> {
    let response = api::delete(&format!("/shares/{}", id))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if response.ok() {
        Ok(())
    } else {
        Err("Failed to delete share".to_string())
    }
}
