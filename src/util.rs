use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use encoding_rs::{Encoding, UTF_8};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicI32, Ordering};

/// 16 random bytes, base64url without padding: 22 chars, unguessable.
pub fn new_id() -> String {
    let mut buf = [0u8; 16];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

/// 32 random bytes, base64url without padding. Only ever returned once.
pub fn new_token() -> String {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

/// Constant-time comparison of two hex digests.
pub fn ct_eq_hex(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

pub fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

pub fn rfc3339(ts: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// 表示用タイムゾーンの UTC からのオフセット（秒）。既定は JST (+09:00)。
static TZ_OFFSET_SECS: AtomicI32 = AtomicI32::new(9 * 3600);

/// 表示用タイムゾーンを設定する。保存・API は UTC のまま。
pub fn set_tz_offset(secs: i32) {
    TZ_OFFSET_SECS.store(secs, Ordering::Relaxed);
}

pub fn tz_offset_secs() -> i32 {
    TZ_OFFSET_SECS.load(Ordering::Relaxed)
}

fn tz_label_of(secs: i32) -> String {
    match secs {
        0 => "UTC".to_string(),
        32400 => "JST".to_string(),
        s => {
            let sign = if s < 0 { '-' } else { '+' };
            let a = s.abs();
            format!("{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60)
        }
    }
}

/// "JST" / "UTC" / "+05:45" のような短い表示ラベル。
pub fn tz_label() -> String {
    tz_label_of(tz_offset_secs())
}

fn dt_at(ts: i64, offset_secs: i32) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let off = chrono::FixedOffset::east_opt(offset_secs)?;
    Some(chrono::DateTime::<chrono::Utc>::from_timestamp(ts, 0)?.with_timezone(&off))
}

/// "11-06 10:00" — 履歴チップ用の短い現地時刻。
pub fn local_short(ts: i64) -> String {
    dt_at(ts, tz_offset_secs())
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// "2026-11-06 10:00 JST" — 一覧・詳細の可視時刻。
pub fn local_human(ts: i64) -> String {
    match dt_at(ts, tz_offset_secs()) {
        Some(d) => format!("{} {}", d.format("%Y-%m-%d %H:%M"), tz_label()),
        None => String::new(),
    }
}

/// "2026-11-06T10:00:08+09:00" — 現地時刻の完全形（title 属性用）。
pub fn local_rfc3339(ts: i64) -> String {
    dt_at(ts, tz_offset_secs())
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
        .unwrap_or_default()
}

/// テスト用の純粋計算版（グローバル設定に触らない）。
pub fn format_short_at(ts: i64, offset_secs: i32) -> String {
    dt_at(ts, offset_secs)
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// "--tz" の値を秒へ。JST / UTC / +09:00 / -5 / 9 を受け付ける。
pub fn parse_tz(spec: &str) -> Option<i32> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    match s.to_ascii_uppercase().as_str() {
        "JST" | "TOKYO" | "ASIA/TOKYO" => return Some(9 * 3600),
        "UTC" | "GMT" | "Z" => return Some(0),
        _ => {}
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1i32, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1i32, r)
    } else {
        (1i32, s)
    };
    let (hs, ms) = match rest.split_once(':') {
        Some((h, m)) => (h, m),
        None => (rest, "0"),
    };
    let h: i32 = hs.parse().ok()?;
    let m: i32 = ms.parse().ok()?;
    if h > 18 || m > 59 {
        return None;
    }
    Some(sign * (h * 3600 + m * 60))
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut o: String = s.chars().take(max).collect();
    o.push('…');
    o
}

pub fn format_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{} B", n)
    }
}

/// Decode a response body to text, honouring the HTTP charset and a UTF-8 BOM,
/// then a <meta charset> sniff in the first 4 KiB of the body.
pub fn decode_body(bytes: &[u8], content_type: &str) -> String {
    let mut label: Option<String> = None;
    for part in content_type.split(';').skip(1) {
        let p = part.trim();
        if let Some(v) = p.strip_prefix("charset=") {
            label = Some(v.trim().trim_matches('"').to_string());
        }
    }
    let mut enc = label
        .as_deref()
        .and_then(|l| Encoding::for_label(l.as_bytes()))
        .unwrap_or(UTF_8);

    // Content-Type に charset が無い頁（価格.com の "text/html" など）は、本文の
    // <meta charset> を見るしかない。ここは必ず **生バイト** で探す: 頁がまだ UTF-8 と
    // して妥当でない（まさに Shift_JIS の頁）ときに str 化を条件にすると、直したい頁
    // だけ sniff を飛ばして UTF-8 で復号し、U+FFFD を焼き込んでしまう。
    if enc == UTF_8 {
        let head = &bytes[..bytes.len().min(4096)];
        if let Some(i) = find_ascii_ci(head, b"charset=") {
            // <meta charset="shift_jis"> の引用符を先に落とす。引用符を終端文字として
            // 扱うと、値が空文字列になって sniff が無かったことになる。
            let rest = &head[i + 8..];
            let skip = rest
                .iter()
                .position(|b| !matches!(b, b'"' | b'\'' | b' ' | b'\t'))
                .unwrap_or(rest.len());
            let rest = &rest[skip..];
            let end = rest
                .iter()
                .position(|b| {
                    matches!(
                        b,
                        b';' | b'"' | b'\'' | b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'
                    )
                })
                .unwrap_or(rest.len());
            let label = String::from_utf8_lossy(&rest[..end]);
            let label = label.trim().trim_matches('"').trim_matches('\'');
            if let Some(e) = Encoding::for_label(label.as_bytes()) {
                enc = e;
            }
        }
    }
    let (cow, _, _) = enc.decode(bytes);
    cow.into_owned()
}

/// ASCII の大小を無視して needle を探す（バイト列のまま）。
fn find_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| hay[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

pub fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_string()))
}

/// 同一URL判定用の正規化キー。URL として解釈できれば WHATWG の直列化に揃える
/// （非ASCII は percent-encode、ホストは小文字化、既定ポートは省略）。解釈できなければ
/// 前後の空白だけ落とした生文字列。保存と照合の両方でこれを通すので、
/// `/wiki/メインページ` と `/wiki/%E3%83%A1%E3%82%A4...` が同じキーになる。
pub fn url_key(url: &str) -> String {
    let t = url.trim();
    match reqwest::Url::parse(t) {
        Ok(u) => u.as_str().to_string(),
        Err(_) => t.to_string(),
    }
}

pub fn is_public_suffix_path(path: &str) -> bool {
    !path.starts_with("//")
}

/// テスト・検証用とみられる魚拓か（表示レイヤー専用の判定。データは消さない）。
/// 検証ラウンドで付けたクエリパラメータ（r18fix / r18check / fbcheck 等）や、
/// 検証用フィクスチャのホスト（example.com / *.toscrape.com）を対象にする。
/// 通常の記事URLに紛れる一般パラメータ（utm_* 等）は対象にしない。
pub fn is_test_archive_url(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "example.com" || host.ends_with(".toscrape.com") || host == "toscrape.com" {
        return true;
    }
    for (k, _) in u.query_pairs() {
        let key = k.to_ascii_lowercase();
        if key == "fbcheck" || key == "wfcheck" || key.ends_with("check") && key.len() > 5 {
            return true;
        }
        // r18fix / r18check の形: r + 数字 + (fix|check)
        if let Some(rest) = key.strip_prefix('r') {
            let digits: usize = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && (rest[digits..] == *"fix" || rest[digits..] == *"check") {
                return true;
            }
        }
    }
    false
}

/// 魚拓の種別ラベル（表示レイヤー専用。URLパターンだけから判定する）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArchiveKind {
    Demo,
    Search,
    Feed,
    Page,
}

impl ArchiveKind {
    pub fn label(self) -> &'static str {
        match self {
            ArchiveKind::Demo => "デモ・検証",
            ArchiveKind::Search => "検索結果",
            ArchiveKind::Feed => "フィード",
            ArchiveKind::Page => "記事・ページ",
        }
    }
    /// 通常一覧の先頭に来させない種別か（デモ・検証）。
    pub fn demoted(self) -> bool {
        matches!(self, ArchiveKind::Demo)
    }
}

pub fn archive_kind(url: &str) -> ArchiveKind {
    if is_demo_archive_url(url) {
        return ArchiveKind::Demo;
    }
    let Ok(u) = reqwest::Url::parse(url.trim()) else {
        return ArchiveKind::Page;
    };
    let path = u.path().to_ascii_lowercase();
    let has_search_q = u.query_pairs().any(|(k, _)| {
        matches!(k.to_ascii_lowercase().as_str(), "q" | "query" | "keyword" | "keywords" | "k" | "search" | "s")
    });
    if path.contains("search") || has_search_q {
        return ArchiveKind::Search;
    }
    if path.split('/').any(|seg| seg == "feed" || seg == "feeds" || seg == "timeline")
        || u.host_str().map(|h| h.to_ascii_lowercase().starts_with("feed.")).unwrap_or(false)
    {
        return ArchiveKind::Feed;
    }
    // ホスト単位で性質が決まるサービスは、パスだけでは拾えないため個別に判定する。
    // - bsky.app は全体が投稿フィードのサービスで、ルートもプロフィールもフィード。
    // - unsplash.com のルートとトピックページ（/t/・/topics/）は写真の一覧。
    let host = u.host_str().map(|h| h.to_ascii_lowercase()).unwrap_or_default();
    if host == "bsky.app" || host.ends_with(".bsky.app") {
        // 例外: 個別投稿ページ（/profile/<handle>/post/<id>）は証拠価値の高い
        // 単体の記録なので「記事・ページ」に残す（Unsplash の /photos/ と同じ考え方）。
        let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 4 && segs[0] == "profile" && segs[2] == "post" {
            return ArchiveKind::Page;
        }
        return ArchiveKind::Feed;
    }
    if host == "unsplash.com" || host.ends_with(".unsplash.com") {
        if path == "/" || path.starts_with("/t/") || path.starts_with("/topics/") {
            return ArchiveKind::Feed;
        }
    }
    ArchiveKind::Page
}

/// デモ・検証らしい魚拓か（表示レイヤー専用。データは消さない）。
/// 既存のテスト判定に加え、URLパスに demo / test / fixture / sandbox / playground の
/// 区切りを含むものも対象にする（例: infinite-scroll.com/demo/full-page/）。
pub fn is_demo_archive_url(url: &str) -> bool {
    if is_test_archive_url(url) {
        return true;
    }
    let Ok(u) = reqwest::Url::parse(url.trim()) else {
        return false;
    };
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    if host.starts_with("demo.") || host.starts_with("test.") {
        return true;
    }
    u.path().split('/').any(|seg| {
        matches!(
            seg.to_ascii_lowercase().as_str(),
            "demo" | "demos" | "test" | "tests" | "fixture" | "fixtures" | "sandbox" | "playground" | "example" | "examples"
        )
    })
}

/// Percent-encode one query-string value. Only RFC 3986 unreserved bytes stay literal.
pub fn urlencode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                o.push(*b as char)
            }
            _ => o.push_str(&format!("%{:02X}", b)),
        }
    }
    o
}

/// 単一 Range の解釈（RFC 9110 14.1.2）。複数レンジ・未知の単位・書式不正は無視して全体を返す。
#[derive(Debug, PartialEq, Eq)]
pub enum RangeSpec {
    Full,
    Satisfiable(u64, u64),
    Unsatisfiable,
}

pub fn parse_range(header: Option<&str>, len: u64) -> RangeSpec {
    let Some(raw) = header else { return RangeSpec::Full };
    let raw = raw.trim();
    let Some((unit, spec)) = raw.split_once('=') else { return RangeSpec::Full };
    if !unit.trim().eq_ignore_ascii_case("bytes") { return RangeSpec::Full; }
    let spec = spec.trim();
    if spec.contains(',') { return RangeSpec::Full; }
    let Some((from, to)) = spec.split_once('-') else { return RangeSpec::Full };
    let (from, to) = (from.trim(), to.trim());
    if from.is_empty() {
        let Some(n) = parse_u64(to) else { return RangeSpec::Full };
        if n == 0 || len == 0 { return RangeSpec::Unsatisfiable; }
        let n = n.min(len);
        return RangeSpec::Satisfiable(len - n, len - 1);
    }
    let Some(start) = parse_u64(from) else { return RangeSpec::Full };
    if start >= len { return RangeSpec::Unsatisfiable; }
    if to.is_empty() { return RangeSpec::Satisfiable(start, len - 1); }
    let Some(end) = parse_u64(to) else { return RangeSpec::Full };
    if end < start { return RangeSpec::Full; }
    RangeSpec::Satisfiable(start, end.min(len - 1))
}

fn parse_u64(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

#[cfg(test)]
mod kind_tests {
    use super::{archive_kind, ArchiveKind};

    #[test]
    fn demo_urls_are_demo_kind() {
        assert_eq!(archive_kind("https://infinite-scroll.com/demo/full-page/"), ArchiveKind::Demo);
        assert_eq!(archive_kind("https://example.com/x"), ArchiveKind::Demo);
        assert_eq!(archive_kind("https://books.toscrape.com/"), ArchiveKind::Demo);
    }

    #[test]
    fn search_and_feed_kinds() {
        assert_eq!(archive_kind("https://jp.mercari.com/search?keyword=%E3%83%AF%E3%83%83%E3%83%81"), ArchiveKind::Search);
        assert_eq!(archive_kind("https://bsky.app/profile/example.com/feed/aa"), ArchiveKind::Feed);
        assert_eq!(archive_kind("https://example.jp/article/1"), ArchiveKind::Page);
    }

    #[test]
    fn host_based_feed_kinds() {
        // Bluesky のルートフィードはパスに手がかりが無いのでホストで判定する
        assert_eq!(archive_kind("https://bsky.app/"), ArchiveKind::Feed);
        assert_eq!(archive_kind("https://bsky.app/profile/example.com"), ArchiveKind::Feed);
        // ただし個別投稿ページは「記事・ページ」に残す
        assert_eq!(archive_kind("https://bsky.app/profile/example.com/post/3l2abc"), ArchiveKind::Page);
        // Unsplash のトピックページとルートは写真の一覧
        assert_eq!(archive_kind("https://unsplash.com/t/nature"), ArchiveKind::Feed);
        assert_eq!(archive_kind("https://unsplash.com/topics/wallpapers"), ArchiveKind::Feed);
        assert_eq!(archive_kind("https://unsplash.com/"), ArchiveKind::Feed);
        // Unsplash の個別写真ページは従来どおり記事・ページ
        assert_eq!(archive_kind("https://unsplash.com/photos/abc123"), ArchiveKind::Page);
    }
}
