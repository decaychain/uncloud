//! How the desktop and Android apps keep the sync engine signed in: with a
//! device credential that needs neither the password nor a TOTP code.

mod common;

use std::sync::Mutex;

use common::BoundTestApp;
use mongodb::bson::{doc, Document};
use reqwest::StatusCode;
use serde_json::{json, Value};
use totp_rs::{Algorithm, Secret, TOTP};
use uncloud_client::{Client, CredentialStore, DeviceCredential, SignInError};
use uncloud_common::DeviceInfo;

const PASSWORD: &str = "password123!";

#[derive(Default)]
struct MemoryStore {
    credential: Mutex<Option<DeviceCredential>>,
    password: Mutex<Option<String>>,
    unavailable: bool,
}

impl MemoryStore {
    fn with_password() -> Self {
        Self {
            password: Mutex::new(Some(PASSWORD.to_string())),
            ..Self::default()
        }
    }

    fn with_credential(credential: DeviceCredential) -> Self {
        Self {
            credential: Mutex::new(Some(credential)),
            ..Self::default()
        }
    }

    fn saved(&self) -> Option<DeviceCredential> {
        self.credential.lock().unwrap().clone()
    }

    fn has_password(&self) -> bool {
        self.password.lock().unwrap().is_some()
    }
}

impl CredentialStore for MemoryStore {
    fn credential(&self) -> Result<Option<DeviceCredential>, String> {
        if self.unavailable {
            return Err("locked".to_string());
        }
        Ok(self.saved())
    }

    fn save_credential(&self, credential: &DeviceCredential) -> Result<(), String> {
        *self.credential.lock().unwrap() = Some(credential.clone());
        Ok(())
    }

    fn forget_credential(&self) {
        *self.credential.lock().unwrap() = None;
    }

    fn password(&self) -> Result<Option<String>, String> {
        Ok(self.password.lock().unwrap().clone())
    }

    fn forget_password(&self) {
        *self.password.lock().unwrap() = None;
    }
}

fn device() -> DeviceInfo {
    DeviceInfo {
        id: "sync-1".to_string(),
        name: "laptop (desktop app)".to_string(),
    }
}

async fn post(
    app: &BoundTestApp,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{}{path}", app.base_url))
        .json(&body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.expect("request");
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn works(app: &BoundTestApp, token: &str) -> bool {
    reqwest::Client::new()
        .get(format!("{}/api/auth/me", app.base_url))
        .bearer_auth(token)
        .send()
        .await
        .expect("me")
        .status()
        .is_success()
}

fn text(value: &Value, key: &str) -> String {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("no {key} in {value}"))
        .to_string()
}

async fn web_login(app: &BoundTestApp, username: &str) -> Value {
    let body = json!({ "username": username, "password": PASSWORD });
    let (status, login) = post(app, "/api/auth/login", None, body).await;
    assert_eq!(status, StatusCode::OK);
    login
}

async fn register(app: &BoundTestApp, username: &str) {
    app.setup_user(username).await;
}

fn current_code(secret: &str) -> String {
    let secret = Secret::Encoded(secret.to_string()).to_bytes().unwrap();
    TOTP::new(Algorithm::SHA1, 6, 1, 30, secret, None, String::new())
        .unwrap()
        .generate_current()
        .unwrap()
}

/// Returns the TOTP secret.
async fn enable_totp(app: &BoundTestApp, username: &str) -> String {
    let token = text(&web_login(app, username).await, "session_token");
    let (_, setup) = post(app, "/api/auth/totp/setup", Some(&token), json!({})).await;
    let secret = text(&setup, "secret");
    let code = json!({ "code": current_code(&secret) });
    let (status, _) = post(app, "/api/auth/totp/enable", Some(&token), code).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    secret
}

/// What the web view does after the user typed the code: ask for a session
/// for the sync engine. Returns the web view's own token with it.
async fn hand_over(app: &BoundTestApp, username: &str, secret: &str) -> (String, DeviceCredential) {
    let login = web_login(app, username).await;
    assert_eq!(login["totp_required"], true);
    let answer = json!({ "totp_token": login["totp_token"], "code": current_code(secret) });
    let (status, verified) = post(app, "/api/auth/totp/verify", None, answer).await;
    assert_eq!(status, StatusCode::OK);
    let web_token = text(&verified, "session_token");

    let request = json!({ "device": device(), "new_session": true });
    let (status, issued) = post(app, "/api/auth/device", Some(&web_token), request).await;
    assert_eq!(status, StatusCode::OK);
    let credential = DeviceCredential {
        session_token: text(&issued, "session_token"),
        refresh_token: text(&issued, "refresh_token"),
    };
    (web_token, credential)
}

async fn end_session(app: &BoundTestApp, token: &str) {
    let deleted = app
        .db
        .collection::<Document>("sessions")
        .delete_one(doc! { "token": token })
        .await
        .expect("delete session");
    assert_eq!(deleted.deleted_count, 1);
}

#[tokio::test]
async fn a_totp_account_syncs_and_stays_signed_in() {
    let app = BoundTestApp::new().await;
    register(&app, "alice").await;
    let secret = enable_totp(&app, "alice").await;
    let (web_token, credential) = hand_over(&app, "alice", &secret).await;
    assert_ne!(web_token, credential.session_token);
    let store = MemoryStore::with_credential(credential.clone());

    let client = app.client();
    let token = client
        .sign_in(&store, "alice", &device(), None)
        .await
        .unwrap();
    assert_eq!(token, credential.session_token);

    // The two sessions are independent of each other.
    post(&app, "/api/auth/logout", Some(&web_token), json!({})).await;
    assert!(!works(&app, &web_token).await);

    let (engine, dir) = app.new_sync_engine(client.clone()).await;
    std::fs::write(dir.path().join("one.txt"), b"one").unwrap();
    assert!(engine.incremental_sync().await.unwrap().errors.is_empty());

    end_session(&app, &token).await;
    assert!(client.me().await.unwrap_err().is_unauthorized());
    let renewed = client
        .sign_in(&store, "alice", &device(), Some(&token))
        .await
        .unwrap();
    assert_ne!(renewed, token);
    let saved = store.saved().unwrap();
    assert_eq!(saved.session_token, renewed);
    assert_ne!(saved.refresh_token, credential.refresh_token);

    // The engine shares the client, so it carries on without a rebuild.
    std::fs::write(dir.path().join("two.txt"), b"two").unwrap();
    assert!(engine.incremental_sync().await.unwrap().errors.is_empty());
    let names: Vec<_> = client.list_files(None).await.unwrap();
    assert_eq!(names.len(), 2);
}

#[tokio::test]
async fn a_stored_password_is_traded_for_a_credential_that_survives_enabling_totp() {
    let app = BoundTestApp::new().await;
    register(&app, "bob").await;
    let store = MemoryStore::with_password();

    let client = app.client();
    let token = client
        .sign_in(&store, "bob", &device(), None)
        .await
        .unwrap();
    assert_eq!(store.saved().unwrap().session_token, token);
    assert!(!store.has_password());

    enable_totp(&app, "bob").await;
    end_session(&app, &token).await;
    let restarted = Client::new(&app.base_url);
    restarted
        .sign_in(&store, "bob", &device(), None)
        .await
        .unwrap();
    restarted.me().await.unwrap();
}

#[tokio::test]
async fn a_password_alone_is_refused_once_totp_is_on() {
    let app = BoundTestApp::new().await;
    register(&app, "carol").await;
    enable_totp(&app, "carol").await;
    let store = MemoryStore::with_password();

    let result = app.client().sign_in(&store, "carol", &device(), None).await;
    assert!(
        matches!(result, Err(SignInError::SignedOut(_))),
        "{result:?}"
    );
    // Turning TOTP off again makes the password usable.
    assert!(store.has_password());
}

#[tokio::test]
async fn a_revoked_credential_asks_for_a_new_sign_in() {
    let app = BoundTestApp::new().await;
    register(&app, "dave").await;
    let secret = enable_totp(&app, "dave").await;
    let (web_token, credential) = hand_over(&app, "dave", &secret).await;
    let store = MemoryStore::with_credential(credential.clone());

    let change = json!({ "current_password": PASSWORD, "new_password": "another-one-1!" });
    let (status, _) = post(&app, "/api/auth/change-password", Some(&web_token), change).await;
    assert!(status.is_success(), "{status}");

    let client = app.client();
    let result = client
        .sign_in(&store, "dave", &device(), Some(&credential.session_token))
        .await;
    assert!(
        matches!(result, Err(SignInError::SignedOut(_))),
        "{result:?}"
    );
    assert!(store.saved().is_none());
    let result = client.sign_in(&store, "dave", &device(), None).await;
    assert!(matches!(result, Err(SignInError::Missing)), "{result:?}");
}

#[tokio::test]
async fn an_outage_does_not_cost_the_credential() {
    let credential = DeviceCredential {
        session_token: "s".to_string(),
        refresh_token: "r".to_string(),
    };
    let store = MemoryStore::with_credential(credential.clone());
    // Bound and dropped, so nothing listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let client = Client::new(&format!("http://127.0.0.1:{port}"));
    for stale in [None, Some("s")] {
        let result = client.sign_in(&store, "erin", &device(), stale).await;
        assert!(
            matches!(result, Err(SignInError::Temporary(_))),
            "{result:?}"
        );
    }
    assert!(store.saved() == Some(credential));

    let locked = MemoryStore {
        unavailable: true,
        ..MemoryStore::with_password()
    };
    let result = client.sign_in(&locked, "erin", &device(), None).await;
    assert!(
        matches!(result, Err(SignInError::Temporary(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_session_somebody_else_renewed_is_used_as_is() {
    let app = BoundTestApp::new().await;
    register(&app, "frank").await;
    let store = MemoryStore::with_password();
    let engine = app.client();
    let first = engine
        .sign_in(&store, "frank", &device(), None)
        .await
        .unwrap();

    end_session(&app, &first).await;
    let webview = app.client();
    let renewed = webview
        .sign_in(&store, "frank", &device(), Some(&first))
        .await
        .unwrap();
    let picked_up = engine
        .sign_in(&store, "frank", &device(), Some(&first))
        .await
        .unwrap();
    assert_eq!(picked_up, renewed);
    assert!(works(&app, &renewed).await);
}

#[tokio::test]
async fn a_device_can_still_be_tied_to_the_calling_session() {
    let app = BoundTestApp::new().await;
    register(&app, "grace").await;
    let token = text(&web_login(&app, "grace").await, "session_token");

    let request = json!({ "device": { "id": "webview", "name": "Phone" } });
    let (status, issued) = post(&app, "/api/auth/device", Some(&token), request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(issued.get("session_token").is_none());

    // A refused device must not leave a session behind.
    let sessions = app.db.collection::<Document>("sessions");
    let before = sessions.count_documents(doc! {}).await.unwrap();
    let request = json!({ "device": { "id": "", "name": "x" }, "new_session": true });
    let (status, _) = post(&app, "/api/auth/device", Some(&token), request).await;
    assert!(status.is_client_error());
    assert_eq!(sessions.count_documents(doc! {}).await.unwrap(), before);
}
