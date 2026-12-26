use std::{fmt, time::Duration};

/// Why a call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The API refused, with its status and reason.
    Refused {
        status: u16,
        message: String,
        /// How long to wait, on 429.
        retry_after: Option<Duration>,
    },
    /// The key or an option can't be sent as it is.
    Invalid(&'static str),
    /// A value isn't the JSON you asked for, or can't be saved as JSON.
    Json(serde_json::Error),
    /// The call got no answer: no connection, or it took too long.
    Http(reqwest::Error),
}

impl Error {
    /// The API's status, when it answered.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Refused { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// 412: `if_match` or `only_if_new` didn't hold, and nothing was saved.
    pub fn is_conflict(&self) -> bool {
        self.status() == Some(412)
    }

    /// 429: wait [`retry_after`](Self::retry_after), or the plan's monthly allowance is used up.
    pub fn is_rate_limited(&self) -> bool {
        self.status() == Some(429)
    }

    /// 403: a read-only key tried to write, or the key is outside this API key's prefix.
    pub fn is_read_only(&self) -> bool {
        self.status() == Some(403)
    }

    /// How long to wait, on 429.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::Refused { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Refused { status, message, .. } if message.is_empty() => write!(f, "kiwikv answered {status}"),
            Error::Refused { status, message, .. } => write!(f, "{message} ({status})"),
            Error::Invalid(why) => f.write_str(why),
            Error::Json(e) => write!(f, "not the expected JSON: {e}"),
            Error::Http(e) => write!(f, "no answer from kiwikv: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Json(e) => Some(e),
            Error::Http(e) => Some(e),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Error::Http(e)
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}
