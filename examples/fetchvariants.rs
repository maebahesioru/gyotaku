use std::time::Instant;
use reqwest::Client;

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

async fn hit(name: &str, c: Client, url: &reqwest::Url, sec: bool) {
    let t = Instant::now();
    let mut q = c.get(url.clone())
        .header("accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        .header("accept-language", "ja,en;q=0.7");
    if sec {
        q = q
            .header("sec-ch-ua", "\"Chromium\";v=\"141\", \"Not?A_Brand\";v=\"24\", \"Google Chrome\";v=\"141\"")
            .header("sec-ch-ua-mobile", "?0")
            .header("sec-ch-ua-platform", "\"Linux\"")
            .header("sec-fetch-site", "none")
            .header("sec-fetch-mode", "navigate")
            .header("sec-fetch-user", "?1")
            .header("sec-fetch-dest", "document")
            .header("upgrade-insecure-requests", "1");
    }
    match q.send().await {
        Ok(r) => {
            let s = r.status().as_u16();
            let len = r.bytes().await.map(|b| b.len()).unwrap_or(0);
            println!("{name}: {s} {len}B {}ms", t.elapsed().as_millis());
        }
        Err(e) => println!("{name}: ERR {e} {}ms", t.elapsed().as_millis()),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url: reqwest::Url = std::env::args().nth(1).expect("url").parse()?;
    let base = || Client::builder().redirect(reqwest::redirect::Policy::none()).user_agent(UA);
    hit("plain", base().build()?, &url, false).await;
    hit("h1", base().http1_only().build()?, &url, false).await;
    hit("sec", base().build()?, &url, true).await;
    hit("sec-h1", base().http1_only().build()?, &url, true).await;
    Ok(())
}