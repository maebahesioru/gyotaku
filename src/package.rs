//! 1 魚拓を 1 ファイルで持ち出せる ZIP に畳む。
//!
//! 保存物（`data/pages` と `data/blobs`）には一切触らない。ここで作るのは
//! 「いま配信している魚拓を、サーバの無い場所へ持って行く」ための派生パッケージで、
//! 中の `/r/<sha256>` を `resources/<sha256>.<ext>` に差し替えた写しを `index.html`
//! として入れるだけ。素材は `resources/` に実体で入れるので、展開して
//! `index.html` を開けばそのまま読める（ハッシュは `manifest.sha256` で検算できる）。

use crate::db::ArchiveMeta;
use anyhow::{bail, Result};
use flate2::write::DeflateEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;

/// 1 パッケージの上限。これを超える頁は持ち出し用には大きすぎるので、組み立てずに断る。
pub const MAX_PACKAGE_BYTES: usize = 384 * 1024 * 1024;

/// 組み上がった ZIP。
pub struct Built {
    pub bytes: Vec<u8>,
    pub entries: usize,
    pub sha256: String,
    /// 素材として持っていないのに HTML から参照されていた `/r/<sha256>` の数。
    pub dangling: usize,
}

/// 保存物から自己完結パッケージを組み立てる。
///
/// `resources` は `(hash, mime, bytes)`、`extras` は `(相対パス, bytes)`。
/// `self_url` は魚拓自身の URL（`{base}/a/{id}`）。空でなければ `index.html` に畳む。
pub fn build(
    meta: &ArchiveMeta,
    saved_html: &str,
    resources: Vec<(String, String, Vec<u8>)>,
    extras: Vec<(String, Vec<u8>)>,
    self_url: &str,
    keep_original: bool,
) -> Result<Built> {
    // 1) 先に全素材の置き場所を決める。CSS の中の参照は、まだ読んでいない素材も
    //    指しうるので、置換は必ず「全部の名前が決まってから」行う。
    let mut places: BTreeMap<String, String> = BTreeMap::new();
    for (hash, mime, _) in &resources {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        // 置き場所は裸の名前で持つ。HTML からは `resources/` を前置し、素材の中からは
        // 兄弟として裸名で指す（`resources/resources/...` を避ける）。
        places.insert(hash.clone(), format!("{}.{}", hash, ext_for(mime)));
    }
    // 復元（--import）で mime を引き継げるように、同梱する素材の一覧も残す。
    let resource_list: Vec<serde_json::Value> = resources
        .iter()
        .map(|(hash, mime, bytes)| {
            serde_json::json!({ "hash": hash, "mime": mime, "size": bytes.len() })
        })
        .collect();

    // 2) HTML を派生させる（保存物は無改変）。
    let (index_html, mut dangling) = rewrite_refs(saved_html, &places, "resources/");
    // 同梱した extras のうちルート直下に置くもの（style.css など）は、絶対参照を相対へ畳む。
    let mut index_html = index_html;
    for (name, _) in &extras {
        if name.is_empty() || name.contains('/') {
            continue;
        }
        for quote in ['"', '\''] {
            let needle = format!("{quote}/{name}{quote}");
            let repl = format!("{quote}{name}{quote}");
            index_html = index_html.replace(&needle, &repl);
        }
    }
    let index_html = if self_url.is_empty() {
        index_html
    } else {
        // 相方の口（markdown / text）は同梱物へ、それ以外は同じ頁へ。
        // 保存物の中のリンクは絶対 URL のことも根からの相対（`/a/<id>`）のこともあるので、
        // 両方の綴りを順に畳む（絶対を先に消さないと、相対の置換が URL の途中に刺さる）。
        let path = self_url
            .split_once("://")
            .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
            .unwrap_or("");
        let base = self_url.rsplit_once("/a/").map(|(b, _)| b).unwrap_or("");
        let with_host = if base.is_empty() {
            index_html
        } else {
            index_html
                .replace("\"/host/", &format!("\"{base}/host/"))
                .replace("\"/url/", &format!("\"{base}/url/"))
        };
        let mut out = with_host;
        for stem in [self_url, path] {
            if stem.is_empty() {
                continue;
            }
            out = out.replace(&format!("{stem}/markdown"), "page.md");
            out = out.replace(&format!("{stem}/text"), "text.txt");
            out = replace_unless_slash(&out, stem, "index.html");
        }
        out
    };

    // 3) 素材を並べる。文字の素材（CSS/JS/SVG）は中の `/r/` を同じ階層の名前に直す。
    //    素材は `resources/` の下に置くので、その中の相対参照は「同じ階層の名前」でなければ
    //    解決しない（`resources/resources/...` になってしまう）。
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    for (hash, mime, bytes) in resources {
        let Some(name) = places.get(&hash).cloned() else {
            continue;
        };
        let rewritten = if is_textual(&mime) {
            match std::str::from_utf8(&bytes) {
                Ok(text) => {
                    let (fixed, miss) = rewrite_refs(text, &places, "");
                    dangling += miss;
                    fixed.into_bytes()
                }
                Err(_) => bytes.clone(),
            }
        } else {
            bytes.clone()
        };
        // 文字の素材は中の参照を畳むので、そのままだと内容の指紋が原名と食い違う。
        // 持ち出し束（復元用）では、畳む前のバイトも `original/` に控えて `--import` が
        // 原本どおりに戻せるようにする。畳んでも同じバイトなら要らない。
        if keep_original && rewritten != bytes {
            files.push((format!("original/{hash}"), bytes));
        }
        // 実体は `resources/` の下に置く（HTML の参照と揃える）。
        files.push((format!("resources/{name}"), rewritten));
    }

    // 4) 台帳。何をいつ、どこから取ったかと、各ファイルの指紋を残す。
    let page_sha = sha256_hex(saved_html.as_bytes());
    let index_sha = sha256_hex(index_html.as_bytes());
    let captured_at = chrono::DateTime::<chrono::Utc>::from_timestamp(meta.created_at, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default();
    let ledger = serde_json::json!({
        "format": "gyotaku-package/1",
        "id": meta.id,
        "url": meta.url,
        "final_url": meta.final_url,
        "title": meta.title,
        "host": meta.host,
        "lang": meta.lang,
        "mode": meta.mode,
        "status": meta.status,
        "content_type": meta.content_type,
        "captured_at": captured_at,
        "size": meta.size,
        "resource_count": meta.resource_count,
        "resource_bytes": meta.resource_bytes,
        "resources": resource_list,
        "page_sha256": page_sha,
        "index_sha256": index_sha,
        "dangling_refs": dangling,
    });
    let mut meta_bytes = serde_json::to_vec_pretty(&ledger)?;
    meta_bytes.push(b'\n');

    let mut list: Vec<(String, Vec<u8>)> = Vec::new();
    list.push(("index.html".to_string(), index_html.into_bytes()));
    if keep_original {
        // 復元用の原本。`index.html` は参照を畳んだ派生なので、これが無いと
        // `--import` した頁の指紋が元と一致しなくなる。
        list.push(("saved.html".to_string(), saved_html.as_bytes().to_vec()));
    }
    list.push(("meta.json".to_string(), meta_bytes));
    list.extend(files);
    for (name, bytes) in extras {
        if name.is_empty() || name == "index.html" || name == "meta.json" || name == "manifest.sha256" {
            continue;
        }
        list.push((name, bytes));
    }
    list.sort_by(|a, b| a.0.cmp(&b.0));

    let mut manifest = String::new();
    for (name, bytes) in &list {
        manifest.push_str(&format!("{}  {}\n", sha256_hex(bytes), name));
    }
    list.push(("manifest.sha256".to_string(), manifest.into_bytes()));

    let total: usize = list.iter().map(|(_, b)| b.len()).sum();
    if total > MAX_PACKAGE_BYTES {
        bail!("パッケージが大きすぎます（{total} バイト > {MAX_PACKAGE_BYTES} バイト）");
    }
    if list.len() > 0xFFFF {
        bail!("ファイル数が多すぎます（{} 件）", list.len());
    }

    let bytes = zip_bytes(&list, meta.created_at)?;
    let sha256 = sha256_hex(&bytes);
    Ok(Built {
        entries: list.len(),
        bytes,
        sha256,
        dangling,
    })
}

/// `/r/<sha256>` を `prefix + 置き場所` に直す。返り値の 2 番目は置き場所の無い参照の数。
fn rewrite_refs(text: &str, places: &BTreeMap<String, String>, prefix: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut dangling = 0usize;
    while let Some(pos) = rest.find("/r/") {
        let (head, tail) = rest.split_at(pos);
        out.push_str(head);
        let after = &tail[3..];
        // 64 桁ちょうどの hex だけを素材参照とみなす（65 桁以上は別物）。
        let hex: String = after
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .take(65)
            .collect();
        if hex.len() == 64 {
            if let Some(name) = places.get(&hex) {
                out.push_str(prefix);
                out.push_str(name);
                rest = &after[hex.len()..];
                continue;
            }
            dangling += 1;
        }
        out.push_str("/r/");
        rest = after;
    }
    out.push_str(rest);
    (out, dangling)
}

/// `needle` を `replacement` に畳む。ただし `needle/` と続く別の口は触らない。
fn replace_unless_slash(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(needle) {
        let (head, tail) = rest.split_at(pos);
        out.push_str(head);
        let after = &tail[needle.len()..];
        if after.starts_with('/') {
            out.push_str(needle);
        } else {
            out.push_str(replacement);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// 中に `/r/` が混ざりうる素材か。
fn is_textual(mime: &str) -> bool {
    let m = base_mime(mime);
    m == "text/css"
        || m == "text/html"
        || m == "image/svg+xml"
        || m == "application/json"
        || m.contains("javascript")
}

fn base_mime(mime: &str) -> String {
    mime.split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase()
}

/// 置き場所の拡張子。中身は変えず、開いたときに OS が扱える名前にするだけ。
fn ext_for(mime: &str) -> &'static str {
    match base_mime(mime).as_str() {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/webm" => "weba",
        "audio/ogg" => "ogg",
        "audio/wav" | "audio/x-wav" => "wav",
        "font/woff" | "application/font-woff" => "woff",
        "font/woff2" => "woff2",
        "font/ttf" | "application/x-font-ttf" => "ttf",
        "font/otf" => "otf",
        "application/vnd.ms-fontobject" => "eot",
        "text/css" => "css",
        "text/html" => "html",
        "text/plain" => "txt",
        "text/xml" | "application/xml" => "xml",
        "application/json" => "json",
        "application/javascript" | "text/javascript" | "application/x-javascript" => "js",
        "application/pdf" => "pdf",
        "application/wasm" => "wasm",
        _ => "bin",
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn dos_datetime(ts: i64) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let dt = chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::from_timestamp(0, 0).expect("epoch"));
    let (mut year, mut month, mut day) = (dt.year(), dt.month(), dt.day());
    if year < 1980 {
        year = 1980;
        month = 1;
        day = 1;
    }
    let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | (day as u16);
    let time = ((dt.hour() as u16) << 11) | ((dt.minute() as u16) << 5) | (dt.second() as u16 / 2);
    (time, date)
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// ZIP を書く。deflate して短くなるときだけ method 8、それ以外は無圧縮で入れる。
pub fn zip_bytes(entries: &[(String, Vec<u8>)], ts: i64) -> Result<Vec<u8>> {
    let (time, date) = dos_datetime(ts);
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        if data.len() > u32::MAX as usize {
            bail!("1 ファイルが大きすぎます: {name}");
        }
        let name_bytes = name.as_bytes();
        if name_bytes.len() > 0xFFFF {
            bail!("ファイル名が長すぎます: {name}");
        }
        let offset = out.len() as u32;
        let crc = crc32fast::hash(data);
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::new(6));
        enc.write_all(data)?;
        let packed = enc.finish()?;
        let (method, body): (u16, &[u8]) = if packed.len() + 16 < data.len() {
            (8, packed.as_slice())
        } else {
            (0, data.as_slice())
        };
        // ローカルヘッダ。
        push_u32(&mut out, 0x0403_4b50);
        push_u16(&mut out, 20);
        push_u16(&mut out, 0x0800); // ファイル名は UTF-8
        push_u16(&mut out, method);
        push_u16(&mut out, time);
        push_u16(&mut out, date);
        push_u32(&mut out, crc);
        push_u32(&mut out, body.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name_bytes.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(body);
        // 中央ディレクトリ。
        push_u32(&mut central, 0x0201_4b50);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0x0800);
        push_u16(&mut central, method);
        push_u16(&mut central, time);
        push_u16(&mut central, date);
        push_u32(&mut central, crc);
        push_u32(&mut central, body.len() as u32);
        push_u32(&mut central, data.len() as u32);
        push_u16(&mut central, name_bytes.len() as u16);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0o100644 << 16);
        push_u32(&mut central, offset);
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = out.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, 0x0605_4b50);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, entries.len() as u16);
    push_u16(&mut out, entries.len() as u16);
    push_u32(&mut out, central.len() as u32);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> ArchiveMeta {
        ArchiveMeta {
            id: "abc".to_string(),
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
            fetch_ms: 1,
            resource_count: 1,
            resource_bytes: 1,
            lang: "ja".to_string(),
            visibility: "public".to_string(),
        }
    }

    fn hash_of(fill: char) -> String {
        std::iter::repeat(fill).take(64).collect()
    }

    /// EOCD と中央ディレクトリを自前で読み、名前・CRC32・中身を突き合わせる。
    fn unzip_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], &[0x50, 0x4b, 0x05, 0x06], "EOCD");
        let count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]) as usize;
        let cd_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
        let cd_offset = u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        assert_eq!(cd_offset + cd_size, eocd, "中央ディレクトリの位置");
        let mut out = Vec::new();
        let mut p = cd_offset;
        for _ in 0..count {
            assert_eq!(&bytes[p..p + 4], &[0x50, 0x4b, 0x01, 0x02], "中央ヘッダ");
            let method = u16::from_le_bytes([bytes[p + 10], bytes[p + 11]]);
            let crc = u32::from_le_bytes(bytes[p + 16..p + 20].try_into().unwrap());
            let csize = u32::from_le_bytes(bytes[p + 20..p + 24].try_into().unwrap()) as usize;
            let usize_ = u32::from_le_bytes(bytes[p + 24..p + 28].try_into().unwrap()) as usize;
            let nlen = u16::from_le_bytes([bytes[p + 28], bytes[p + 29]]) as usize;
            let elen = u16::from_le_bytes([bytes[p + 30], bytes[p + 31]]) as usize;
            let clen = u16::from_le_bytes([bytes[p + 32], bytes[p + 33]]) as usize;
            let lho = u32::from_le_bytes(bytes[p + 42..p + 46].try_into().unwrap()) as usize;
            let name = String::from_utf8(bytes[p + 46..p + 46 + nlen].to_vec()).unwrap();
            // ローカルヘッダから中身を読む。
            let lnlen = u16::from_le_bytes([bytes[lho + 26], bytes[lho + 27]]) as usize;
            let lelen = u16::from_le_bytes([bytes[lho + 28], bytes[lho + 29]]) as usize;
            let start = lho + 30 + lnlen + lelen;
            let raw = &bytes[start..start + csize];
            let body = match method {
                0 => raw.to_vec(),
                8 => {
                    use std::io::Read;
                    let mut d = flate2::read::DeflateDecoder::new(raw);
                    let mut v = Vec::new();
                    d.read_to_end(&mut v).unwrap();
                    v
                }
                other => panic!("未知の method: {other}"),
            };
            assert_eq!(body.len(), usize_, "展開後の長さ {name}");
            assert_eq!(crc32fast::hash(&body), crc, "CRC32 {name}");
            out.push((name, body));
            p += 46 + nlen + elen + clen;
        }
        out
    }

    #[test]
    fn package_is_self_contained_and_its_manifest_matches() {
        let img = hash_of('a');
        let css = hash_of('b');
        let html = format!(
            concat!(
                "<html><head><link rel=stylesheet href=\"/r/{css}\"></head>",
                "<body style=\"background-image: url(&quot;/r/{img}&quot;)\">",
                "<a href=\"http://127.0.0.1:8099/a/abc\">魚拓</a></body></html>"
            ),
            css = css,
            img = img,
        );
        let resources = vec![
            (img.clone(), "image/png".to_string(), vec![0x89, b'P', b'N', b'G']),
            (css.clone(), "text/css".to_string(), format!("body{{background:url(/r/{img})}}").into_bytes()),
            (hash_of('c'), "image/gif".to_string(), vec![b'G', b'I', b'F']),
        ];
        let built = build(
            &meta(),
            &html,
            resources,
            vec![("page.md".to_string(), b"# \xe4\xbe\x8b\n".to_vec())],
            "http://127.0.0.1:8099/a/abc",
            true,
        )
        .unwrap();
        assert_eq!(built.dangling, 0, "参照は全部入っている");
        let entries = unzip_entries(&built.bytes);
        let index = entries.iter().find(|(n, _)| n == "index.html").unwrap();
        let index_text = String::from_utf8(index.1.clone()).unwrap();
        assert!(!index_text.contains("/r/"), "素材参照は相対パスへ: {index_text}");
        assert!(index_text.contains(&format!("resources/{img}.png")));
        assert!(index_text.contains(&format!("resources/{css}.css")));
        assert!(
            !index_text.contains("resources/resources"),
            "置き場所を二重に前置しない: {index_text}"
        );
        assert!(index_text.contains("index.html"), "自分の URL は相対へ");
        assert!(
            entries.iter().any(|(n, _)| n == &format!("resources/{img}.png")),
            "素材の実体は resources/ の下に置く"
        );
        let css_entry = entries.iter().find(|(n, _)| n.ends_with(".css")).unwrap();
        let css_text = String::from_utf8(css_entry.1.clone()).unwrap();
        assert_eq!(css_text, format!("body{{background:url({img}.png)}}"));
        let original = entries
            .iter()
            .find(|(n, _)| n == &format!("original/{css}"))
            .expect("畳む前の素材も持ち出し束には入れる");
        assert_eq!(
            String::from_utf8(original.1.clone()).unwrap(),
            format!("body{{background:url(/r/{img})}}"),
            "原本は参照を畳む前のまま"
        );
        assert!(
            !entries.iter().any(|(n, _)| n == &format!("original/{img}")),
            "書き換わらない素材は二重に入れない"
        );
        let manifest = entries.iter().find(|(n, _)| n == "manifest.sha256").unwrap();
        let manifest = String::from_utf8(manifest.1.clone()).unwrap();
        for (name, body) in entries.iter().filter(|(n, _)| n != "manifest.sha256") {
            assert!(
                manifest.contains(&format!("{}  {}\n", sha256_hex(body), name)),
                "manifest に {name} が無い"
            );
        }
        let meta_entry = entries.iter().find(|(n, _)| n == "meta.json").unwrap();
        let meta_text = String::from_utf8(meta_entry.1.clone()).unwrap();
        assert!(meta_text.contains("\"id\": \"abc\""));
        assert!(meta_text.contains(&format!("\"index_sha256\": \"{}\"", sha256_hex(index.1.as_slice()))));
        assert!(entries.iter().any(|(n, _)| n == "page.md"));
        let saved = entries.iter().find(|(n, _)| n == "saved.html").expect("持ち出し束は生の保存 HTML も同梱する");
        assert_eq!(String::from_utf8(saved.1.clone()).unwrap(), html, "保存 HTML は書き換えずに入れる");
    }

    #[test]
    fn a_missing_resource_is_counted_but_leaves_the_markup_alone() {
        let known = hash_of('d');
        let unknown = hash_of('e');
        let html = format!("<img src=\"/r/{known}\"><img src=\"/r/{unknown}\">");
        let built = build(
            &meta(),
            &html,
            vec![(known.clone(), "image/webp".to_string(), vec![1, 2, 3])],
            Vec::new(),
            "",
            false,
        )
        .unwrap();
        assert_eq!(built.dangling, 1);
        let entries = unzip_entries(&built.bytes);
        let index = String::from_utf8(entries.iter().find(|(n, _)| n == "index.html").unwrap().1.clone()).unwrap();
        assert!(index.contains(&format!("resources/{known}.webp")));
        assert!(index.contains(&format!("/r/{unknown}")), "知らない参照はそのまま残す");
    }

    #[test]
    fn a_short_or_long_hex_run_is_not_a_resource_reference() {
        let short = "a".repeat(63);
        let long = hash_of('f') + "0";
        let text = format!("/r/{short} /r/{long}");
        let (out, dangling) = rewrite_refs(&text, &BTreeMap::new(), "");
        assert_eq!(out, text);
        assert_eq!(dangling, 0);
    }
}
