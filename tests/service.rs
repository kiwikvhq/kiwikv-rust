//! The client against a running service. Does nothing unless KIWI_KEY and
//! KIWI_URL are set. It writes and deletes keys starting with "sdk-test-".

use kiwikv::KiwiKV;
use std::{
    env,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn service(name: &str) -> Option<(KiwiKV, String)> {
    let (Ok(key), Ok(url)) = (env::var("KIWI_KEY"), env::var("KIWI_URL")) else {
        eprintln!("skipped: set KIWI_KEY and KIWI_URL to run");
        return None;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    Some((
        KiwiKV::builder().api_key(key).base_url(url).build().unwrap(),
        format!("sdk-test-{now:x}-{name}."),
    ))
}

async fn clean(kv: &KiwiKV, prefix: &str) {
    let mut keys = kv.keys(prefix);
    while let Some(k) = keys.next().await.unwrap() {
        kv.delete(&k.key).await.unwrap();
    }
}

#[tokio::test]
async fn values() {
    let Some((kv, p)) = service("values") else { return };
    let k = |name: &str| format!("{p}{name}");
    let saved = kv.put(&k("text"), "héllo").await.unwrap();
    let e = kv.get(&k("text")).await.unwrap().unwrap();
    assert_eq!((e.text(), e.info.version_id), ("héllo".into(), saved.version_id));
    let json = serde_json::json!({ "name": "Budi", "n": [1, 2.5, null, true] });
    kv.put_json(&k("json"), &json).await.unwrap();
    assert_eq!(kv.get_json::<serde_json::Value>(&k("json")).await.unwrap().unwrap(), json);
    let big: Vec<u8> = (0..1_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    kv.put(&k("big"), big.clone()).await.unwrap();
    assert!(kv.get(&k("big")).await.unwrap().unwrap().value == big);
    kv.put(&k("empty"), "").await.unwrap();
    assert_eq!(kv.get_text(&k("empty")).await.unwrap().unwrap(), "");
    let odd = k("user:1 é?#%+& 😀");
    kv.put(&odd, "odd").await.unwrap();
    assert_eq!(kv.get_text(&odd).await.unwrap().unwrap(), "odd");
    assert_eq!(kv.list(&odd, None, None).await.unwrap().keys[0].key, odd);
    assert!(!kv.has(&k("missing")).await.unwrap());
    kv.delete(&k("missing")).await.unwrap();
    clean(&kv, &p).await;
}

#[tokio::test]
async fn versions() {
    let Some((kv, p)) = service("versions") else { return };
    let doc = &format!("{p}doc");
    let text = || async { kv.get_text(doc).await.unwrap() };
    let v1 = kv.put(doc, "one").await.unwrap().version_id;
    assert!(kv.put(doc, "x").only_if_new().await.unwrap_err().is_conflict());
    let v2 = kv.put(doc, "two").if_match(&v1).await.unwrap().version_id;
    assert!(kv.put(doc, "stale").if_match(&v1).await.unwrap_err().is_conflict());
    let ids: Vec<_> = kv.versions(doc).await.unwrap().into_iter().map(|v| v.version_id).collect();
    assert_eq!(ids, [v2.clone(), v1.clone()]);
    assert_eq!(kv.get_version(doc, &v1).await.unwrap().unwrap().text(), "one");
    assert!(kv.versions(&format!("{p}never")).await.unwrap().is_empty());
    kv.restore(doc, &v1).await.unwrap();
    assert_eq!(text().await.unwrap(), "one");
    kv.delete(doc).await.unwrap();
    assert_eq!(text().await, None);
    assert!(kv.versions(doc).await.unwrap()[0].is_delete_marker);
    kv.restore(doc, &v2).await.unwrap();
    assert_eq!(text().await.unwrap(), "two");
    clean(&kv, &p).await;
}

#[tokio::test]
async fn expiry_and_counters() {
    let Some((kv, p)) = service("expiry") else { return };
    let k = |name: &str| format!("{p}{name}");
    let hour = Duration::from_secs(3600);
    let left = kv
        .put(&k("tmp"), "t")
        .expires_in(hour)
        .await
        .unwrap()
        .expires_at
        .unwrap()
        .duration_since(SystemTime::now())
        .unwrap();
    assert!(left > hour - Duration::from_secs(60) && left <= hour, "{left:?}");
    kv.put(&k("gone"), "t").expires_in(Duration::from_secs(1)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!kv.has(&k("gone")).await.unwrap());
    let adds: Vec<_> = (0..40)
        .map(|_| {
            let (kv, key) = (kv.clone(), k("n"));
            tokio::spawn(async move { kv.incr(&key, 1).await.unwrap() })
        })
        .collect();
    for add in adds {
        add.await.unwrap();
    }
    assert_eq!(kv.incr(&k("n"), -2).await.unwrap(), 38);
    kv.put(&k("word"), "abc").await.unwrap();
    assert_eq!(kv.incr(&k("word"), 1).await.unwrap_err().status(), Some(409));
    clean(&kv, &p).await;
}

#[tokio::test]
async fn listing_usage_and_refusals() {
    let Some((kv, p)) = service("listing") else { return };
    for name in ["a.1", "a.2", "a.3", "b.1"] {
        kv.put(&format!("{p}{name}"), name).await.unwrap();
    }
    let a = format!("{p}a.");
    let page = kv.list(&a, Some(2), None).await.unwrap();
    assert_eq!(page.keys.len(), 2);
    let page = kv.list(&a, Some(2), page.cursor.as_deref()).await.unwrap();
    assert_eq!((page.keys[0].key.clone(), page.cursor), (format!("{p}a.3"), None));
    let usage = kv.usage().await.unwrap();
    assert!(usage.requests.unwrap().used > 0);
    let bad = KiwiKV::builder()
        .api_key("kiwi_nope")
        .base_url(env::var("KIWI_URL").unwrap())
        .build()
        .unwrap();
    assert_eq!(bad.get("a").await.unwrap_err().status(), Some(401));
    clean(&kv, &p).await;
}
