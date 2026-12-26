//! A small async client for the [kiwikv](https://kiwikv.my.id) key-value API,
//! with version history, expiring keys, counters and compare-and-swap.
//!
//! ```no_run
//! # async fn run() -> Result<(), kiwikv::Error> {
//! use kiwikv::KiwiKV;
//!
//! let kv = KiwiKV::new(std::env::var("KIWI_KEY").unwrap())?;
//! kv.put("greeting", "Hello").await?;
//! assert_eq!(kv.get_text("greeting").await?.as_deref(), Some("Hello"));
//! # Ok(())
//! # }
//! ```

mod error;
mod types;

pub use error::Error;
/// The HTTP client underneath, for [`Builder::http_client`] and [`KiwiKV::request`].
pub use reqwest;
pub use types::{Amount, ConnectRequest, Connected, Entry, KeyListing, ListPage, Usage, Version, VersionInfo};

use reqwest::{Method, RequestBuilder, Response};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fmt,
    future::{Future, IntoFuture},
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Where the API lives.
pub const DEFAULT_BASE_URL: &str = "https://api.kiwikv.my.id";

pub type Result<T> = std::result::Result<T, Error>;

type Sending<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Sets up a client: see [`KiwiKV::builder`].
#[derive(Default)]
pub struct Builder {
    api_key: String,
    base_url: Option<String>,
    http: Option<reqwest::Client>,
}

impl Builder {
    /// An API key from the dashboard (`kiwi_…`).
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = key.into();
        self
    }

    /// Another address for the API.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Your own HTTP client, for other timeouts or a proxy.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http = Some(client);
        self
    }

    pub fn build(self) -> Result<KiwiKV> {
        if self.api_key.is_empty() {
            return Err(Error::Invalid("the API key is empty (get one from the dashboard, kiwi_…)"));
        }
        self.client()
    }

    fn client(self) -> Result<KiwiKV> {
        let http = match self.http {
            Some(http) => http,
            None => reqwest::Client::builder()
                .user_agent(concat!("kiwikv-rust/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(10))
                .read_timeout(Duration::from_secs(30))
                .build()?,
        };
        let base_url = self.base_url.as_deref().unwrap_or(DEFAULT_BASE_URL).trim_end_matches('/').into();
        Ok(KiwiKV {
            api_key: self.api_key.into(),
            base_url,
            http,
        })
    }

    /// As [`KiwiKV::connect`], with this builder's address and HTTP client.
    pub async fn connect(self, name: &str, on_code: impl FnOnce(&ConnectRequest)) -> Result<Connected> {
        #[derive(Deserialize)]
        struct Start {
            #[serde(flatten)]
            request: ConnectRequest,
            token: String,
            interval: u64,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Approved {
            api_key: String,
            key_id: String,
            namespace: String,
            read_only: bool,
        }

        let mut client = self.client()?;
        let post = |path: &str, body: serde_json::Value| {
            let req = client.http.post(format!("{}{path}", client.base_url));
            req.header("Content-Type", "application/json").body(body.to_string()).send()
        };
        let ask = if name.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::json!({ "name": name })
        };
        let start: Start = read_json(check(post("/agent/connect", ask).await?).await?).await?;
        on_code(&start.request);

        let mut wait = Duration::from_secs(start.interval);
        let deadline = Instant::now() + Duration::from_secs(start.request.expires_in + 60);
        while Instant::now() < deadline {
            tokio::time::sleep(wait).await;
            let res = post("/agent/token", serde_json::json!({ "token": start.token })).await?;
            match res.status().as_u16() {
                202 => {}
                429 => wait += Duration::from_secs(1),
                _ => {
                    let a: Approved = read_json(check(res).await?).await?;
                    client.api_key = a.api_key.as_str().into();
                    return Ok(Connected {
                        client,
                        api_key: a.api_key,
                        key_id: a.key_id,
                        namespace: a.namespace,
                        read_only: a.read_only,
                    });
                }
            }
        }
        Err(Error::Refused {
            status: 410,
            message: "the approve code expired".into(),
            retry_after: None,
        })
    }
}

/// A client for one API key. Cloning it is cheap, and clones share connections.
#[derive(Clone)]
pub struct KiwiKV {
    api_key: Arc<str>,
    base_url: Arc<str>,
    http: reqwest::Client,
}

impl fmt::Debug for KiwiKV {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KiwiKV").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl KiwiKV {
    /// A client for an API key from the dashboard (`kiwi_…`).
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        Self::builder().api_key(api_key).build()
    }

    pub fn builder() -> Builder {
        Builder::default()
    }

    /// For an AI agent or script without a key: asks for one with an approve
    /// link. `on_code` gets the link to show your person, and this answers
    /// once they approve. It fails if they deny or the code expires. `name` is
    /// what your person sees; it may be empty.
    pub async fn connect(name: &str, on_code: impl FnOnce(&ConnectRequest)) -> Result<Connected> {
        Self::builder().connect(name, on_code).await
    }

    /// Any other call, with your key. Send it to get the response as it came,
    /// errors included.
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        // Without the "/", the path could change the host the key goes to.
        let slash = if path.starts_with('/') { "" } else { "/" };
        self.http
            .request(method, format!("{}{slash}{path}", self.base_url))
            .bearer_auth(&self.api_key)
    }

    /// The newest value; `None` when the key doesn't exist.
    pub async fn get(&self, key: &str) -> Result<Option<Entry>> {
        self.read(key_path(key)?).await
    }

    /// The newest value as text; `None` when the key doesn't exist.
    pub async fn get_text(&self, key: &str) -> Result<Option<String>> {
        Ok(self.get(key).await?.map(|e| e.text()))
    }

    /// The newest value read as JSON; `None` when the key doesn't exist.
    pub async fn get_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        self.get(key).await?.map(|e| e.json()).transpose()
    }

    /// An older version of a key; `None` when there's no such version.
    pub async fn get_version(&self, key: &str, version_id: &str) -> Result<Option<Entry>> {
        self.read(format!("{}?version={}", key_path(key)?, encode(version_id))).await
    }

    async fn read(&self, path: String) -> Result<Option<Entry>> {
        let res = self.request(Method::GET, &path).send().await?;
        if res.status() == 404 {
            return Ok(None);
        }
        let res = check(res).await?;
        let info = info(&res);
        Ok(Some(Entry {
            value: res.bytes().await?.to_vec(),
            info,
        }))
    }

    /// Whether the key exists, without downloading it.
    pub async fn has(&self, key: &str) -> Result<bool> {
        let res = self.request(Method::HEAD, &key_path(key)?).send().await?;
        if res.status() == 404 {
            return Ok(false);
        }
        check(res).await.map(|_| true)
    }

    /// Saves a new version: a string as text, bytes as binary. Set options
    /// before `.await`:
    ///
    /// ```no_run
    /// # async fn run(kv: kiwikv::KiwiKV) -> Result<(), kiwikv::Error> {
    /// let v = kv.put("doc", "first draft").await?;
    /// kv.put("doc", "second").if_match(v.version_id).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn put<'a>(&'a self, key: &'a str, value: impl Into<Value>) -> Put<'a> {
        Put {
            kv: self,
            key,
            body: Ok(value.into()),
            headers: vec![],
        }
    }

    /// Saves a new version as JSON. Takes the same options as [`put`](Self::put).
    pub fn put_json<'a, T: Serialize + ?Sized>(&'a self, key: &'a str, value: &T) -> Put<'a> {
        let body = serde_json::to_vec(value).map(|bytes| Value {
            bytes,
            content_type: "application/json".into(),
        });
        Put {
            kv: self,
            key,
            body,
            headers: vec![],
        }
    }

    /// Deletes the key; one that doesn't exist is fine. Its versions stay for
    /// 30 days and can be read or restored.
    pub async fn delete(&self, key: &str) -> Result<()> {
        let res = self.request(Method::DELETE, &key_path(key)?).send().await?;
        if res.status() == 404 {
            return Ok(());
        }
        check(res).await.map(|_| ())
    }

    /// Adds `by` (which may be negative) to a counter and answers the new
    /// total. Takes the same `if_match`, `expires_in` and `expires_at` as
    /// [`put`](Self::put).
    pub fn incr<'a>(&'a self, key: &'a str, by: i64) -> Incr<'a> {
        Incr {
            kv: self,
            key,
            by,
            headers: vec![],
        }
    }

    /// The key's versions, newest first, deletes included.
    pub async fn versions(&self, key: &str) -> Result<Vec<Version>> {
        self.get_answer(&format!("{}/versions", key_path(key)?)).await
    }

    /// Puts an older version back as the newest. It works on a deleted key too.
    pub async fn restore(&self, key: &str, version_id: &str) -> Result<VersionInfo> {
        let Some(old) = self.get_version(key, version_id).await? else {
            return Err(Error::Refused {
                status: 404,
                message: format!("no version {version_id} of {key}"),
                retry_after: None,
            });
        };
        let mut put = self.put(key, old.value);
        if let Some(content_type) = old.info.content_type {
            put = put.content_type(content_type);
        }
        match self.versions(key).await?.first() {
            Some(newest) if !newest.is_delete_marker => put.if_match(&newest.version_id).await,
            _ => put.only_if_new().await,
        }
    }

    /// One page of live keys, sorted: at most `limit` of them (up to 1000),
    /// from `cursor`, which comes from the page before.
    pub async fn list(&self, prefix: &str, limit: Option<u32>, cursor: Option<&str>) -> Result<ListPage> {
        let mut query = vec![];
        if !prefix.is_empty() {
            query.push(format!("prefix={}", encode(prefix)));
        }
        if let Some(limit) = limit {
            query.push(format!("limit={limit}"));
        }
        if let Some(cursor) = cursor {
            query.push(format!("cursor={}", encode(cursor)));
        }
        let path = if query.is_empty() {
            "/kv".into()
        } else {
            format!("/kv?{}", query.join("&"))
        };
        self.get_answer(&path).await
    }

    /// Every live key with a prefix (`""` for all), page after page.
    ///
    /// ```no_run
    /// # async fn run(kv: kiwikv::KiwiKV) -> Result<(), kiwikv::Error> {
    /// let mut keys = kv.keys("user:");
    /// while let Some(k) = keys.next().await? {
    ///     println!("{} {}", k.key, k.size);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn keys(&self, prefix: &str) -> Keys {
        Keys {
            kv: self.clone(),
            prefix: prefix.into(),
            page: vec![].into_iter(),
            cursor: None,
            last: false,
        }
    }

    /// Your plan and this month's usage against it.
    pub async fn usage(&self) -> Result<Usage> {
        self.get_answer("/usage").await
    }

    async fn get_answer<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        read_json(check(self.request(Method::GET, path).send().await?).await?).await
    }
}

/// Goes through keys: see [`KiwiKV::keys`].
#[derive(Debug)]
pub struct Keys {
    kv: KiwiKV,
    prefix: String,
    page: std::vec::IntoIter<KeyListing>,
    cursor: Option<String>,
    last: bool,
}

impl Keys {
    /// The next key, or `None` after the last one.
    #[allow(clippy::should_implement_trait)]
    pub async fn next(&mut self) -> Result<Option<KeyListing>> {
        loop {
            if let Some(key) = self.page.next() {
                return Ok(Some(key));
            }
            if self.last {
                return Ok(None);
            }
            let page = self.kv.list(&self.prefix, None, self.cursor.as_deref()).await?;
            self.last = page.cursor.is_none();
            self.cursor = page.cursor;
            self.page = page.keys.into_iter();
        }
    }
}

/// What to save, and its type. Made from strings and bytes.
#[derive(Debug, Clone)]
pub struct Value {
    bytes: Vec<u8>,
    content_type: String,
}

macro_rules! value_from {
    ($content_type:literal: $($t:ty),*) => {$(
        impl From<$t> for Value {
            fn from(v: $t) -> Self {
                Value { bytes: v.into(), content_type: $content_type.into() }
            }
        }
    )*};
}
value_from!("text/plain; charset=utf-8": &str, String);
value_from!("application/octet-stream": &[u8], Vec<u8>);

impl From<&String> for Value {
    fn from(v: &String) -> Self {
        v.as_str().into()
    }
}

impl<const N: usize> From<&[u8; N]> for Value {
    fn from(v: &[u8; N]) -> Self {
        v.as_slice().into()
    }
}

type Headers = Vec<(&'static str, String)>;

macro_rules! conditions {
    () => {
        /// Only if this version is still the newest (compare-and-swap).
        pub fn if_match(mut self, version_id: impl Into<String>) -> Self {
            self.headers.push(("If-Match", version_id.into()));
            self
        }

        /// How long until the value expires. Part of a second counts as a whole one.
        pub fn expires_in(mut self, after: Duration) -> Self {
            let seconds = after.as_secs() + u64::from(after.subsec_nanos() > 0);
            self.headers.push(("Kiwi-Expires-In", seconds.to_string()));
            self
        }

        /// When the value expires. Use one of the two.
        pub fn expires_at(mut self, at: SystemTime) -> Self {
            let seconds = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
            self.headers.push(("Kiwi-Expires-At", seconds.to_string()));
            self
        }
    };
}

/// A save, sent when awaited: see [`KiwiKV::put`].
#[must_use = "nothing is saved until you .await it"]
#[derive(Debug)]
pub struct Put<'a> {
    kv: &'a KiwiKV,
    key: &'a str,
    body: serde_json::Result<Value>,
    headers: Headers,
}

impl Put<'_> {
    conditions!();

    /// Only if the key doesn't exist yet.
    pub fn only_if_new(mut self) -> Self {
        self.headers.push(("If-None-Match", "*".into()));
        self
    }

    /// How many versions this key keeps, from 1 to your plan's ceiling. Kept until changed.
    pub fn max_versions(mut self, n: u32) -> Self {
        self.headers.push(("Kiwi-Max-Versions", n.to_string()));
        self
    }

    /// Goes back to keeping as many versions as the plan does by default.
    pub fn default_versions(mut self) -> Self {
        self.headers.push(("Kiwi-Max-Versions", "default".into()));
        self
    }

    /// Replaces the type picked from the value.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        if let Ok(value) = &mut self.body {
            value.content_type = content_type.into();
        }
        self
    }
}

impl<'a> IntoFuture for Put<'a> {
    type Output = Result<VersionInfo>;
    type IntoFuture = Sending<'a, VersionInfo>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let path = key_path(self.key)?;
            let value = self.body?;
            let req = self
                .kv
                .request(Method::PUT, &path)
                .header("Content-Type", value.content_type)
                .header("Content-Length", value.bytes.len()) // else an empty value goes without one
                .body(value.bytes);
            let res = check(with(req, self.headers).send().await?).await?;
            Ok(info(&res))
        })
    }
}

/// An add, sent when awaited: see [`KiwiKV::incr`].
#[must_use = "nothing is added until you .await it"]
#[derive(Debug)]
pub struct Incr<'a> {
    kv: &'a KiwiKV,
    key: &'a str,
    by: i64,
    headers: Headers,
}

impl Incr<'_> {
    conditions!();
}

impl<'a> IntoFuture for Incr<'a> {
    type Output = Result<i64>;
    type IntoFuture = Sending<'a, i64>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let path = format!("{}/incr", key_path(self.key)?);
            let req = self
                .kv
                .request(Method::POST, &path)
                .header("Content-Type", "text/plain; charset=utf-8")
                .body(self.by.to_string());
            read_json(check(with(req, self.headers).send().await?).await?).await
        })
    }
}

fn with(req: RequestBuilder, headers: Headers) -> RequestBuilder {
    headers.into_iter().fold(req, |req, (name, value)| req.header(name, value))
}

fn key_path(key: &str) -> Result<String> {
    // "." and ".." would be read as folders in the address.
    if matches!(key, "" | "." | "..") || key.contains('/') || key.len() > 512 {
        return Err(Error::Invalid(
            "a key must be 1 to 512 bytes, without \"/\", and not \".\" or \"..\"",
        ));
    }
    Ok(format!("/kv/{}", encode(key)))
}

fn encode(s: &str) -> String {
    s.bytes().fold(String::with_capacity(s.len()), |mut out, b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
        out
    })
}

fn header(res: &Response, name: &str) -> Option<String> {
    res.headers().get(name)?.to_str().ok().map(String::from)
}

fn info(res: &Response) -> VersionInfo {
    let etag = || header(res, "ETag").map(|v| v.trim_start_matches("W/").trim_matches('"').to_string());
    VersionInfo {
        version_id: header(res, "X-Version-Id").or_else(etag).unwrap_or_default(),
        updated_at: header(res, "X-Updated-At"),
        content_type: header(res, "Content-Type"),
        expires_at: header(res, "Kiwi-Expires-At")
            .and_then(|v| v.parse().ok())
            .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s))),
    }
}

async fn read_json<T: DeserializeOwned>(res: Response) -> Result<T> {
    Ok(serde_json::from_slice(&res.bytes().await?)?)
}

/// Turns a refusal into an error with its reason.
async fn check(res: Response) -> Result<Response> {
    if res.status().is_success() {
        return Ok(res);
    }
    let status = res.status().as_u16();
    let retry_after = header(&res, "Retry-After").and_then(|v| v.parse().ok()).map(Duration::from_secs);
    let is_json = header(&res, "Content-Type").is_some_and(|t| t.contains("json"));
    let body = res.bytes().await.unwrap_or_default();
    let mut message = String::from_utf8_lossy(&body).trim().to_string();
    if is_json {
        let answer: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        if let Some(reason) = answer["message"].as_str().or(answer["status"].as_str()) {
            message = reason.into();
        }
    }
    Err(Error::Refused {
        status,
        message,
        retry_after,
    })
}
