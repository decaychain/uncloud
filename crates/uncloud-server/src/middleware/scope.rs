//! Scope enforcement for OAuth bearers.
//!
//! `oauth_scope_guard` wraps every authenticated API route and denies by
//! default: a scoped token reaches only what [`required_access`] lists.
//! Without that, a `files:read` token could mint itself an unrestricted
//! personal access token. `require_files_write` / `require_files_delete`
//! additionally pin individual routes to a scope.
//!
//! The auth middleware has already placed `Scopes` in the request
//! extensions. Sessions and legacy PATs (`Scopes(None)`) bypass all of
//! this, so the web UI is unaffected.
//!
//! Spec note: 403 carries a `WWW-Authenticate: Bearer scope="..."`
//! challenge so a well-behaved OAuth client knows which scope to
//! request a stepped-up token with.

use axum::{
    extract::Request,
    http::{HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::auth::Scopes;

async fn require(scope: &'static str, request: Request, next: Next) -> Response {
    let scopes = request
        .extensions()
        .get::<Scopes>()
        .cloned()
        .unwrap_or_default();
    if scopes.allows(scope) {
        return next.run(request).await;
    }
    let challenge = format!("Bearer scope=\"{}\"", scope);
    (
        StatusCode::FORBIDDEN,
        [(
            axum::http::header::WWW_AUTHENTICATE,
            HeaderValue::from_str(&challenge)
                .unwrap_or_else(|_| HeaderValue::from_static("Bearer")),
        )],
        format!("Scope `{}` required", scope),
    )
        .into_response()
}

pub async fn require_files_write(request: Request, next: Next) -> Response {
    require("files:write", request, next).await
}

pub async fn require_files_delete(request: Request, next: Next) -> Response {
    require("files:delete", request, next).await
}

#[derive(Debug, PartialEq, Eq)]
enum Access {
    /// Any valid token, whatever its scopes.
    AnyToken,
    Scope(&'static str),
    /// Sessions and personal access tokens only.
    FirstPartyOnly,
}

fn required_access(method: &Method, path: &str) -> Access {
    let path = path
        .strip_prefix("/api/v1/")
        .or_else(|| path.strip_prefix("/api/"))
        .unwrap_or(path);
    let resource = path.split('/').next().unwrap_or("");
    let is_read = matches!(*method, Method::GET | Method::HEAD);

    match resource {
        "auth" if is_read && path == "auth/me" => Access::AnyToken,
        "files" | "folders" | "gallery" | "music" | "playlists" | "search" | "trash" | "sync"
        | "sync-events" | "storages" | "duplicates"
            if is_read =>
        {
            Access::Scope("files:read")
        }
        "files" | "folders" | "trash" if *method == Method::DELETE => Access::Scope("files:delete"),
        "files" | "folders" | "trash" | "uploads" | "music" | "playlists" if !is_read => {
            Access::Scope("files:write")
        }
        _ => Access::FirstPartyOnly,
    }
}

fn first_party_only() -> Response {
    (
        StatusCode::FORBIDDEN,
        "Not available to third-party applications",
    )
        .into_response()
}

fn is_scoped(request: &Request) -> bool {
    request
        .extensions()
        .get::<Scopes>()
        .is_some_and(|scopes| scopes.0.is_some())
}

pub async fn oauth_scope_guard(request: Request, next: Next) -> Response {
    if !is_scoped(&request) {
        return next.run(request).await;
    }
    match required_access(request.method(), request.uri().path()) {
        Access::AnyToken => next.run(request).await,
        Access::Scope(scope) => require(scope, request, next).await,
        Access::FirstPartyOnly => first_party_only(),
    }
}

/// For route groups no scope covers at all, such as the app reverse proxy.
pub async fn deny_scoped_tokens(request: Request, next: Next) -> Response {
    if is_scoped(&request) {
        return first_party_only();
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlisted_routes_are_denied() {
        for (method, path) in [
            (Method::POST, "/api/v1/auth/tokens"),
            (Method::GET, "/api/v1/auth/tokens"),
            (Method::POST, "/api/v1/s3/credentials"),
            (Method::GET, "/api/mail/accounts/1/credential"),
            (Method::GET, "/api/finance/accounts"),
            (Method::POST, "/api/auth/change-password"),
            (Method::POST, "/api/v1/oauth/authorize"),
            (Method::POST, "/api/shares"),
            (Method::POST, "/api/folder-shares"),
        ] {
            assert_eq!(
                required_access(&method, path),
                Access::FirstPartyOnly,
                "{method} {path}"
            );
        }
    }

    #[test]
    fn file_routes_map_to_their_scope() {
        for (method, path, scope) in [
            (Method::GET, "/api/files/1/download", "files:read"),
            (Method::GET, "/api/v1/sync/tree", "files:read"),
            (Method::POST, "/api/uploads/simple", "files:write"),
            (Method::DELETE, "/api/uploads/1", "files:write"),
            (
                Method::POST,
                "/api/files/1/versions/2/restore",
                "files:write",
            ),
            (Method::POST, "/api/trash/1/restore", "files:write"),
            (Method::DELETE, "/api/folders/1", "files:delete"),
            (Method::DELETE, "/api/trash", "files:delete"),
        ] {
            assert_eq!(
                required_access(&method, path),
                Access::Scope(scope),
                "{method} {path}"
            );
        }
    }
}
