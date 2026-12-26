use crate::util;
use anyhow::Result;
use kuchiki::traits::TendrilSink;
use kuchiki::{parse_html, ElementData, NodeData, NodeRef};
use regex::Regex;
use reqwest::Url;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::OnceLock;

// 落とすのは「中身が別オリジンの文書」か「JS が無いと意味を成さない」要素だけ。
//
// svg / button / form / input / select / textarea は落とさない。
//  - svg: アイコンはほぼ SVG で、X の左ナビは X ロゴの SVG 1個だけ。落とすと
//    幅0の空箱になり「UIが崩れている」ように見える。
//  - button: いいね・リポスト等の見た目の一部（CSP script-src 'none' で動作はしない）。
//  - form / input / select / textarea: 検索ボックスや絞り込みの見た目の一部。
//    送信は CSP の form-action 'none' が塞ぎ、action/formaction 属性も
//    clean_attributes が落とすので、置いておいても外部へは飛ばない。
//    （ikioi-ranking.com は検索ボックスと設定フォームが消えて別サイトに見えた）
const DROP_TAGS: &str = "noscript, iframe, frame, frameset, object, embed, applet, template, math, canvas, foreignobject";

/// 中身が空のまま残る「読み込み中の骨組み」を class 名から見分ける手掛かり。
const PLACEHOLDER_HINTS: [&str; 6] = [
    "skeleton", "shimmer", "animate-pulse", "placeholder", "spinner", "loader",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceKind {
    Image,
    Media,
    Style,
    Script,
    /// Web フォント。アイコンをリガチャ（`check` 等の語をグリフに置換する仕組み）で
    /// 描くサイトでは、フォントが無いとアイコンが全部その語の文字として出てしまう。
    Font,
}

#[derive(Clone, Debug)]
pub struct ResourceRequest {
    pub url: Url,
    pub kind: ResourceKind,
    /// 直接表示に要る URL (img の src・link・script・CSS 参照) は true、
    /// srcset の変種だけは false。素材数の上限がある頁では、変種が枠を食って
    /// 本来の画像 (src) まで消えてしまうため、先に primary を全件取る。
    pub primary: bool,
}

/// 収集キュー。値の bool は primary (src 等の直接参照) かどうか。
type Queue = BTreeMap<String, (ResourceKind, bool)>;

fn qi(queue: &mut Queue, url: String, kind: ResourceKind, primary: bool) {
    let e = queue.entry(url).or_insert((kind, primary));
    e.1 = e.1 || primary;
}

pub struct Prepared {
    pub doc: NodeRef,
    pub base: Url,
    pub title: String,
    pub description: String,
    pub lang: String,
    pub resources: Vec<ResourceRequest>,
}

// 広告枠のように中身（iframe 等）を落とした結果からっぽになった箱を畳む。
// depth は親を辿る段数で、文書構造の要になる要素では止める。
fn prune_empty_box(node: &NodeRef, depth: u8) {
    if depth == 0 {
        return;
    }
    let name = match node.as_element() {
        Some(e) => e.name.local.to_string(),
        None => return,
    };
    if matches!(
        name.as_str(),
        "html" | "body" | "head" | "main" | "article" | "section" | "table" | "tbody" | "thead" | "tr"
    ) {
        return;
    }
    let filled = node.children().any(|c| match c.data() {
        NodeData::Text(t) => !t.borrow().trim().is_empty(),
        NodeData::Element(_) => c
            .as_element()
            .map(|e| {
                let name = e.name.local.to_string();
                let inert = name == "script"
                    && e.attributes.borrow().get("type")
                        == Some("application/x-gyotaku-inert");
                !inert
            })
            .unwrap_or(true),
        _ => false,
    });
    if filled {
        return;
    }
    let parent = node.parent();
    node.detach();
    if let Some(p) = parent {
        prune_empty_box(&p, depth - 1);
    }
}
// 固定表示のまま中身だけ失った枠（広告・追従バナー）を消す。
// 中身があるものは触らないので、元サイトの追従ナビ等は残る。
fn prune_contentless_overlays(doc: &NodeRef) {
    let Ok(sel) = doc.select("[style]") else {
        return;
    };
    let nodes: Vec<NodeRef> = sel.map(|e| e.as_node().clone()).collect();
    for n in nodes {
        let fixed = match n.as_element() {
            Some(e) => {
                let attrs = e.attributes.borrow();
                let style = attrs.get("style").unwrap_or("").to_ascii_lowercase();
                let compact: String = style.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                compact.contains("position:fixed")
            }
            None => false,
        };
        if fixed && !has_rendered_content(&n) {
            let parent = n.parent();
            n.detach();
            if let Some(p) = parent {
                prune_empty_box(&p, 2);
            }
        }
    }
}

// ×・✕・close のような「閉じる」記号だけの文字列か。広告枠の閉じるボタン対策。
fn is_close_glyph(text: &str) -> bool {
    let t: String = text.trim().to_lowercase();
    if t.is_empty() {
        return true;
    }
    if matches!(t.as_str(), "close" | "閉じる" | "とじる" | "閉じる×") {
        return true;
    }
    t.chars().count() <= 2 && t.chars().all(|c| "×✕✖✗✘x".contains(c))
}

// 要素そのものが描画内容かどうか。has_rendered_content は子しか見ないため、
// 葉の位置にあるメディア要素は「子が無い＝空」と誤判定される。実測:
// Dailymotion のサムネイル img は class に ImgLoader / imgPlaceholder を含み、
// 実 src を持つのに骨組み扱いで外れ、親の器ごと畳まれてサムネイルが全滅した
// （第10ラウンド）。実 URL を持つメディア要素は骨組みではない。
fn is_rendered_media(el: &ElementData) -> bool {
    let name = el.name.local.to_string();
    match name.as_str() {
        "img" | "picture" => {
            let attrs = el.attributes.borrow();
            ["src", "srcset", "data-src", "data-original", "data-lazy-src"]
                .iter()
                .any(|a| {
                    attrs
                        .get(*a)
                        .map(|v| !v.trim().is_empty())
                        .unwrap_or(false)
                })
        }
        "video" | "audio" | "canvas" | "iframe" | "object" | "embed" | "svg" | "input" => true,
        _ => false,
    }
}

// 文字もメディアも持たない「骨組み」要素（スケルトンローダー等）を畳む。
// JS が後から埋める前提の箱は魚拓では永久に空なので、残すと画面に灰色の帯が出る。
fn prune_placeholder_boxes(doc: &NodeRef) {
    let Ok(sel) = doc.select("[class]") else {
        return;
    };
    let nodes: Vec<NodeRef> = sel.map(|e| e.as_node().clone()).collect();
    for n in nodes {
        let hinted = match n.as_element() {
            Some(e) => {
                let classes = e
                    .attributes
                    .borrow()
                    .get("class")
                    .map(|c| c.to_ascii_lowercase())
                    .unwrap_or_default();
                PLACEHOLDER_HINTS.iter().any(|h| classes.contains(h))
            }
            None => false,
        };
        if !hinted || has_rendered_content(&n) {
            continue;
        }
        if let Some(e) = n.as_element() {
            if is_rendered_media(e) {
                continue;
            }
        }
        let parent = n.parent();
        n.detach();
        if let Some(p) = parent {
            prune_empty_box(&p, 3);
        }
    }
}

// JSON 文字列のエスケープ（\/ や \u002F）を素の文字に戻す。
// メディア URL は HTML 中では <script> の JSON にエスケープされて埋まっていることが多い。
fn unescape_slashes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('\\') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let bytes = tail.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b'/' {
            out.push('/');
            rest = &tail[2..];
            continue;
        }
        let mut consumed = 1usize;
        if bytes.len() >= 6 && bytes[1] == b'u' && bytes[1..6].iter().all(|b| b.is_ascii()) {
            let kind = &tail[1..6];
            if kind.eq_ignore_ascii_case("u002F") {
                out.push('/');
                consumed = 6;
            } else if kind.eq_ignore_ascii_case("u0026") {
                out.push('&');
                consumed = 6;
            } else if kind.eq_ignore_ascii_case("u003D") {
                out.push('=');
                consumed = 6;
            }
        }
        if consumed == 1 {
            out.push('\\');
        }
        rest = &tail[consumed..];
    }
    out.push_str(rest);
    out
}

// 動画 URL のパスから解像度（縦）を拾う。並べ替えの目安にだけ使う。
fn media_height(url: &str) -> u32 {
    static RES: OnceLock<Regex> = OnceLock::new();
    let re = RES.get_or_init(|| Regex::new(r"/(\d{2,4})x(\d{2,4})(?:/|\?)").expect("resolution regex"));
    re.captures_iter(url)
        .filter_map(|c| c.get(2).and_then(|m| m.as_str().parse::<u32>().ok()))
        .max()
        .unwrap_or(0)
}

// 2 つの HTML から動画 URL を拾って 1 本の候補列にする。
fn embedded_candidates(html: &str, hint: &str) -> Vec<String> {
    let mut found = embedded_media_candidates(html);
    if !hint.is_empty() && hint != html {
        for url in embedded_media_candidates(hint) {
            if !found.iter().any(|u| *u == url) {
                found.push(url);
            }
        }
        found.sort_by(|a, b| media_height(b).cmp(&media_height(a)));
    }
    found
}

// src を持たない <video>（JS が MSE/blob で後から差し込む型）を救うため、
// 元 HTML に残っている動画 URL を拾い出す。上位ほど高解像度。
fn embedded_media_candidates(html: &str) -> Vec<String> {
    static ABS: OnceLock<Regex> = OnceLock::new();
    let re = ABS.get_or_init(|| {
        Regex::new(r#"(?i)https?://[^\s"'<>\\(\)\[\]{}]+\.(?:mp4|webm)(?:\?[^\s"'<>\\(\)\[\]{}]*)?"#)
            .expect("media url regex")
    });
    let flat = unescape_slashes(html);
    let mut found: Vec<(u32, String)> = Vec::new();
    for m in re.find_iter(&flat) {
        let url = m.as_str().to_string();
        if found.iter().any(|(_, u)| *u == url) {
            continue;
        }
        found.push((media_height(&url), url));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, u)| u).collect()
}

// 画面に出る中身（文字・メディア・リンク）を持っているか。
fn has_rendered_content(node: &NodeRef) -> bool {
    for child in node.children() {
        match child.data() {
            NodeData::Text(t) => {
                if !is_close_glyph(&t.borrow()) {
                    return true;
                }
            }
            NodeData::Element(_) => {
                let name = match child.as_element() {
                    Some(e) => e.name.local.to_string(),
                    None => continue,
                };
                if matches!(
                    name.as_str(),
                    "script" | "style" | "head" | "title" | "meta" | "link" | "base" | "noscript"
                        | "template"
                ) {
                    continue;
                }
                if matches!(
                    name.as_str(),
                    "img" | "picture" | "video" | "audio" | "canvas" | "iframe" | "object"
                        | "embed" | "input" | "button" | "select" | "textarea" | "svg"
                ) {
                    return true;
                }
                if has_rendered_content(&child) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
/// html5ever（kuchiki）は `<button>` の入れ子を「外側の button を閉じる」と解釈する。
/// そのため内側の button が外側の兄弟へ昇格し、**それ以降の兄弟が親の外へ押し出される**。
/// 実測: YouTube の魚拓で `#secondary`（関連動画）が `#columns` の外へ出て画面下へ落ちた。
///
/// パース前に「入れ子になっている内側の button」だけを span へ置き換えて、木構造を素直にする。
/// 置換するのはタグ名だけで、属性と中身はそのまま残す。
pub fn flatten_nested_buttons(html: &str) -> Cow<'_, str> {
    let bytes = html.as_bytes();
    let mut out: Option<String> = None;
    // true = その button を span へ置換した（対応する閉じタグも span にする）。
    let mut stack: Vec<bool> = Vec::new();
    let mut i = 0usize;
    let mut copied = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if html[i..].starts_with("<!--") {
            match html[i + 4..].find("-->") {
                Some(k) => {
                    i = i + 4 + k + 3;
                    continue;
                }
                None => break,
            }
        }
        let mut j = i + 1;
        let closing = j < bytes.len() && bytes[j] == b'/';
        if closing {
            j += 1;
        }
        let name_start = j;
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b':')
        {
            j += 1;
        }
        if j == name_start {
            i += 1;
            continue;
        }
        let name = html[name_start..j].to_ascii_lowercase();
        // タグの終端。属性値の中の `>` は数えない。
        let mut k = j;
        let mut quote: Option<u8> = None;
        while k < bytes.len() {
            let b = bytes[k];
            match quote {
                Some(q) => {
                    if b == q {
                        quote = None;
                    }
                }
                None => {
                    if b == b'"' || b == b'\'' {
                        quote = Some(b);
                    } else if b == b'>' {
                        break;
                    }
                }
            }
            k += 1;
        }
        if k >= bytes.len() {
            break;
        }
        let self_closing = k > i && bytes[k - 1] == b'/';
        let tag_end = k + 1;
        // script / style / textarea / title の中身はタグではないので丸ごと飛ばす。
        if !closing && matches!(name.as_str(), "script" | "style" | "textarea" | "title") {
            let needle = format!("</{name}");
            match find_ci(html, tag_end, needle.as_bytes()) {
                Some(off) => {
                    i = off;
                    continue;
                }
                None => {
                    i = tag_end;
                    continue;
                }
            }
        }
        if name == "button" {
            if closing {
                if let Some(true) = stack.pop() {
                    let o = out.get_or_insert_with(|| String::with_capacity(html.len()));
                    o.push_str(&html[copied..i]);
                    o.push_str("</span");
                    copied = j;
                }
            } else if !self_closing {
                let nested = !stack.is_empty();
                stack.push(nested);
                if nested {
                    let o = out.get_or_insert_with(|| String::with_capacity(html.len()));
                    o.push_str(&html[copied..i]);
                    o.push_str("<span");
                    copied = j;
                }
            }
        }
        i = tag_end;
    }
    match out {
        Some(mut o) => {
            o.push_str(&html[copied..]);
            Cow::Owned(o)
        }
        None => Cow::Borrowed(html),
    }
}

/// 大文字小文字を無視して `needle`（ASCII）を探す。`to_ascii_lowercase()` で
/// 残り全体を複製すると O(n^2) になるので、その場で比較する。
fn find_ci(hay: &str, start: usize, needle: &[u8]) -> Option<usize> {
    let h = hay.as_bytes();
    if needle.is_empty() || h.len() < needle.len() {
        return None;
    }
    let first = needle[0].to_ascii_lowercase();
    let mut i = start;
    while i + needle.len() <= h.len() {
        if h[i].to_ascii_lowercase() == first
            && h[i..i + needle.len()]
                .iter()
                .zip(needle)
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
        i += 1;
    }
    None
}
pub fn prepare(html: &str, document_url: &Url) -> Result<Prepared> {
    prepare_hinted(html, document_url, "")
}

/// prepare と同じだが、素材の手掛かりとして別の HTML（レンダー前の素の HTML）を渡せる。
///
/// レンダー後の DOM では <video> の src が blob: になり、実体の URL が消える。
/// 一方で素の HTML 側には mp4 の URL がスクリプト内に残っているので、
/// 「描画後 DOM で骨組みを取る／素材は素の HTML から拾う」という分担にする。
pub fn prepare_hinted(html: &str, document_url: &Url, media_hint: &str) -> Result<Prepared> {
    // パース前に button の入れ子を潰す。html5ever のエラー回復に任せると
    // 内側の button が兄弟へ昇格し、以降の兄弟が親の外へ押し出される。
    let doc = parse_html().one(flatten_nested_buttons(html).into_owned());

    if let Ok(sel) = doc.select(DROP_TAGS) {
        let nodes: Vec<NodeRef> = sel.map(|e| e.as_node().clone()).collect();
        for n in nodes {
            let parent = n.parent();
            n.detach();
            if let Some(p) = parent {
                prune_empty_box(&p, 2);
            }
        }
    }
    // DROP_TAGS（iframe/noscript 等）を落とした後で、中身の無い固定枠を畳む。
    // noscript の中の広告 img を「中身」と数えてしまうのを避けるため順序が重要。
    prune_contentless_overlays(&doc);
    // 固定枠を畳んだ後、読み込み中の骨組み（class 依存の空箱）も落とす。
    prune_placeholder_boxes(&doc);

    let comments: Vec<NodeRef> = doc
        .descendants()
        .filter(|n| n.as_comment().is_some())
        .collect();
    for n in comments {
        n.detach();
    }

    let mut base = document_url.clone();
    if let Ok(b) = doc.select_first("base") {
        let href = b
            .attributes
            .borrow()
            .get("href")
            .map(|s| s.to_string());
        if let Some(h) = href {
            if let Ok(u) = document_url.join(&h) {
                base = u;
            }
        }
    }

    let title = doc
        .select_first("title")
        .ok()
        .map(|t| collapse_ws(&text_of(t.as_node(), 0)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| base.host_str().unwrap_or("archive").to_string());
    let description = meta_content(&doc, "description")
        .or_else(|| meta_content(&doc, "og:description"))
        .map(|s| collapse_ws(&s))
        .unwrap_or_default();
    let lang = doc
        .select_first("html")
        .ok()
        .and_then(|h| {
            h.attributes
                .borrow()
                .get("lang")
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty() && s.len() <= 35)
        .unwrap_or_else(|| "ja".to_string());

    let mut queue: Queue = BTreeMap::new();
    // src の無い video を救うための候補（元 HTML のスクリプト内に URL が残っている）。
    let embedded = embedded_candidates(html, media_hint);
    let mut embedded_used: Vec<String> = Vec::new();
    let nodes: Vec<NodeRef> = doc.descendants().collect();
    for node in nodes {
        let Some(el) = node.as_element() else {
            continue;
        };
        let name = el.name.local.to_string().to_ascii_lowercase();
        match name.as_str() {
            "link" => handle_link(&node, el, &base, &mut queue),
            "img" => handle_img(el, &base, &mut queue),
            "video" | "audio" => {
                handle_media(&node, el, &base, &mut queue, &embedded, &mut embedded_used)
            }
            "source" => handle_source(&node, el, &base, &mut queue),
            "track" => handle_track(&node, el, &base, &mut queue),
            "script" => handle_script(&node, el, &base, &mut queue),
            "a" | "area" => handle_anchor(el, &base, &mut queue),
            "style" => handle_style(&node, &base, &mut queue),
            _ => {
                clean_attributes(el);
            }
        }
        // style 属性はどのハンドラも見ていないので、ここで一括して処理する。
        // clean_attributes が data-* を落とすため、必ず match の後（掃除の後）に置く。
        if name != "style" {
            handle_inline_style(el, &base, &mut queue);
        }
    }

    let resources = queue
        .into_iter()
        .filter_map(|(s, (kind, primary))| Url::parse(&s).ok().map(|url| ResourceRequest { url, kind, primary }))
        .collect();

    Ok(Prepared {
        doc,
        base,
        title: util::truncate_chars(&title, 300),
        description: util::truncate_chars(&description, 600),
        lang,
        resources,
    })
}

/// 資源URLだけを棚卸しする。doc（Rc ベースで !Send）は返さず、await を跨がない。
pub fn collect_resources(html: &str, document_url: &Url) -> Result<Vec<ResourceRequest>> {
    collect_resources_hinted(html, document_url, "")
}

pub fn collect_resources_hinted(
    html: &str,
    document_url: &Url,
    media_hint: &str,
) -> Result<Vec<ResourceRequest>> {
    let prepared = prepare_hinted(html, document_url, media_hint)?;
    Ok(prepared.resources)
}

fn meta_content(doc: &NodeRef, key: &str) -> Option<String> {
    for sel in [
        format!("meta[name=\"{key}\"]"),
        format!("meta[property=\"{key}\"]"),
    ] {
        if let Ok(m) = doc.select_first(&sel) {
            let c = m
                .attributes
                .borrow()
                .get("content")
                .map(|s| s.to_string());
            if c.is_some() {
                return c;
            }
        }
    }
    None
}

fn handle_link(
    node: &NodeRef,
    el: &ElementData,
    base: &Url,
    queue: &mut Queue,
) {
    let rel = el
        .attributes
        .borrow()
        .get("rel")
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let href = el
        .attributes
        .borrow()
        .get("href")
        .map(|s| s.to_string())
        .unwrap_or_default();
    let abs = absolutize(base, &href);
    let is_css = rel.split_whitespace().any(|r| r == "stylesheet");
    let is_icon = rel
        .split_whitespace()
        .any(|r| r == "icon" || r == "shortcut" || r == "apple-touch-icon");
    if !is_css && !is_icon {
        node.detach();
        return;
    }
    clean_attributes(el);
    match abs {
        Some(u) => {
            let kind = if is_css {
                ResourceKind::Style
            } else {
                ResourceKind::Image
            };
            qi(queue, u.to_string(), kind, true);
            set_attr(el, "href", u.as_str());
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => {
            node.detach();
        }
    }
}

/// srcset 属性を (絶対URL, 記述子) の列へ。data: と解決不能な項目は捨てる。
fn srcset_absolute(base: &Url, raw: &str) -> Vec<(Url, String)> {
    let mut out: Vec<(Url, String)> = Vec::new();
    for item in raw.split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let mut parts = item.split_whitespace();
        let Some(url_part) = parts.next() else { continue };
        if url_part.to_ascii_lowercase().starts_with("data:") {
            continue;
        }
        let Some(u) = absolutize(base, url_part) else { continue };
        let descriptor = parts.next().unwrap_or("").to_string();
        if out.iter().any(|(prev, d)| prev == &u && d == &descriptor) {
            continue;
        }
        out.push((u, descriptor));
    }
    out
}

fn join_srcset(pairs: &[(Url, String)]) -> String {
    pairs
        .iter()
        .map(|(u, d)| {
            if d.is_empty() {
                u.to_string()
            } else {
                format!("{} {}", u, d)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 当て絵（読み込み前に置かれる 1×1 や「画像なし」絵）の URL かどうか。
/// ファイル名で見分ける。当て絵でない実画像を誤判定しないよう、名前が
/// 当て絵らしいものだけを挙げる。
fn is_placeholder_image_url(u: &Url) -> bool {
    let seg = u
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        seg.as_str(),
        "p.gif"
            | "spacer.gif"
            | "spacer.png"
            | "blank.gif"
            | "blank.png"
            | "transparent.gif"
            | "transparent.png"
            | "placeholder.gif"
            | "placeholder.png"
            | "placeholder.jpg"
            | "placeholder.jpeg"
            | "1x1.gif"
            | "1x1.png"
            | "pixel.gif"
            | "pixel.png"
            | "clear.gif"
            | "empty.gif"
            | "empty.png"
    ) || seg.starts_with("noimage")
        || seg.starts_with("no-image")
}

/// img の data-* 属性の中から、当て絵でない実画像らしい URL を探す。
/// 遅延読み込みの差し替え先は data-src 系の決まった名前とは限らない
/// （実測: togetter は data-s / data-p）ので、名前でなく値で拾う。
fn better_image_url(el: &ElementData, base: &Url) -> Option<Url> {
    let attrs = el.attributes.borrow();
    for (k, av) in attrs.map.iter() {
        if !k.local.to_string().starts_with("data-") {
            continue;
        }
        let v = av.value.trim();
        if v.is_empty() {
            continue;
        }
        // 相対パスや ID 等の文字列を URL と誤認しないよう、絶対 URL の
        // 形をしている値だけを候補にする。
        if !(v.starts_with("https://") || v.starts_with("http://") || v.starts_with("//")) {
            continue;
        }
        if let Some(u) = absolutize(base, v) {
            if !is_placeholder_image_url(&u) {
                return Some(u);
            }
        }
    }
    None
}

fn handle_img(el: &ElementData, base: &Url, queue: &mut Queue) {
    let srcset_raw = el
        .attributes
        .borrow()
        .get("srcset")
        .map(|s| s.to_string())
        .unwrap_or_default();
    let srcset = srcset_absolute(base, &srcset_raw);
    // 描画後に img へ直接埋め込まれる data: URI（Google の検索結果 favicon など）は
    // 取りに行く先が無いので、そのまま src に残す。absolutize は data: を捨てるため、
    // ここで先に拾わないと src ごと消えて空の枠だけが残る。
    let inline_img = ["data-src", "data-original", "data-lazy-src", "src"]
        .iter()
        .find_map(|a| {
            el.attributes
                .borrow()
                .get(*a)
                .map(|s| s.trim().to_string())
                .filter(|s| is_inline_image(s))
        });
    if let Some(raw) = inline_img {
        // 取得のときに焼き付けた絵（CANVAS_JS が置く img）は、置き場所と大きさを
        // inline style で持っている。clean_attributes に落とされると、幅 0 の親の
        // 中で位置も大きさも失って見えなくなる（実測: Google マップの地図）。
        // data: 画像は取得側が自分で埋めたものなので、style だけは元のまま戻す。
        let saved_style = el.attributes.borrow().get("style").map(|s| s.to_string());
        clean_attributes(el);
        if let Some(st) = saved_style {
            set_attr(el, "style", &st);
        }
        // 幅 0 の箱に入っていてもデコードさせる（lazy のままだと読まれない）。
        set_attr(el, "loading", "eager");
        set_attr(el, "decoding", "sync");
        set_attr(el, "referrerpolicy", "no-referrer");
        set_attr(el, "src", &raw);
        return;
    }
    let candidate = ["data-src", "data-original", "data-lazy-src", "src"]
        .iter()
        .find_map(|a| {
            el.attributes
                .borrow()
                .get(*a)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .and_then(|c| absolutize(base, &c))
        .or_else(|| srcset.first().map(|(u, _)| u.clone()));
    // src が当て絵（1×1 の p.gif 等）で、実画像の URL が他の data-* 属性に
    // 載っている頁がある（実測: togetter。src は s.tgstc.com の p.gif、
    // 実画像は data-s / data-p にあり JS が差し替える。素の HTML で保存すると
    // 差し替えが起きず、全サムネイルが当て絵のまま空白になる。第10ラウンド）。
    // 当て絵と判定したら、属性の中から当て絵でない URL を探してそちらを採る。
    let candidate = match candidate {
        Some(u) if is_placeholder_image_url(&u) => better_image_url(el, base)
            .or_else(|| {
                srcset
                    .iter()
                    .find(|(su, _)| !is_placeholder_image_url(su))
                    .map(|(su, _)| su.clone())
            })
            .or(Some(u)),
        other => other,
    };
    clean_attributes(el);
    set_attr(el, "loading", "lazy");
    set_attr(el, "decoding", "async");
    set_attr(el, "referrerpolicy", "no-referrer");
    // srcset の変種は後回し (primary=false)。枠が足りない頁では変種より src を優先する。
    for (u, _) in &srcset {
        qi(queue, u.to_string(), ResourceKind::Image, false);
    }
    match candidate {
        Some(u) => {
            qi(queue, u.to_string(), ResourceKind::Image, true);
            set_attr(el, "src", u.as_str());
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => remove_attr(el, "src"),
    }
    if !srcset.is_empty() {
        let joined = join_srcset(&srcset);
        set_attr(el, "srcset", &joined);
        set_attr(el, "data-gyotaku-srcset", &joined);
    }
}

/// インラインの `<style>` も、外部 CSS と同じく中の url() / @import を素材として棚卸しする。
/// ここを素通りさせると、Web フォント（アイコンのリガチャ用フォントなど）やロゴの
/// 背景画像が外部 URL のまま残り、CSP の `font-src 'self'` / `img-src 'self'` に
/// 阻まれて読めなくなる（実測: one.google.com の魚拓で Material Icons の `check` が
/// そのまま文字として表示され、Google One のロゴが消えた）。
fn handle_style(node: &NodeRef, base: &Url, queue: &mut Queue) {
    let mut css = String::new();
    for child in node.children() {
        if let NodeData::Text(t) = child.data() {
            css.push_str(&t.borrow());
        }
    }
    if css.trim().is_empty() {
        return;
    }
    for r in css_references(&css, base) {
        // フォントは見た目の根幹（アイコン・書体）なので Image と同じ扱いにする。
        // 拡張子で判別できないものは画像として扱う（従来の挙動を変えない）。
        let kind = if is_font_url(&r.url) {
            ResourceKind::Font
        } else {
            ResourceKind::Image
        };
        qi(queue, r.url.to_string(), kind, true);
    }
}

/// 要素の style 属性に書かれた url() も素材として棚卸しする。
///
/// 実測: YouTube の魚拓ではプレイヤーのサムネイルが
/// `<div class="ytp-cued-thumbnail-overlay-image" style="background-image: url(...)">`
/// の形でしか残らず、style 属性を素通りさせると CSP の `img-src 'self'` に阻まれて
/// プレイヤーが真っ黒なままになる。
///
/// 元の文字列は `data-gyotaku-style` に退避し、素材を保存できた後に
/// `service::apply_rewrites` が `/r/{hash}` へ差し替える。
fn handle_inline_style(el: &ElementData, base: &Url, queue: &mut Queue) {
    let style = el
        .attributes
        .borrow()
        .get("style")
        .map(|s| s.to_string());
    let Some(style) = style else { return };
    if !style.contains("url(") && !style.contains("@import") {
        return;
    }
    let refs = css_references(&style, base);
    if refs.is_empty() {
        return;
    }
    for r in &refs {
        let kind = if is_font_url(&r.url) {
            ResourceKind::Font
        } else {
            ResourceKind::Image
        };
        qi(queue, r.url.to_string(), kind, true);
    }
    set_attr(el, "data-gyotaku-style", &style);
}

/// フォントファイルの URL か（拡張子ベース）。
fn is_font_url(url: &Url) -> bool {
    let path = url.path().to_ascii_lowercase();
    [".woff2", ".woff", ".ttf", ".otf", ".eot"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

/// script は「保存するが実行しない」扱い。src を退避し、type を不活性 MIME に差し替える。
fn handle_script(
    node: &NodeRef,
    el: &ElementData,
    base: &Url,
    queue: &mut Queue,
) {
    let src = el
        .attributes
        .borrow()
        .get("src")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    clean_attributes(el);
    remove_attr(el, "async");
    remove_attr(el, "defer");
    remove_attr(el, "nomodule");
    set_attr(el, "type", "application/x-gyotaku-inert");
    match src.as_deref().and_then(|c| absolutize(base, c)) {
        Some(u) => {
            qi(queue, u.to_string(), ResourceKind::Script, true);
            set_attr(el, "src", u.as_str());
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => {
            remove_attr(el, "src");
            let empty = node.children().all(|c| match c.data() {
                NodeData::Text(t) => t.borrow().trim().is_empty(),
                _ => true,
            });
            if empty {
                node.detach();
            }
        }
    }
}

fn handle_media(
    node: &NodeRef,
    el: &ElementData,
    base: &Url,
    queue: &mut Queue,
    embedded: &[String],
    embedded_used: &mut Vec<String>,
) {
    let src = el
        .attributes
        .borrow()
        .get("src")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let poster = el
        .attributes
        .borrow()
        .get("poster")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // 元の class は大きさ・配置に効くので残しつつ、g-media を足して前面に出す。
    // X のように再生用の透明な覆いを被せてくるサイトでも、こちらの controls が効く。
    let class = el.attributes.borrow().get("class").map(|s| s.to_string());
    clean_attributes(el);
    let class = match class {
        Some(c) if !c.trim().is_empty() => format!("{} g-media", c.trim()),
        _ => "g-media".to_string(),
    };
    set_attr(el, "class", &class);
    set_attr(el, "controls", "controls");
    set_attr(el, "playsinline", "playsinline");
    set_attr(el, "preload", "none");
    set_attr(el, "referrerpolicy", "no-referrer");
    let child_source = node.children().any(|c| {
        c.as_element()
            .map(|e| {
                let n = e.name.local.to_string().to_ascii_lowercase();
                n == "source" || n == "track"
            })
            .unwrap_or(false)
    });
    let resolved = src
        .as_deref()
        .and_then(|c| absolutize(base, c))
        .or_else(|| {
            // <source> に任せる形（src 属性を持たないのが正常）なら何もしない。
            if child_source {
                return None;
            }
            for cand in embedded {
                if embedded_used.iter().any(|u| u == cand) {
                    continue;
                }
                if let Ok(u) = Url::parse(cand) {
                    embedded_used.push(cand.clone());
                    return Some(u);
                }
            }
            None
        });
    match resolved {
        Some(u) => {
            qi(queue, u.to_string(), ResourceKind::Media, true);
            set_attr(el, "src", u.as_str());
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => remove_attr(el, "src"),
    }
    if let Some(u) = poster.as_deref().and_then(|c| absolutize(base, c)) {
        qi(queue, u.to_string(), ResourceKind::Image, true);
        set_attr(el, "poster", u.as_str());
        set_attr(el, "data-gyotaku-poster", u.as_str());
    }
}

fn handle_source(
    node: &NodeRef,
    el: &ElementData,
    base: &Url,
    queue: &mut Queue,
) {
    let parent = node
        .parent()
        .and_then(|p| {
            p.as_element()
                .map(|e| e.name.local.to_string().to_ascii_lowercase())
        })
        .unwrap_or_default();
    let in_picture = parent == "picture";
    let kind = if in_picture {
        ResourceKind::Image
    } else {
        ResourceKind::Media
    };
    let srcset_raw = el
        .attributes
        .borrow()
        .get("srcset")
        .map(|s| s.to_string())
        .unwrap_or_default();
    let srcset = if in_picture {
        srcset_absolute(base, &srcset_raw)
    } else {
        Vec::new()
    };
    let candidate = ["src", "data-src"]
        .iter()
        .find_map(|a| {
            el.attributes
                .borrow()
                .get(*a)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .and_then(|c| absolutize(base, &c))
        .or_else(|| srcset.first().map(|(u, _)| u.clone()));
    clean_attributes(el);
    if in_picture && !srcset.is_empty() {
        for (u, _) in &srcset {
            qi(queue, u.to_string(), kind, true);
        }
        let joined = join_srcset(&srcset);
        set_attr(el, "srcset", &joined);
        set_attr(el, "data-gyotaku-srcset", &joined);
        return;
    }
    match candidate {
        Some(u) => {
            qi(queue, u.to_string(), kind, true);
            if in_picture {
                set_attr(el, "srcset", u.as_str());
            } else {
                set_attr(el, "src", u.as_str());
            }
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => {
            if in_picture {
                node.detach();
            } else {
                remove_attr(el, "src");
            }
        }
    }
}

fn handle_track(
    node: &NodeRef,
    el: &ElementData,
    base: &Url,
    queue: &mut Queue,
) {
    let src = el
        .attributes
        .borrow()
        .get("src")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    clean_attributes(el);
    match src.as_deref().and_then(|c| absolutize(base, c)) {
        Some(u) => {
            qi(queue, u.to_string(), ResourceKind::Media, true);
            set_attr(el, "src", u.as_str());
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => node.detach(),
    }
}
fn handle_anchor(el: &ElementData, base: &Url, queue: &mut Queue) {
    let (href, preview) = {
        let attrs = el.attributes.borrow();
        let href = attrs
            .get("href")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let preview = attrs
            .get("src")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (href, preview)
    };
    clean_attributes(el);
    match href.as_deref().and_then(|c| absolutize(base, c)) {
        Some(u) => {
            set_attr(el, "href", u.as_str());
            set_attr(el, "rel", "noopener noreferrer nofollow");
            set_attr(el, "target", "_blank");
        }
        None => remove_attr(el, "href"),
    }
    // 一部のサイトはサムネイルの URL を a の src 属性に置き、中の img は src を持たない
    // まま置く（実測: ikioi-ranking.com の新着ライブ一覧。a.src が 236 件あるのに
    // img 964 件のうち 919 件が src 無し）。href だけ見ていると画像が丸ごと落ちるので、
    // src も素材として棚卸しし、後で子の img に配る。
    match preview.as_deref().and_then(|c| absolutize(base, c)) {
        Some(u) => {
            qi(queue, u.to_string(), ResourceKind::Image, true);
            set_attr(el, "data-gyotaku-src", u.as_str());
        }
        None => remove_attr(el, "src"),
    }
}

#[derive(Debug, Clone)]
pub struct CssRef {
    pub url: Url,
    /// CSS 文字列中での URL 本体のバイト範囲（引用符は含まない）
    pub start: usize,
    pub end: usize,
}

/// CSS 中の url(...) と引用符付き @import を列挙する。断片参照（#で始まるもの）と
/// 保存対象外のスキームは結果に含めない。
pub fn css_references(css: &str, base: &Url) -> Vec<CssRef> {
    let bytes = css.as_bytes();
    let mut out: Vec<CssRef> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' && starts_with_ci(&bytes[i..], b"@import") {
            if let Some((start, end)) = quoted_body(bytes, i + 7) {
                push_css_ref(css, base, start, end, &mut out);
            }
            i += 7;
            continue;
        }
        if (bytes[i] == b'u' || bytes[i] == b'U') && starts_with_ci(&bytes[i..], b"url(") {
            if let Some((start, end)) = url_body(bytes, i + 4) {
                push_css_ref(css, base, start, end, &mut out);
            }
            i += 4;
            continue;
        }
        i += 1;
    }
    out.sort_by_key(|r| r.start);
    out
}

/// refs の URL を保存済みの /r/{hash} へ置き換える。保存できなかったものは
/// 外部への読み込みを避けるため data:, にする。
pub fn rewrite_css(css: &str, refs: &[CssRef], saved: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(css.len() + 32);
    let mut cursor = 0usize;
    for r in refs {
        if r.start < cursor || r.end > css.len() || r.start >= r.end {
            continue;
        }
        out.push_str(&css[cursor..r.start]);
        match saved.get(r.url.as_str()) {
            Some(hash) => {
                out.push_str("/r/");
                out.push_str(hash);
            }
            None => out.push_str("data:,"),
        }
        cursor = r.end;
    }
    out.push_str(&css[cursor..]);
    out
}

fn push_css_ref(css: &str, base: &Url, start: usize, end: usize, out: &mut Vec<CssRef>) {
    if start >= end || end > css.len() {
        return;
    }
    let raw = css[start..end].trim();
    if raw.is_empty() || raw.starts_with('#') {
        return;
    }
    if let Some(url) = absolutize(base, raw) {
        out.push(CssRef { url, start, end });
    }
}

fn starts_with_ci(hay: &[u8], needle: &[u8]) -> bool {
    hay.len() >= needle.len() && hay[..needle.len()].eq_ignore_ascii_case(needle)
}

/// @import 直後の引用符付き URL 本体の範囲。url(...) 形式は url_body が拾う。
fn quoted_body(bytes: &[u8], mut j: usize) -> Option<(usize, usize)> {
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let quote = *bytes.get(j)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let start = j + 1;
    let mut k = start;
    while k < bytes.len() && bytes[k] != quote {
        k += 1;
    }
    if k >= bytes.len() {
        return None;
    }
    Some((start, k))
}

fn url_body(bytes: &[u8], mut j: usize) -> Option<(usize, usize)> {
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    let first = *bytes.get(j)?;
    if first == b'"' || first == b'\'' {
        return quoted_body(bytes, j);
    }
    let start = j;
    while j < bytes.len() && bytes[j] != b')' && !bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    if j == start {
        return None;
    }
    Some((start, j))
}
/// 消してはいけない data 属性。
///
/// `clean_attributes` は JS 用の目印を一掃するために data-* をまとめて捨てるが、
/// Bootstrap 5.3 以降の `data-bs-theme="dark"` のように **CSS が直接参照する**
/// ものまで消すと、色が変数の既定値（黒）へ戻って文字が読めなくなる。
/// `data-gy-pop` は取得のときに開いて控えたメニューの中身（HTML 文字列）で、
/// 配信時にだけ再生する。どれも値が CSS を選ぶか、配信側の自前スクリプトが
/// 読むだけで、頁のスクリプトは動かせない（CSP も script-src を塞いでいる）。
const KEPT_DATA_ATTRIBUTES: [&str; 25] = [
    "data-bs-theme",
    "data-theme",
    "data-color-mode",
    "data-color-scheme",
    "data-mode",
    "data-scheme",
    "data-gy-pop",
    // 取得のときに「外すと見た目が変わる」と判定した data 属性の名前一覧。
    // 中身を読んで該当属性だけ復元し、目印そのものは clean_attributes が落とす。
    "data-gy-keep",
    // 取得のときに控えたタブの中身（HTML 文字列）と、差し替え先の目印。
    "data-gy-tabhost",
    "data-gy-tabstore",
    "data-gy-tabstate",
    // 押すと中身が入れ替わる器そのものの目印と、各タブがどの状態かを示す札。
    "data-gy-tabpane",
    "data-gy-tab",
    // 大きな埋め込み枠を写し取って置き換えた静止画の目印。配信側で地図と誤認させないため残す。
    "data-gy-frame",
    // 凍結した埋め込み枠が YouTube だったときの動画 ID と、素材として保存した実動画の参照先。
    // 配信時にだけ、静止画を実動画へ戻す（頁のスクリプトは動かさない）。
    "data-gy-ytid",
    "data-gy-vsrc",
    // Radix 等の UI 部品は data-state（closed/open 等）で高さ・表示を切り替える。
    // これを落とすと閉じたはずのメニュー枠が展開したまま保存される。
    "data-state",
    // Headless UI v2 は開閉・選択状態を data-state ではなく個別の属性で表す。
    // 描画パスでは見た目判定で拾えるが、素の HTML で保存した頁では判定が
    // 働かないため、data-state と同様に常時残す（値は状態語のみ）。
    "data-open",
    "data-closed",
    "data-checked",
    "data-disabled",
    "data-selected",
    "data-highlighted",
    "data-active",
    // 取得のときに控えた要素のスクロール位置。配信側のスクリプトが読み戻して戻す。
    "data-gy-scroll",
];

/// この data 属性は配色の切り替えに使われるので残す、という判定。
pub fn keeps_data_attribute(name: &str) -> bool {
    // Vue のスコープ付き CSS は `data-v-<hash>` 属性を目印に規則を当てる。
    // 値は空で JS の目印にはならず、落とすと `.menu[data-v-…]{display:none}`
    // のような規則が外れて、閉じているはずのメニューが全部開いたまま保存される
    //（2026-12-23 vite.dev で実測。特に描画が間に合わず素の HTML で保存した
    // 頁では取得時の見た目判定が働かないため、常時残す）。
    if name.starts_with("data-v-") {
        return true;
    }
    KEPT_DATA_ATTRIBUTES.contains(&name)
}

fn clean_attributes(el: &ElementData) {
    // 取得のときに「外すと見た目が変わる」と判定された data 属性は
    // data-gy-keep に名前だけ控えてある。CSS の :checked や [data-...] の
    // ような状態依存の見た目を保存物でも再現するために、名前が載っている
    // ものだけは残す（値は元のまま）。目印自体は配信に要らないので落とす。
    let keep: Vec<String> = el
        .attributes
        .borrow()
        .get("data-gy-keep")
        .map(|v| {
            v.split_whitespace()
                .filter(|n| {
                    n.starts_with("data-")
                        && n.len() <= 64
                        && n.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
                .map(|n| n.to_string())
                .collect()
        })
        .unwrap_or_default();
    el.attributes.borrow_mut().map.retain(|k, _| {
        if !k.ns.to_string().is_empty() {
            return false;
        }
        let local = k.local.to_string().to_ascii_lowercase();
        if local.starts_with("on") {
            return false;
        }
        if local.starts_with("data-") {
            return keeps_data_attribute(&local) || keep.iter().any(|n| n == &local);
        }
        !matches!(
            local.as_str(),
            "integrity"
                | "nonce"
                | "ping"
                | "srcdoc"
                | "background"
                | "action"
                | "formaction"
                | "lowsrc"
                | "dynsrc"
                | "srcset"
                | "crossorigin"
                | "form"
                | "formmethod"
                | "formenctype"
                | "formtarget"
                | "formnovalidate"
        )
    });
}

/// 保持目印 data-gy-keep を最終段で落とす。マーカー除去を clean_attributes から
/// ここへ移したのは、要素へ clean が複数回当たると 1 回目の除去で 2 回目の
/// keep 判定が空になり保持すべき data 属性が落ちるため（冪等に保つ）。
pub fn strip_keep_markers(doc: &NodeRef) {
    let nodes: Vec<NodeRef> = doc.descendants().collect();
    for node in nodes {
        if let Some(el) = node.as_element() {
            el.attributes.borrow_mut().remove("data-gy-keep");
        }
    }
}

/// 抽出した動画を、本文の最初の video に 1 本だけ差し込む。
///
/// ここで入れる URL は実在しない仮のもの（media::seed_url）で、素材の実体は
/// 保存済みの blob 側が持っている。後段の apply_rewrites が data-gyotaku-src を
/// 見て /r/{hash} に置き換える。video が 1 つも無ければ false。
pub fn attach_media_seed(doc: &NodeRef, seed: &str) -> bool {
    let Ok(sel) = doc.select("video") else {
        return false;
    };
    for node in sel {
        set_attr(&node, "src", seed);
        set_attr(&node, "data-gyotaku-src", seed);
        // controls は付けない。YouTube のように自前の操作バーを持つサイトでは
        // ブラウザ標準の操作子と二重に重なるため、操作はビューア側の配線に任せる。
        set_attr(&node, "playsinline", "");
        set_attr(&node, "preload", "metadata");
        // 自前で差し込んだ動画だと分かる目印。外枠 CSS がこれを見て可視化する。
        set_attr(&node, "data-gyotaku-media", "");
        // 元のプレイヤーが「再生できません」を出している状態（YouTube の
        // [player-unavailable] など）は、中身を差し替えた時点で無効なので外す。
        // 残すとサイト側 CSS がプレイヤー一式を visibility:hidden にし、
        // 差し込んだ動画まで見えなくなる（実測: YouTube の watch 頁）。
        clear_unavailable_flag(node.as_node());
        return true;
    }
    false
}

/// 差し込んだ動画の祖先から「再生できません」の印を外す。
///
/// 印の名前はサイトごとに違うが、いずれも「プレイヤーは使えない」を表す属性で、
/// この属性があるとサイト自身の CSS が動画を隠す。中身を差し替えた以上、
/// その表示は嘘になるので消す。
fn clear_unavailable_flag(node: &NodeRef) {
    for ancestor in node.ancestors() {
        if let Some(el) = ancestor.as_element() {
            let has_flag = el.attributes.borrow().get("player-unavailable").is_some();
            if has_flag {
                remove_attr(el, "player-unavailable");
            }
        }
    }
}

fn set_attr(el: &ElementData, name: &str, value: &str) {
    el.attributes.borrow_mut().insert(name, value.to_string());
}

fn remove_attr(el: &ElementData, name: &str) {
    el.attributes.borrow_mut().remove(name);
}

/// 描画後に要素へ直接埋め込まれる画像（data: URI）か。
/// 取りに行く先が無いので素材化せず、そのまま残す。上限を超えるものは捨てる。
fn is_inline_image(raw: &str) -> bool {
    const MAX_INLINE: usize = 256 * 1024;
    raw.len() <= MAX_INLINE && raw.to_ascii_lowercase().starts_with("data:image/")
}

fn absolutize(base: &Url, raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('#') {
        return base.join(raw).ok();
    }
    let lower = raw.to_ascii_lowercase();
    for scheme in ["javascript:", "data:", "blob:", "vbscript:", "file:"] {
        if lower.starts_with(scheme) {
            return None;
        }
    }
    let u = base.join(raw).ok()?;
    match u.scheme() {
        "http" | "https" => Some(u),
        _ => None,
    }
}

pub fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

pub fn text_of(node: &NodeRef, depth: usize) -> String {
    if depth > 400 {
        return String::new();
    }
    let mut out = String::new();
    for child in node.children() {
        match child.data() {
            NodeData::Text(t) => {
                out.push_str(t.borrow().as_str());
                out.push(' ');
            }
            NodeData::Element(e) => {
                let name = e.name.local.to_string().to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    "script" | "style" | "noscript" | "template" | "svg" | "head"
                ) {
                    continue;
                }
                out.push_str(&text_of(&child, depth + 1));
            }
            _ => {}
        }
    }
    out
}

pub fn extract_text(doc: &NodeRef) -> String {
    let raw = if let Ok(body) = doc.select_first("body") {
        text_of(body.as_node(), 0)
    } else {
        text_of(doc, 0)
    };
    let mut out = String::new();
    for line in raw.lines() {
        let line = collapse_ws(line);
        if line.is_empty() {
            if !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    util::truncate_chars(out.trim(), 400_000)
}

pub fn to_markdown(doc: &NodeRef, title: &str, url: &str) -> String {
    let mut out = String::new();
    out.push_str("# ");
    out.push_str(title);
    out.push_str("\n\n- Source: ");
    out.push_str(url);
    out.push_str("\n\n");
    let body = doc
        .select_first("body")
        .ok()
        .map(|b| b.as_node().clone())
        .unwrap_or_else(|| doc.clone());
    md_blocks(&body, &mut out, 0);
    util::truncate_chars(out.trim(), 600_000)
}

fn md_blocks(node: &NodeRef, out: &mut String, depth: usize) {
    if depth > 200 || out.len() > 600_000 {
        return;
    }
    for child in node.children() {
        let Some(el) = child.as_element() else {
            continue;
        };
        let name = el.name.local.to_string().to_ascii_lowercase();
        match name.as_str() {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = name[1..].parse::<usize>().unwrap_or(1).min(6);
                let t = collapse_ws(&md_inline(&child, 0));
                if !t.is_empty() {
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                    out.push_str(&t);
                    out.push_str("\n\n");
                }
            }
            "p" => {
                let t = md_inline(&child, 0);
                let t = t.trim();
                if !t.is_empty() {
                    out.push_str(t);
                    out.push_str("\n\n");
                }
            }
            "li" => {
                let t = collapse_ws(&md_inline(&child, 0));
                if !t.is_empty() {
                    out.push_str("- ");
                    out.push_str(&t);
                    out.push('\n');
                }
            }
            "pre" => {
                out.push_str("\u{60}\u{60}\u{60}\n");
                out.push_str(text_of(&child, 0).trim());
                out.push_str("\n\u{60}\u{60}\u{60}\n\n");
            }
            "blockquote" => {
                let t = collapse_ws(&md_inline(&child, 0));
                if !t.is_empty() {
                    out.push_str("> ");
                    out.push_str(&t);
                    out.push_str("\n\n");
                }
            }
            "script" | "style" | "noscript" | "template" | "svg" | "nav" | "footer" => {}
            _ => md_blocks(&child, out, depth + 1),
        }
    }
}

fn md_inline(node: &NodeRef, depth: usize) -> String {
    if depth > 200 {
        return String::new();
    }
    let mut out = String::new();
    for child in node.children() {
        if let Some(t) = child.as_text() {
            out.push_str(t.borrow().as_str());
            continue;
        }
        let Some(el) = child.as_element() else {
            continue;
        };
        let name = el.name.local.to_string().to_ascii_lowercase();
        match name.as_str() {
            "a" => {
                let href = el
                    .attributes
                    .borrow()
                    .get("href")
                    .map(|s| s.to_string());
                let inner = collapse_ws(&md_inline(&child, depth + 1));
                if !inner.is_empty() {
                    match href {
                        Some(h) => {
                            out.push('[');
                            out.push_str(&inner);
                            out.push_str("](");
                            out.push_str(&h);
                            out.push(')');
                        }
                        None => out.push_str(&inner),
                    }
                }
            }
            "img" => {
                let a = el.attributes.borrow();
                let alt = a.get("alt").unwrap_or("");
                let src = a.get("src").unwrap_or("");
                if !src.is_empty() {
                    out.push('!');
                    out.push('[');
                    out.push_str(alt);
                    out.push_str("](");
                    out.push_str(src);
                    out.push(')');
                }
            }
            "br" => out.push('\n'),
            "strong" | "b" => {
                let inner = collapse_ws(&md_inline(&child, depth + 1));
                if !inner.is_empty() {
                    out.push_str("**");
                    out.push_str(&inner);
                    out.push_str("**");
                }
            }
            "em" | "i" => {
                let inner = collapse_ws(&md_inline(&child, depth + 1));
                if !inner.is_empty() {
                    out.push('*');
                    out.push_str(&inner);
                    out.push('*');
                }
            }
            "code" => {
                let inner = collapse_ws(&md_inline(&child, depth + 1));
                if !inner.is_empty() {
                    out.push('\u{60}');
                    out.push_str(&inner);
                    out.push('\u{60}');
                }
            }
            "script" | "style" | "noscript" | "template" | "svg" => {}
            _ => out.push_str(&md_inline(&child, depth + 1)),
        }
    }
    out
}

// ---- CSS のスコープ化 ---------------------------------------------------
// 魚拓した CSS は html/body/:root に書かれることが多いため、そのまま貼ると
// 魚拓ページ自身の外枠 (header/meta/footer) まで上書きしてしまう。
// すべての規則を .g-page 配下へ閉じ込める。

/// CSS を scope セレクタ配下に閉じ込めた CSS を返す。
/// CSS の `\\` エスケープ1つ分を読み飛ばし、次の文字境界を返す。
///
/// `\\` はセレクタ中でも次の1文字をエスケープするので、引用符の外でも尊重する必要がある。
/// たとえば Tailwind の任意プロパティ `.\\[font-feature-settings\\:\\'ss01\\'\\]` では
/// `\\'` を「文字列の開始」と誤認してしまい、以降の CSS 全体がスコープされず素通しになる
/// （実測: X の styles.css では 63.9% が未スコープになり、`.sm\\:block` が外枠に漏れて
///  魚拓の中身が崩れた）。
fn skip_escape(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    if j >= bytes.len() {
        return j;
    }
    j += 1;
    while j < bytes.len() && (bytes[j] & 0xC0) == 0x80 {
        j += 1;
    }
    j
}

pub fn scope_css(css: &str, scope: &str) -> String {
    scope_css_with_classes(css, scope, &[])
}

/// 魚拓側ラッパーが引き継いだ html/body のクラスを考慮してスコープ化する。
///
/// `scope_css` は `.srp{...}` を `.g-page .srp{...}`（子孫）へ書き換えるが、
/// 配信時のラッパーは `<div class="g-page srp">` のように body のクラスを
/// **自分自身**に持つため、子孫セレクタでは当たらない。body に付いていた
/// クラス向けの宣言（`container-type`/`container-name` など）がこれで落ち、
/// Google 検索のグリッドが段数を切り替えられず本文と右パネルが重なる。
/// ここでは `classes` に載っているクラスだけ「自己形」（`.g-page.srp`）も併記する。
pub fn scope_css_with_classes(css: &str, scope: &str, classes: &[String]) -> String {
    let mut out = String::with_capacity(css.len() + css.len() / 4);
    scope_block(css, scope, classes, &mut out);
    out
}

fn scope_block(css: &str, scope: &str, classes: &[String], out: &mut String) {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            out.push(bytes[i] as char);
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&css[start..i]);
            continue;
        }
        let start = i;
        let mut quote: Option<u8> = None;
        let mut paren = 0i32;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == b'\\' {
                    i = skip_escape(bytes, i);
                    continue;
                }
                if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            // 引用符の外の `\\` も次の1文字をエスケープする（`.\\[a\\:\\'b\\'\\]` 等）。
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            match c {
                b'"' | b'\'' => quote = Some(c),
                b'(' => paren += 1,
                b')' => paren = (paren - 1).max(0),
                b'{' | b';' if paren == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i >= bytes.len() {
            out.push_str(&css[start..]);
            break;
        }
        let prelude = &css[start..i];
        if bytes[i] == b';' {
            out.push_str(prelude);
            out.push(';');
            i += 1;
            continue;
        }
        let Some(inner_end) = block_end(bytes, i + 1) else {
            out.push_str(&css[start..]);
            break;
        };
        let inner = &css[i + 1..inner_end];
        let trimmed = prelude.trim();
        if trimmed.starts_with('@') {
            let at = at_name(trimmed);
            // 魚拓は「取得した時点の見た目」を固定して残すものなので、閲覧者の OS 設定で
            // 配色が変わる prefers-color-scheme は落としてライト固定にする。
            // これが無いと、ダーク設定の人が見たときに元サイトのダーク用 CSS だけが
            // 効いて、地の色だけ黒くなり文字が読めなくなる（X で実測）。
            // dark だけを条件にしたブロックは丸ごと捨て、light を含むものは
            // メディア条件を外して中身だけ残す（＝常にライトの見た目）。
            if at == "@media" {
                // 先頭の "@media" 語は条件ではないので外してから渡す（残すと
                // "@media @media ..." のように二重になって壊れる）。
                let conds = trimmed[at.len()..].trim_start();
                if let Some((schemes, rest)) = strip_color_scheme(conds) {
                    let has_light = schemes.iter().any(|v| v == "light");
                    let has_dark = schemes.iter().any(|v| v == "dark");
                    // dark 専用のブロックは捨てる（ライト固定なので決して当たらない）。
                    if has_dark && !has_light {
                        i = inner_end + 1;
                        continue;
                    }
                    // light 専用なら、色の条件だけ外して中身を常時適用にする。
                    // 幅などの他の条件が残っていれば、それはそのまま活かす。
                    if has_light && !has_dark {
                        if rest.is_empty() {
                            scope_block(inner, scope, classes, out);
                        } else {
                            out.push_str("@media ");
                            out.push_str(&rest);
                            out.push('{');
                            scope_block(inner, scope, classes, out);
                            out.push('}');
                        }
                        i = inner_end + 1;
                        continue;
                    }
                }
            }
            let nested = matches!(
                at.as_str(),
                "@media" | "@supports" | "@container" | "@layer" | "@document" | "@scope"
            );
            out.push_str(prelude);
            out.push('{');
            if nested {
                scope_block(inner, scope, classes, out);
            } else {
                out.push_str(inner);
            }
            out.push('}');
        } else if trimmed.is_empty() {
            out.push_str(prelude);
            out.push('{');
            out.push_str(inner);
            out.push('}');
        } else {
            let scoped = scope_selectors(trimmed, scope, classes);
            out.push_str(&scoped);
            out.push('{');
            if targets_scope(&scoped, scope) {
                out.push_str(&strip_page_hiding(inner));
            } else {
                out.push_str(inner);
            }
            out.push('}');
        }
        i = inner_end + 1;
    }
}

/// 保存済みの CSS から prefers-color-scheme 依存の規則だけを取り除く（スコープは付けない）。
///
/// 魚拓は取得した時点の見た目を固定して残すものなので、閲覧者の OS 設定で配色が
/// 変わる規則は残さない。scope_css を通していない古い保存物を配信時に補正するために使う。
pub fn strip_color_scheme_media(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    strip_scheme_block(css, &mut out);
    out
}

fn strip_scheme_block(css: &str, out: &mut String) {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        let mut quote: Option<u8> = None;
        let mut paren = 0i32;
        while i < bytes.len() {
            let c = bytes[i];
            if let Some(q) = quote {
                if c == b'\\' {
                    i = skip_escape(bytes, i);
                    continue;
                }
                if c == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            match c {
                b'"' | b'\'' => quote = Some(c),
                b'(' => paren += 1,
                b')' => paren = (paren - 1).max(0),
                b'{' | b';' if paren == 0 => break,
                _ => {}
            }
            i += 1;
        }
        if i >= bytes.len() {
            out.push_str(&css[start..]);
            break;
        }
        let prelude = &css[start..i];
        if bytes[i] == b';' {
            out.push_str(prelude);
            out.push(';');
            i += 1;
            continue;
        }
        let Some(inner_end) = block_end(bytes, i + 1) else {
            out.push_str(&css[start..]);
            break;
        };
        let inner = &css[i + 1..inner_end];
        let trimmed = prelude.trim();
        let at = if trimmed.starts_with('@') { at_name(trimmed) } else { String::new() };
        if at == "@media" {
            let conds = trimmed[at.len()..].trim_start();
            if let Some((schemes, rest)) = strip_color_scheme(conds) {
                let has_light = schemes.iter().any(|v| v == "light");
                let has_dark = schemes.iter().any(|v| v == "dark");
                if has_dark && !has_light {
                    i = inner_end + 1;
                    continue;
                }
                if has_light && !has_dark {
                    if rest.is_empty() {
                        strip_scheme_block(inner, out);
                    } else {
                        out.push_str("@media ");
                        out.push_str(&rest);
                        out.push('{');
                        strip_scheme_block(inner, out);
                        out.push('}');
                    }
                    i = inner_end + 1;
                    continue;
                }
            }
        }
        let nested = matches!(at.as_str(), "@media" | "@supports" | "@layer" | "@container" | "@document" | "@scope");
        out.push_str(prelude);
        out.push('{');
        if nested {
            strip_scheme_block(inner, out);
        } else {
            out.push_str(inner);
        }
        out.push('}');
        i = inner_end + 1;
    }
}
fn block_end(bytes: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'{' => depth += 1,
            b'}' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// @media の条件から prefers-color-scheme の指定だけを取り除く。
///
/// 戻り値は (取り出した値の一覧, 残った条件)。prefers-color-scheme が無ければ None。
/// 値は light / dark などの語で、and / or / not は条件の区切りとして扱う。
/// 例: `@media (prefers-color-scheme:dark)` -> (["dark"], "")
///     `@media screen and (prefers-color-scheme:light)` -> (["light"], "screen")
///     `@media (width >= 512px) and (prefers-color-scheme:dark)` -> (["dark"], "(width >= 512px)")
fn strip_color_scheme(prelude: &str) -> Option<(Vec<String>, String)> {
    let lower = prelude.to_ascii_lowercase();
    const KEY: &str = "prefers-color-scheme";
    let mut values: Vec<String> = Vec::new();
    let mut rest = String::new();
    let mut cursor = 0usize;
    let mut found = false;
    while let Some(rel) = lower[cursor..].find(KEY) {
        found = true;
        let at = cursor + rel;
        // 条件のかたまり ( ... ) の開始位置まで戻る（無ければキーの直前から）。
        let open = lower[..at].rfind('(').unwrap_or(at);
        let close = match lower[at..].find(')') {
            Some(off) => at + off,
            None => prelude.len(),
        };
        // キーの後ろの : 以降を値として拾う。
        let after = &lower[at + KEY.len()..close.min(lower.len())];
        if let Some(colon) = after.find(':') {
            for word in after[colon + 1..].split(|c: char| !c.is_ascii_alphanumeric()) {
                if (word == "light" || word == "dark") && !values.iter().any(|v| v == word) {
                    values.push(word.to_string());
                }
            }
        }
        rest.push_str(&prelude[cursor..open]);
        cursor = (close + 1).min(prelude.len());
        // 続きの条件（and / or）は残す側に寄せる。
        let tail = &lower[cursor..];
        let skip = tail.len() - tail.trim_start().len();
        cursor += skip;
        if tail[skip..].starts_with("and ") {
            cursor += 4;
        } else if tail[skip..].starts_with("or ") {
            cursor += 3;
        }
    }
    if !found {
        return None;
    }
    rest.push_str(&prelude[cursor..]);
    let mut words: Vec<&str> = rest.split_whitespace().collect();
    // 色条件を抜いた跡に and / or だけが残ることがある（例:
    // "screen and (prefers-color-scheme:light)" は "screen and" になる）。
    // 末尾に残ると "@media screen and{...}" という壊れた条件になるので落とす。
    while matches!(words.last(), Some(&"and") | Some(&"or")) {
        words.pop();
    }
    let rest = words.join(" ");
    Some((values, rest))
}

fn at_name(prelude: &str) -> String {
    prelude
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// スコープ要素そのものを対象にした規則か（選択子リストに scope が直接含まれるか）。
fn targets_scope(selector: &str, scope: &str) -> bool {
    let bytes = selector.as_bytes();
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            b',' if depth == 0 => {
                parts.push(&selector[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&selector[start..]);
    parts.iter().any(|p| {
        let p = p.trim();
        if p.eq_ignore_ascii_case(scope) {
            return true;
        }
        // .g-page.layout-3-r のような修飾付きラッパーも、元の body 規則の名残として扱う。
        match p.strip_prefix(scope) {
            Some(rest) => rest.starts_with(['.', '#', ':', '[']),
            None => false,
        }
    })
}

/// body 相当の規則から「ページ全体を隠す」宣言だけを落とす。
/// display:none 型の FOUC 対策は、スクリプトを実行しない魚拓では永久に非表示になるため。
fn strip_page_hiding(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut decls: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b';' if paren == 0 => {
                decls.push(&inner[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    decls.push(&inner[start..]);
    let kept: Vec<&str> = decls
        .into_iter()
        .map(|d| d.trim())
        .filter(|d| !d.is_empty() && !is_hiding_decl(d))
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(inner.len());
    for (n, d) in kept.iter().enumerate() {
        if n > 0 {
            out.push(';');
        }
        out.push_str(d);
    }
    out.push(';');
    out
}

fn is_hiding_decl(decl: &str) -> bool {
    let Some((name, value)) = decl.split_once(':') else {
        return false;
    };
    let lower = value.to_ascii_lowercase();
    let value = lower.trim().trim_end_matches("!important").trim();
    match name.trim().to_ascii_lowercase().as_str() {
        "display" => value == "none",
        "visibility" => value == "hidden",
        "opacity" => value == "0" || value == "0.0" || value == "0%",
        _ => false,
    }
}

fn scope_selectors(prelude: &str, scope: &str, classes: &[String]) -> String {
    let bytes = prelude.as_bytes();
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        // 引用符の外の `\\` も次の1文字をエスケープする。`.sm\\:block` を `:` で
        // 疑似クラスと誤認しないため、また `\\,` をセレクタ区切りと誤認しないため。
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            b',' if depth == 0 => {
                parts.push(scope_selector(&prelude[start..i], scope, classes));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(scope_selector(&prelude[start..], scope, classes));
    // html,body{...} のように複数のルートが同じ scope に縮退するので重複を落とす
    let mut uniq: Vec<String> = Vec::with_capacity(parts.len());
    for p in parts {
        if !uniq.iter().any(|q| *q == p) {
            uniq.push(p);
        }
    }
    uniq.join(", ")
}

fn scope_selector(sel: &str, scope: &str, classes: &[String]) -> String {
    let mut rest = sel.trim().to_string();
    if rest.is_empty() {
        return scope.to_string();
    }
    // body.layout-3-r のような修飾クラスは「魚拓側ラッパーが元の body クラスを引き継ぐ」
    // 前提で残す。落とすと同じサイトの別レイアウト用規則が全部マッチして崩れる。
    let mut prefix = String::from(scope);
    let mut replaced = false;
    // ルート要素の直後の結合子は落とさない。`body>div` の `>` を子孫に落とすと
    // マッチ範囲が広がり、Spotify の `body>div:not([id],[class]){display:none}`
    // （body 直下の空 div だけを隠す規則）が本文の器まで隠してしまう（sweep3 実測）。
    let mut joiner = " ";
    loop {
        if rest.is_empty() {
            break;
        }
        // 関数形のルート指定（`:where(:root,:host)`・`:host(.dark)` 等）は、素の
        // `:root` と等価な形へ直してから通常のルート処理に乗せる。子孫形
        // （`.g-page :where(:root,:host)`）のままだとラッパーの内側に html 要素が
        // 要る形になって永遠にマッチせず、テーマ変数が全滅する（ニコニコ動画の
        // Panda CSS で実測: プレイヤーの aspect-ratio が消えて高さ 0 に潰れた）。
        if let Some(rewritten) = rewrite_functional_root(&rest) {
            rest = rewritten;
            continue;
        }
        let lower = rest.to_ascii_lowercase();
        let mut cut: Option<usize> = None;
        for root in ["html", "body", ":root", ":host"] {
            if let Some(tail) = lower.strip_prefix(root) {
                let boundary = tail.is_empty()
                    || tail.starts_with(|c: char| c.is_ascii_whitespace())
                    || matches!(
                        tail.as_bytes()[0],
                        b'>' | b'+' | b'~' | b'.' | b'#' | b'[' | b':'
                    );
                if boundary {
                    cut = Some(root.len());
                    break;
                }
            }
        }
        let Some(n) = cut else { break };
        let (qual, tail) = split_compound(&rest[n..]);
        prefix.push_str(&qual);
        let mut next = tail.trim_start().to_string();
        if let Some(c) = next.chars().next() {
            if matches!(c, '>' | '+' | '~') {
                joiner = match c {
                    '>' => " > ",
                    '+' => " + ",
                    _ => " ~ ",
                };
                next = next[c.len_utf8()..].trim_start().to_string();
            }
        }
        replaced = true;
        rest = next;
    }
    if !replaced {
        if rest == "*" {
            return format!("{scope}, {scope} *");
        }
        if rest.starts_with(scope) {
            return rest;
        }
        // `.srp{container-type:inline-size}` のようなクラスだけの先頭コンパウンドは、
        // ラッパーが同じクラスを持っていればそちらにも当てる（自己形）。これが無いと
        // body に付いていた宣言がラッパーで失われ、container クエリが全部不発になる。
        if let Some(self_form) = self_form_selector(&rest, scope, classes) {
            return format!("{self_form}, {scope} {rest}");
        }
        return format!("{scope} {rest}");
    }
    if rest.is_empty() {
        prefix
    } else {
        format!("{prefix}{joiner}{rest}")
    }
}

/// 先頭コンパウンドがクラスだけで、そのクラスをラッパー自身が持つ場合の「自己形」を返す。
/// `.srp .x` → `.g-page.srp .x`。`classes` に無いクラスは対象外（巨大 CSS で
/// セレクタが倍増するのを防ぐ）。
fn self_form_selector(sel: &str, scope: &str, classes: &[String]) -> Option<String> {
    // 属性だけで始まる先頭コンパウンド `[data-bui-theme=light]{...}` は、元の
    // html 要素自身への宣言だった。これを子孫形だけにするとラッパー配下のどの
    // 要素にも属性が無くて永遠にマッチせず、CSS 変数が未定義のまま残る（booking
    // の --bui_font_* で実測・アイコンが巨大化した）。data-* だけを自己形にも
    // 当てる: ラッパーがその属性を持つ時だけマッチするので、内側向けの規則では
    // 無害で、html/body の属性をラッパーへ移した頁でのみ効く。
    if sel.starts_with('[') {
        let (compound, tail) = split_compound(sel);
        let mut found = false;
        let mut rest = compound.as_str();
        while let Some(open) = rest.find('[') {
            let inner = &rest[open + 1..];
            let name_end = inner
                .find(|c: char| c.is_whitespace() || matches!(c, '=' | '~' | '|' | '^' | '$' | '*' | ']'))
                .unwrap_or(inner.len());
            let name = inner[..name_end].trim().to_ascii_lowercase();
            if !name.starts_with("data-") || name.len() <= 5 {
                return None;
            }
            found = true;
            rest = match inner.find(']') {
                Some(close) => &inner[close + 1..],
                None => return None,
            };
        }
        if !found {
            return None;
        }
        return Some(format!("{scope}{compound}{tail}"));
    }
    if !sel.starts_with('.') {
        return None;
    }
    let (compound, tail) = split_compound(sel);
    // 擬似クラスより前だけをクラス名として見る（.foo:hover → .foo）
    let head = compound.split(':').next().unwrap_or("");
    let mut found = false;
    for token in head.split('.') {
        if token.is_empty() {
            continue;
        }
        if !classes.iter().any(|c| c == token) {
            return None;
        }
        found = true;
    }
    if !found {
        return None;
    }
    Some(format!("{scope}{compound}{tail}"))
}

/// 先頭のコンパウンド選択子（クラス・属性・擬似を含む）と残りへ分割する。
fn split_compound(s: &str) -> (String, String) {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'+' | b'~' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    (s[..i].to_string(), s[i..].to_string())
}

/// 関数形のルート指定を、素の `:root` と等価な形へ書き換える。
///
/// - `:where(:root,:host)` / `:is(:root)` / `:matches(...)`: 引数が全部ルート
///   （html / body / :root / :host）だけなら、それ全体がルート要素そのもの。
/// - `:host(.dark)`: ホストへの修飾は `:root` の直後に移す（`:root.dark`）。
///
/// 対象でない形（引数に通常のセレクタが混ざる等）は None を返し、呼び出し側は
/// 従来どおり子孫形にする。
fn rewrite_functional_root(rest: &str) -> Option<String> {
    let lower = rest.to_ascii_lowercase();
    for name in [":where(", ":is(", ":matches("] {
        if lower.starts_with(name) {
            let open = name.len() - 1;
            let close = matching_paren(rest, open)?;
            let inner = &rest[open + 1..close];
            let all_roots = split_top_commas(inner).iter().all(|arg| {
                matches!(
                    arg.trim().to_ascii_lowercase().as_str(),
                    "html" | "body" | ":root" | ":host"
                )
            });
            if !all_roots {
                return None;
            }
            return Some(format!(":root{}", &rest[close + 1..]));
        }
    }
    if lower.starts_with(":host(") {
        let close = matching_paren(rest, 5)?;
        let inner = rest[6..close].trim();
        return Some(format!(":root{}{}", inner, &rest[close + 1..]));
    }
    None
}

/// `s[open]` の `(` に対応する `)` の位置を返す（エスケープ・引用符を考慮）。
fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// 括弧の深さ 0 にあるカンマで割る（`:where(a, b)` の引数分割用）。
fn split_top_commas(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i = skip_escape(bytes, i);
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' {
            i = skip_escape(bytes, i);
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            b',' if depth == 0 => {
                parts.push(s[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(s[start..].to_string());
    parts
}

#[cfg(test)]
mod tests {
    use super::keeps_data_attribute;
    use super::scope_css;

    #[test]
    fn round2_headless_ui_state_attributes_survive() {
        // 第2ラウンド再現テスト（2026-12-24）: Headless UI v2 は開閉・選択の
        // 状態を data-open / data-checked 等の属性で持ち、Tailwind の
        // data-[...] バリアントがその属性セレクタで見た目を決める。
        // 描画パスでは STATE_ATTR_JS が拾うが、素の HTML で保存された頁では
        // 常時保持リストに無いと落ちて、閉じたパネルが開いたまま保存される
        //（Radix の data-state を常時保持にしたのと同じ理由）。
        for name in [
            "data-open",
            "data-closed",
            "data-checked",
            "data-disabled",
            "data-selected",
            "data-highlighted",
            "data-active",
        ] {
            assert!(keeps_data_attribute(name), "{name} は常時保持する");
        }
    }

    #[test]
    fn functional_roots_collapse_to_scope() {
        // Panda CSS のテーマ変数は `:where(:root,:host)` に定義される。
        // 子孫形にすると変数が全滅するので、ラッパー自身へ畳む。
        assert_eq!(
            scope_css(":where(:root,:host){--a: 1}", ".g-page"),
            ".g-page{--a: 1;}"
        );
        assert_eq!(scope_css(":host{--a: 1}", ".g-page"), ".g-page{--a: 1;}");
        assert_eq!(
            scope_css(":host(.dark){--a: 1}", ".g-page"),
            ".g-page.dark{--a: 1;}"
        );
        assert_eq!(scope_css(":root{--a: 1}", ".g-page"), ".g-page{--a: 1;}");
        // Tailwind v4 型のカンマ並び（:root と :host が別セレクタ）
        assert_eq!(
            scope_css(":root, :host{--a: 1}", ".g-page"),
            ".g-page{--a: 1;}"
        );
    }

    #[test]
    fn wrapper_body_classes_get_self_form() {
        // 第15ラウンド（The Verge）: テーマ変数が body のクラス配下で定義される頁。
        // ラッパー自身がそのクラスを引き継ぐので、自己形が無いと変数が全滅する。
        let classes = vec!["_theme".to_string()];
        assert_eq!(
            super::scope_css_with_classes("._theme{--a: 1}", ".g-page", &classes),
            ".g-page._theme, .g-page ._theme{--a: 1;}"
        );
        // ラッパーが持たないクラスは自己形を作らない（セレクタ倍増の抑制）。
        assert_eq!(
            super::scope_css_with_classes(".other{--a: 1}", ".g-page", &classes),
            ".g-page .other{--a: 1}"
        );
        // 子孫セレクタでも先頭コンパウンドが body クラスなら自己形を併記する。
        assert_eq!(
            super::scope_css_with_classes("._theme .x{color: red}", ".g-page", &classes),
            ".g-page._theme .x, .g-page ._theme .x{color: red;}"
        );
    }

    #[test]
    fn non_root_selectors_stay_descendant() {
        assert_eq!(
            scope_css(":where(.a,.b){color: red}", ".g-page"),
            ".g-page :where(.a,.b){color: red}"
        );
        assert_eq!(scope_css(".a{color: red}", ".g-page"), ".g-page .a{color: red}");
    }
}
