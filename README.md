# kiwikv for Rust

A small client for [kiwikv](https://kiwikv.my.id), a key-value store with version history: every save is kept as a version you can read or restore, with expiring keys, counters and compare-and-swap.

Async, on `reqwest` and `tokio`. Rust 1.85 or newer.

```sh
cargo add kiwikv --git https://github.com/kiwikvhq/kiwikv-rust
cargo add tokio --features macros,rt-multi-thread
```

The crate isn't on crates.io yet. This adds the same `kiwikv` crate from GitHub.

```rust
use kiwikv::KiwiKV;

#[tokio::main]
async fn main() -> Result<(), kiwikv::Error> {
    let kv = KiwiKV::new(std::env::var("KIWI_KEY").unwrap())?; // a key from https://kiwikv.my.id/dashboard

    kv.put("greeting", "Hello").await?;
    kv.get_text("greeting").await?; // Some("Hello")

    kv.put_json("user:1", &User { name: "Budi".into() }).await?; // anything serde can write
    let user: Option<User> = kv.get_json("user:1").await?;
    Ok(())
}
```

## Saving

```rust
let v = kv.put("doc", "first draft").await?; // version_id, updated_at, content_type, expires_at
kv.put("doc", "second").if_match(v.version_id).await?; // only if nobody saved since (compare-and-swap)
kv.put("lock", "me").only_if_new().await?; // only if the key doesn't exist
kv.put("session", "abc").expires_in(Duration::from_secs(3600)).await?; // gone in an hour
kv.put("photo", std::fs::read("photo.png")?).content_type("image/png").await?;
```

Strings are saved as text and bytes as binary. `put_json` takes the same options.

## Reading

```rust
let entry = kv.get("doc").await?; // None if there's no such key
if let Some(e) = entry {
    e.value; // the bytes
    e.text(); // as text
    e.json::<User>()?; // decoded
    e.info.version_id; // and updated_at, content_type, expires_at
}
kv.has("doc").await?; // true or false, without downloading
```

## Versions

```rust
let versions = kv.versions("doc").await?; // newest first, deletes included
kv.get_version("doc", &versions[1].version_id).await?;
kv.restore("doc", &versions[1].version_id).await?; // puts it back as the newest
kv.delete("doc").await?; // versions stay for 30 days, so restore still works
```

## Counters

```rust
kv.incr("page.views", 1).await?; // 1
kv.incr("page.views", 10).await?; // 11
kv.incr("stock", -1).await?;
```

Concurrent calls never lose a count.

## Listing

```rust
let page = kv.list("user:", Some(100), None).await?; // keys, cursor
let more = kv.list("user:", None, page.cursor.as_deref()).await?;

let mut keys = kv.keys("user:");
while let Some(k) = keys.next().await? {
    println!("{} {}", k.key, k.size);
}
```

## Usage

```rust
kv.usage().await?; // your plan and this month's requests, downloads and storage
```

## Errors

```rust
match kv.put("doc", "x").if_match(old_version).await {
    Err(e) if e.is_conflict() => {} // someone saved first: read again and retry
    Err(e) if e.is_rate_limited() => {} // wait e.retry_after()
    other => {
        other?;
    }
}
```

`Error::Refused` holds the API's status and reason. A read-only key gets `is_read_only()` (403) on every write. `Error::Http` means there was no answer at all.

## AI agents without a key

An agent or script can ask its person for a key with an approve link:

```rust
let got = KiwiKV::connect("My agent", |r| println!("Open {} and approve code {}", r.url, r.code)).await?;
// save got.api_key for next time
got.client.put("hello", "from the agent").await?;
```

The person signs in, checks the code and presses Approve; `connect` then answers with a working client. It fails if they deny or the code expires (10 minutes).

## Options

```rust
KiwiKV::builder()
    .api_key("kiwi_…")
    .base_url("https://api.kiwikv.my.id") // the default
    .http_client(my_reqwest_client) // optional: your own timeouts or proxy
    .build()?;
```

Cloning a client is cheap, and clones share connections. `kv.request(method, path)` starts any other call with your key. TLS is rustls; for the system's own, use `default-features = false, features = ["native-tls"]`.

Docs: https://kiwikv.my.id/docs · API reference: https://kiwikv.my.id/api-reference

## Example

[examples/stock.rs](examples/stock.rs): sells the last items of a product to five buyers at once, without selling one twice.

## Development

```sh
cargo clippy --all-targets
cargo test
```

The tests use a small fake server. With `KIWI_KEY` and `KIWI_URL` set they also run against that service, writing and deleting keys that start with `sdk-test-`.

Bugs and ideas: https://github.com/kiwikvhq/kiwikv-rust/issues

## Releasing

1. Change `version` in `Cargo.toml`.
2. Tag the commit (`v0.1.0`).
3. For crates.io: `cargo login`, then `cargo publish`.

## License

MIT
