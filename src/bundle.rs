//! サーバごと失っても魚拓を読み戻せるようにする「持ち出し束」。
//!
//! `--export <DIR>` は 1 魚拓 1 ZIP（`package::build` と同じ形）に加えて、素の
//! `index.html`・`meta.jsonl`・`manifest.sha256`・`source/webfossil-src.zip` を書き出す。
//! 展開して `index.html` を開けばサーバも DB も Rust も要らない。
//! `--import <DIR>` はその ZIP 群から `data/pages`・`data/blobs`・DB・台帳を組み直す。

use crate::db::{ArchiveMeta, Db, NewResource};
use crate::package;
use crate::util;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 束の形式名。meta.jsonl とレポートに入れる。
pub const FORMAT: &str = "gyotaku-bundle/1";

const HOW_TO_RESTORE: &str = r#"webfossil 持ち出し束の読み方

1. 読むだけなら zip を展開して index.html を開く（サーバ不要）。
2. 元のサイトへ戻すときは、このディレクトリを丸ごと取っておいて
     webfossil --data <保存先> --import <このディレクトリ>
   を実行する。data/pages・data/blobs・DB・台帳が組み上がる。
3. 復元した魚拓の削除トークンは <保存先>/import-tokens.txt に書かれる。
   このファイルは束には入らない（配ると誰でも消せるようになるため）。
4. 中身の検算は sha256sum -c manifest.sha256（全ファイル）と
   webfossil --data <保存先> --verify（頁と素材の突き合わせ）。

source/webfossil-src.zip はこの魚拓アプリ自身のソース（Cargo.toml・Cargo.lock・
src/・README.md）。アプリが配られなくなっても、ここから建て直せる。
"#;

#[derive(Serialize)]
pub struct Skip {
    pub id: String,
    pub why: String,
}

#[derive(Serialize)]
pub struct ExportReport {
    pub format: &'static str,
    pub dir: String,
    pub archives: usize,
    pub resources: usize,
    pub bytes: u64,
    pub index: String,
    pub source: String,
    pub skipped: Vec<Skip>,
}

#[derive(Serialize)]
pub struct ImportReport {
    pub format: &'static str,
    pub dir: String,
    pub zips: usize,
    pub imported: usize,
    pub resources: usize,
    pub bytes: u64,
    pub tokens: String,
    pub skipped: Vec<Skip>,
}

#[derive(Serialize)]
struct Row {
    id: String,
    url: String,
    final_url: String,
    title: String,
    host: String,
    captured_at: i64,
    size: u64,
    zip: String,
    zip_bytes: u64,
    zip_sha256: String,
}

fn blob_path(data: &Path, hash: &str) -> PathBuf {
    let a = hash.get(0..2).unwrap_or("00");
    let b = hash.get(2..4).unwrap_or("00");
    data.join("blobs").join(a).join(b).join(hash)
}

fn title_of(meta: &ArchiveMeta) -> String {
    if meta.title.trim().is_empty() {
        meta.url.clone()
    } else {
        meta.title.clone()
    }
}

/// 保存物から持ち出し束を書き出す。保存物（data/）は読むだけで触らない。
pub async fn export(data: &Path, db: &Db, base: &str, dir: &Path) -> Result<ExportReport> {
    let zips = dir.join("zips");
    tokio::fs::create_dir_all(&zips)
        .await
        .with_context(|| format!("{} を作れません", zips.display()))?;
    let metas = db.all_meta().await.context("魚拓の一覧を読めません")?;
    let mut rows: Vec<Row> = Vec::new();
    let mut skipped: Vec<Skip> = Vec::new();
    let mut bytes = 0u64;
    let mut resources_total = 0usize;
    for meta in &metas {
        let page = data.join("pages").join(format!("{}.html", meta.id));
        let html = match tokio::fs::read_to_string(&page).await {
            Ok(html) => html,
            Err(e) => {
                skipped.push(Skip { id: meta.id.clone(), why: format!("本文が読めません: {e}") });
                continue;
            }
        };
        let entries = db.resources_of(&meta.id).await?;
        let mut resources: Vec<(String, String, Vec<u8>)> = Vec::new();
        for entry in &entries {
            match tokio::fs::read(blob_path(data, &entry.hash)).await {
                Ok(body) => resources.push((entry.hash.clone(), entry.mime.clone(), body)),
                Err(e) => skipped.push(Skip {
                    id: meta.id.clone(),
                    why: format!("素材 {} が読めません: {e}", entry.hash),
                }),
            }
        }
        resources_total += resources.len();
        let mut extras: Vec<(String, Vec<u8>)> = Vec::new();
        extras.push(("style.css".to_string(), crate::templates::CSS.as_bytes().to_vec()));
        for (name, ext) in [("page.md", "md"), ("text.txt", "txt")] {
            let path = data.join("pages").join(format!("{}.{}", meta.id, ext));
            if let Ok(text) = tokio::fs::read_to_string(&path).await {
                extras.push((name.to_string(), text.into_bytes()));
            }
        }
        let self_url = format!("{base}/a/{}", meta.id);
        let built = match package::build(meta, &html, resources, extras, &self_url, true) {
            Ok(built) => built,
            Err(e) => {
                skipped.push(Skip { id: meta.id.clone(), why: format!("ZIP を組めません: {e}") });
                continue;
            }
        };
        let zip = format!("{}.zip", meta.id);
        tokio::fs::write(zips.join(&zip), &built.bytes)
            .await
            .with_context(|| format!("{zip} を書けません"))?;
        bytes += built.bytes.len() as u64;
        rows.push(Row {
            id: meta.id.clone(),
            url: meta.url.clone(),
            final_url: meta.final_url.clone(),
            title: title_of(meta),
            host: meta.host.clone(),
            captured_at: meta.created_at,
            size: meta.size,
            zip,
            zip_bytes: built.bytes.len() as u64,
            zip_sha256: built.sha256.clone(),
        });
    }
    let mut jsonl = String::new();
    for row in &rows {
        jsonl.push_str(&serde_json::to_string(row)?);
        jsonl.push('\n');
    }
    tokio::fs::write(dir.join("meta.jsonl"), jsonl.as_bytes()).await?;
    let index = render_index(&rows);
    tokio::fs::write(dir.join("index.html"), index.as_bytes()).await?;
    let source = source_zip()?;
    tokio::fs::create_dir_all(dir.join("source")).await?;
    tokio::fs::write(dir.join("source/webfossil-src.zip"), &source).await?;
    tokio::fs::write(dir.join("HOW-TO-RESTORE.txt"), HOW_TO_RESTORE.as_bytes()).await?;
    let mut manifest = String::new();
    let mut names: Vec<String> = rows.iter().map(|r| format!("zips/{}", r.zip)).collect();
    names.push("meta.jsonl".to_string());
    names.push("index.html".to_string());
    names.push("source/webfossil-src.zip".to_string());
    names.push("HOW-TO-RESTORE.txt".to_string());
    for name in names {
        let body = tokio::fs::read(dir.join(&name)).await?;
        manifest.push_str(&format!("{}  {name}\n", util::sha256_hex(&body)));
    }
    tokio::fs::write(dir.join("manifest.sha256"), manifest.as_bytes()).await?;
    Ok(ExportReport {
        format: FORMAT,
        dir: dir.display().to_string(),
        archives: rows.len(),
        resources: resources_total,
        bytes,
        index: dir.join("index.html").display().to_string(),
        source: dir.join("source/webfossil-src.zip").display().to_string(),
        skipped,
    })
}

fn render_index(rows: &[Row]) -> String {
    let mut body = String::new();
    for row in rows {
        body.push_str(&format!("<li><a href=\"zips/{zip}\">{title}</a><br><span class=u>{url}</span><br><span class=u>{host} ・ {time} ・ {size} ・ <code>{sha}</code></span></li>\n",
            zip = util::escape(&row.zip),
            title = util::escape(&row.title),
            url = util::escape(&row.url),
            host = util::escape(&row.host),
            time = util::escape(&util::local_short(row.captured_at)),
            size = util::escape(&util::format_bytes(row.size)),
            sha = util::escape(&row.zip_sha256),
        ));
    }
    format!(r#"<!doctype html>
<html lang="ja"><meta charset="utf-8">
<title>webfossil 持ち出し束</title>
<style>body{{font:15px/1.6 system-ui,sans-serif;margin:2rem auto;max-width:52rem;padding:0 1rem;color:#111}}
h1{{font-size:1.3rem}}li{{margin:0 0 1.1rem}}.u{{color:#555;font-size:.85em}}code{{font-size:.75em}}
a{{color:#0645ad}}</style>
<h1>webfossil 持ち出し束</h1>
<p>{count} 件の魚拓。zip を展開して中の index.html を開けば、サーバ無しで読めます。
元へ戻す手順は HOW-TO-RESTORE.txt にあります。</p>
<ul>
{body}</ul>
<p class=u>manifest.sha256 で全ファイルを検算できます（sha256sum -c manifest.sha256）。</p>
</html>
"#, count = rows.len(), body = body)
}

/// アプリ自身のソースを束に入れる（アプリが配られなくなっても建て直せるように）。
fn source_zip() -> Result<Vec<u8>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for name in ["Cargo.toml", "Cargo.lock", "README.md"] {
        if let Ok(body) = std::fs::read(root.join(name)) {
            files.push((name.to_string(), body));
        }
    }
    let mut stack = vec![root.join("src")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(rel) = path.strip_prefix(root) {
                if let Ok(body) = std::fs::read(&path) {
                    files.push((rel.to_string_lossy().replace('\\', "/"), body));
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    package::zip_bytes(&files, util::now_ts())
}

/// 持ち出し束から保存物と DB を組み直す（既にある id は飛ばす）。
pub async fn import(data: &Path, db: &Db, dir: &Path) -> Result<ImportReport> {
    let zips_dir = dir.join("zips");
    let mut rd = tokio::fs::read_dir(&zips_dir)
        .await
        .with_context(|| format!("{} が読めません", zips_dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    while let Some(entry) = rd.next_entry().await? {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("zip") {
            paths.push(path);
        }
    }
    paths.sort();
    tokio::fs::create_dir_all(data.join("pages")).await?;
    tokio::fs::create_dir_all(data.join("blobs")).await?;
    let mut imported = 0usize;
    let mut resources_total = 0usize;
    let mut bytes = 0u64;
    let mut tokens = String::new();
    let mut skipped: Vec<Skip> = Vec::new();
    let zips = paths.len();
    for path in &paths {
        let raw = tokio::fs::read(path).await?;
        let files = match unzip(&raw) {
            Ok(files) => files,
            Err(e) => {
                skipped.push(Skip { id: file_stem(path), why: format!("ZIP が読めません: {e}") });
                continue;
            }
        };
        let Some(meta_raw) = files.get("meta.json") else {
            skipped.push(Skip { id: file_stem(path), why: "meta.json が入っていません".to_string() });
            continue;
        };
        let v: serde_json::Value = match serde_json::from_slice(meta_raw) {
            Ok(v) => v,
            Err(e) => {
                skipped.push(Skip { id: file_stem(path), why: format!("meta.json が壊れています: {e}") });
                continue;
            }
        };
        let id = text(&v, "id");
        if id.is_empty() || id.contains('/') || id.contains('.') {
            skipped.push(Skip { id: file_stem(path), why: "id が無いか不正です".to_string() });
            continue;
        }
        if db.get_archive(&id).await?.is_some() {
            skipped.push(Skip { id, why: "既にある魚拓なので飛ばしました".to_string() });
            continue;
        }
        let Some(html_raw) = files.get("saved.html").or_else(|| files.get("index.html")) else {
            skipped.push(Skip { id, why: "本文が入っていません".to_string() });
            continue;
        };
        let html = String::from_utf8_lossy(html_raw).to_string();
        // 文字の素材は ZIP の中で参照を畳んであるので、原本が同梱されていればそちらを使う。
        let mut originals: BTreeMap<&str, &Vec<u8>> = BTreeMap::new();
        for (name, body) in &files {
            if let Some(hash) = name.strip_prefix("original/") {
                if hash.len() == 64 {
                    originals.insert(hash, body);
                }
            }
        }
        let mut resources: Vec<NewResource> = Vec::new();
        for (name, body) in &files {
            let Some(rest) = name.strip_prefix("resources/") else { continue };
            let hash = rest.split('.').next().unwrap_or("");
            if hash.len() != 64 {
                continue;
            }
            let body = originals.get(hash).copied().unwrap_or(body);
            let mime = mime_in_meta(&v, hash).unwrap_or_else(|| mime_for_name(rest));
            let dest = blob_path(data, hash);
            if let Some(parent) = dest.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::write(&dest, body).await?;
            resources.push(NewResource { hash: hash.to_string(), mime, size: body.len() as u64 });
        }
        resources_total += resources.len();
        let url = text(&v, "url");
        let mut final_url = text(&v, "final_url");
        if final_url.is_empty() {
            final_url = url.clone();
        }
        let meta = ArchiveMeta {
            id: id.clone(),
            url,
            final_url,
            title: text(&v, "title"),
            description: String::new(),
            host: text(&v, "host"),
            mode: text(&v, "mode"),
            status: num(&v, "status").unwrap_or(200) as u16,
            content_type: text(&v, "content_type"),
            size: num(&v, "size").unwrap_or(html.len() as u64),
            created_at: num(&v, "created_at").map(|n| n as i64).unwrap_or_else(util::now_ts),
            fetch_ms: 0,
            resource_count: resources.len(),
            resource_bytes: resources.iter().map(|r| r.size).sum(),
            lang: text(&v, "lang"),
            visibility: crate::db::normalize_visibility(&text(&v, "visibility")),
        };
        let token = util::new_token();
        let delete_hash = util::sha256_hex(token.as_bytes());
        match db.insert_archive(&meta, &delete_hash, &resources, &html).await {
            Ok(()) => {}
            Err(e) => {
                skipped.push(Skip { id, why: format!("DB に書けません: {e}") });
                continue;
            }
        }
        tokio::fs::write(data.join("pages").join(format!("{id}.html")), html.as_bytes()).await?;
        for (name, ext) in [("page.md", "md"), ("text.txt", "txt")] {
            if let Some(body) = files.get(name) {
                tokio::fs::write(data.join("pages").join(format!("{id}.{ext}")), body).await?;
            }
        }
        // unlisted は台帳にも載せない（作成経路の service.rs と同じ。
        // 台帳APIは原本URLと直リンクを公開するため、載せると
        // 「リンクを知る人だけ」が崩れる。復元・取り込み経路でも揃える）
        if !meta.is_unlisted() {
            if let Err(e) = crate::ledger::append(data, &meta, html.as_bytes()) {
                eprintln!("[webfossil] 台帳に書けませんでした（復元自体は成功）: {e}");
            }
        }
        tokens.push_str(&format!("{id}\t{token}\n"));
        imported += 1;
        bytes += html.len() as u64;
    }
    let tokens_path = data.join("import-tokens.txt");
    if !tokens.is_empty() {
        write_private(&tokens_path, tokens.as_bytes())?;
    }
    Ok(ImportReport {
        format: FORMAT,
        dir: dir.display().to_string(),
        zips,
        imported,
        resources: resources_total,
        bytes,
        tokens: if tokens.is_empty() { String::new() } else { tokens_path.display().to_string() },
        skipped,
    })
}

fn write_private(path: &Path, body: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("{} を開けません", path.display()))?;
    file.write_all(body)?;
    Ok(())
}

fn file_stem(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

fn text(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or_default().to_string()
}

fn num(v: &serde_json::Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|x| x.as_u64())
}

fn mime_in_meta(v: &serde_json::Value, hash: &str) -> Option<String> {
    v.get("resources")?
        .as_array()?
        .iter()
        .find(|r| r.get("hash").and_then(|h| h.as_str()) == Some(hash))
        .and_then(|r| r.get("mime").and_then(|m| m.as_str()))
        .map(|m| m.to_string())
}

fn mime_for_name(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let mime = match ext.as_str() {
        "css" => "text/css",
        "js" => "text/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "txt" => "text/plain",
        "html" => "text/html",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

fn le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn le32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn find_eocd(raw: &[u8]) -> Option<usize> {
    if raw.len() < 22 {
        return None;
    }
    let start = raw.len().saturating_sub(22 + 65535);
    (start..=raw.len() - 22).rev().find(|&i| le32(raw, i) == 0x0605_4b50)
}

/// 最小の ZIP 読み取り（method 0 と 8 のみ、Zip64 非対応）。
fn unzip(raw: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let eocd = find_eocd(raw).context("ZIP の終端（EOCD）が見つかりません")?;
    let count = le16(raw, eocd + 10) as usize;
    let mut off = le32(raw, eocd + 16) as usize;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        if off + 46 > raw.len() {
            bail!("中央ディレクトリが途中で切れています");
        }
        if le32(raw, off) != 0x0201_4b50 {
            bail!("中央ディレクトリの署名が違います（Zip64 は未対応）");
        }
        let method = le16(raw, off + 10);
        let csize = le32(raw, off + 20) as usize;
        let usize_hint = le32(raw, off + 24) as usize;
        let name_len = le16(raw, off + 28) as usize;
        let extra_len = le16(raw, off + 30) as usize;
        let comment_len = le16(raw, off + 32) as usize;
        let local = le32(raw, off + 42) as usize;
        if off + 46 + name_len > raw.len() {
            bail!("ファイル名が途中で切れています");
        }
        let name = String::from_utf8_lossy(&raw[off + 46..off + 46 + name_len]).to_string();
        off += 46 + name_len + extra_len + comment_len;
        if local + 30 > raw.len() {
            bail!("{name} のローカルヘッダが切れています");
        }
        let lname = le16(raw, local + 26) as usize;
        let lextra = le16(raw, local + 28) as usize;
        let start = local + 30 + lname + lextra;
        if start + csize > raw.len() {
            bail!("{name} のデータが切れています");
        }
        let body = &raw[start..start + csize];
        let data = match method {
            0 => body.to_vec(),
            8 => {
                let mut decoder = flate2::read::DeflateDecoder::new(body);
                let mut buf = Vec::with_capacity(usize_hint);
                decoder.read_to_end(&mut buf).context("ZIP の中身を展開できません")?;
                buf
            }
            other => bail!("未対応の圧縮方式 {other}: {name}"),
        };
        out.insert(name, data);
    }
    Ok(out)
}