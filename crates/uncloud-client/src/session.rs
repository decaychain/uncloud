//! Keeping a native device signed in without its user around.

use serde::{Deserialize, Serialize};
use uncloud_common::DeviceInfo;

use crate::{Client, ClientError};

/// What a device needs to stay signed in. Neither part reveals the password,
/// and the server can revoke both.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCredential {
    pub session_token: String,
    pub refresh_token: String,
}

/// Where the credentials of one account on one server are kept. An `Err`
/// from a read means the store cannot be asked right now, so a credential
/// may well be there.
pub trait CredentialStore: Send + Sync {
    fn credential(&self) -> Result<Option<DeviceCredential>, String>;
    fn save_credential(&self, credential: &DeviceCredential) -> Result<(), String>;
    fn forget_credential(&self);
    /// The password older versions stored, and that is still stored for
    /// servers without device credentials.
    fn password(&self) -> Result<Option<String>, String>;
    fn forget_password(&self);
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// The server or the credential store cannot be reached.
    #[error("{0}")]
    Temporary(String),
    #[error("not signed in")]
    Missing,
    /// Only the user can fix this, by signing in again.
    #[error("{0}")]
    SignedOut(String),
}

impl From<ClientError> for SignInError {
    fn from(e: ClientError) -> Self {
        if e.is_rejection() {
            SignInError::SignedOut(e.to_string())
        } else {
            SignInError::Temporary(e.to_string())
        }
    }
}

impl Client {
    /// Sign in with what `store` holds and return the session token.
    ///
    /// `stale` is a session token the server has just refused; a different
    /// one in the store was put there by somebody else since and is tried
    /// first. Calls for the same store must not overlap, because a refresh
    /// invalidates the credential it was made with.
    pub async fn sign_in(
        &self,
        store: &dyn CredentialStore,
        username: &str,
        device: &DeviceInfo,
        stale: Option<&str>,
    ) -> Result<String, SignInError> {
        let mut refused = false;
        if let Some(credential) = store.credential().map_err(SignInError::Temporary)? {
            if stale != Some(credential.session_token.as_str()) {
                self.resume(&credential.session_token);
                match self.me().await {
                    Ok(_) => return Ok(credential.session_token),
                    Err(e) if e.is_unauthorized() => {}
                    Err(e) => return Err(e.into()),
                }
            }
            match self.refresh(&credential.refresh_token).await {
                Ok(renewed) => {
                    save(store, &renewed);
                    return Ok(renewed.session_token);
                }
                Err(e) if e.is_unauthorized() => {
                    store.forget_credential();
                    refused = true;
                }
                Err(e) => return Err(e.into()),
            }
        }

        let Some(password) = store.password().map_err(SignInError::Temporary)? else {
            return Err(if refused {
                SignInError::SignedOut(
                    "the server signed this device out, please sign in again".to_owned(),
                )
            } else {
                SignInError::Missing
            });
        };
        let (user, credential) = self.login_device(username, &password, device).await?;
        if let Some(credential) = credential {
            if save(store, &credential) {
                store.forget_password();
            }
        }
        user.session_token
            .ok_or_else(|| SignInError::SignedOut("the server returned no session".to_owned()))
    }
}

fn save(store: &dyn CredentialStore, credential: &DeviceCredential) -> bool {
    match store.save_credential(credential) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!("Could not save the device credential: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refusal_signs_the_device_out() {
        let signed_out = |status| {
            matches!(
                SignInError::from(ClientError::Api {
                    status,
                    message: String::new(),
                }),
                SignInError::SignedOut(_)
            )
        };
        for status in [400, 401, 403, 404] {
            assert!(signed_out(status), "{status}");
        }
        for status in [408, 425, 429, 500, 502, 503, 504] {
            assert!(!signed_out(status), "{status}");
        }
        assert!(ClientError::Unauthenticated.is_rejection());
        assert!(ClientError::TotpRequired.is_rejection());
        assert!(!ClientError::Io("reset".to_owned()).is_rejection());
    }
}
