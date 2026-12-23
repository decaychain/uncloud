use std::path::Path;
use std::sync::Arc;

use reqwest::cookie::Jar;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tracing::instrument;
use uncloud_common::{
    CreateFolderRequest, DeviceInfo, EffectiveStrategyResponse, FileResponse, FolderResponse,
    LoginRequest, LoginResponse, RefreshSessionRequest, RefreshSessionResponse, SyncTreeResponse,
    UpdateFolderRequest, UserResponse,
};

mod error;
mod session;
pub use error::{ClientError, Result};
pub use session::{CredentialStore, DeviceCredential, SignInError};

/// Caller identity advertised on every request via `X-Uncloud-*` headers so the
/// server's audit log can attribute writes. The desktop/mobile apps pass one
/// of these at construction time; the web UI doesn't use this crate at all.
#[derive(Clone, Debug, Default)]
pub struct ClientIdentity {
    pub source: Option<String>,
    pub client_id: Option<String>,
    pub os: Option<String>,
}

impl ClientIdentity {
    pub fn sync(client_id: impl Into<String>, os: impl Into<String>) -> Self {
        Self {
            source: Some("sync".to_owned()),
            client_id: Some(client_id.into()),
            os: Some(os.into()),
        }
    }
}

/// Native async HTTP client for the Uncloud server API.
///
/// Uses a persistent cookie jar so that the session cookie returned by `login`
/// is automatically sent on subsequent requests.
pub struct Client {
    base_url: String,
    jar: Arc<Jar>,
    http: reqwest::Client,
}

impl Client {
    pub fn new(base_url: &str) -> Self {
        Self::with_identity(base_url, ClientIdentity::default())
    }

    pub fn with_identity(base_url: &str, identity: ClientIdentity) -> Self {
        let jar = Arc::new(Jar::default());
        let mut builder = reqwest::Client::builder().cookie_provider(Arc::clone(&jar));

        let mut headers = HeaderMap::new();
        if let Some(src) = identity.source.as_deref() {
            if let Ok(v) = HeaderValue::from_str(src) {
                headers.insert(HeaderName::from_static("x-uncloud-source"), v);
            }
        }
        if let Some(id) = identity.client_id.as_deref() {
            if let Ok(v) = HeaderValue::from_str(id) {
                headers.insert(HeaderName::from_static("x-uncloud-client"), v);
            }
        }
        if let Some(os) = identity.os.as_deref() {
            if let Ok(v) = HeaderValue::from_str(os) {
                headers.insert(HeaderName::from_static("x-uncloud-os"), v);
            }
        }
        if !headers.is_empty() {
            builder = builder.default_headers(headers);
        }

        let http = builder.build().expect("failed to build reqwest client");
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            jar,
            http,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn api_path_url(&self, path: &str) -> String {
        let path = path.trim_start_matches('/');
        if path.starts_with("api/") {
            self.url(&format!("/{path}"))
        } else {
            self.url(&format!("/api/{path}"))
        }
    }

    // ── Auth ──────────────────────────────────────────────────────────────────

    #[instrument(skip(self, password))]
    pub async fn login(&self, username: &str, password: &str) -> Result<UserResponse> {
        Ok(self.request_login(username, password, None).await?.0)
    }

    /// Log in and ask for a credential that keeps this device signed in
    /// without the password. Servers that predate device credentials return
    /// none.
    #[instrument(skip(self, password))]
    pub async fn login_device(
        &self,
        username: &str,
        password: &str,
        device: &DeviceInfo,
    ) -> Result<(UserResponse, Option<DeviceCredential>)> {
        self.request_login(username, password, Some(device.clone()))
            .await
    }

    async fn request_login(
        &self,
        username: &str,
        password: &str,
        device: Option<DeviceInfo>,
    ) -> Result<(UserResponse, Option<DeviceCredential>)> {
        let resp = self
            .http
            .post(self.url("/api/auth/login"))
            .json(&LoginRequest {
                username: username.to_owned(),
                password: password.to_owned(),
                device,
            })
            .send()
            .await?;
        let login: LoginResponse = self.parse(resp).await?;
        if login.totp_required {
            return Err(ClientError::TotpRequired);
        }
        let user = login.user.ok_or(ClientError::Unauthenticated)?;
        let credential = user.session_token.clone().zip(login.refresh_token).map(
            |(session_token, refresh_token)| DeviceCredential {
                session_token,
                refresh_token,
            },
        );
        if let Some(token) = &user.session_token {
            self.resume(token);
        }
        Ok((user, credential))
    }

    /// Use an existing session. The cookie carries no expiry of its own: the
    /// server extends sessions while they are used, but does not send the
    /// cookie again.
    pub fn resume(&self, session_token: &str) {
        if let Ok(url) = self.base_url.parse() {
            self.jar
                .add_cookie_str(&format!("session={session_token}; Path=/; HttpOnly"), &url);
        }
    }

    /// Trade a device's refresh token for a new session. The server replaces
    /// the refresh token too, so the result has to be saved.
    pub async fn refresh(&self, refresh_token: &str) -> Result<DeviceCredential> {
        let resp = self
            .http
            .post(self.url("/api/auth/refresh"))
            .json(&RefreshSessionRequest {
                refresh_token: refresh_token.to_owned(),
            })
            .send()
            .await?;
        let refreshed: RefreshSessionResponse = self.parse(resp).await?;
        self.resume(&refreshed.session_token);
        Ok(DeviceCredential {
            session_token: refreshed.session_token,
            refresh_token: refreshed.refresh_token,
        })
    }

    pub async fn logout(&self) -> Result<()> {
        let resp = self.http.post(self.url("/api/auth/logout")).send().await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(ClientError::api(resp).await)
        }
    }

    pub async fn me(&self) -> Result<UserResponse> {
        let resp = self.http.get(self.url("/api/auth/me")).send().await?;
        self.parse(resp).await
    }

    // ── Files ─────────────────────────────────────────────────────────────────

    pub async fn list_files(&self, parent_id: Option<&str>) -> Result<Vec<FileResponse>> {
        let url = match parent_id {
            Some(id) => format!("{}/api/files?parent_id={}", self.base_url, id),
            None => self.url("/api/files"),
        };
        let resp = self.http.get(&url).send().await?;
        self.parse(resp).await
    }

    /// Download a file by ID to `dest` on the local filesystem.
    pub async fn download_file(&self, id: &str, dest: &Path) -> Result<()> {
        self.download_api_path(&format!("/files/{id}/download"), dest)
            .await
    }

    /// Download an authenticated API path to `dest` on the local filesystem.
    pub async fn download_api_path(&self, path: &str, dest: &Path) -> Result<()> {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;

        let resp = self.http.get(self.api_path_url(path)).send().await?;

        if !resp.status().is_success() {
            return Err(ClientError::api(resp).await);
        }

        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|e| ClientError::Io(format!("cannot create {}: {}", dest.display(), e)))?;

        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            file.write_all(&bytes)
                .await
                .map_err(|e| ClientError::Io(format!("write error: {}", e)))?;
        }
        Ok(())
    }

    /// Upload a local file to the server.
    pub async fn upload_file(&self, path: &Path, parent_id: Option<&str>) -> Result<FileResponse> {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();

        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| ClientError::Io(format!("cannot read {}: {}", path.display(), e)))?;

        let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name);
        let mut form = reqwest::multipart::Form::new().part("file", part);
        if let Some(pid) = parent_id {
            form = form.text("parent_id", pid.to_owned());
        }

        let resp = self
            .http
            .post(self.url("/api/uploads/simple"))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Replace the content of an existing file, archiving the previous version server-side.
    pub async fn update_file_content(&self, file_id: &str, path: &Path) -> Result<FileResponse> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| ClientError::Io(format!("cannot read {}: {}", path.display(), e)))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name);
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .http
            .post(self.url(&format!("/api/files/{}/content", file_id)))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Download a file by ID and return its bytes. Used by `uncloud-sync` so
    /// the engine can write through a `LocalFs` backend instead of `std::fs`.
    pub async fn download_file_bytes(&self, id: &str) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(self.url(&format!("/api/files/{}/download", id)))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(ClientError::api(resp).await);
        }
        let bytes = resp.bytes().await?;
        Ok(bytes.to_vec())
    }

    /// Upload raw bytes as a new file. Parallel to [`upload_file`] but sourced
    /// from memory rather than disk.
    pub async fn upload_bytes(
        &self,
        file_name: &str,
        bytes: Vec<u8>,
        parent_id: Option<&str>,
    ) -> Result<FileResponse> {
        let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name.to_owned());
        let mut form = reqwest::multipart::Form::new().part("file", part);
        if let Some(pid) = parent_id {
            form = form.text("parent_id", pid.to_owned());
        }
        let resp = self
            .http
            .post(self.url("/api/uploads/simple"))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Replace existing file content with raw bytes.
    pub async fn update_file_content_bytes(
        &self,
        file_id: &str,
        file_name: &str,
        bytes: Vec<u8>,
    ) -> Result<FileResponse> {
        let part = reqwest::multipart::Part::bytes(bytes).file_name(file_name.to_owned());
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .http
            .post(self.url(&format!("/api/files/{}/content", file_id)))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Download a file by ID as a stream of chunks, so the caller decides
    /// where the bytes go without the whole file being held in memory.
    pub async fn download_file_stream(
        &self,
        id: &str,
    ) -> Result<impl futures::Stream<Item = Result<bytes::Bytes>> + Send + 'static> {
        use futures::StreamExt;

        let resp = self
            .http
            .get(self.url(&format!("/api/files/{}/download", id)))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(ClientError::api(resp).await);
        }
        Ok(resp
            .bytes_stream()
            .map(|chunk| chunk.map_err(ClientError::from)))
    }

    /// A multipart file part fed from a stream. With `length` the request
    /// carries a `Content-Length` and the stream must yield exactly that
    /// many bytes; without it the request goes out with chunked transfer
    /// encoding.
    fn stream_part<S, E>(
        file_name: &str,
        chunks: S,
        length: Option<u64>,
    ) -> reqwest::multipart::Part
    where
        S: futures::Stream<Item = std::result::Result<bytes::Bytes, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let body = reqwest::Body::wrap_stream(chunks);
        match length {
            Some(length) => reqwest::multipart::Part::stream_with_length(body, length),
            None => reqwest::multipart::Part::stream(body),
        }
        .file_name(file_name.to_owned())
    }

    /// Upload a stream of chunks as a new file.
    pub async fn upload_stream<S, E>(
        &self,
        file_name: &str,
        chunks: S,
        length: Option<u64>,
        parent_id: Option<&str>,
    ) -> Result<FileResponse>
    where
        S: futures::Stream<Item = std::result::Result<bytes::Bytes, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let part = Self::stream_part(file_name, chunks, length);
        let mut form = reqwest::multipart::Form::new().part("file", part);
        if let Some(pid) = parent_id {
            form = form.text("parent_id", pid.to_owned());
        }
        let resp = self
            .http
            .post(self.url("/api/uploads/simple"))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Replace existing file content with a stream of chunks.
    pub async fn update_file_content_stream<S, E>(
        &self,
        file_id: &str,
        file_name: &str,
        chunks: S,
        length: Option<u64>,
    ) -> Result<FileResponse>
    where
        S: futures::Stream<Item = std::result::Result<bytes::Bytes, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let part = Self::stream_part(file_name, chunks, length);
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .http
            .post(self.url(&format!("/api/files/{}/content", file_id)))
            .multipart(form)
            .send()
            .await?;
        self.parse(resp).await
    }

    pub async fn delete_file(&self, id: &str) -> Result<()> {
        let resp = self
            .http
            .delete(self.url(&format!("/api/files/{}", id)))
            .send()
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(ClientError::api(resp).await)
        }
    }

    // ── Folders ───────────────────────────────────────────────────────────────

    pub async fn list_folders(&self, parent_id: Option<&str>) -> Result<Vec<FolderResponse>> {
        let url = match parent_id {
            Some(id) => format!("{}/api/folders?parent_id={}", self.base_url, id),
            None => self.url("/api/folders"),
        };
        let resp = self.http.get(&url).send().await?;
        self.parse(resp).await
    }

    pub async fn create_folder(
        &self,
        name: &str,
        parent_id: Option<&str>,
    ) -> Result<FolderResponse> {
        let body = CreateFolderRequest {
            name: name.to_owned(),
            parent_id: parent_id.map(|s| s.to_owned()),
            storage_id: None,
        };
        let resp = self
            .http
            .post(self.url("/api/folders"))
            .json(&body)
            .send()
            .await?;
        self.parse(resp).await
    }

    pub async fn delete_folder(&self, id: &str) -> Result<()> {
        let resp = self
            .http
            .delete(self.url(&format!("/api/folders/{}", id)))
            .send()
            .await?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(ClientError::api(resp).await)
        }
    }

    pub async fn get_effective_strategy(
        &self,
        folder_id: &str,
    ) -> Result<EffectiveStrategyResponse> {
        let resp = self
            .http
            .get(self.url(&format!("/api/folders/{}/effective-strategy", folder_id)))
            .send()
            .await?;
        self.parse(resp).await
    }

    /// Fetch the breadcrumb (root → leaf) for a folder.
    pub async fn get_folder_breadcrumb(&self, folder_id: &str) -> Result<Vec<FolderResponse>> {
        let resp = self
            .http
            .get(self.url(&format!("/api/folders/{}/breadcrumb", folder_id)))
            .send()
            .await?;
        self.parse(resp).await
    }

    pub async fn update_folder(
        &self,
        id: &str,
        req: &UpdateFolderRequest,
    ) -> Result<FolderResponse> {
        let resp = self
            .http
            .put(self.url(&format!("/api/folders/{}", id)))
            .json(req)
            .send()
            .await?;
        self.parse(resp).await
    }

    // ── Sync ──────────────────────────────────────────────────────────────────

    pub async fn sync_tree(&self, parent_id: Option<&str>) -> Result<SyncTreeResponse> {
        let url = match parent_id {
            Some(id) => format!("{}/api/sync/tree?parent_id={}", self.base_url, id),
            None => self.url("/api/sync/tree"),
        };
        let resp = self.http.get(&url).send().await?;
        self.parse(resp).await
    }

    // ── Internal ──────────────────────────────────────────────────────────────

    async fn parse<T: serde::de::DeserializeOwned>(&self, resp: reqwest::Response) -> Result<T> {
        if resp.status().is_success() {
            resp.json::<T>().await.map_err(ClientError::from)
        } else {
            Err(ClientError::api(resp).await)
        }
    }
}
