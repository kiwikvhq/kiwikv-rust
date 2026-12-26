//! Checks what the client sends and how it reads answers, against a local fake server.

use kiwikv::{Builder, ConnectRequest, Error, KiwiKV};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, UNIX_EPOCH},
};

#[derive(Debug, Clone, Default)]
struct Call {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Call {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v)
    }
}

type Answer = (u16, &'static str, &'static [u8]);
type Calls = Arc<Mutex<Vec<Call>>>;

/// Answers each call with `answer(call, how many came before)`: status, header lines, body.
fn fake(answer: impl Fn(&Call, usize) -> Answer + Send + Sync + 'static) -> (Builder, Calls) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    let calls = Calls::default();
    let (seen, answer) = (calls.clone(), Arc::new(answer));
    std::thread::spawn(move || {
        for conn in server.incoming() {
            let (seen, answer) = (seen.clone(), answer.clone());
            std::thread::spawn(move || {
                let mut out = conn.unwrap();
                let mut input = BufReader::new(out.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if input.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut first = line.split(' ').map(String::from);
                    let mut call = Call {
                        method: first.next().unwrap(),
                        path: first.next().unwrap(),
                        ..Default::default()
                    };
                    loop {
                        line.clear();
                        input.read_line(&mut line).unwrap();
                        let Some((name, value)) = line.trim_end().split_once(": ") else {
                            break;
                        };
                        call.headers.insert(name.to_lowercase(), value.into());
                    }
                    call.body = vec![0; call.header("content-length").parse().unwrap_or(0)];
                    input.read_exact(&mut call.body).unwrap();
                    let before = seen.lock().unwrap().len();
                    let (status, headers, body) = answer(&call, before);
                    let head = call.method == "HEAD";
                    seen.lock().unwrap().push(call);
                    write!(out, "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\n\r\n", body.len()).unwrap();
                    if !head {
                        out.write_all(body).unwrap();
                    }
                }
            });
        }
    });
    (KiwiKV::builder().api_key("kiwi_test").base_url(url), calls)
}

const JSON: &str = "content-type: application/json\r\n";

#[tokio::test]
async fn reads_values() {
    let (b, calls) = fake(|c, _| {
        if c.path.contains("missing") {
            return (404, "", b"not found");
        }
        (
            200,
            "content-type: application/json\r\nx-version-id: v1\r\nx-updated-at: 2026-01-01T00:00:00Z\r\nkiwi-expires-at: 2000000000\r\n",
            "{\"a\":\"é\"}".as_bytes(),
        )
    });
    let kv = b.build().unwrap();
    let e = kv.get_version("k", "v 1").await.unwrap().unwrap();
    assert_eq!(e.text(), "{\"a\":\"é\"}");
    assert_eq!(
        (e.info.version_id.as_str(), e.info.updated_at.as_deref()),
        ("v1", Some("2026-01-01T00:00:00Z"))
    );
    assert_eq!(e.info.expires_at, Some(UNIX_EPOCH + Duration::from_secs(2_000_000_000)));
    assert_eq!(kv.get_json::<HashMap<String, String>>("k").await.unwrap().unwrap()["a"], "é");
    assert!(matches!(kv.get_json::<Vec<i32>>("k").await, Err(Error::Json(_))));
    assert_eq!(kv.get("missing").await.unwrap(), None);
    assert_eq!(kv.get_text("missing").await.unwrap(), None);
    assert!(kv.has("k").await.unwrap());
    assert!(!kv.has("missing").await.unwrap());
    assert!(!format!("{kv:?} {:?}", kv.put("k", "v")).contains("kiwi_test"));
    let calls = calls.lock().unwrap();
    assert_eq!(calls[0].path, "/kv/k?version=v%201");
    assert_eq!(calls[0].header("authorization"), "Bearer kiwi_test");
    assert!(calls[0].header("user-agent").starts_with("kiwikv-rust/"));
}

#[tokio::test]
async fn escapes_keys() {
    let (b, calls) = fake(|_, _| (200, "", b"x"));
    let kv = b.build().unwrap();
    kv.get("user:1 é?#%+&").await.unwrap();
    assert_eq!(calls.lock().unwrap()[0].path, "/kv/user%3A1%20%C3%A9%3F%23%25%2B%26");
    let long = "é".repeat(257);
    for bad in ["", "a/b", ".", "..", &long] {
        assert!(matches!(kv.get(bad).await, Err(Error::Invalid(_))), "took {bad}");
        assert!(matches!(kv.put(bad, "v").await, Err(Error::Invalid(_))), "took {bad}");
    }
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(matches!(KiwiKV::new(""), Err(Error::Invalid(_))));
}

#[tokio::test]
async fn sends_options_as_headers() {
    let (b, calls) = fake(|_, _| (200, "etag: \"v2\"\r\n", b""));
    let kv = b.build().unwrap();
    let saved = kv
        .put("k", "text")
        .if_match("v1")
        .expires_in(Duration::from_millis(1500))
        .max_versions(3)
        .await
        .unwrap();
    assert_eq!(saved.version_id, "v2");
    let at = UNIX_EPOCH + Duration::from_secs(2_000_000_000);
    kv.put_json("k", &serde_json::json!({ "s": "é" }))
        .only_if_new()
        .expires_at(at)
        .default_versions()
        .await
        .unwrap();
    kv.put("k", b"\x01\xff").content_type("image/png").await.unwrap();
    kv.put("k", vec![1u8]).await.unwrap();
    kv.put("k", String::new()).await.unwrap();
    // JSON only takes text as map keys: the error waits for the .await.
    assert!(matches!(
        kv.put_json("k", &HashMap::from([(vec![1], 1)])).await,
        Err(Error::Json(_))
    ));

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 5);
    let sent = |i: usize, name: &str| calls[i].header(name).to_string();
    assert_eq!((calls[0].method.as_str(), calls[0].body.as_slice()), ("PUT", b"text".as_slice()));
    assert_eq!(sent(0, "content-type"), "text/plain; charset=utf-8");
    assert_eq!(
        (sent(0, "if-match"), sent(0, "kiwi-expires-in"), sent(0, "kiwi-max-versions")),
        ("v1".into(), "2".into(), "3".into())
    );
    assert_eq!(sent(0, "if-none-match"), "");
    assert_eq!(calls[1].body, "{\"s\":\"é\"}".as_bytes());
    assert_eq!(
        (sent(1, "content-type"), sent(1, "if-none-match")),
        ("application/json".into(), "*".into())
    );
    assert_eq!(
        (sent(1, "kiwi-expires-at"), sent(1, "kiwi-max-versions")),
        ("2000000000".into(), "default".into())
    );
    assert_eq!(
        (calls[2].body.as_slice(), sent(2, "content-type")),
        (b"\x01\xff".as_slice(), "image/png".into())
    );
    assert_eq!(sent(3, "content-type"), "application/octet-stream");
    assert_eq!(sent(4, "content-length"), "0");
}

#[tokio::test]
async fn reports_refusals() {
    let (b, _) = fake(|c, _| match c.method.as_str() {
        "PUT" => (412, "", b"version changed\n"),
        "DELETE" => (403, JSON, b"{\"status\":\"denied\",\"message\":\"read-only key\"}"),
        "HEAD" => (401, "", b""),
        _ => (429, "retry-after: 7\r\n", b"slow down"),
    });
    let kv = b.build().unwrap();
    let e = kv.put("k", "v").if_match("old").await.unwrap_err();
    assert!(e.is_conflict());
    assert_eq!(e.to_string(), "version changed (412)");
    let e = kv.delete("k").await.unwrap_err();
    assert!(e.is_read_only());
    assert_eq!(e.to_string(), "read-only key (403)");
    let e = kv.usage().await.unwrap_err();
    assert!(e.is_rate_limited());
    assert_eq!(e.retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(kv.has("k").await.unwrap_err().to_string(), "kiwikv answered 401");
    let nobody = KiwiKV::builder().api_key("k").base_url("http://127.0.0.1:1").build().unwrap();
    assert!(matches!(nobody.get("k").await, Err(Error::Http(_))));
}

#[tokio::test]
async fn counts_versions_pages_and_usage() {
    let (b, calls) = fake(|c, _| {
        match c.path.as_str() {
        "/kv/n/incr" => (200, "", b"6\n"),
        "/kv/doc/versions" => (200, JSON, b"[{\"VersionID\":\"v2\",\"ETag\":\"\",\"LastModified\":\"t\",\"IsDeleteMarker\":true,\"Size\":3}]"),
        "/usage" => (200, JSON, b"{\"plan\":\"free\",\"month\":\"2026-12\",\"used\":5,\"storage\":{\"used\":5,\"included\":1000000000},\"requests\":{\"used\":2},\"downloads\":{\"used\":1,\"included\":\"unlimited\"}}"),
        p if p.contains("cursor=c1") => (200, JSON, b"{\"keys\":[{\"Key\":\"b\",\"Size\":1,\"LastModified\":\"t\",\"VersionID\":\"v\"}],\"cursor\":null}"),
        _ => (200, JSON, b"{\"keys\":[{\"Key\":\"a\",\"Size\":1,\"LastModified\":\"t\",\"VersionID\":\"v\"}],\"cursor\":\"c1\"}"),
    }
    });
    let kv = b.build().unwrap();
    assert_eq!(kv.incr("n", 5).await.unwrap(), 6);
    assert_eq!(calls.lock().unwrap()[0].body, b"5");
    let v = kv.versions("doc").await.unwrap();
    assert_eq!((v[0].version_id.as_str(), v[0].is_delete_marker, v[0].size), ("v2", true, 3));
    let (mut keys, mut names) = (kv.keys("p"), vec![]);
    while let Some(k) = keys.next().await.unwrap() {
        names.push(k.key);
    }
    assert_eq!(names, ["a", "b"]);
    assert_eq!(calls.lock().unwrap()[3].path, "/kv?prefix=p&cursor=c1");
    kv.list("", None, None).await.unwrap();
    assert_eq!(calls.lock().unwrap()[4].path, "/kv");
    let u = kv.usage().await.unwrap();
    assert_eq!(
        (
            u.storage.unwrap().included,
            u.requests.unwrap().included,
            u.downloads.unwrap().included
        ),
        (Some(1_000_000_000), None, None)
    );
    assert_eq!(u.more["used"], 5);
}

#[tokio::test]
async fn connects_an_agent_once_approved() {
    let (b, calls) = fake(|_, before| match before {
        0 => (
            201,
            JSON,
            b"{\"code\":\"ABCD-1234\",\"url\":\"https://kv.test/connect\",\"token\":\"t\",\"expiresIn\":600,\"interval\":0}",
        ),
        1 => (202, JSON, b"{}"),
        2 => (
            200,
            JSON,
            b"{\"apiKey\":\"kiwi_new\",\"keyId\":\"k1\",\"namespace\":\"default\",\"readOnly\":false}",
        ),
        _ => (404, "", b""),
    });
    let mut seen = None;
    let got = b.connect("bot", |r: &ConnectRequest| seen = Some(r.clone())).await.unwrap();
    assert_eq!(
        seen.unwrap(),
        ConnectRequest {
            code: "ABCD-1234".into(),
            url: "https://kv.test/connect".into(),
            expires_in: 600
        }
    );
    assert_eq!(
        (got.api_key.as_str(), got.key_id.as_str(), got.read_only),
        ("kiwi_new", "k1", false)
    );
    assert!(!format!("{got:?}").contains("kiwi_new"));
    got.client.get("k").await.unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(
        (calls[0].body.as_slice(), calls[1].body.as_slice()),
        (b"{\"name\":\"bot\"}".as_slice(), b"{\"token\":\"t\"}".as_slice())
    );
    assert_eq!(
        (calls[0].header("authorization"), calls[3].header("authorization")),
        ("", "Bearer kiwi_new")
    );
}

#[tokio::test]
async fn other_calls_stay_on_the_same_host() {
    let (b, calls) = fake(|_, _| (200, "", b"x"));
    let kv = b.build().unwrap();
    for path in ["/usage", "usage", "@other.test/x", ".other.test/x"] {
        kv.request(kiwikv::reqwest::Method::GET, path).send().await.unwrap();
    }
    let paths: Vec<_> = calls.lock().unwrap().iter().map(|c| c.path.clone()).collect();
    assert_eq!(paths, ["/usage", "/usage", "/@other.test/x", "/.other.test/x"]);
}
