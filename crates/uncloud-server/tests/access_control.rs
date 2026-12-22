//! Credentials must stop working when they should, and must not reach further
//! than they were issued for.

mod common;

use axum::http::StatusCode;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use common::TestApp;
use mongodb::bson::{doc, oid::ObjectId, Document};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use totp_rs::{Algorithm, Secret, TOTP};

const REDIRECT: &str = "http://localhost:9999/cb";

async fn oauth_token(app: &TestApp, scope: &str) -> String {
    let client: Value = app
        .server
        .post("/oauth/register")
        .json(&json!({
            "client_name": "test client",
            "redirect_uris": [REDIRECT],
            "token_endpoint_auth_method": "none",
            "scope": scope,
        }))
        .await
        .json();
    let client_id = client["client_id"].as_str().unwrap();
    let verifier = "v".repeat(64);
    let consent: Value = app
        .server
        .post("/api/v1/oauth/authorize")
        .json(&json!({
            "client_id": client_id,
            "redirect_uri": REDIRECT,
            "response_type": "code",
            "scope": scope,
            "code_challenge": URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
            "code_challenge_method": "S256",
            "decision": "allow",
        }))
        .await
        .json();
    let code = consent["redirect_to"]
        .as_str()
        .unwrap()
        .split("code=")
        .nth(1)
        .unwrap();
    let token: Value = app
        .server
        .post("/oauth/token")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("redirect_uri", REDIRECT),
            ("code_verifier", &verifier),
        ])
        .await
        .json();
    token["access_token"].as_str().unwrap().to_string()
}

async fn personal_token(app: &TestApp) -> String {
    let token: Value = app
        .server
        .post("/api/v1/auth/tokens")
        .json(&json!({ "name": "test" }))
        .await
        .json();
    token["token"].as_str().unwrap().to_string()
}

async fn status_with_bearer(
    app: &TestApp,
    method: axum::http::Method,
    path: &str,
    token: &str,
) -> StatusCode {
    app.server
        .method(method, path)
        .add_header("Authorization", format!("Bearer {token}"))
        .clear_cookies()
        .json(&json!({ "name": "x" }))
        .await
        .status_code()
}

#[tokio::test]
async fn scoped_token_cannot_escalate() {
    use axum::http::Method;
    let app = TestApp::new().await;
    app.create_admin_and_login("root-admin", "password123!")
        .await;
    let scoped = oauth_token(&app, "files:read").await;

    for (method, path) in [
        (Method::POST, "/api/v1/auth/tokens"),
        (Method::POST, "/api/v1/s3/credentials"),
        (Method::GET, "/api/v1/mail/accounts"),
        (Method::GET, "/api/finance/accounts"),
        (Method::GET, "/api/admin/users"),
        (Method::GET, "/apps/anything"),
        (Method::POST, "/api/folders"),
    ] {
        assert_eq!(
            status_with_bearer(&app, method.clone(), path, &scoped).await,
            StatusCode::FORBIDDEN,
            "{method} {path}"
        );
    }
    for path in ["/api/v1/auth/me", "/api/files", "/api/folders"] {
        assert_eq!(
            status_with_bearer(&app, Method::GET, path, &scoped).await,
            StatusCode::OK,
            "{path}"
        );
    }

    let pat = personal_token(&app).await;
    assert_eq!(
        status_with_bearer(&app, Method::GET, "/api/admin/users", &pat).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn disabling_a_user_disables_their_api_tokens() {
    use axum::http::Method;
    let app = TestApp::new().await;
    let user = app.register_and_login("mallory").await;
    let pat = personal_token(&app).await;
    assert_eq!(
        status_with_bearer(&app, Method::GET, "/api/files", &pat).await,
        StatusCode::OK
    );

    let id = ObjectId::parse_str(user["id"].as_str().unwrap()).unwrap();
    app.db
        .collection::<Document>("users")
        .update_one(
            doc! { "_id": id },
            doc! { "$set": { "status": "disabled" } },
        )
        .await
        .unwrap();
    assert_eq!(
        status_with_bearer(&app, Method::GET, "/api/files", &pat).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn password_change_ends_other_sessions_but_not_the_current_one() {
    let app = TestApp::new().await;
    app.register("alice", "alice@example.com", "password123!")
        .await;
    let other = app.login("alice", "password123!").await["session_token"]
        .as_str()
        .unwrap()
        .to_string();
    app.login("alice", "password123!").await;

    app.server
        .post("/api/auth/change-password")
        .json(&json!({
            "current_password": "password123!",
            "new_password": "another-password!",
        }))
        .await
        .assert_status(StatusCode::NO_CONTENT);

    app.server.get("/api/auth/me").await.assert_status_ok();
    assert_eq!(
        status_with_bearer(&app, axum::http::Method::GET, "/api/auth/me", &other).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn usernames_that_would_leave_the_storage_root_are_rejected() {
    let app = TestApp::new().await;
    for username in ["../bob", "a/b", ".thumbs", "..."] {
        app.server
            .post("/api/auth/register")
            .json(&json!({ "username": username, "password": "password123!" }))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
}

// ── TOTP ─────────────────────────────────────────────────────────────────────

fn current_code(secret: &str) -> String {
    TOTP::new(
        Algorithm::SHA1,
        6,
        1,
        30,
        Secret::Encoded(secret.to_string()).to_bytes().unwrap(),
        None,
        String::new(),
    )
    .unwrap()
    .generate_current()
    .unwrap()
}

/// Six digits that are certain not to be valid right now.
fn wrong_code(secret: &str) -> String {
    let right: u32 = current_code(secret).parse().unwrap();
    format!("{:06}", (right + 500_000) % 1_000_000)
}

/// Returns the TOTP secret and the recovery codes.
async fn enable_totp(app: &TestApp) -> (String, Vec<String>) {
    let setup: Value = app.server.post("/api/auth/totp/setup").await.json();
    let secret = setup["secret"].as_str().unwrap().to_string();
    app.server
        .post("/api/auth/totp/enable")
        .json(&json!({ "code": current_code(&secret) }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    let recovery = setup["recovery_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();
    (secret, recovery)
}

async fn login_challenge(app: &TestApp, username: &str) -> String {
    let login = app.login(username, "password123!").await;
    assert_eq!(login["totp_required"], true);
    login["totp_token"].as_str().unwrap().to_string()
}

async fn verify(app: &TestApp, challenge: &str, code: &str) -> StatusCode {
    app.server
        .post("/api/auth/totp/verify")
        .json(&json!({ "totp_token": challenge, "code": code }))
        .await
        .status_code()
}

#[tokio::test]
async fn totp_setup_offers_a_scannable_image_and_a_typeable_key() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let setup: Value = app.server.post("/api/auth/totp/setup").await.json();

    let png = setup["qr_svg"]
        .as_str()
        .unwrap()
        .strip_prefix("data:image/png;base64,")
        .expect("an image data URI");
    let png = base64::engine::general_purpose::STANDARD
        .decode(png)
        .unwrap();
    assert!(png.starts_with(b"\x89PNG"));

    let secret = setup["secret"].as_str().unwrap();
    assert!(secret
        .chars()
        .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
    assert!(setup["otpauth_uri"]
        .as_str()
        .unwrap()
        .contains(&format!("secret={secret}")));
}

#[tokio::test]
async fn totp_login_accepts_a_code_or_an_unused_recovery_code() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (secret, recovery) = enable_totp(&app).await;

    let challenge = login_challenge(&app, "alice").await;
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::OK
    );

    let challenge = login_challenge(&app, "alice").await;
    assert_eq!(verify(&app, &challenge, &recovery[0]).await, StatusCode::OK);
    let challenge = login_challenge(&app, "alice").await;
    assert_eq!(
        verify(&app, &challenge, &recovery[0]).await,
        StatusCode::BAD_REQUEST,
        "a recovery code works only once"
    );
}

#[tokio::test]
async fn totp_can_be_disabled_with_a_recovery_code() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (_, recovery) = enable_totp(&app).await;
    app.server
        .post("/api/auth/totp/disable")
        .json(&json!({ "code": recovery[3] }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(
        app.login("alice", "password123!").await["username"],
        "alice"
    );
}

#[tokio::test]
async fn totp_guessing_is_throttled_across_challenges() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (secret, _) = enable_totp(&app).await;

    for _ in 0..5 {
        let challenge = login_challenge(&app, "alice").await;
        for _ in 0..2 {
            assert_eq!(
                verify(&app, &challenge, &wrong_code(&secret)).await,
                StatusCode::BAD_REQUEST
            );
        }
    }

    // Simulate the TTL monitor removing all expired five-minute challenges.
    app.db
        .collection::<Document>("totp_challenges")
        .delete_many(doc! {})
        .await
        .unwrap();
    let challenge = login_challenge(&app, "alice").await;
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::TOO_MANY_REQUESTS,
        "a fresh challenge must not reset the budget"
    );
    let old =
        mongodb::bson::DateTime::from_chrono(chrono::Utc::now() - chrono::Duration::minutes(16));
    app.db
        .collection::<Document>("users")
        .update_one(
            doc! { "username": "alice" },
            doc! { "$set": { "totp_attempts": vec![old; 10] } },
        )
        .await
        .unwrap();
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn password_change_invalidates_pending_totp() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (secret, _) = enable_totp(&app).await;
    let challenge = login_challenge(&app, "alice").await;
    app.server
        .post("/api/auth/change-password")
        .json(&json!({
            "current_password":"password123!", "new_password":"another-password!"
        }))
        .await
        .assert_status_success();
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn active_totp_cannot_be_replaced_without_a_code() {
    let app = TestApp::new().await;
    app.register_and_login("alice").await;
    let (secret, _) = enable_totp(&app).await;

    app.server
        .post("/api/auth/totp/setup")
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    let challenge = login_challenge(&app, "alice").await;
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::OK,
        "the original authenticator keeps working"
    );
}

#[tokio::test]
async fn admin_reset_invalidates_pending_totp() {
    let app = TestApp::new().await;
    let user = app.register_and_login("alice").await;
    let id = user["id"].as_str().unwrap();
    let (secret, _) = enable_totp(&app).await;
    let challenge = login_challenge(&app, "alice").await;
    app.create_admin_and_login("admin", "password123!").await;
    app.server
        .post(&format!("/api/admin/users/{id}/reset-password"))
        .json(&json!({ "new_password": "another-password!" }))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(
        verify(&app, &challenge, &current_code(&secret)).await,
        StatusCode::UNAUTHORIZED
    );
}
