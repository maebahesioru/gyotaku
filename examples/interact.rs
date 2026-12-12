// 操作込みキャプチャ（src/cdp.rs）を単体で走らせて取れ高を見るための道具。
// 使い方: cargo run --release --example interact -- <URL> [出力先]

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let url = match args.next() {
        Some(u) => u,
        None => {
            eprintln!("使い方: interact <URL> [出力先.html]");
            std::process::exit(2);
        }
    };
    let out = args.next().unwrap_or_else(|| "/tmp/gyw/interact.html".to_string());
    let started = std::time::Instant::now();
    match webfossil::cdp::capture(&url, webfossil::cdp::DEFAULT_SETTLE_MS).await {
        Ok(dom) => {
            let (filled, empty) = webfossil::cdp::img_counts(&dom);
            println!("ok bytes={} in {:?}", dom.len(), started.elapsed());
            println!("imgs filled={filled} empty={empty}");
            println!("threads={}", count(&dom, "ytd-comment-thread-renderer"));
            println!("models={}", count(&dom, "ytd-comment-view-model"));
            println!("more-replies={}", count(&dom, MORE_REPLIES));
            println!("replies={}", count(&dom, "ytd-comment-replies-renderer"));
            if let Err(e) = std::fs::write(&out, dom.as_bytes()) {
                eprintln!("書き出しに失敗しました: {e}");
            } else {
                println!("wrote {out}");
            }
        }
        Err(e) => eprintln!("capture 失敗: {e:#}"),
    }
}

const MORE_REPLIES: &str = "id=\"more-replies\"";

fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}