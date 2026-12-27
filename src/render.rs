//! レンダーモード: JS を実行した後の DOM を得る。
//!
//! JS で組み立てられる UI（SPA、X のタイムライン等）は、素の HTML を魚拓にすると
//! 中身が空の殻になる。ここではヘッドレス Chrome を一度起動し、描画が済んだ DOM を
//! 標準出力から受け取る。CDP を持たないので追加依存は無く、プロセスの寿命も短い。
//!
//! 速度について: X のポストで実測 5.1〜6.2 秒（--virtual-time-budget=12000）。
//! 素の取得が 0.2 秒程度なので、レンダーモードは明確に重い。よって既定は auto
//! （JS 依存と判定できた時だけ発動）にしてある。
//!
//! 予算は 2 段構え。まず既定予算で描き、結果が「まだ殻のまま」なら一度だけ
//! 大きい予算で描き直す。予算を常に大きくすると、遅いサイト（ikioi-ranking.com は
//! 実測 +7.1 秒）を毎回待たせることになるため、必要な時だけ払う。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::{bail, Result};

/// 既定の描画待ち（仮想時間ミリ秒）。
///
/// X のポストは 4000 と 2000 で品質差が無かったが、遅れて差し込まれる UI を持つ
/// サイトでは足りない（実測: ikioi-ranking.com は 4000 だと上部のタグ列が出ず、
/// 12000 で出た）。仮想時間は実時間と別物で、4000 と 12000 の実測はどちらも
/// 3.4〜3.7 秒だった（待ちの大半が通信なので、予算を増やしても遅くならない）。
pub const DEFAULT_BUDGET_MS: u32 = 12000;
/// 1 回目で殻のままだった時の追い予算。
///
/// 実測（YouTube の watch ページ、`ytd-watch-flexy` が出たかで判定）:
/// 12000 は 0/1、30000 は 1/3（実時間 3.0〜5.6 秒）、60000 は 3/3
/// （実時間 7.6〜16.4 秒）。30000 では取りこぼすので 60000 を採る。
/// 殻のときだけ払うので、通常のサイトはこの予算を払わない。
pub const DEEP_BUDGET_MS: u32 = 60000;
/// 偽装する UA。既定の HeadlessChrome UA だと X は 403 を返す（実測）。
pub const UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Safari/537.36";

const MODE_OFF: u8 = 0;
const MODE_AUTO: u8 = 1;
const MODE_ALWAYS: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(MODE_AUTO);

/// CLI の --render を受け取る。auto|off|always 以外は auto。
pub fn set_mode(spec: &str) {
    let mode = match spec.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "never" => MODE_OFF,
        "always" | "on" | "force" => MODE_ALWAYS,
        _ => MODE_AUTO,
    };
    MODE.store(mode, Ordering::Relaxed);
}

pub fn mode_label() -> &'static str {
    match MODE.load(Ordering::Relaxed) {
        MODE_OFF => "off",
        MODE_ALWAYS => "always",
        _ => "auto",
    }
}

/// レンダーに使う Chrome の実体。WEBFOSSIL_CHROME が最優先。
pub fn chrome_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("WEBFOSSIL_CHROME") {
        let p = p.trim().to_string();
        if !p.is_empty() {
            let pb = PathBuf::from(&p);
            if pb.is_file() {
                return Some(pb);
            }
        }
    }
    const CANDIDATES: [&str; 6] = [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/opt/google/chrome/chrome",
        "/snap/bin/chromium",
    ];
    for c in CANDIDATES {
        let pb = PathBuf::from(c);
        if pb.is_file() {
            return Some(pb);
        }
    }
    None
}

/// 素の HTML だけでは中身が組み上がらない（＝JS 描画前提の）ページかどうか。
///
/// 判定は「見出し級のテキストが極端に少ない」＋「典型マーカーがある」の組み合わせ。
/// 片方だけだと、文章が短いだけの静的ページや、たまたま id="root" を持つページで
/// 無駄に 6 秒かけることになる。
pub fn looks_script_driven(html: &str) -> bool {
    const MARKERS: [&str; 12] = [
        "react-root",
        "__NEXT_DATA__",
        "__NUXT__",
        "id=\"root\"",
        "id='root'",
        "id=\"app\"",
        "id=\"__next\"",
        "ng-version",
        "data-reactroot",
        "enable JavaScript",
        "js-app",
        "window.__INITIAL_STATE__",
    ];
    let lower = html.to_ascii_lowercase();
    let marker = MARKERS.iter().any(|m| lower.contains(&m.to_ascii_lowercase()));
    let text_len = visible_text_chars(html);
    if text_len < 200 {
        return true;
    }
    // 旧式の頁はヘッダーや地図などの構造節を document.write で注入する。
    // 素の HTML は本文が厚くても <header> を持たず、描かずに保存すると
    // その節ごと欠ける（実測: じゃらんトップ。素HTMLに wrapper / ヘッダー /
    // 地図の器が無く、document.write が11件）。マーカーには寄せず、
    // 「write で組み立てるのに header 要素が無い」形で拾う。
    if lower.contains("document.write") && !lower.contains("<header") && element_count(html) >= 60 {
        return true;
    }
    marker && text_len < 1200
}

/// JS スライダー（bxSlider / slick / swiper 等）の初期化で組み上がる頁かどうか。
///
/// 素の HTML にはスライドの器だけがあり、実測の高さや複製スライドは JS の
/// 初期化が作る。描かずに保存すると高さ 0 で潰れ、直後の本文が上に重なる
/// （実測: entry.uuum.jp、bxSlider のヒーロー）。マーカーは各ライブラリの
/// クラス名・初期化関数の綴りで、サイト名には寄せない。
pub fn has_js_slider(html: &str) -> bool {
    const MARKERS: [&str; 8] = [
        "bxslider",
        "bx-wrapper",
        "slick-",
        "swiper-",
        "owl-carousel",
        "splide",
        "flickity",
        "glide__",
    ];
    let lower = html.to_ascii_lowercase();
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Web Components（shadow DOM を持つカスタム要素）が頁の見た目を担うかどうか。
///
/// SSR 済みで本文テキストが厚い頁は [`looks_script_driven`] をすり抜けるが、
/// カスタム要素の実体（ボタンの中身やアイコンの SVG）は shadow DOM の中に
/// しか無く、素の HTML には器だけが残る。描かずに保存すると要素が 0x0 に
/// 潰れて本文の部品が消える（実測: shoelace.style。sl-button / sl-icon が
/// 無サイズ化し、shadow 内の SVG が全欠落。第5ラウンド）。
/// 宣言的 shadow DOM（template の shadowrootmode）がある頁は素の HTML の
/// ままでもブラウザが組み立てるので対象外。定義スクリプトが無い頁の
/// ハイフン要素はただの未知要素なので対象にしない。部品の種類が 1 つだけの
/// 頁（時刻表示だけ等）は、描く利益より 6 秒の対価が重いので対象にしない。
pub fn has_shadow_components(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if lower.contains("shadowrootmode") || lower.contains("shadowroot=") {
        return false;
    }
    let has_script = lower.contains("type=\"module\"")
        || lower.contains("type='module'")
        || lower.contains("<script src=");
    if !has_script {
        return false;
    }
    let mut names: Vec<&str> = Vec::new();
    let bytes = html.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1].is_ascii_alphabetic() {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
                j += 1;
            }
            let name = &html[start..j];
            if name.contains('-') && !names.contains(&name) {
                names.push(name);
                if names.len() >= 2 {
                    return true;
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

/// クライアント側の取得で後から埋まる節を持つ SSR 頁かどうか。
///
/// Vue 系の SSR は、非同期コンポーネントや条件分岐の場所に空コメント
/// `<!---->` を埋めて返す。スポンサー壁のようにデータ取得が終わるまで
/// 器だけの節は、素の HTML には見出ししか残らない（実測: vuejs.org。
/// 素の HTML に `<!---->` が 129 件あり、スポンサーロゴ 33 枚は
/// automation.vuejs.org/data.json の取得後にしか DOM に現れず、素の
/// 保存では節ごと欠けた。第5・第6ラウンド）。プレースホルダが僅かな
/// 頁は静的な条件分岐と見分けがつかないので、実行スクリプトがあり、
/// かつ件数がまとまっている頁だけを描画に回す。
pub fn has_client_filled_sections(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let has_script = lower.contains("type=\"module\"")
        || lower.contains("type='module'")
        || lower.contains("<script src=");
    if !has_script {
        return false;
    }
    html.matches("<!---->").count() >= 20
}

/// 地図ウィジェット（Leaflet / MapLibre 等）が JS 初期化待ちのまま残って
/// いる頁かどうか。
///
/// 地図は本文テキストを持たないので、SSR で本文が厚い頁では他のどの
/// マーカーにも掛からないまま描画を飛ばされ、地図の場所が空白の魚拓に
/// なる（実測: leafletjs.com。本文は完全に SSR 済みだが、地図の器
/// `<div id="map">` は空で、タイルも操作ボタンも JS が初期化して初めて
/// 現れる。第17ラウンド）。ライブラリの読み込みがあり、かつ地図の器が
/// 空のときだけ描画に回す。器に中身がある（サーバー描画済みの）頁は
/// 対象にしない。
pub fn has_unrendered_map_widget(html: &str) -> bool {
    const LIB_MARKERS: [&str; 9] = [
        "leaflet@",
        "leaflet.js",
        "leaflet.css",
        "maplibre",
        "mapbox-gl",
        "api.mapbox.com",
        "maps.googleapis.com",
        "openlayers",
        "js.arcgis.com",
    ];
    let lower = html.to_ascii_lowercase();
    if !LIB_MARKERS.iter().any(|m| lower.contains(m)) {
        return false;
    }
    for marker in ["id=\"map\"", "id='map'"] {
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(marker) {
            let at = from + rel;
            let Some(tag_start) = lower[..at].rfind('<') else {
                return false;
            };
            let Some(rel_end) = lower[at..].find('>') else {
                return false;
            };
            let tag_end = at + rel_end + 1;
            let head = &lower[tag_start..tag_end];
            if head.starts_with('<') && !head.starts_with("</") {
                if starts_with_close_tag(&lower[tag_end..]) {
                    return true;
                }
            }
            from = tag_end;
        }
    }
    false
}

/// 大きな iframe を抱える頁かどうか。
///
/// SSR 済みで本文が厚い頁は描画段に入らず、sanitize が iframe を丸ごと
/// 落とすため、埋め込みの中身が無言で欠ける（実測: MDN の iframe 解説頁。
/// 640x400 と 640x300 のライブサンプル枠が欠落した。2026-12-27 の
/// レイアウト検証ラウンド）。描画段に入れば cdp::freeze_iframe_frames が
/// 大きな枠を静止画化して残せるので、面積の大きい枠がある頁は描画対象に
/// する。広告枠の定型サイズ（300x250・728x90 等）は対象にしない。
/// 寸法は属性の素の数値だけを見て、CSS で決まる枠は対象外（静的 HTML
/// からは確かめようがない）。
pub fn has_large_iframe(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<iframe") {
        let at = pos + rel;
        let end = lower[at..]
            .find('>')
            .map(|i| at + i)
            .unwrap_or(lower.len());
        let tag = &lower[at..end];
        if let (Some(w), Some(h)) = (attr_px(tag, "width"), attr_px(tag, "height")) {
            if w >= 400 && h >= 200 {
                return true;
            }
        }
        pos = end;
    }
    false
}

/// タグ文字列から `name="123"` / `name='123'` / `name=123` の数値属性を拾う。
fn attr_px(tag: &str, name: &str) -> Option<u32> {
    let mut from = 0usize;
    while let Some(rel) = tag[from..].find(name) {
        let at = from + rel;
        let rest = &tag[at + name.len()..];
        let rest = rest.trim_start();
        if let Some(v) = rest.strip_prefix('=') {
            let v = v.trim_start().trim_start_matches(['"', '\'']);
            let digits: String = v.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return digits.parse().ok();
            }
        }
        from = at + name.len();
    }
    None
}

#[cfg(test)]
mod large_iframe_tests {
    use super::has_large_iframe;

    #[test]
    fn mdn_live_sample_frames_need_a_render() {
        // 実測: MDN の iframe 解説頁のライブサンプル枠。
        let page = "<html><body><p>text</p>\
                    <iframe class=\"sample-code-frame\" width=\"640\" height=\"400\" src=\"about:blank\"></iframe>\
                    <iframe width=\"640\" height=\"300\" src=\"about:blank\"></iframe></body></html>";
        assert!(has_large_iframe(page));
    }

    #[test]
    fn ad_sized_frames_do_not_trigger_a_render() {
        let page = "<html><body>\
                    <iframe width=\"300\" height=\"250\" src=\"https://ads.example/x\"></iframe>\
                    <iframe width=\"728\" height=\"90\" src=\"https://ads.example/y\"></iframe>\
                    <iframe src=\"https://example.com/no-size\"></iframe></body></html>";
        assert!(!has_large_iframe(page));
    }

    #[test]
    fn youtube_embed_size_triggers_a_render() {
        let page = "<html><body><iframe width=\"560\" height=\"315\" src=\"https://www.youtube.com/embed/abc\" title=\"v\"></iframe></body></html>";
        assert!(has_large_iframe(page));
    }
}

#[cfg(test)]
mod map_widget_tests {
    use super::has_unrendered_map_widget;

    #[test]
    fn leaflet_page_with_empty_map_mount_needs_a_render() {
        // 実測 leafletjs.com の形: 本文は SSR 済み、地図の器だけが空。
        let page = "<html><head><link rel=\"stylesheet\" href=\"https://cdn.jsdelivr.net/npm/leaflet@2.0.0/dist/leaflet.css\"></head>\
                    <body><p>Leaflet is a JavaScript library for interactive maps.</p>\
                    <div id=\"map\" class=\"map map-home\"></div><p>Features</p></body></html>";
        assert!(has_unrendered_map_widget(page));
    }

    #[test]
    fn map_with_server_rendered_content_stays_unrendered() {
        let page = "<html><head><link rel=\"stylesheet\" href=\"/leaflet.css\"></head>\
                    <body><div id=\"map\"><img src=\"/tile.png\" alt=\"map\"></div></body></html>";
        assert!(!has_unrendered_map_widget(page));
    }

    #[test]
    fn empty_map_div_without_a_map_library_is_inert() {
        let page = "<body><div id=\"map\"></div><p>店舗の地図は準備中です。</p></body>";
        assert!(!has_unrendered_map_widget(page));
    }
}

/// ライブカウンタ等の「取得中」プレースホルダが大量に残っている頁かどうか。
///
/// カウンタ類は初期表示がプレースホルダ文で、実数は JS が取得して差し
/// 替える。本文自体は SSR で厚いため他のマーカーに掛からず、描画を
/// 飛ばすとプレースホルダ文だけが魚拓に残る（実測: worldometers。
/// 素の HTML に "retrieving data" が 66 件あり、魚拓のカウンタ 27 件
/// すべてがその文のままだった。第17ラウンド）。プレースホルダ文は
/// 1〜2 件なら静的頁にも混ざるので、まとまった件数がある頁だけを
/// 描画に回す。
pub fn has_loading_placeholders(html: &str) -> bool {
    const PHRASES: [&str; 6] = [
        "retrieving data",
        "now loading",
        "please wait...",
        "読み込み中",
        "読込中",
        "ロード中",
    ];
    let lower = html.to_ascii_lowercase();
    let total: usize = PHRASES.iter().map(|p| lower.matches(p).count()).sum();
    total >= 5
}

#[cfg(test)]
mod loading_placeholder_tests {
    use super::has_loading_placeholders;

    #[test]
    fn counter_page_full_of_placeholders_needs_a_render() {
        // 実測 worldometers の形: カウンタの初期文が何十件も並ぶ。
        let mut page = String::from("<html><body><h1>World Population</h1>");
        for _ in 0..27 {
            page.push_str("<span class=\"rts-counter\">retrieving data...</span>");
        }
        page.push_str("</body></html>");
        assert!(has_loading_placeholders(&page));
    }

    #[test]
    fn a_couple_of_loading_words_stay_unrendered() {
        let page = "<body><p>読み込み中</p><img src=\"/a.png\" alt=\"now loading\"></body>";
        assert!(!has_loading_placeholders(page));
    }
}

/// 本文テキストの大半が「画面読み上げ専用」の隠し要素の中にしか無い頁
/// かどうか。
///
/// 視覚側を全部 JS で組み立てる頁は、素の HTML にスクリーンリーダー
/// 向けの本文コピーだけを置くことがある。文字数だけ見ると本文が厚く
/// 見えるため他のマーカーをすり抜け、描画を飛ばすと真っ白な魚拓に
/// なる（実測: fontawesome.com。素の HTML の本文 3,832 字すべてが
/// width:1px の sr-only な <main> の中で、視覚側の器は空だった。
/// 第17ラウンド）。隠し要素の本文が頁全体の大半を占め、かつ量も
/// まとまっているときだけ描画に回す。
pub fn has_hidden_text_payload(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<script") {
        return false;
    }
    let total = visible_text_chars(html);
    if total < 800 {
        return false;
    }
    const VOID_TAGS: [&str; 6] = ["input", "img", "br", "hr", "meta", "link"];
    let mut hidden = 0usize;
    let bytes = lower.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] != b'<' || !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let name_start = i + 1;
        let mut j = name_start;
        while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
            j += 1;
        }
        let name = &lower[name_start..j];
        let Some(rel_end) = lower[j..].find('>') else {
            break;
        };
        let tag_end = j + rel_end + 1;
        let tag = &lower[i..tag_end];
        let is_hidden = !VOID_TAGS.contains(&name)
            && !tag.ends_with("/>")
            && (tag.contains("sr-only")
                || tag.contains("visually-hidden")
                || ((tag.contains("width:1px") || tag.contains("width: 1px"))
                    && (tag.contains("clip:rect(0") || tag.contains("clip-path"))));
        if !is_hidden {
            i = tag_end;
            continue;
        }
        // 同名タグの入れ子を数えて、対応する閉じタグまでを内側とする。
        let open = format!("<{name}");
        let close = format!("</{name}>");
        let mut depth = 1usize;
        let mut k = tag_end;
        let inner_end = loop {
            let next_open = lower[k..].find(&open).map(|r| k + r);
            let next_close = lower[k..].find(&close).map(|r| k + r);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    k = o + open.len();
                }
                (_, Some(c)) => {
                    depth -= 1;
                    if depth == 0 {
                        break c;
                    }
                    k = c + close.len();
                }
                _ => break lower.len(),
            }
        };
        hidden += visible_text_chars(&html[tag_end..inner_end]);
        i = inner_end;
    }
    hidden >= 800 && hidden * 2 >= total
}

#[cfg(test)]
mod hidden_text_tests {
    use super::has_hidden_text_payload;

    #[test]
    fn page_whose_text_lives_in_an_sr_only_block_needs_a_render() {
        // 実測 fontawesome.com の形: 本文は全部 sr-only の器の中、
        // 視覚側は JS が組み立てる。
        let body_text = "Font Awesome is the internet s icon library and toolkit ".repeat(30);
        let page = format!(
            "<html><head><script src=\"/app.js\"></script></head><body>\
             <div id=\"vue-container\"><main style=\"position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0,0,0,0)\">\
             <h1>Font Awesome</h1><p>{body_text}</p></main></div></body></html>"
        );
        assert!(has_hidden_text_payload(&page));
    }

    #[test]
    fn normal_page_with_a_small_sr_only_note_stays_unrendered() {
        let visible = "これは普通の静的な本文です。".repeat(60);
        let page = format!(
            "<html><head><script src=\"/app.js\"></script></head><body>\
             <span class=\"sr-only\">メニューを開く</span><p>{visible}</p></body></html>"
        );
        assert!(!has_hidden_text_payload(&page));
    }

    #[test]
    fn hidden_payload_without_scripts_is_inert() {
        let body_text = "some long hidden text for screen readers only ".repeat(30);
        let page = format!(
            "<body><main style=\"width:1px;clip:rect(0,0,0,0)\"><p>{body_text}</p></main></body>"
        );
        assert!(!has_hidden_text_payload(&page));
    }
}

/// タグ文字列から属性値を取り出す（引用符つきの値のみ）。
fn tag_attr_value(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let bytes = tag.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = tag[pos..].find(&needle) {
        let at = pos + rel;
        // data-src 等の後半に一致した場合は属性名そのものではない。
        if at > 0 && (bytes[at - 1] == b' ' || bytes[at - 1] == b'\t' || bytes[at - 1] == b'\n') {
            let q = at + needle.len();
            if q < bytes.len() && (bytes[q] == b'"' || bytes[q] == b'\'') {
                let quote = bytes[q] as char;
                let start = q + 1;
                if let Some(end_rel) = tag[start..].find(quote) {
                    return Some(tag[start..start + end_rel].to_string());
                }
            }
            return None;
        }
        pos = at + needle.len();
    }
    None
}

/// src の値が当て絵（1×1 や「画像なし」絵）らしいかどうか。
fn is_placeholder_src(src: &str) -> bool {
    let path = src.split(['?', '#']).next().unwrap_or("");
    let seg = path
        .rsplit('/')
        .next()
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

/// 遅延読み込みの当て絵だけが src に入り、実画像は data 属性から JS が
/// 差し替える頁かどうか。
///
/// SSR で本文が厚い頁は他のマーカーをすり抜けるが、サムネイルが全部
/// 当て絵のまま保存されると画像が全滅する（実測: togetter。src は
/// s.tgstc.com の p.gif、実画像は data-s / data-p にあり、サイト自身の
/// JS が画面に入ったものから差し替える。第10ラウンド）。描画段へ回せば
/// 差し替えが起きた状態で保存できる。当て絵 src ＋ data 属性に絶対 URL
/// という img がまとまってある頁だけを対象にする。
/// コード断片に `language-*` の目印だけが付いていて、まだ色付けされて
/// いない頁。Prism や highlight.js は読み込み後にコードをトークン span へ
/// 割り直す。本文が厚い静的頁ほどこの形になり、「殻ではない」だけを見ると
/// 描画不要と判断して、色付けと、同じ読み込みで走る他の JS の仕上げ
/// （実測: animate.style の隅のリボンと文書索引、Bootstrap 文書のサイド
/// バーの現在位置スクロール）まで丸ごと抜けた魚拓になっていた。
pub fn has_unhighlighted_code(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<script") {
        return false;
    }
    if !lower.contains("language-") || !(lower.contains("<code") || lower.contains("<pre")) {
        return false;
    }
    // サーバー側で色付け済みの頁は、割り直しが終わっているので対象外。
    !(lower.contains("class=\"token") || lower.contains("hljs-"))
}

#[cfg(test)]
mod unhighlighted_code_tests {
    use super::has_unhighlighted_code;

    #[test]
    fn prism_style_page_needs_a_render() {
        // 実測 animate.style / Bootstrap 文書の形: 本文は厚く静的に見えるが、
        // コードの色付けは読み込み後の JS が付ける。
        let page = "<html><head><script src=\"/prism.min.js\"></script></head>\
                    <body><h1>Docs</h1><p>本文テキスト。</p>\
                    <pre><code class=\"language-css\">a { color: red; }</code></pre></body></html>";
        assert!(has_unhighlighted_code(page));
    }

    #[test]
    fn server_highlighted_page_stays_unrendered() {
        let page = "<html><head><script src=\"/app.js\"></script></head>\
                    <body><pre><code class=\"language-css\"><span class=\"token property\">color</span></code></pre></body></html>";
        assert!(!has_unhighlighted_code(page));
    }

    #[test]
    fn code_without_scripts_is_inert() {
        let page = "<body><pre><code class=\"language-css\">a { color: red; }</code></pre></body>";
        assert!(!has_unhighlighted_code(page));
    }
}

pub fn has_placeholder_lazy_images(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<script") {
        return false;
    }
    let mut hits = 0usize;
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<img") {
        let start = pos + rel;
        let end = lower[start..]
            .find('>')
            .map(|e| start + e)
            .unwrap_or(lower.len());
        let tag = &lower[start..end];
        pos = end;
        let Some(src) = tag_attr_value(tag, "src") else {
            continue;
        };
        if !is_placeholder_src(&src) {
            continue;
        }
        if tag.contains("data-") && (tag.contains("https://") || tag.contains("http://")) {
            hits += 1;
            if hits >= 3 {
                return true;
            }
        }
    }
    false
}

/// 本文の大きな部分が、スクリプトで出し入れされる初期非表示の器に
/// 入っている頁かどうか。
///
/// アプリ系のトップ頁は、ランディング全体を `style="display:none"` の
/// 器に入れて返し、初回訪問かどうかをスクリプトで判定してから表示する。
/// 素の HTML を保存するとスクリプトが動かず、器が非表示のまま固定され、
/// 本文が全部あるのに真っ白な魚拓になる（実測: photopea.com。器 #cap が
/// display:none で本文 2,700 字超を抱え、魚拓では 0x0 に潰れて本文が
/// 見えなかった。第7ラウンド）。描画段では取得用ブラウザの初回訪問
/// 状態でスクリプトが表示側に倒すので、そちらへ回す。小さい隠し要素
/// （メニューやモーダルの初期状態）は対価に見合わないので対象にしない。
pub fn has_script_gated_content(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    if !lower.contains("<script") {
        return false;
    }
    let total = visible_text_chars(html);
    if total < 800 {
        return false;
    }
    let bytes = html.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("style=") {
        let attr_at = pos + rel;
        let q = attr_at + "style=".len();
        if q >= bytes.len() || (bytes[q] != b'"' && bytes[q] != b'\'') {
            pos = q;
            continue;
        }
        let quote = bytes[q];
        let val_start = q + 1;
        let Some(end_rel) = lower[val_start..].find(quote as char) else {
            break;
        };
        let val_end = val_start + end_rel;
        let style_val = lower[val_start..val_end].replace(' ', "");
        pos = val_end + 1;
        if !style_val.contains("display:none") {
            continue;
        }
        // この属性を持つ開始タグの名前を特定する。
        let Some(tag_open) = lower[..attr_at].rfind('<') else {
            continue;
        };
        let name_start = tag_open + 1;
        let mut name_end = name_start;
        while name_end < bytes.len()
            && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
        {
            name_end += 1;
        }
        if name_end == name_start {
            continue;
        }
        let tag = &lower[name_start..name_end];
        // 中身を持たない要素や、隠すのが本来の意味の要素は数えない。
        if matches!(
            tag,
            "script" | "style" | "template" | "input" | "img" | "br" | "hr" | "meta" | "link"
                | "source" | "area" | "base" | "col" | "embed" | "param" | "track" | "wbr"
        ) {
            continue;
        }
        let Some(gt_rel) = lower[val_end..].find('>') else {
            continue;
        };
        if gt_rel >= 1 && bytes[val_end + gt_rel - 1] == b'/' {
            continue; // 自己終了タグには中身が無い
        }
        let inner_start = val_end + gt_rel + 1;
        let inner = matching_inner(&lower, inner_start, tag);
        let text = visible_text_chars(inner);
        if text >= 600 && (text * 4 >= total || text >= 1500) {
            return true;
        }
    }
    false
}

/// `start` から始まる要素の中身（同名タグの入れ子を数えた内側）を返す。
/// 対応する閉じタグが無ければ末尾までを中身とみなす。
fn matching_inner<'a>(lower: &'a str, start: usize, tag: &str) -> &'a str {
    // バイト列で走査する（本文のマルチバイト文字の途中で &str を切ると panic する）。
    // 切り出し位置は開始タグ直後と閉じタグの '<' で、どちらも ASCII 境界。
    let bytes = lower.as_bytes();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let open = open.as_bytes();
    let close = close.as_bytes();
    let mut depth = 1i32;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i..].starts_with(close) {
            depth -= 1;
            if depth == 0 {
                return &lower[start..i];
            }
            i += close.len();
        } else if bytes[i..].starts_with(open) {
            // `<divx` のような別タグを数えないよう、直後が名前の続きでないことを見る。
            let after = i + open.len();
            match bytes.get(after) {
                Some(b) if b.is_ascii_alphanumeric() || *b == b'-' => {
                    i = after;
                }
                _ => {
                    depth += 1;
                    i = after;
                }
            }
        } else {
            i += 1;
        }
    }
    &lower[start..]
}

#[cfg(test)]
mod shadow_component_tests {
    use super::has_shadow_components;

    #[test]
    fn ssr_page_full_of_web_components_needs_a_render() {
        // 実測 shoelace.style の形: 本文テキストは厚いが、部品の実体は
        // shadow DOM の中だけにあり、素の保存では 0x0 に潰れる。
        let page = "<html><head><script type=\"module\" src=\"/cdn/shoelace.js\"></script></head>\
                    <body><h1>Shoelace</h1><p>本文テキストが十分にある紹介文。</p>\
                    <sl-button href=\"/start\">Get Started</sl-button>\
                    <sl-icon name=\"github\"></sl-icon>\
                    <sl-input label=\"Name\"></sl-input></body></html>";
        assert!(has_shadow_components(page));
    }

    #[test]
    fn declarative_shadow_dom_renders_without_scripts() {
        let page = "<script type=\"module\" src=\"/x.js\"></script>\
                    <my-card><template shadowrootmode=\"open\"><p>中身</p></template></my-card>\
                    <my-badge>3</my-badge>";
        assert!(!has_shadow_components(page));
    }

    #[test]
    fn custom_tags_without_definition_scripts_are_inert() {
        let page = "<body><my-card>静的な中身</my-card><my-badge>3</my-badge></body>";
        assert!(!has_shadow_components(page));
    }

    #[test]
    fn a_single_component_kind_is_not_worth_a_render() {
        let page = "<script type=\"module\" src=\"/x.js\"></script>\
                    <body><relative-time datetime=\"2026-01-01\">Jan 1</relative-time></body>";
        assert!(!has_shadow_components(page));
    }

    #[test]
    fn plain_static_pages_stay_unrendered() {
        let page = "<html><body><h1>記事</h1><p>ただの静的な本文。</p></body></html>";
        assert!(!has_shadow_components(page));
    }
}

#[cfg(test)]
mod client_filled_section_tests {
    use super::has_client_filled_sections;

    #[test]
    fn ssr_page_with_many_async_placeholders_needs_a_render() {
        // 実測 vuejs.org の形: 本文テキストは厚いが、スポンサー節は
        // クライアント側の取得が終わるまで器しかない。
        let ph = "<!---->".repeat(24);
        let page = format!(
            "<html><head><script type=\"module\" src=\"/assets/app.js\"></script></head>\
             <body><h1>Vue.js</h1><section id=\"spsrs\"><h2>Platinum Sponsors</h2>\
             <div class=\"spsr-container\">{ph}</div></section><p>本文テキスト。</p></body></html>"
        );
        assert!(has_client_filled_sections(&page));
    }

    #[test]
    fn a_few_placeholders_are_just_static_conditionals() {
        let page = "<script type=\"module\" src=\"/x.js\"></script>\
                    <body><div><!----></div><p>本文。</p></body>";
        assert!(!has_client_filled_sections(page));
    }

    #[test]
    fn placeholders_without_scripts_cannot_be_filled_later() {
        let ph = "<!---->".repeat(30);
        let page = format!("<body><div>{ph}</div></body>");
        assert!(!has_client_filled_sections(&page));
    }
}

#[cfg(test)]
mod script_gated_content_tests {
    use super::has_script_gated_content;

    #[test]
    fn landing_hidden_until_script_runs_needs_a_render() {
        // 実測 photopea.com の形: 本文の大半が display:none の器の中にあり、
        // 初回訪問ではスクリプトがそれを表示側に倒す。
        let body_text = "オンライン写真エディタの紹介文。".repeat(60);
        let page = format!(
            "<html><head><script>var cap=document.getElementById('cap');</script></head>\
             <body><div id=\"cap\" style=\"display:none;\"><h1>Free Online Photo Editor</h1>\
             <p>{body_text}</p></div></body></html>"
        );
        assert!(has_script_gated_content(&page));
    }

    #[test]
    fn a_small_hidden_menu_is_not_worth_a_render() {
        let page = "<html><head><script src=\"/app.js\"></script></head><body>\
                    <div style=\"display:none\"><p>メニューの項目が少し。</p></div>\
                    <p>本文はこちらに十分ある。</p></body></html>"
                    .to_string()
            + &"<p>追加の本文。</p>".repeat(40);
        assert!(!has_script_gated_content(&page));
    }

    #[test]
    fn hidden_content_without_any_script_stays_as_is() {
        let body_text = "隠れた本文。".repeat(200);
        let page = format!(
            "<body><div style=\"display:none\"><p>{body_text}</p></div></body>"
        );
        assert!(!has_script_gated_content(&page));
    }

    #[test]
    fn plain_static_pages_stay_unrendered() {
        let page = "<html><body><h1>記事</h1><p>ただの静的な本文。</p></body></html>";
        assert!(!has_script_gated_content(page));
    }
}

#[cfg(test)]
mod slider_tests {
    use super::has_js_slider;

    #[test]
    fn slider_libraries_trigger_a_render() {
        assert!(has_js_slider("<div class=\"bx-wrapper\"><ul class=\"bxslider\">"));
        assert!(has_js_slider("<div class=\"swiper-container\">"));
        assert!(has_js_slider("<div class=\"slick-list\">"));
        assert!(!has_js_slider("<div class=\"hero\"><h1>UUUM NETWORK</h1></div>"));
    }
}

/// 素の HTML のままだと本文が薄すぎる（＝描画で増える見込みがある）ページかどうか。
///
/// [`looks_script_driven`] は「殻」を狙い撃つ判定なので、静的な markup を
/// そこそこ持ちながら一覧や本文を JS で後から差し込む頁を取りこぼす。
/// 実測: ヤフオクは素の HTML で可視 2,071 字・要素 894（描画後 9,983 字）、
/// ニコニコは 475 字・要素 693（描画後 3,241 字）、じゃらんは 1,335 字
/// （描画後 2,008 字）。どれもマーカーが無いので描画されず、殻のまま保存されていた。
///
/// ここでは「本文がそもそも少ない」か「要素の割に本文が少ない」を見る。
/// 要素がごく少ない頁（about 程度の静的頁）は描いても増えないので対象外。
pub fn looks_thin(html: &str) -> bool {
    let text_len = visible_text_chars(html);
    let elements = element_count(html);
    if elements < 60 {
        return false;
    }
    if text_len < THIN_TEXT_CHARS {
        return true;
    }
    // 要素 1 個あたり 2.4 字未満は「器だけ」の典型（実測: ヤフオク 2.3 字）。
    text_len * 5 < elements * 12
}

/// これ未満の本文しか無い頁は、描画で増える見込みがあると見なす。
const THIN_TEXT_CHARS: usize = 1500;

/// 要素数（開始タグの数）を数える。厳密な DOM ではなく、
/// 「この頁はそもそも小さいのか」の判定にしか使わない。
pub fn element_count(html: &str) -> usize {
    let bytes = html.as_bytes();
    let mut n = 0usize;
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'<' {
            if let Some(c) = bytes.get(i + 1) {
                if c.is_ascii_alphabetic() {
                    n += 1;
                }
            }
        }
    }
    n
}

/// タグと script/style の中身を落として数える、雑な可視テキストの文字数。
/// 発動判定にしか使わないので厳密でなくてよい。
fn visible_text_chars(html: &str) -> usize {
    let lower = html.to_ascii_lowercase();
    let mut kept = String::with_capacity(html.len().min(1 << 20));
    let mut i = 0usize;
    while i < html.len() {
        let Some(rel) = lower[i..].find('<') else { break };
        let start = i + rel;
        kept.push_str(&html[i..start]);
        let (close, skip_body) = if lower[start..].starts_with("<script") {
            ("</script>", true)
        } else if lower[start..].starts_with("<style") {
            ("</style>", true)
        } else {
            ("", false)
        };
        if skip_body {
            match lower[start..].find(close) {
                Some(end) => i = start + end + close.len(),
                None => {
                    i = html.len();
                    break;
                }
            }
        } else {
            match lower[start..].find('>') {
                Some(end) => i = start + end + 1,
                None => {
                    i = html.len();
                    break;
                }
            }
        }
    }
    if i < html.len() {
        kept.push_str(&html[i..]);
    }
    kept.chars().filter(|c| c.is_alphanumeric()).count()
}

/// 開始タグの直後が閉じタグかどうか（コメントと空白は読み飛ばす）。
///
/// YouTube は器の開始タグの直後に `<!--css-build:shady-->` のようなコメントを
/// 吐くので、単純な `trim_start().starts_with("</")` では空の殻を検出できない。
fn starts_with_close_tag(rest: &str) -> bool {
    let mut s = rest;
    loop {
        s = s.trim_start();
        if let Some(tail) = s.strip_prefix("<!--") {
            match tail.find("-->") {
                Some(end) => {
                    s = &tail[end + 3..];
                    continue;
                }
                None => return false,
            }
        }
        return s.starts_with("</");
    }
}

/// 描画結果が「まだ殻のまま」かどうか。
///
/// 2 回目（大きい予算）を回すかの判定に使う。殻の判定は 2 通り:
/// - 可視テキストが極端に少ない（本文が組み上がっていない）
/// - ページ本体の器（`#page-manager` など）が空タグのまま
///
/// 素の HTML と比べて文字数が増えていない場合も殻とみなす（描画が空振りした）。
pub fn looks_unrendered(dom: &str, plain_text_len: usize) -> bool {
    let text_len = visible_text_chars(dom);
    if text_len < 200 {
        return true;
    }
    // 素の HTML と同文でも、本文が揃っていれば描画は空振りではない
    // （サーバー描画の頁は描画後も同文で、追い描画が毎回空振りになる）。
    // 殻とみなすのは、描画で本文が半分以下に減ったときだけ。
    if text_len.saturating_mul(2) < plain_text_len {
        return true;
    }
    // 器だけあって中身が無い型（YouTube の ytd-page-manager 等）。
    has_empty_shell(dom)
}

/// ページ本体の器（`#page-manager`・`#root` など）が空タグのまま残っているか。
///
/// 属性の並び順はサイト次第（YouTube は class が id より先に来る）なので、
/// 開始タグ全体を文字列一致で探さず、id だけを手掛かりに開始タグを遡る。
pub fn has_empty_shell(dom: &str) -> bool {
    const EMPTY_SHELL_IDS: [&str; 4] = [
        "id=\"page-manager\"",
        "id=\"root\"",
        "id=\"app\"",
        "id=\"__next\"",
    ];
    let lower = dom.to_ascii_lowercase();
    EMPTY_SHELL_IDS.iter().any(|marker| {
        let mut from = 0usize;
        while let Some(rel) = lower[from..].find(marker) {
            let at = from + rel;
            // 開始タグの先頭まで遡る。
            let Some(tag_start) = lower[..at].rfind('<') else {
                return false;
            };
            // その id が開始タグの外（本文やコメント中）なら読み飛ばす。
            let Some(rel_end) = lower[at..].find('>') else {
                return false;
            };
            let tag_end = at + rel_end + 1;
            let head = &lower[tag_start..tag_end];
            if !head.starts_with('<') || head.starts_with("</") {
                from = tag_end;
                continue;
            }
            // 開始タグの直後が即閉じなら中身が無い。
            //
            // 直後にコメントや空白が挟まる形もある（YouTube は
            // `<ytd-page-manager ...><!--css-build:shady-->...</ytd-page-manager>`
            // のように CSS ビルド用コメントを吐く）。コメントを読み飛ばしてから
            // 判定しないと、中身が空の殻を取りこぼす（実測: 予算 12000 の
            // YouTube watch はこれで「描画済み」と誤判定され、追い描画が
            // 発動しなかった）。
            if starts_with_close_tag(&lower[tag_end..]) {
                return true;
            }
            from = tag_end;
        }
        false
    })
}

/// コメント欄の器だけがあって、中身が 1 件も無いかどうか。
///
/// コメントは遅れて読まれる（実測: YouTube の watch は予算 12000 で 0 件、
/// 60000 で 160 件）。本文が組み上がっていてもコメントだけ空の状態があるので、
/// 殻判定とは別にこれを見て追い描画へ落とす。
pub fn comments_empty(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    if !lower.contains("id=\"comments\"") && !lower.contains("id='comments'") {
        return false;
    }
    const ITEM_MARKERS: [&str; 4] = [
        "ytd-comment-thread-renderer",
        "comment-thread",
        "data-comment-id",
        "itemprop=\"comment\"",
    ];
    !ITEM_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// 素の HTML の可視文字数（`looks_unrendered` に渡す比較値）。
pub fn plain_text_len(html: &str) -> usize {
    visible_text_chars(html)
}

/// 予算を指定して描画後の DOM を返す。
///
/// 中身の描画は CDP 経路（`cdp::dump_dom`）に任せる。`--dump-dom` はヘッドレスの
/// コマンドハンドラが頁を読む作りで、systemd ユニットの中では常に
/// `net::ERR_NETWORK_CHANGED` になって空文字が返る（実測）。同じ Chrome でも
/// `--remote-debugging-pipe` で繋げば読めるので、取得の描画はそちらで行う。
///
/// `budget_ms` は仮想時間ではなく「頁が動き出すまで黙って待つ実時間」として扱う。
/// `pre` に先に起動しておいた Chrome（`cdp::prefetch`）を渡すと、
/// その接続をそのまま使う。素の HTML の取得と Chrome の起動は互いに
/// 依存しないので、取得の裏で起動と接続だけ済ませておける。頁を開く
/// （navigate）のは描画が要ると決まってから＝描画しない頁で二度読まない。
pub async fn render_dom_with_budget(
    url: &str,
    budget_ms: u32,
    pre: Option<crate::cdp::Prefetch>,
) -> Result<String> {
    if chrome_path().is_none() {
        bail!("Chrome が見つかりません（WEBFOSSIL_CHROME で指定できます）");
    }
    crate::cdp::dump_dom_with(url, budget_ms as u64, false, pre).await
}

/// 予算を指定して、押すところまで込みの DOM を返す。
///
/// 素の HTML に押すべきものが見えている頁は、描画段と操作段で Chrome を二度
/// 起動していた。一度で済ませるための入口。
pub async fn render_dom_interactive_with_budget(
    url: &str,
    budget_ms: u32,
    pre: Option<crate::cdp::Prefetch>,
) -> Result<String> {
    if chrome_path().is_none() {
        bail!("Chrome が見つかりません（WEBFOSSIL_CHROME で指定できます）");
    }
    crate::cdp::dump_dom_with(url, budget_ms as u64, true, pre).await
}
