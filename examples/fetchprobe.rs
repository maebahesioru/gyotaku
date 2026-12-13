use webfossil::fetch::{self, HttpClient};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url: reqwest::Url = std::env::args().nth(1).expect("url").parse()?;
    let http = HttpClient::new(None, false);
    let t = std::time::Instant::now();
    match http.get(&url, fetch::MAX_HTML, None).await {
        Ok(f) => println!("OK status={} type={} bytes={} ms={} final={}", f.status, f.content_type, f.body.len(), t.elapsed().as_millis(), f.final_url),
        Err(e) => println!("ERR {e:#} ms={}", t.elapsed().as_millis()),
    }
    Ok(())
}