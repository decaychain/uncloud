use thiserror::Error;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("HTTP {status}: {message}")]
    Api { status: u16, message: String },

    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("not authenticated")]
    Unauthenticated,

    #[error("this account needs a two-factor code, please sign in again")]
    TotpRequired,

    #[error("I/O error: {0}")]
    Io(String),
}

pub type Result<T> = std::result::Result<T, ClientError>;

impl ClientError {
    pub fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            ClientError::Unauthenticated | ClientError::Api { status: 401, .. }
        )
    }

    /// Whether the server turned the credentials down, as opposed to being
    /// unreachable or temporarily unable to answer.
    pub fn is_rejection(&self) -> bool {
        match self {
            ClientError::Unauthenticated | ClientError::TotpRequired => true,
            ClientError::Api { status, .. } => {
                (400..500).contains(status) && !matches!(status, 408 | 425 | 429)
            }
            ClientError::Network(_) | ClientError::Io(_) => false,
        }
    }

    /// Build an `Api` error by reading the response body for an error message.
    pub(crate) async fn api(resp: reqwest::Response) -> Self {
        let status = resp.status().as_u16();
        let message = resp
            .text()
            .await
            .unwrap_or_else(|_| "unknown error".to_owned());
        ClientError::Api { status, message }
    }
}
