//! 簡易ロードジェネレータ（ベンチ専用）
//! 依存追加なし: tokio + reqwest をそのまま使う。
//! 使い方: loadgen <url> [接続数] [秒数]

use std::time::{Duration, Instant};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let url = args.next().unwrap_or_else(|| "http://127.0.0.1:8099/healthz".to_string());
    let conns: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(32);
    let secs: f64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(5.0);

    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(conns)
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(10))
        .build()?;

    let deadline = Instant::now() + Duration::from_secs_f64(secs);
    let start = Instant::now();

    let mut handles = Vec::with_capacity(conns);
    for _ in 0..conns {
        let client = client.clone();
        let url = url.clone();
        handles.push(tokio::spawn(async move {
            let mut lat: Vec<u64> = Vec::new();
            let mut errors = 0u64;
            while Instant::now() < deadline {
                let t0 = Instant::now();
                match client.get(&url).send().await {
                    Ok(r) => {
                        let ok = r.status().is_success();
                        let _ = r.bytes().await;
                        if ok {
                            lat.push(t0.elapsed().as_micros() as u64);
                        } else {
                            errors += 1;
                        }
                    }
                    Err(_) => errors += 1,
                }
            }
            (lat, errors)
        }));
    }

    let mut all: Vec<u64> = Vec::new();
    let mut errors = 0u64;
    for h in handles {
        let (lat, err) = h.await?;
        all.extend(lat);
        errors += err;
    }
    let elapsed = start.elapsed().as_secs_f64();
    all.sort_unstable();

    let n = all.len();
    let pct = |p: f64| -> f64 {
        if n == 0 { return 0.0; }
        all[((n as f64 * p) as usize).min(n - 1)] as f64 / 1000.0
    };
    let mean = if n == 0 { 0.0 } else { all.iter().sum::<u64>() as f64 / n as f64 / 1000.0 };

    println!(
        "url={} conns={} secs={:.1} n={} rps={:.1} err={} p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms mean={:.2}ms",
        url, conns, elapsed, n, n as f64 / elapsed, errors,
        pct(0.50), pct(0.95), pct(0.99), pct(1.0), mean
    );
    Ok(())
}
