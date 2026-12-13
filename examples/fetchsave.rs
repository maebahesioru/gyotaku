use webfossil::fetch::{self, HttpClient};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url: reqwest::Url = std::env::args().nth(1).expect("url").parse()?;
    let out = std::env::args().nth(2).expect("out");
    let referer = std::env::args().nth(3);
    let http = HttpClient::new(None, false);
    match http.get(&url, fetch::MAX_RESOURCE, referer.as_deref()).await {
        Ok(f) => { std::fs::write(&out, &f.body)?; println!("OK status={} type={} bytes={} final={}", f.status, f.content_type, f.body.len(), f.final_url); }
        Err(e) => println!("ERR {e:#}"),
    }
    Ok(())
}
