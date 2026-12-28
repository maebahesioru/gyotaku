//! 固定性の台帳。魚拓を1件保存するたびに「何を・いつ・どんな hash で」保存したかを
//! data/ledger.jsonl へ1行ずつ追記し、直前の行の hash を次行の prev に入れて鎖にする。
//! 保存物や台帳の途中を後から書き換えると鎖が切れるので、保存の履歴を検証できる。

use crate::util;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

/// 台帳のファイル名（data/ の直下）。
pub const FILE: &str = "ledger.jsonl";
/// 台帳の形式版。読み手は v が違う行を見つけたら鎖を切れた扱いにする。
pub const VERSION: u32 = 1;
/// 先頭行の prev。64 個の 0。
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// 台帳への追記はプロセス内で直列化する（鎖が枝分かれしないように）。
static APPEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub v: u32,
    pub id: String,
    pub url: String,
    pub final_url: String,
    pub captured_at: i64,
    pub html_sha256: String,
    pub resources: usize,
    pub resource_bytes: u64,
    pub prev: String,
    pub hash: String,
}

/// hash の対象（hash 自身は含めない）。フィールドの並びは固定＝直列化が決定的になる。
#[derive(Serialize)]
struct Body<'a> {
    v: u32,
    id: &'a str,
    url: &'a str,
    final_url: &'a str,
    captured_at: i64,
    html_sha256: &'a str,
    resources: usize,
    resource_bytes: u64,
    prev: &'a str,
}

impl Entry {
    fn body(&self) -> Body<'_> {
        Body {
            v: self.v,
            id: &self.id,
            url: &self.url,
            final_url: &self.final_url,
            captured_at: self.captured_at,
            html_sha256: &self.html_sha256,
            resources: self.resources,
            resource_bytes: self.resource_bytes,
            prev: &self.prev,
        }
    }

    fn compute_hash(&self) -> Result<String> {
        let bytes = serde_json::to_vec(&self.body())?;
        Ok(util::sha256_hex(&bytes))
    }
}

pub fn path(data: &Path) -> PathBuf {
    data.join(FILE)
}

/// 素材の実体（data/blobs/<先頭2桁>/<次の2桁>/<hash>）。
fn blob_path_under(data: &Path, hash: &str) -> PathBuf {
    let a = hash.get(0..2).unwrap_or("00");
    let b = hash.get(2..4).unwrap_or("00");
    data.join("blobs").join(a).join(b).join(hash)
}

/// 台帳の全行を読む。空行は飛ばす。
pub fn read_entries(data: &Path) -> Result<Vec<Entry>> {
    let p = path(data);
    let text = match std::fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("台帳を読めません: {}", p.display())),
    };
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let e: Entry = serde_json::from_str(line)
            .with_context(|| format!("台帳の {} 行目を読めません", i + 1))?;
        out.push(e);
    }
    Ok(out)
}

/// 1 件追記する。追記はプロセス内で直列化する（鎖が枝分かれしないように）。
pub fn append(data: &Path, meta: &crate::db::ArchiveMeta, saved_html: &[u8]) -> Result<Entry> {
    let _guard = APPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entries = read_entries(data)?;
    let prev = entries.last().map(|e| e.hash.clone()).unwrap_or_else(|| GENESIS.to_string());
    let mut e = Entry {
        v: VERSION,
        id: meta.id.clone(),
        url: meta.url.clone(),
        final_url: meta.final_url.clone(),
        captured_at: meta.created_at,
        html_sha256: util::sha256_hex(saved_html),
        resources: meta.resource_count,
        resource_bytes: meta.resource_bytes,
        prev,
        hash: String::new(),
    };
    e.hash = e.compute_hash()?;
    write_entry(data, &e)?;
    Ok(e)
}

/// 台帳へ1行書き出す。呼び手が APPEND_LOCK を握っていること。
fn write_entry(data: &Path, e: &Entry) -> Result<()> {
    std::fs::create_dir_all(data)?;
    let line = serde_json::to_string(e)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path(data))?;
    f.write_all(line.as_bytes())?;
    f.write_all(b"\n")?;
    f.flush()?;
    Ok(())
}

/// 魚拓の削除を台帳へ追記する。html_sha256 が空の行が削除の印で、verify は
/// 最新行がこれなら頁の欠落として数えない。台帳に無い id と削除済みの id には触らない。
pub fn tombstone(data: &Path, id: &str) -> Result<Option<Entry>> {
    let _guard = APPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let entries = read_entries(data)?;
    let Some(last) = entries.iter().rev().find(|e| e.id == id) else {
        return Ok(None);
    };
    if last.html_sha256.is_empty() {
        return Ok(None);
    }
    let prev = entries
        .last()
        .map(|e| e.hash.clone())
        .unwrap_or_else(|| GENESIS.to_string());
    let mut e = last.clone();
    e.html_sha256 = String::new();
    e.captured_at = util::now_ts();
    e.prev = prev;
    e.hash = e.compute_hash()?;
    write_entry(data, &e)?;
    Ok(Some(e))
}

/// 台帳を入れる前に保存された魚拓へ、現在の保存物の行を後から付ける。
/// 既に台帳にある id（削除行も含む）と保存物の無い id は飛ばす。付けた件数を返す。
pub fn seal_missing(data: &Path, metas: &[crate::db::ArchiveMeta]) -> Result<usize> {
    let known_ids: std::collections::HashSet<String> =
        read_entries(data)?.iter().map(|e| e.id.clone()).collect();
    let mut added = 0;
    for meta in metas {
        if known_ids.contains(&meta.id) {
            continue;
        }
        let p = data.join("pages").join(format!("{}.html", meta.id));
        let bytes = match std::fs::read(&p) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("保存物を読めません: {}", p.display()))
            }
        };
        append(data, meta, &bytes)?;
        added += 1;
    }
    Ok(added)
}
/// 外枠の作り直しなどで保存頁が変わったとき、台帳へ新しい行を追記して検算を保つ。
/// 台帳に載っていない古い魚拓には触らない（None を返す）。
pub fn reseal(data: &Path, meta: &crate::db::ArchiveMeta) -> Result<Option<Entry>> {
    let entries = read_entries(data)?;
    let Some(last) = entries.iter().rev().find(|e| e.id == meta.id) else {
        return Ok(None);
    };
    let p = data.join("pages").join(format!("{}.html", meta.id));
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("保存物を読めません: {}", p.display())),
    };
    if util::sha256_hex(&bytes) == last.html_sha256 {
        return Ok(None);
    }
    Ok(Some(append(data, meta, &bytes)?))
}

#[derive(Clone, Debug, Serialize)]
pub struct Chain {
    pub entries: usize,
    pub ok: bool,
    /// 最初に鎖が切れた行番号（1 始まり）。切れていなければ None。
    pub broken_at: Option<usize>,
    pub last_hash: String,
}

/// prev の連鎖と各行の hash を検算する。
pub fn chain(data: &Path) -> Result<Chain> {
    let entries = read_entries(data)?;
    let mut expected = GENESIS.to_string();
    let mut broken_at = None;
    for (i, e) in entries.iter().enumerate() {
        let recomputed = e.compute_hash()?;
        let linked = e.prev == expected;
        let intact = e.v == VERSION && linked && recomputed == e.hash;
        if !intact {
            broken_at = Some(i + 1);
            break;
        }
        expected = e.hash.clone();
    }
    let last_hash = entries.last().map(|e| e.hash.clone()).unwrap_or_else(|| GENESIS.to_string());
    Ok(Chain {
        entries: entries.len(),
        ok: broken_at.is_none(),
        broken_at,
        last_hash,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub chain: Chain,
    pub pages_checked: usize,
    pub pages_missing: Vec<String>,
    pub pages_mismatched: Vec<String>,
    pub blobs_checked: usize,
    pub blobs_bad: Vec<String>,
    /// 台帳に載っていない保存物の数（台帳を入れている前の魚拓）。
    pub not_in_ledger: usize,
}

/// 台帳と実体を突き合わせる。known は (id, [(hash, size)]) の一覧（DB から作る）。
/// deep のときは blobs まで読み直して名前の hash と一致するか確かめる。
pub fn verify(data: &Path, known: &[(String, Vec<(String, u64)>)], deep: bool) -> Result<Report> {
    let entries = read_entries(data)?;
    let page_dir = data.join("pages");
    // 同じ id が複数行あるとき（外枠を作り直して reseal したとき）は最後の行だけ照合する。
    let mut latest = std::collections::BTreeMap::new();
    for e in &entries {
        latest.insert(e.id.as_str(), e);
    }
    let mut pages_checked = 0usize;
    let mut pages_missing = Vec::new();
    let mut pages_mismatched = Vec::new();
    for e in latest.values() {
        // 最新行が削除の印（html_sha256 が空）なら、頁の有無は問わない。
        if e.html_sha256.is_empty() {
            continue;
        }
        let p = page_dir.join(format!("{}.html", e.id));
        match std::fs::read(&p) {
            Ok(bytes) => {
                pages_checked += 1;
                if util::sha256_hex(&bytes) != e.html_sha256 {
                    pages_mismatched.push(e.id.clone());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                pages_missing.push(e.id.clone());
            }
            Err(err) => {
                return Err(err).with_context(|| format!("保存物を読めません: {}", p.display()));
            }
        }
    }
    let ledger_ids: std::collections::HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let not_in_ledger = known
        .iter()
        .filter(|(id, _)| !ledger_ids.contains(id.as_str()))
        .count();
    let mut blobs_checked = 0usize;
    let mut blobs_bad = Vec::new();
    if deep {
        let mut seen = std::collections::HashSet::new();
        for (_, res) in known {
            for (hash, size) in res {
                if !seen.insert(hash.clone()) {
                    continue;
                }
                let p = blob_path_under(data, hash);
                match std::fs::read(&p) {
                    Ok(bytes) => {
                        blobs_checked += 1;
                        if bytes.len() as u64 != *size || util::sha256_hex(&bytes) != *hash {
                            blobs_bad.push(hash.clone());
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        blobs_bad.push(hash.clone());
                    }
                    Err(err) => {
                        return Err(err).with_context(|| format!("素材を読めません: {}", p.display()));
                    }
                }
            }
        }
    }
    Ok(Report {
        chain: chain(data)?,
        pages_checked,
        pages_missing,
        pages_mismatched,
        blobs_checked,
        blobs_bad,
        not_in_ledger,
    })
}

impl Report {
    pub fn healthy(&self) -> bool {
        self.chain.ok
            && self.pages_missing.is_empty()
            && self.pages_mismatched.is_empty()
            && self.blobs_bad.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::ArchiveMeta;

    fn meta(id: &str) -> ArchiveMeta {
        ArchiveMeta {
            id: id.to_string(),
            url: "https://example.com/".to_string(),
            final_url: "https://example.com/".to_string(),
            title: "例".to_string(),
            description: String::new(),
            host: "example.com".to_string(),
            mode: "snapshot".to_string(),
            status: 200,
            content_type: "text/html".to_string(),
            size: 10,
            created_at: 1_700_000_000,
            fetch_ms: 10,
            resource_count: 0,
            resource_bytes: 0,
            lang: "ja".to_string(),
            visibility: "public".to_string(),
        }
    }

    fn tmpdir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("gyledger-{}", util::new_id()));
        std::fs::create_dir_all(d.join("pages")).unwrap();
        d
    }

    #[test]
    fn the_chain_links_each_capture_to_the_one_before_it() {
        let d = tmpdir();
        std::fs::write(d.join("pages/a.html"), b"<html>a</html>").unwrap();
        std::fs::write(d.join("pages/b.html"), b"<html>b</html>").unwrap();
        let a = append(&d, &meta("a"), b"<html>a</html>").unwrap();
        let b = append(&d, &meta("b"), b"<html>b</html>").unwrap();
        assert_eq!(a.prev, GENESIS);
        assert_eq!(b.prev, a.hash);
        let c = chain(&d).unwrap();
        assert_eq!(c.entries, 2);
        assert!(c.ok);
        assert!(c.broken_at.is_none());
        assert_eq!(c.last_hash, b.hash);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_rewritten_line_and_a_rewritten_page_are_both_caught() {
        let d = tmpdir();
        std::fs::write(d.join("pages/a.html"), b"<html>a</html>").unwrap();
        std::fs::write(d.join("pages/b.html"), b"<html>b</html>").unwrap();
        append(&d, &meta("a"), b"<html>a</html>").unwrap();
        append(&d, &meta("b"), b"<html>b</html>").unwrap();
        let known = vec![("a".to_string(), Vec::new()), ("b".to_string(), Vec::new())];
        assert!(verify(&d, &known, false).unwrap().healthy());
        std::fs::write(d.join("pages/a.html"), b"<html>evil</html>").unwrap();
        let r = verify(&d, &known, false).unwrap();
        assert_eq!(r.pages_mismatched, vec!["a".to_string()]);
        let p = path(&d);
        let text = std::fs::read_to_string(&p).unwrap();
        let patched = text.replacen("example.com/", "example.org/", 1);
        std::fs::write(&p, patched).unwrap();
        let c = chain(&d).unwrap();
        assert!(!c.ok);
        assert_eq!(c.broken_at, Some(1));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_page_that_is_rebuilt_on_startup_is_resealed_into_the_ledger() {
        let d = tmpdir();
        std::fs::write(d.join("pages/a.html"), b"<html>a</html>").unwrap();
        append(&d, &meta("a"), b"<html>a</html>").unwrap();
        let known = vec![("a".to_string(), Vec::new())];
        assert!(verify(&d, &known, false).unwrap().healthy());
        std::fs::write(d.join("pages/a.html"), b"<html>chrome v2</html>").unwrap();
        assert_eq!(
            verify(&d, &known, false).unwrap().pages_mismatched,
            vec!["a".to_string()]
        );
        reseal(&d, &meta("a")).unwrap().expect("外枠の作り直しを追記する");
        let r = verify(&d, &known, false).unwrap();
        assert!(r.healthy());
        assert_eq!(r.pages_checked, 1);
        assert_eq!(r.chain.entries, 2);
        assert!(r.chain.ok);
        std::fs::write(d.join("pages/old.html"), b"<html>old</html>").unwrap();
        assert!(reseal(&d, &meta("old")).unwrap().is_none());
        assert!(reseal(&d, &meta("a")).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_deleted_archive_gets_a_tombstone_and_verify_stays_quiet() {
        let d = tmpdir();
        std::fs::write(d.join("pages/a.html"), b"<html>a</html>").unwrap();
        append(&d, &meta("a"), b"<html>a</html>").unwrap();
        let known = vec![("a".to_string(), Vec::new())];
        // 削除されて保存物が無くなると欠落として数える。
        std::fs::remove_file(d.join("pages/a.html")).unwrap();
        let r = verify(&d, &known, false).unwrap();
        assert_eq!(r.pages_missing, vec!["a".to_string()]);
        assert!(!r.healthy());
        // 削除の行を付けると欠落ではなくなり、鎖も壊れない。
        tombstone(&d, "a").unwrap().expect("削除の行を追記する");
        let r = verify(&d, &known, false).unwrap();
        assert!(r.healthy());
        assert_eq!(r.pages_missing, Vec::<String>::new());
        assert_eq!(r.pages_checked, 0);
        assert_eq!(r.chain.entries, 2);
        assert!(r.chain.ok);
        // 二度付けない。台帳に無い id には触らない。
        assert!(tombstone(&d, "a").unwrap().is_none());
        assert!(tombstone(&d, "ghost").unwrap().is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn archives_predating_the_ledger_get_sealed_exactly_once() {
        let d = tmpdir();
        std::fs::write(d.join("pages/a.html"), b"<html>a</html>").unwrap();
        std::fs::write(d.join("pages/b.html"), b"<html>b</html>").unwrap();
        append(&d, &meta("a"), b"<html>a</html>").unwrap();
        let metas = vec![meta("a"), meta("b")];
        assert_eq!(seal_missing(&d, &metas).unwrap(), 1);
        assert_eq!(seal_missing(&d, &metas).unwrap(), 0);
        let known = vec![
            ("a".to_string(), Vec::new()),
            ("b".to_string(), Vec::new()),
        ];
        let r = verify(&d, &known, false).unwrap();
        assert!(r.healthy());
        assert_eq!(r.chain.entries, 2);
        assert_eq!(r.not_in_ledger, 0);
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn an_archive_that_predates_the_ledger_is_counted_but_not_blamed() {
        let d = tmpdir();
        let known = vec![("old".to_string(), Vec::new())];
        let r = verify(&d, &known, false).unwrap();
        assert!(r.healthy());
        assert_eq!(r.not_in_ledger, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
