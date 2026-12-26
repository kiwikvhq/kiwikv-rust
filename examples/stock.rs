//! Sells the last items of a product without ever selling one twice.
//!
//!     KIWI_KEY=kiwi_… cargo run --example stock

use kiwikv::{Error, KiwiKV};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
struct Product {
    name: String,
    stock: u32,
}

/// Takes one from the stock; `false` when it is sold out.
async fn sell(kv: &KiwiKV, key: &str) -> Result<bool, Error> {
    loop {
        let entry = kv.get(key).await?.expect("the product is saved");
        let mut product: Product = entry.json()?;
        if product.stock == 0 {
            return Ok(false);
        }
        product.stock -= 1;
        // Saved only if nobody sold one since we read it.
        match kv.put_json(key, &product).if_match(entry.info.version_id).await {
            Err(e) if e.is_conflict() => continue,
            result => return result.map(|_| true),
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut kv = KiwiKV::builder().api_key(std::env::var("KIWI_KEY").expect("set KIWI_KEY"));
    if let Ok(url) = std::env::var("KIWI_URL") {
        kv = kv.base_url(url);
    }
    let kv = kv.build()?;

    let key = "example.stock";
    kv.put_json(key, &Product { name: "Kopi Gayo 250 g".into(), stock: 3 }).await?;

    // Five buyers at once, three packs.
    let buyers: Vec<_> = (1..=5)
        .map(|n| {
            let kv = kv.clone();
            tokio::spawn(async move { (n, sell(&kv, key).await) })
        })
        .collect();
    for buyer in buyers {
        let (n, sold) = buyer.await.expect("the task ran");
        println!("Buyer {n}: {}", if sold? { "got one" } else { "sold out" });
    }

    println!("Left: {}", kv.get_json::<Product>(key).await?.expect("still there").stock);
    println!("Versions kept: {}", kv.versions(key).await?.len());
    kv.delete(key).await
}
