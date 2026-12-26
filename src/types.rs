use crate::Error;
use serde::{de::DeserializeOwned, Deserialize, Deserializer};
use std::{fmt, time::SystemTime};

/// One saved version of a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    /// For `get_version`, `restore` and `if_match`.
    pub version_id: String,
    /// When it was saved (ISO time).
    pub updated_at: Option<String>,
    pub content_type: Option<String>,
    /// When the value expires, if it does.
    pub expires_at: Option<SystemTime>,
}

/// A value with its version id, time and expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub value: Vec<u8>,
    pub info: VersionInfo,
}

impl Entry {
    /// The value as text. Bytes that aren't UTF-8 become `�`.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.value).into_owned()
    }

    /// The value read as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, Error> {
        Ok(serde_json::from_slice(&self.value)?)
    }
}

/// One line of a key's history.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Version {
    #[serde(rename = "VersionID")]
    pub version_id: String,
    pub last_modified: String,
    pub is_delete_marker: bool,
    pub size: u64,
}

/// One key in a list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct KeyListing {
    pub key: String,
    pub size: u64,
    pub last_modified: String,
    #[serde(rename = "VersionID")]
    pub version_id: String,
}

/// One page of keys.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListPage {
    pub keys: Vec<KeyListing>,
    /// For the next page; `None` on the last one.
    pub cursor: Option<String>,
}

/// Something the plan counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Amount {
    pub used: u64,
    /// `None` when the plan has no limit on it.
    pub included: Option<u64>,
}

impl<'de> Deserialize<'de> for Amount {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            used: f64,
            // A number, "unlimited" or nothing.
            #[serde(default)]
            included: serde_json::Value,
        }
        let raw = Raw::deserialize(d)?;
        Ok(Amount {
            used: raw.used as u64,
            included: raw.included.as_f64().map(|n| n as u64),
        })
    }
}

/// The plan and this month's use of it. A key limited to a prefix gets the
/// plan only, and the amounts are `None`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Usage {
    pub plan: String,
    pub month: String,
    pub storage: Option<Amount>,
    pub requests: Option<Amount>,
    pub downloads: Option<Amount>,
    /// The rest of the answer.
    #[serde(flatten)]
    pub more: serde_json::Map<String, serde_json::Value>,
}

/// What to show your person: they open `url` and check `code`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ConnectRequest {
    pub code: String,
    pub url: String,
    /// Seconds until the code stops working.
    #[serde(rename = "expiresIn")]
    pub expires_in: u64,
}

/// An approved key, and a client that uses it.
#[derive(Clone)]
pub struct Connected {
    pub client: crate::KiwiKV,
    pub api_key: String,
    pub key_id: String,
    pub namespace: String,
    pub read_only: bool,
}

impl fmt::Debug for Connected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connected")
            .field("key_id", &self.key_id)
            .field("namespace", &self.namespace)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}
