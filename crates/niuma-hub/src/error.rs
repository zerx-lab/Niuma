use std::time::Duration;

use serde_json::Value;

/// Why a call to the Worker failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No connection, or no answer in time.
    #[error("cannot reach the Worker")]
    Offline,
    /// The token is missing, wrong or signed out.
    #[error("not signed in to the Worker")]
    Unauthorized,
    /// The change does not fit what the Worker has now (409).
    #[error("{message}")]
    Conflict { message: String, body: Value },
    /// The Worker refuses more requests for now (429).
    #[error("too many requests to the Worker")]
    Busy { retry_after: Option<Duration> },
    /// Any other refusal.
    #[error("{message} (HTTP {status} {code})")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    /// The answer is not what this version expects.
    #[error("unreadable answer from the Worker: {0}")]
    Decode(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// The error of an answer whose status is not a success.
    pub(crate) fn refused(status: u16, retry_after: Option<Duration>, body: &[u8]) -> Self {
        match status {
            401 => return Self::Unauthorized,
            429 => return Self::Busy { retry_after },
            _ => {}
        }
        // Cloudflare's own error pages are not JSON.
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        let field = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
        let code = field("error").unwrap_or_default();
        let message = field("message")
            .or_else(|| field("error"))
            .unwrap_or_else(|| "the Worker refused the request".to_owned());
        if status == 409 {
            Self::Conflict { message, body }
        } else {
            Self::Api {
                status,
                code,
                message,
            }
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        tracing::debug!("request to the Worker failed: {error}");
        Self::Offline
    }
}
