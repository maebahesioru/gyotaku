use rusqlite::Connection;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn row_len(r: &rusqlite::Row<'_>) -> rusqlite::Result<i64> {
    let mut n = 0i64;
    if let Ok(v) = r.get_ref(0) {
        match v {
            rusqlite::types::ValueRef::Text(t) => n = t.len() as i64,
            rusqlite::types::ValueRef::Integer(i) => n = i,
            _ => {}
        }
    }
    Ok(n)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).cloned().unwrap_or_else(|| "/tmp/gyperf/webfossil.sqlite3".to_string());
    let q = args.get(2).cloned().unwrap_or_else(|| "uniq0123".to_string());
    let threads: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(8);
    let variants: Vec<(&str, String)> = vec![
        (
            "full",
            "SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY rank LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "no-snippet",
            "SELECT a.data FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY rank LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "no-rank",
            "SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "snippet-only",
            "SELECT snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM archive_fts WHERE archive_fts MATCH ?1 LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "count",
            "SELECT count(*) FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1".to_string(),
        ),
        (
            "by-date",
            "SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY a.created_at DESC LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "two-phase-200",
            "SELECT data, snip, created_at FROM (SELECT a.data AS data, a.created_at AS created_at, snippet(archive_fts, 4, '<<', '>>', '...', 24) AS snip FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 LIMIT 200) ORDER BY created_at DESC LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "by-date-nosnip",
            "SELECT a.data FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY a.created_at DESC LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "ids-rank",
            "SELECT a.id FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY rank LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "ids-bydate",
            "SELECT a.id, a.created_at FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 ORDER BY a.created_at DESC LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "ids-norank",
            "SELECT a.id FROM archive_fts JOIN archives a ON a.id = archive_fts.id WHERE archive_fts MATCH ?1 LIMIT 20 OFFSET 0".to_string(),
        ),
        (
            "win-100",
            "WITH m AS (SELECT rowid AS rid FROM archive_fts WHERE archive_fts MATCH ?1 ORDER BY rowid DESC LIMIT 100) SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM m JOIN archive_fts ON archive_fts.rowid = m.rid JOIN archives a ON a.id = archive_fts.id ORDER BY rank LIMIT 20".to_string(),
        ),
        (
            "win-400",
            "WITH m AS (SELECT rowid AS rid FROM archive_fts WHERE archive_fts MATCH ?1 ORDER BY rowid DESC LIMIT 400) SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '...', 24) FROM m JOIN archive_fts ON archive_fts.rowid = m.rid JOIN archives a ON a.id = archive_fts.id ORDER BY rank LIMIT 20".to_string(),
        ),
    ];

    for (name, sql) in &variants {
        let stop = Arc::new(AtomicBool::new(false));
        let ok = Arc::new(AtomicU64::new(0));
        let rows = Arc::new(AtomicU64::new(0));
        let mut hs = Vec::new();
        for _ in 0..threads {
            let sql = sql.clone();
            let q = q.clone();
            let path = path.clone();
            let stop = stop.clone();
            let ok = ok.clone();
            let rows = rows.clone();
            hs.push(std::thread::spawn(move || {
                let conn = match Connection::open(&path) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("open: {e}");
                        return;
                    }
                };
                let _ = conn.busy_timeout(Duration::from_secs(5));
                if let Ok(prag) = std::env::var("PROBE_PRAGMAS") {
                    let _ = conn.execute_batch(&prag);
                }
                let cached = std::env::var("PROBE_CACHED").is_ok();
                while !stop.load(Ordering::Relaxed) {
                    let res = if cached {
                        match conn.prepare_cached(&sql) {
                            Ok(mut st) => st.query_row([&q], |r| row_len(r)),
                            Err(e) => Err(e),
                        }
                    } else {
                        conn.query_row(&sql, [&q], |r| row_len(r))
                    };
                    match res {
                        Ok(n) => {
                            ok.fetch_add(1, Ordering::Relaxed);
                            rows.fetch_add(n as u64, Ordering::Relaxed);
                        }
                        Err(e) => {
                            eprintln!("query: {e}");
                            break;
                        }
                    }
                }
            }));
        }
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_secs(3));
        stop.store(true, Ordering::Relaxed);
        for h in hs {
            let _ = h.join();
        }
        let el = t0.elapsed().as_secs_f64();
        let n = ok.load(Ordering::Relaxed);
        println!(
            "{:<14} q={:<10} threads={} rps={:.0} per_query={:.3}ms",
            name,
            q,
            threads,
            n as f64 / el,
            el * 1000.0 * threads as f64 / (n.max(1) as f64)
        );
    }
}
