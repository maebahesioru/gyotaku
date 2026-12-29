use webfossil::fetch::Refused;
use webfossil::{agent, sanitize, service, util};
use url::Url;

#[test]
fn ids_are_urlsafe_22_chars_and_unique() {
    let a = util::new_id();
    let b = util::new_id();
    assert_eq!(a.len(), 22, "id must be 22 base64url chars: {a}");
    assert_eq!(b.len(), 22);
    assert_ne!(a, b);
    assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
}

#[test]
fn tokens_are_32_bytes_and_hash_is_sha256() {
    let t = util::new_token();
    assert!(!t.is_empty());
    assert_eq!(util::sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(util::sha256_hex(t.as_bytes()).len(), 64);
}

#[test]
fn escape_blocks_html_injection() {
    let out = util::escape("<script>alert(1)</script> & \"q\" 'a'");
    assert!(!out.contains('<'));
    assert!(!out.contains('>'));
    assert!(out.contains("&amp;"));
    assert!(out.contains("&quot;"));
    assert!(out.contains("&#39;"));
}

#[test]
fn truncate_respects_char_boundaries() {
    let s = "あいうえおかきくけこ";
    assert_eq!(util::truncate_chars(s, 3), "あいう…");
    assert_eq!(util::truncate_chars("abc", 10), "abc");
    assert_eq!(util::truncate_chars("", 5), "");
}

#[test]
fn format_bytes_is_human_readable() {
    assert_eq!(util::format_bytes(0), "0 B");
    assert_eq!(util::format_bytes(1023), "1023 B");
    assert_eq!(util::format_bytes(1024), "1.0 KiB");
    assert_eq!(util::format_bytes(1536 * 1024), "1.5 MiB");
}

#[test]
fn host_of_parses_urls() {
    assert_eq!(util::host_of("https://example.com/a/b?c=1").as_deref(), Some("example.com"));
    assert_eq!(util::host_of("http://127.0.0.1:8099/x").as_deref(), Some("127.0.0.1"));
    assert_eq!(util::host_of("not a url"), None);
}

const SAMPLE: &str = r#"<!doctype html>
<html lang="ja"><head>
<base href="https://cdn.example.org/assets/">
<title>  テスト ページ  </title>
<meta name="description" content="説明文です。">
<meta property="og:image" content="/og.png">
<link rel="stylesheet" href="/style.css">
<script>window.evil = 1;</script>
</head>
<body onload="hack()">
<h1>見出し</h1>
<p>本文 <a href="/rel?x=1" onclick="bad()">リンク</a> <b>強調</b></p>
<img src="pic.png" alt="絵" onerror="bad()">
<iframe src="https://evil.example/frame"></iframe>
<noscript>no js</noscript>
<form action="/x"><input name="q"></form>
<!-- コメント -->
</body></html>"#;

#[test]
fn prepare_extracts_metadata_and_resources() {
    let base = Url::parse("https://example.com/page").unwrap();
    let p = sanitize::prepare(SAMPLE, &base).unwrap();
    assert_eq!(p.title, "テスト ページ");
    assert_eq!(p.description, "説明文です。");
    assert_eq!(p.lang, "ja");
    // <base href> を尊重して解決される
    assert_eq!(p.base.as_str(), "https://cdn.example.org/assets/");
    let urls: Vec<String> = p.resources.iter().map(|r| r.url.to_string()).collect();
    assert!(urls.iter().any(|u| u == "https://cdn.example.org/assets/pic.png"), "{urls:?}");
    assert!(urls.iter().any(|u| u == "https://cdn.example.org/style.css"), "{urls:?}");
    assert!(!urls.iter().any(|u| u.contains("evil.example")), "iframe must not become a resource");
}

#[test]
fn prepare_collects_fonts_and_images_from_inline_style() {
    // インライン <style> の中の url() も素材として棚卸しする。ここを素通りさせると
    // アイコン用のリガチャ・フォントやロゴが外部 URL のまま残り、CSP に阻まれて
    // 読めなくなる（実測: one.google.com の魚拓でアイコンが全部 check という文字に化けた）。
    let base = Url::parse("https://example.com/page").unwrap();
    let html = r#"<!doctype html><html><head><style>
        @font-face{font-family:icons;src:url(/fonts/icons.woff2) format('woff2')}
        .logo{background:url(https://cdn.example.org/logo.svg) no-repeat}
    </style></head><body><p>本文</p></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let fonts: Vec<String> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Font)
        .map(|r| r.url.to_string())
        .collect();
    assert_eq!(fonts, vec!["https://example.com/fonts/icons.woff2".to_string()], "{fonts:?}");
    let images: Vec<String> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Image)
        .map(|r| r.url.to_string())
        .collect();
    assert!(images.iter().any(|u| u == "https://cdn.example.org/logo.svg"), "{images:?}");
}
#[test]
fn prepare_strips_dangerous_nodes_and_attributes() {
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(SAMPLE, &base).unwrap();
    let body = sanitize::extract_text(&p.doc);
    assert!(!body.contains("window.evil"), "script text leaked");
    assert!(!body.contains("no js"), "noscript text leaked");
    assert!(body.contains("見出し"));
    assert!(body.contains("リンク"));
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let html = String::from_utf8_lossy(&buf).to_string();
    assert!(!html.contains("onerror"), "on* attribute leaked: {html}");
    assert!(!html.contains("onclick"), "on* attribute leaked: {html}");
    // スクリプトは「保存はするが実行しない」方針: 実行可能な script は残さない。
    assert!(!html.contains("<script>"), "executable script leaked: {html}");
    assert!(!html.contains("text/javascript"), "executable script leaked: {html}");
    assert!(html.contains("type=\"application/x-gyotaku-inert\""), "inert script marker missing: {html}");
}

#[test]
fn prepare_prunes_boxes_left_empty_by_dropped_nodes() {
    let base = Url::parse("https://example.com/").unwrap();
    let html = r#"<!doctype html><html><body><div id="ad-slot"><iframe src="https://ads.example/frame"></iframe></div><div class="keep"><p>本文</p><iframe src="https://example.com/embed"></iframe></div><p id="tail">末尾</p></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(!out.contains("ad-slot"), "empty ad box survived: {out}");
    assert!(out.contains("class=\"keep\""), "content box was pruned: {out}");
    assert!(out.contains("末尾"));
}
#[test]
fn prepare_prunes_contentless_fixed_overlays() {
    let base = Url::parse("https://example.com/").unwrap();
    let html = r##"<!doctype html><html><body><div id="bnr" style="position: fixed; z-index: 10000; left:0; bottom:0; width:100%; height:90px;"><div style="position:relative;width:728px;height:90px;"></div><script type="text/plain">var ad=1;</script></div><div id="to-top" style="position: fixed; right:12px; bottom:12px;"><a href="#top">↑</a></div><div id="cookie" style="position: fixed; bottom:0; left:0;">クッキーについて</div><p id="tail">末尾</p></body></html>"##;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(!out.contains("id=\"bnr\""), "contentless overlay survived: {out}");
    assert!(out.contains("id=\"to-top\""), "overlay with a link was pruned: {out}");
    assert!(out.contains("クッキーについて"), "overlay with text was pruned: {out}");
    assert!(out.contains("末尾"));
}

#[test]
fn prepare_prunes_empty_skeleton_boxes() {
    let base = Url::parse("https://example.com/").unwrap();
    let html = r#"<!doctype html><html><body><div class="animate-pulse"><div class="x-skeleton block h-4"></div><div class="shimmer h-2"></div></div><div class="keep"><p>本文</p></div><div class="x-skeleton"><img src="/a.png" alt="骨組み内の画像"></div><div class="w-120 h-120 rounded-circle shadow-loader"></div><div class="loader-note"><p>読み込み案内</p></div><p id="tail">末尾</p></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(!out.contains("x-skeleton block"), "empty skeleton survived: {out}");
    assert!(!out.contains("shimmer"), "empty shimmer survived: {out}");
    assert!(out.contains("class=\"keep\""), "content box was pruned: {out}");
    assert!(out.contains("骨組み内の画像"), "skeleton holding an image was pruned: {out}");
    assert!(!out.contains("shadow-loader"), "empty loader survived: {out}");
    assert!(out.contains("読み込み案内"), "loader-class box with text was pruned: {out}");
    assert!(out.contains("末尾"));
}

#[test]
fn prepare_keeps_loaded_img_with_placeholder_class() {
    // 第10ラウンド再現テスト: Dailymotion のサムネイル img は class に
    // ImgLoader / imgPlaceholder を含み、実 src を持つ。has_rendered_content は
    // 子しか見ないため葉の img が「空の骨組み」と誤判定され、親の器ごと
    // 畳まれてサムネイルが全滅していた。実画像は骨組みではない。
    let base = Url::parse("https://example.com/").unwrap();
    let html = r#"<!doctype html><html><body><div class="card"><div class="ImgLoader__imgLoaderWrapper"><img class="ImgLoader__imgPlaceholder" src="https://cdn.example.com/thumb.jpg" alt="サムネイル"></div><p>タイトル</p></div><div class="x-skeleton"></div><p id="tail">末尾</p></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(out.contains("thumb.jpg"), "loaded img with placeholder class was pruned: {out}");
    assert!(out.contains("imgLoaderWrapper"), "wrapper of a loaded img was pruned: {out}");
    assert!(!out.contains("x-skeleton"), "empty skeleton survived: {out}");
    assert!(out.contains("末尾"));
}

#[test]
fn prepare_promotes_real_url_over_placeholder_src() {
    // 第10ラウンド再現テスト: togetter 型。src は 1×1 の当て絵 p.gif で、
    // 実画像の URL は data-s に載り、JS が差し替える。素の HTML のまま
    // 保存すると差し替えが起きず全サムネイルが当て絵になる。当て絵の
    // ときは data 属性の実 URL を採る。
    let base = Url::parse("https://togetter.example.com/").unwrap();
    let html = r#"<!doctype html><html><body><div class="card"><img class="lazy" data-s="https://img.example.com/real.jpg" src="https://static.example.com/p.gif" data-e="https://static.example.com/noimage200.png"><p>本文</p></div></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(
        out.contains("src=\"https://img.example.com/real.jpg\""),
        "real url in data-s was not promoted: {out}"
    );
    let imgs: Vec<&str> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Image)
        .map(|r| r.url.as_str())
        .collect();
    assert!(imgs.iter().any(|u| u.contains("real.jpg")), "{imgs:?}");
}

#[test]
fn placeholder_lazy_images_trigger_render() {
    // 第10ラウンド: 当て絵 src ＋ data 属性に実 URL という img が
    // まとまってある頁は、描画段でサイト自身の JS に差し替えさせる。
    let imgs: String = (0..4)
        .map(|i| {
            format!(
                "<img class=\"lazy\" data-s=\"https://img.example.com/{i}.jpg\" src=\"https://static.example.com/p.gif\">"
            )
        })
        .collect();
    let html = format!(
        "<!doctype html><html><head><script src=\"/app.js\"></script></head><body>{imgs}<p>{}</p></body></html>",
        "本文".repeat(300)
    );
    assert!(webfossil::render::has_placeholder_lazy_images(&html));
    // 当て絵でない通常の img だけの頁は対象にしない。
    let plain = "<!doctype html><html><head><script src=\"/app.js\"></script></head><body><img src=\"https://img.example.com/a.jpg\"><img src=\"/b.png\"></body></html>";
    assert!(!webfossil::render::has_placeholder_lazy_images(plain));
}

#[test]
fn prepare_recovers_media_url_from_embedded_script() {
    let base = Url::parse("https://x.com/user/status/1").unwrap();
    let html = r#"<!doctype html><html><body><article><div class="player"><video poster="https://pbs.example.com/p.jpg" playsinline></video></div><video></video></article><script>{"video":"https:\/\/video.example.com\/amplify_video\/1\/vid\/avc1\/540x270\/low.mp4?tag=29","hd":"https:\/\/video.example.com\/amplify_video\/1\/vid\/avc1\/720x360\/high.mp4?tag=29"}</script></body></html>"#;
    let p = sanitize::prepare(html, &base).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(
        out.contains("src=\"https://video.example.com/amplify_video/1/vid/avc1/720x360/high.mp4?tag=29\""),
        "high resolution candidate was not attached: {out}"
    );
    let media: Vec<&str> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Media)
        .map(|r| r.url.as_str())
        .collect();
    assert_eq!(media.len(), 2, "both candidates should be queued: {media:?}");
    assert!(media.iter().any(|u| u.contains("720x360")), "{media:?}");
}

#[test]
fn prepare_hinted_repairs_blob_media_from_plain_html() {
    // レンダー後の DOM では <video> の src が blob: になる（実体URLは JS が握っている）。
    // 素の HTML 側にだけ mp4 の URL が残っているので、それを hint として渡して復元する。
    let base = Url::parse("https://x.com/user/status/1").unwrap();
    let rendered = r#"<!doctype html><html><body><article><video class="h-full w-full" src="blob:https://x.com/2f1b0c" poster="https://pbs.example.com/p.jpg" playsinline></video></article></body></html>"#;
    let plain = r#"<html><body><script>{"low":"https://video.example.com/amplify_video/1/vid/avc1/540x270/low.mp4?tag=29","hd":"https://video.example.com/amplify_video/1/vid/avc1/720x360/high.mp4?tag=29"}</script></body></html>"#;
    let p = sanitize::prepare_hinted(rendered, &base, plain).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf).to_string();
    assert!(!out.contains("blob:"), "blob: の src が残っている: {out}");
    assert!(
        out.contains(r#"src="https://video.example.com/amplify_video/1/vid/avc1/720x360/high.mp4?tag=29""#),
        "hint の高解像度候補が src に入っていない: {out}"
    );
    assert!(out.contains("g-media"), "再生覆い対策のクラスが付いていない: {out}");
    assert!(out.contains("controls"), "controls が付いていない: {out}");
    assert!(out.contains("h-full w-full"), "元のクラスを落としてはいけない: {out}");
}

#[test]
fn looks_script_driven_separates_shell_from_static_page() {
    let shell = r#"<!doctype html><html><body><div id="root"></div><script src="/app.js"></script></body></html>"#;
    assert!(webfossil::render::looks_script_driven(shell), "CSR の空殻を静的と判定した");

    let next = r#"<!doctype html><html><body><div id="__next"></div><script id="__NEXT_DATA__" type="application/json">{}</script></body></html>"#;
    assert!(webfossil::render::looks_script_driven(next), "Next.js の空殻を静的と判定した");

    let mut body = String::new();
    for i in 0..80 {
        body.push_str(&format!("<p>静的な本文その{}。ここはサーバが返した時点で読める文章です。</p>", i));
    }
    let static_page = format!(
        "<!doctype html><html><body><main>{}</main><script src=\"/track.js\"></script></body></html>",
        body
    );
    assert!(
        !webfossil::render::looks_script_driven(&static_page),
        "本文のある静的ページで無駄に描画しようとしている"
    );
}

#[test]
fn looks_thin_catches_list_pages_that_load_their_rows_by_script() {
    // 実測: ヤフオクの素の HTML は可視 2,071 字・要素 894 で殻マーカーが無く、
    // looks_script_driven() が false のまま描画されず、殻を保存していた。
    // 要素はあるのに本文が伴わない頁を拾えるかを見る。
    let mut shell = String::from("<!doctype html><html><body><div id=\"shell\">");
    for _ in 0..240 {
        shell.push_str(
            // 実物の一覧と同じく、値が入らない器（アイコン枠・価格枠）も並ぶ。
            "<div class=\"row\"><span class=\"ttl\">商品名</span><span class=\"price\"></span><span class=\"ico\"></span></div>",
        );
    }
    shell.push_str("</div><script src=\"/app.js\"></script></body></html>");
    assert!(
        webfossil::render::looks_thin(&shell),
        "要素の割に本文が薄い一覧頁を描画対象にしていない"
    );
    assert!(
        !webfossil::render::looks_script_driven(&shell),
        "この頁は殻マーカーを持たないので、thin 判定だけで救う必要がある"
    );

    // 本文が十分にある静的頁は描かない（描画 20〜40 秒の二重払いを避ける）。
    let mut body = String::new();
    for i in 0..120 {
        body.push_str(&format!("<p>静的な本文その{}。サーバが返した時点で読めるだけの長さがあります。</p>", i));
    }
    let rich = format!("<!doctype html><html><body><main>{}</main></body></html>", body);
    assert!(!webfossil::render::looks_thin(&rich), "十分に厚い静的頁を描画対象にしている");

    // document.write で構造節を注入する旧式の厚い頁（<header> 無し）は描画対象。
    // 実測: じゃらんトップは素HTMLの本文が厚く thin=false でも、地図とヘッダーが
    // document.write 注入でしか存在せず、素HTML保存では丸ごと欠けていた。
    let mut injected = String::from("<!doctype html><html><body><script>document.write('<div>x</div>');</script>");
    for i in 0..90 {
        injected.push_str(&format!("<p>サーバが返した本文その{}。読めるだけの長さがあります。</p>", i));
    }
    injected.push_str("</body></html>");
    assert!(
        webfossil::render::looks_script_driven(&injected),
        "document.write 注入で <header> を持たない厚い頁を描画対象にしていない"
    );
    // <header> がある頁の広告用 document.write は描画対象にしない（二重払い回避）。
    let with_header = injected.replacen("<body>", "<body><header>見出し</header>", 1);
    assert!(
        !webfossil::render::looks_script_driven(&with_header),
        "<header> のある頁まで描画対象にしている"
    );

    // 極端に小さい頁（about 級）は描いても増えないので対象外。
    let tiny = r#"<!doctype html><html><body><h1>About</h1><p>連絡先はこちらです。</p></body></html>"#;
    assert!(!webfossil::render::looks_thin(tiny), "小さい頁を描画対象にしている");
}

#[test]
fn looks_unrendered_detects_youtube_like_empty_shell() {
    // 実測: YouTube の watch ページを予算 12000ms で描くと、ヘッダーとプレイヤーの
    // 殻だけが残り、ページ本体の器 ytd-page-manager が空タグのまま dump される。
    // 属性の並びは実物に合わせる（YouTube は class が id より先に来る）。
    let shell = concat!(
        r#"<html><body><ytd-app><div id="content"><div id="masthead-container">"#,
        r#"<input id="search"><button>検索</button></div></div>"#,
        r#"<ytd-page-manager class="style-scope ytd-app" id="page-manager"></ytd-page-manager>"#,
        r#"</ytd-app></body></html>"#
    );
    assert!(
        webfossil::render::looks_unrendered(shell, 10),
        "器が空タグの殻を描画済みと誤認した"
    );

    // 本文が組み上がった版は殻ではない。
    let mut body = String::new();
    for i in 0..40 {
        body.push_str(&format!("<p>関連動画その{}のタイトルとチャンネル名です。</p>", i));
    }
    let full = format!(
        concat!(
            r#"<html><body><ytd-app><ytd-page-manager id="page-manager" class="style-scope ytd-app">"#,
            r#"<ytd-watch-flexy><div id="primary">{}</div></ytd-watch-flexy>"#,
            r#"</ytd-page-manager></ytd-app></body></html>"#
        ),
        body
    );
    assert!(
        !webfossil::render::looks_unrendered(&full, 10),
        "本文のある描画結果を殻と誤認した"
    );

    // 素の HTML より文字数が増えていないなら、描画は空振りしている。
    assert!(
        webfossil::render::looks_unrendered(&full, 100_000),
        "描画で文字が増えていないのに描画済みと判定した"
    );
}

#[test]
fn a_page_that_was_small_from_the_start_is_not_rendered_twice() {
    // 実測: example.com は本文 90 字・要素 22 個。描画しても増えないので、
    // 追い描画（深い予算での描き直し）に入ると 7 秒を丸ごと捨てていた。
    let small = concat!(
        "<!doctype html><html><head><title>Example Domain</title></head>",
        "<body><div><h1>Example Domain</h1>",
        "<p>This domain is for use in illustrative examples in documents.</p>",
        "<p><a href=\"https://www.iana.org/domains/example\">More information...</a></p>",
        "</div></body></html>"
    );
    assert!(
        webfossil::render::element_count(small) < 80,
        "example.com 級の小頁を大きい頁と誤認した"
    );
    assert!(
        !webfossil::render::has_empty_shell(small),
        "中身のある小頁を殻と誤認した"
    );

    // 逆に、SPA の器だけが残っている殻は要素数が少なくても追い描画が要る。
    let shell = "<!doctype html><html><body><div id=\"root\"></div></body></html>";
    assert!(
        webfossil::render::element_count(shell) < 80,
        "殻の要素数を大きいと誤認した"
    );
    assert!(
        webfossil::render::has_empty_shell(shell),
        "追い描画が要る殻を「小頁」と誤認した"
    );
    assert!(
        webfossil::render::looks_unrendered(shell, 0),
        "殻を描画済みと誤認した"
    );

    // 本文が組み上がった頁は要素数が多く、従来どおり判定を通す。
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!("<p>段落その{}の本文です。</p>", i));
    }
    let full = format!("<!doctype html><html><body><div id=\"root\">{}</div></body></html>", body);
    assert!(
        webfossil::render::element_count(&full) >= 80,
        "本文のある頁を小頁と誤認した"
    );
}

#[test]
fn looks_unrendered_ignores_comments_after_open_tag() {
    // 実測: 予算 12000ms の YouTube watch は可視文字が 127 万字あるのに
    // 本体の器が空だった。開始タグの直後は即閉じではなく CSS ビルド用の
    // コメントが並ぶため、コメントを読み飛ばさないと殻を検出できない。
    let mut filler = String::new();
    for i in 0..40 {
        filler.push_str(&format!("<span>ナビの項目{}です。</span>", i));
    }
    let shell = format!(
        concat!(
            r#"<html><body><ytd-app><div id="masthead-container">{}</div>"#,
            r#"<ytd-page-manager id="page-manager" class="style-scope ytd-app">"#,
            r#"<!--css-build:shady--><!--css_build_scope:ytd-page-manager-->"#,
            r#"<!--css_build_styles:video.youtube.src.web.polymer.shared.ui.styles--></ytd-page-manager>"#,
            r#"</ytd-app></body></html>"#
        ),
        filler
    );
    assert!(
        webfossil::render::looks_unrendered(&shell, 10),
        "開始タグ直後のコメントで空の殻を見逃した"
    );

    // コメントの後ろに中身があれば殻ではない。
    let filled = format!(
        concat!(
            r#"<html><body><ytd-app><div id="masthead-container">{}</div>"#,
            r#"<ytd-page-manager id="page-manager" class="style-scope ytd-app">"#,
            r#"<!--css-build:shady--><ytd-watch-flexy><div id="primary">"#,
            r#"<p>動画のタイトルと説明文がここに入ります。</p></div></ytd-watch-flexy>"#,
            r#"</ytd-page-manager></ytd-app></body></html>"#
        ),
        filler
    );
    assert!(
        !webfossil::render::looks_unrendered(&filled, 10),
        "コメントの後ろに中身がある描画結果を殻と誤認した"
    );
}

#[test]
fn extract_text_and_markdown_are_plain() {
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(SAMPLE, &base).unwrap();
    let text = sanitize::extract_text(&p.doc);
    assert!(text.contains("本文"));
    let md = sanitize::to_markdown(&p.doc, &p.title, p.base.as_str());
    assert!(md.starts_with("# テスト ページ"), "{md}");
    assert!(md.contains("- Source: https://cdn.example.org/assets/"), "{md}");
    assert!(md.contains("# 見出し"), "{md}");
    assert!(md.contains("[リンク](https://cdn.example.org/rel?x=1)"), "{md}");
    assert!(md.contains("**強調**"), "{md}");
    assert!(!md.contains("<script"), "{md}");
    assert!(!md.contains("<p>"), "{md}");
}

#[test]
fn find_url_handles_punctuation_and_japanese_text() {
    assert_eq!(
        agent::find_url("これを魚拓して: https://example.com/a?b=1 。").as_deref(),
        Some("https://example.com/a?b=1")
    );
    assert_eq!(
        agent::find_url("(http://example.com/x)").as_deref(),
        Some("http://example.com/x")
    );
    assert_eq!(agent::find_url("URLなし").as_deref(), None);
}

#[test]
fn find_id_needs_exactly_22_chars() {
    let id = util::new_id();
    assert_eq!(agent::find_id(&format!("id={id} を読んで")).as_deref(), Some(id.as_str()));
    assert_eq!(agent::find_id("abc"), None);
    assert_eq!(agent::find_id(&"a".repeat(30)), None);
    assert_eq!(agent::find_id(&"1".repeat(22)), None, "digits only must be rejected");
}

#[test]
fn strip_video_controls_drops_only_the_attribute() {
    let src = concat!(
        "<p>a</p><video controls src=\"/r/x\" class=\"v\">t</video>",
        "<video class=\"w\" controls=\"\" data-gyotaku-media=\"\"></video>",
        "<video preload=\"metadata\" controlslist=\"nodownload\"></video>",
        "<controls>not a video</controls>"
    );
    let out = service::strip_video_controls(src);
    assert!(out.contains("<video src=\"/r/x\" class=\"v\">"), "{out}");
    assert!(out.contains("<video class=\"w\" data-gyotaku-media=\"\">"), "{out}");
    assert!(out.contains("<video preload=\"metadata\" controlslist=\"nodownload\">"), "{out}");
    assert!(out.contains("<controls>not a video</controls>"), "{out}");
    // 残る " controls" は controlslist= の1個だけ。
    assert_eq!(out.matches(" controls").count(), 1, "{out}");
}

#[test]
fn strip_video_controls_borrows_when_nothing_to_do() {
    let src = "<video src=\"/r/x\"></video><p>hi</p>";
    match service::strip_video_controls(src) {
        std::borrow::Cow::Borrowed(v) => assert_eq!(v, src),
        std::borrow::Cow::Owned(v) => panic!("unexpected rewrite: {v}"),
    }
}

#[test]
fn agent_documents_are_consistent() {
    let base = "https://g.example";
    let spec = agent::openapi(base);
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["paths"]["/api/v1/archives"]["post"].is_object());
    let card = agent::agent_card(base);
    assert_eq!(card["supportedInterfaces"][0]["url"], "https://g.example/a2a");
    assert_eq!(card["supportedInterfaces"][0]["protocolVersion"], "1.0.0");
    assert!(card["skills"].is_array());
    let llms = agent::llms_txt(base);
    assert!(llms.contains("https://g.example/openapi.json"));
    assert!(llms.contains("https://g.example/mcp/server-card"));
}

#[test]
fn css_references_find_urls_and_imports() {
    let base = Url::parse("https://cdn.example.org/css/app.css").unwrap();
    let css = concat!(
        "@import \"theme.css\";\n",
        ".a{background:url(pic.png) no-repeat}\n",
        ".b{background:url('/bg/a b.jpg')}\n",
        ".c{fill:url(#grad)}\n",
        ".d{background:url(data:image/png;base64,AAA)}\n",
        "@font-face{src:url(\"font.woff2\") format('woff2')}",
    );
    let refs = sanitize::css_references(css, &base);
    let urls: Vec<String> = refs.iter().map(|r| r.url.to_string()).collect();
    assert_eq!(urls.len(), 4, "{urls:?}");
    assert_eq!(urls[0], "https://cdn.example.org/css/theme.css");
    assert_eq!(urls[1], "https://cdn.example.org/css/pic.png");
    assert_eq!(urls[2], "https://cdn.example.org/bg/a%20b.jpg");
    assert_eq!(urls[3], "https://cdn.example.org/css/font.woff2");
    // start/end は URL 本体（引用符を含まない）を指す
    assert_eq!(&css[refs[0].start..refs[0].end], "theme.css");
    assert_eq!(&css[refs[3].start..refs[3].end], "font.woff2");
}

#[test]
fn rewrite_css_swaps_saved_and_blanks_unsaved() {
    let base = Url::parse("https://cdn.example.org/css/app.css").unwrap();
    let css = concat!(
        "@import \"theme.css\";\n",
        ".a{background:url(pic.png)}\n",
        ".b{background:url(missing.png)}\n",
        ".c{fill:url(#grad)}",
    );
    let refs = sanitize::css_references(css, &base);
    let mut saved = std::collections::BTreeMap::new();
    saved.insert(
        "https://cdn.example.org/css/theme.css".to_string(),
        "a".repeat(64),
    );
    saved.insert(
        "https://cdn.example.org/css/pic.png".to_string(),
        "b".repeat(64),
    );
    let out = sanitize::rewrite_css(css, &refs, &saved);
    assert!(out.contains(&format!("@import \"\"/r/{}\"\";", "a".repeat(64))) || out.contains(&format!("/r/{}", "a".repeat(64))), "{out}");
    assert!(out.contains(&format!("/r/{}", "b".repeat(64))), "{out}");
    assert!(!out.contains("pic.png"), "{out}");
    assert!(!out.contains("missing.png"), "{out}");
    assert!(out.contains("data:,"), "{out}");
    assert!(out.contains("url(#grad)"), "{out}");
    assert!(out.starts_with("@import "), "{out}");
}

#[test]
fn srcset_keeps_every_candidate_with_descriptor() {
    let base = Url::parse("https://example.com/dir/page.html").unwrap();
    let html = concat!(
        "<html><head><title>s</title></head><body>",
        "<picture><source srcset=\"a.png 1x, b.png 2x, missing.png 3x\" type=\"image/png\">",
        "<img alt=\"p\" src=\"a.png\"></picture>",
        "<img alt=\"q\" srcset=\"b.png 1x, a.png 2x, data:image/png;base64,AA 4x\" src=\"b.png\">",
        "</body></html>",
    );
    let p = sanitize::prepare(html, &base).unwrap();
    let urls: Vec<String> = p.resources.iter().map(|r| r.url.to_string()).collect();
    for want in ["a.png", "b.png", "missing.png"] {
        assert!(
            urls.iter().any(|u| u.ends_with(want)),
            "srcset の全候補を取得対象にする: {want} not in {urls:?}"
        );
    }
    assert!(!urls.iter().any(|u| u.starts_with("data:")), "{urls:?}");
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf);
    assert!(
        out.contains("https://example.com/dir/a.png 1x, https://example.com/dir/b.png 2x, https://example.com/dir/missing.png 3x"),
        "{out}"
    );
    assert!(out.contains("data-gyotaku-srcset"), "{out}");
    assert!(out.contains("https://example.com/dir/b.png 1x, https://example.com/dir/a.png 2x"), "{out}");
    assert!(!out.contains("data:image/png"), "{out}");
}

#[test]
fn prepare_collects_urls_from_inline_style_attribute() {
    // style 属性の url() も素材として棚卸しする。ここを素通りさせると YouTube の
    // プレイヤーサムネイル（background-image: url(...) でしか残らない）が
    // CSP の img-src 'self' に阻かれて黒画面のままになる。
    let base = Url::parse("https://www.youtube.com/watch?v=abc").unwrap();
    let html = concat!(
        "<html><head><title>s</title></head><body>",
        "<div class=\"thumb\" style=\"background-image: url(https://i.ytimg.com/vi/abc/maxresdefault.jpg)\"></div>",
        "<div class=\"icon\" style=\"background:url(/fonts/icons.woff2) no-repeat\"></div>",
        "<div class=\"plain\" style=\"color: red\"></div>",
        "</body></html>",
    );
    let p = sanitize::prepare(html, &base).unwrap();
    let images: Vec<String> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Image)
        .map(|r| r.url.to_string())
        .collect();
    assert!(
        images.iter().any(|u| u == "https://i.ytimg.com/vi/abc/maxresdefault.jpg"),
        "{images:?}"
    );
    let fonts: Vec<String> = p
        .resources
        .iter()
        .filter(|r| r.kind == sanitize::ResourceKind::Font)
        .map(|r| r.url.to_string())
        .collect();
    assert_eq!(fonts, vec!["https://www.youtube.com/fonts/icons.woff2".to_string()], "{fonts:?}");
    let mut buf: Vec<u8> = Vec::new();
    for child in p.doc.children() {
        child.serialize(&mut buf).unwrap();
    }
    let out = String::from_utf8_lossy(&buf);
    assert!(out.contains("data-gyotaku-style"), "{out}");
    // url() を持たない style は素通り（無駄なマーカーを付けない）
    let plain = p.doc.select_first(".plain").expect(".plain");
    let attrs = plain.attributes.borrow();
    assert!(attrs.get("data-gyotaku-style").is_none());
    assert_eq!(attrs.get("style"), Some("color: red"));
}

#[test]
fn url_key_normalizes_encoded_and_decoded_urls() {
    let enc = "https://krsw-wiki.in/wiki/%E3%83%A1%E3%82%A4%E3%83%B3%E3%83%9A%E3%83%BC%E3%82%B8";
    let dec = "https://krsw-wiki.in/wiki/メインページ";
    assert_eq!(util::url_key(enc), util::url_key(dec));
    // 前後空白・ホスト大文字・既定ポートも同じキーに寄る
    assert_eq!(
        util::url_key("  HTTPS://Example.COM:443/a  "),
        util::url_key("https://example.com/a")
    );
    // URL にならない文字列は trim だけで素通し
    assert_eq!(util::url_key("  そのまま  "), "そのまま");
}

#[test]
fn range_header_parses_single_ranges() {
    use util::RangeSpec::{Full, Satisfiable, Unsatisfiable};
    assert_eq!(util::parse_range(None, 1000), Full);
    assert_eq!(util::parse_range(Some("bytes=0-99"), 1000), Satisfiable(0, 99));
    assert_eq!(util::parse_range(Some("bytes=100-"), 1000), Satisfiable(100, 999));
    assert_eq!(util::parse_range(Some("BYTES = 0-0"), 1000), Satisfiable(0, 0));
    assert_eq!(util::parse_range(Some("bytes=-100"), 1000), Satisfiable(900, 999));
    assert_eq!(util::parse_range(Some("bytes=-5000"), 1000), Satisfiable(0, 999));
    assert_eq!(util::parse_range(Some("bytes=900-5000"), 1000), Satisfiable(900, 999));
    assert_eq!(util::parse_range(Some("bytes=1000-"), 1000), Unsatisfiable);
    assert_eq!(util::parse_range(Some("bytes=0-"), 0), Unsatisfiable);
    assert_eq!(util::parse_range(Some("bytes=-0"), 1000), Unsatisfiable);
    // 書式不正・複数レンジ・未知の単位は Range を無視して全体を返す
    assert_eq!(util::parse_range(Some("bytes=abc"), 1000), Full);
    assert_eq!(util::parse_range(Some("bytes=9-2"), 1000), Full);
    assert_eq!(util::parse_range(Some("bytes=0-9,20-29"), 1000), Full);
    assert_eq!(util::parse_range(Some("items=0-9"), 1000), Full);
    assert_eq!(util::parse_range(Some("bytes=+5-9"), 1000), Full);
    assert_eq!(util::parse_range(Some("bytes"), 1000), Full);
}

/// 外枠の `.g-page,.g-page *{box-sizing:content-box}` は必ず `@layer g-chrome` の
/// **中**に無ければならない。層の外に置くと、サイト側の Tailwind preflight（層の中）に
/// 勝ってしまい、w-full + px-6 のような border-box 前提のレイアウトが padding の分だけ
/// 膨らんで右端が切れる（実測: X のポスト魚拓でサイドバーが right=1408 まで伸びた）。
#[test]
fn archive_footer_is_fixed_to_viewport_bottom() {
    let css = webfossil::templates::CSS;
    assert!(
        css.contains(".g-foot{position:fixed;left:0;right:0;bottom:0"),
        "魚拓頁の脚注が画面下端固定になっていない"
    );
}

#[test]
fn content_box_reset_lives_inside_chrome_layer() {
    let css = webfossil::templates::CSS;
    let layer_at = css.find("@layer g-chrome{").expect("@layer g-chrome が無い");
    let rule_at = css
        .find(".g-page,.g-page *{box-sizing:content-box}")
        .expect("content-box のリセットが無い");
    // @layer g-chrome{ の開き括弧に対応する閉じ括弧を数える
    let mut depth = 0usize;
    let mut layer_end = None;
    for (i, ch) in css.char_indices().skip(layer_at) {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    layer_end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let layer_end = layer_end.expect("@layer g-chrome が閉じていない");
    assert!(
        rule_at > layer_at && rule_at < layer_end,
        "content-box のリセットは @layer g-chrome の中に置く必要がある（layer {layer_at}..{layer_end}, rule {rule_at}）"
    );
}

/// 外枠 CSS の `.g-content <要素>` 規則は魚拓（`.g-content > .g-page`）の内側にも当たる。
/// サイトが宣言していないプロパティでは層内の宣言が勝つので、`:not(.g-page *)` で
/// 魚拓の子孫を必ず除外する（実測: Google のページ送り table の td に `--line` の
/// 1px 枠が出て「謎の黒淵」になった）。
#[test]
fn content_rules_never_reach_inside_the_archive() {
    let css = webfossil::templates::CSS;
    let mut rest = css;
    let mut checked = 0usize;
    while let Some(i) = rest.find(".g-content ") {
        let tail = &rest[i..];
        let brace = tail.find('{').expect(".g-content 規則が閉じていない");
        let selector = &tail[..brace];
        assert!(
            selector.contains(":not(.g-page *)"),
            "魚拓の中に漏れる規則: {selector}"
        );
        checked += 1;
        rest = &tail[brace..];
    }
    assert!(checked > 0, ".g-content の要素規則が見つからない");
}

/// 魚拓の中の「先頭要素の負のマージン」は親へマージン相殺で抜ける。example.com は
/// 先頭の svg に margin-top:-2.75em を持つため、受け皿が素のブロックだと
/// main ごと 44px 上へ引き上げられ、上の帯（.g-note / .g-hist）に食い込む。
/// 受け皿は BFC にして外へ逃がさず、はみ出した描画は自分の中で切る。
#[test]
fn archive_content_cannot_push_the_outer_chrome() {
    let css = webfossil::templates::CSS;
    let start = css.find(".g-content{").expect(".g-content の基底規則が無い");
    let rule = &css[start..start + css[start..].find('}').expect("閉じていない")];
    assert!(rule.contains("display:flow-root"), "BFC になっていない: {rule}");
    assert!(rule.contains("overflow:clip"), "はみ出しを切っていない: {rule}");
}

/// `.g-page` は transform で固定配置の基準を内側に閉じ込めている。その副作用で
/// 画面外へ逃がしてある fixed の中身（Bootstrap offcanvas の translateX(100%)）が
/// 頁のスクロール幅に算入される。切り落としは無条件ではなく、配信時の
/// viewer スクリプトが「溢れの原因が画面外の待機要素だけ」と確かめてから行う。
/// ここではその土台（transform）が残っていることだけを固定する。
#[test]
fn archive_wrapper_keeps_fixed_containment_transform() {
    let css = webfossil::templates::CSS;
    // 魚拓の中身を受ける基底規則（min-height を持つ方）を選ぶ。
    let mark = css
        .find("min-height:calc(100vh - 64px)")
        .expect("魚拓を受ける .g-page の基底規則が無い");
    let at = css[..mark].rfind(".g-page{").expect(".g-page の基底規則が無い");
    let tail = &css[at..];
    let end = tail.find('}').expect(".g-page の基底規則が閉じていない");
    let rule = &tail[..end];
    assert!(
        rule.contains("transform:translateZ(0)"),
        "固定配置を閉じ込める transform が消えている: {rule}"
    );
}

#[test]
fn scope_css_confines_page_styles_to_scope() {
    let css = concat!(
        "html,body{margin:0;padding:0}\n",
        "body.theme p{color:#111}\n",
        "*{box-sizing:border-box}\n",
        ".card:hover{color:red}\n",
        "@media (min-width:600px){body{padding:10px}.x{color:blue}}\n",
        "@font-face{font-family:A;src:url(/r/abc)}",
    );
    let out = sanitize::scope_css(css, ".g-page");
    // html と body は同じ scope に縮退するので重複しない
    assert!(out.contains(".g-page{margin:0;padding:0;}"), "{out}");
    // body.theme p は body の修飾クラスを保ったまま scope 配下の p に
    assert!(out.contains(".g-page.theme p{color:#111;}"), "{out}");
    assert!(out.contains(".g-page, .g-page *{box-sizing:border-box;}"), "{out}");
    assert!(out.contains(".g-page .card:hover{color:red}"), "{out}");
    assert!(
        out.contains("@media (min-width:600px){.g-page{padding:10px;}.g-page .x{color:blue}}"),
        "{out}"
    );
    // @font-face はセレクタではないので素通し
    assert!(out.contains("@font-face{font-family:A;src:url(/r/abc)}"), "{out}");
    // 外枠（実ページの body）に届くセレクタは残さない
    assert!(!out.contains("body{"), "{out}");
    assert!(!out.contains("html{"), "{out}");
}
#[test]
fn scope_css_keeps_page_visible_but_keeps_layout() {
    let css = concat!(
        "body{content:url(a.png) url(b.png);display:none}\n",
        "body{background:#eee}\n",
        "body{display:flex;visibility:hidden}\n",
        "body>.wrap{display:none}\n",
    );
    let out = sanitize::scope_css(css, ".g-page");
    // body 側のブロックだけを見る（子孫の display:none は残すため）
    let page_block = out.split(".g-page > .wrap").next().unwrap_or("");
    // body の display:none は FOUC 用なので落とす
    assert!(!page_block.contains("display:none"), "{out}");
    // 本文を隠す宣言も落とす
    assert!(!page_block.contains("visibility:hidden"), "{out}");
    // 余計なレイアウト宣言は残す
    assert!(out.contains("background:#eee"), "{out}");
    assert!(out.contains("display:flex"), "{out}");
    // 子孫の display:none は元サイトの意図なので残す
    assert!(out.contains(".g-page > .wrap{display:none}"), "{out}");
    // content の url() は表示に影響しないので残す
    assert!(out.contains("content:url(a.png) url(b.png)"), "{out}");
}

#[test]
fn scope_css_keeps_body_qualifiers_for_layout_branches() {
    // body.layout-3-r の修飾クラスを落とすと、同じ CSS に並ぶ他レイアウト用の規則まで
    // 一斉にマッチし、負のマージンだけが効いて本文が左へ飛ぶ（seesaawiki で実測）。
    let css = concat!(
        "body.layout-3-r div#main{margin:0 0 0 -460px}\n",
        "body.layout-3-r div#main div.column-inner{margin:0 10px 0 460px}\n",
        "html.side-on body.layout-3-r #wrap{width:950px}\n",
        "body.layout-3-r.foo{display:none}\n",
    );
    let out = sanitize::scope_css(css, ".g-page");
    assert!(
        out.contains(".g-page.layout-3-r div#main{margin:0 0 0 -460px;}"),
        "{out}"
    );
    assert!(
        out.contains(".g-page.layout-3-r div#main div.column-inner{margin:0 10px 0 460px;}"),
        "{out}"
    );
    // html 側の修飾も同じラッパーへ寄せる
    assert!(out.contains(".g-page.side-on.layout-3-r #wrap{width:950px;}"), "{out}");
    // 修飾付きラッパーを隠す宣言も落とす
    assert!(!out.contains("display:none"), "{out}");
}

#[test]
fn scope_css_applies_body_classes_to_the_wrapper_itself() {
    // 配信ラッパーは <div class="g-page srp"> のように body のクラスを自分自身に持つ。
    // `.srp{container-type:inline-size}` を `.g-page .srp`（子孫）だけにするとラッパーに
    // 当たらず、@container クエリの基準が消える。Google 検索の魚拓でこれが起き、
    // グリッドが 22 トラックから 14 トラックへ落ちて右パネルが本文に重なった（実測）。
    let classes = vec!["srp".to_string(), "g-body".to_string()];
    let css = concat!(
        ".srp{container-name:srp;container-type:inline-size}\n",
        ".srp .x{color:red}\n",
        ".other{color:blue}\n",
    );
    let out = sanitize::scope_css_with_classes(css, ".g-page", &classes);
    assert!(out.contains(".g-page.srp, .g-page .srp{container-name:srp;"), "{out}");
    // 子孫セレクタにも自己形を併記する（.g-page.srp .x）
    assert!(out.contains(".g-page.srp .x, .g-page .srp .x{color:red;}"), "{out}");
    // ラッパーが持たないクラスは従来どおり子孫形だけ
    assert!(out.contains(".g-page .other{color:blue}"), "{out}");
    assert!(!out.contains(".g-page.other"), "{out}");
    // クラス情報を渡さない従来経路は挙動不変
    let plain = sanitize::scope_css(css, ".g-page");
    assert!(plain.contains(".g-page .srp{"), "{out}");
    assert!(!plain.contains(".g-page.srp"), "{out}");
}

#[test]
fn scope_css_applies_root_data_attributes_to_the_wrapper_itself() {
    // booking の `[data-bui-theme=traveller-light]{--bui_font_size:...}` は
    // html 要素自身への規則。子孫形だけだと永遠にマッチせず変数が未定義になる。
    // data-* は自己形を併記し、内側向けの属性セレクタではラッパーが属性を
    // 持たないので無害。非 data-* の属性先頭は従来どおり子孫形だけ。
    let css = concat!(
        "[data-bui-theme=traveller-light]{--bui_font:14px}\n",
        "[data-bui-theme=traveller-dark] .x{color:red}\n",
        "[hidden]{display:none}\n",
    );
    let out = sanitize::scope_css(css, ".g-page");
    assert!(
        out.contains(".g-page[data-bui-theme=traveller-light], .g-page [data-bui-theme=traveller-light]"),
        "{out}"
    );
    assert!(
        out.contains(".g-page[data-bui-theme=traveller-dark] .x, .g-page [data-bui-theme=traveller-dark] .x"),
        "{out}"
    );
    assert!(out.contains(".g-page [hidden]{display:none}"), "{out}");
    assert!(!out.contains(".g-page[hidden]"), "{out}");
}

#[test]
fn scope_css_survives_escaped_class_names() {
    // Tailwind の任意プロパティは `.\\[font-feature-settings\\:\\'ss01\\'\\]` のように
    // バックスラッシュを含む。これを「引用符の開始」と誤認すると、以降の CSS 全体が
    // 1個の文字列として飲み込まれ、スコープが途中で止まる（X の styles.css で実測:
    // 63.9% が未スコープになり .sm\\:block が外枠へ漏れて魚拓のレイアウトが崩れた）。
    let css = concat!(
        r#".\[font-feature-settings\:\'ss01\'\]{font-feature-settings:"ss01"}"#,
        "\n",
        ".hidden{display:none}\n",
        ".sm\\:block{display:block}\n",
        "@media (width >= 512px){.sm\\:block{display:block}}\n",
        r#".before\:content-\[\'x\'\]::before{content:'x'}"#,
        "\n",
        ".after{color:red}",
    );
    let out = sanitize::scope_css(css, ".g-page");
    assert!(
        out.contains(r#".g-page .\[font-feature-settings\:\'ss01\'\]{font-feature-settings:"ss01"}"#),
        "{out}"
    );
    // エスケープ付きセレクタの後ろもスコープされ続ける
    assert!(out.contains(".g-page .hidden{display:none}"), "{out}");
    assert!(out.contains(r#".g-page .sm\:block{display:block}"#), "{out}");
    assert!(
        out.contains("@media (width >= 512px){"),
        "media query should survive: {out}"
    );
    assert!(
        out.contains(r#".g-page .before\:content-\[\'x\'\]::before{content:'x'}"#),
        "{out}"
    );
    assert!(out.contains(".g-page .after{color:red}"), "{out}");
    // スコープされていない素のセレクタが残っていない
    assert!(!out.contains("}.hidden{"), "{out}");
    assert!(!out.contains("}.after{"), "{out}");
}

#[test]
fn scope_css_pins_color_scheme_to_light() {
    // 魚拓は「取得した時点の見た目」を残すものなので、閲覧者の OS がダークでも
    // 配色が変わってはいけない。X はページ内に
    //   @media (prefers-color-scheme:dark){.g-page:not([data-theme]){background:#000}}
    // を埋め込んでおり、これを保存すると地の色だけ黒くなって文字が読めなくなる（実測）。
    let css = concat!(
        "@media (prefers-color-scheme:dark){.dark-only{color:#fff}}\n",
        "@media (prefers-color-scheme:light){.light-only{color:#000}}\n",
        "@media screen and (prefers-color-scheme:light){.screen-light{color:#111}}\n",
        "@media (width >= 512px) and (prefers-color-scheme:dark){.wide-dark{color:#222}}\n",
        "@media (prefers-color-scheme:light) and (width >= 512px){.light-wide{color:#333}}\n",
        "@media (width >= 512px){.wide{color:#444}}",
    );
    let out = sanitize::scope_css(css, ".g-page");
    // dark 専用は丸ごと落とす
    assert!(!out.contains("dark-only"), "{out}");
    assert!(!out.contains("wide-dark"), "{out}");
    assert!(!out.contains("prefers-color-scheme"), "{out}");
    // light 専用は条件を外して常時適用にする
    assert!(out.contains(".g-page .light-only{color:#000}"), "{out}");
    // 他の条件は残す
    assert!(out.contains("@media screen{"), "{out}");
    assert!(out.contains(".g-page .screen-light{color:#111}"), "{out}");
    assert!(out.contains("@media (width >= 512px){"), "{out}");
    assert!(out.contains(".g-page .light-wide{color:#333}"), "{out}");
    assert!(out.contains(".g-page .wide{color:#444}"), "{out}");
}

#[test]
fn scrub_stored_color_scheme_cleans_only_style_blocks() {
    // 古い保存物には prefers-color-scheme 依存の CSS が残っている。配信時に落とす。
    let html = concat!(
        "<html><head><style>.g-page{background:#fff}",
        "@media (prefers-color-scheme:dark){.g-page{background:#000}}</style>",
        "<style>.g-page .x{color:red}</style></head>",
        "<body><p>prefers-color-scheme という文字列は本文にも出る</p></body></html>",
    );
    let out = service::scrub_stored_color_scheme(html).expect("should change");
    assert!(!out.contains("@media (prefers-color-scheme"), "{out}");
    assert!(out.contains(".g-page{background:#fff}"), "{out}");
    assert!(out.contains(".g-page .x{color:red}"), "{out}");
    // 本文の文字列は書き換えない
    assert!(out.contains("本文にも出る"), "{out}");
    // 対象が無ければ None（無駄な書き込みをしない）
    assert!(service::scrub_stored_color_scheme("<html><body>x</body></html>").is_none());
}

#[test]
fn strip_color_scheme_media_keeps_light_rules() {
    let css = concat!(
        "@media (prefers-color-scheme:dark){.a{color:#fff}}",
        "@media (prefers-color-scheme:light){.b{color:#000}}",
        "@media (width >= 512px){.c{color:#333}}",
    );
    let out = sanitize::strip_color_scheme_media(css);
    assert!(!out.contains("prefers-color-scheme"), "{out}");
    assert!(!out.contains(".a{"), "{out}");
    assert!(out.contains(".b{color:#000}"), "{out}");
    assert!(out.contains("@media (width >= 512px){.c{color:#333}}"), "{out}");
}
#[test]
fn parse_tz_accepts_common_notations() {
    assert_eq!(util::parse_tz("JST"), Some(9 * 3600));
    assert_eq!(util::parse_tz("utc"), Some(0));
    assert_eq!(util::parse_tz("Asia/Tokyo"), Some(9 * 3600));
    assert_eq!(util::parse_tz("+09:00"), Some(9 * 3600));
    assert_eq!(util::parse_tz("-5"), Some(-5 * 3600));
    assert_eq!(util::parse_tz("9"), Some(9 * 3600));
    assert_eq!(util::parse_tz("+05:45"), Some(5 * 3600 + 45 * 60));
    assert_eq!(util::parse_tz("19"), None);
    assert_eq!(util::parse_tz("+09:60"), None);
    assert_eq!(util::parse_tz("JST5"), None);
    assert_eq!(util::parse_tz(""), None);
}

#[test]
fn short_time_follows_offset_and_day_boundary() {
    // 2026-11-05T16:00:00Z = 2026-11-06T01:00 JST
    assert_eq!(util::format_short_at(1_793_894_400, 9 * 3600), "11-06 01:00");
    assert_eq!(util::format_short_at(1_793_894_400, 0), "11-05 16:00");
    assert_eq!(util::format_short_at(0, 9 * 3600), "01-01 09:00");
    assert_eq!(util::format_short_at(0, 0), "01-01 00:00");
}

#[test]
fn visible_times_are_local_while_epoch_stays_utc() {
    // 既定の表示タイムゾーンは JST。機械可読側は UTC のまま。
    let ts = 1_793_894_400; // 2026-11-05T16:00:00Z
    assert_eq!(util::tz_offset_secs(), 9 * 3600);
    assert_eq!(util::tz_label(), "JST");
    assert_eq!(util::local_short(ts), "11-06 01:00");
    assert!(util::local_human(ts).ends_with(" JST"), "{}", util::local_human(ts));
    assert!(util::local_rfc3339(ts).ends_with("+09:00"), "{}", util::local_rfc3339(ts));
    assert_eq!(util::rfc3339(ts), "2026-11-05T16:00:00Z");
}

#[test]
fn chrome_refresh_updates_outer_frame_and_keeps_body() {
    let meta = webfossil::db::ArchiveMeta {
        id: "abcdefghijklmnopqrstuv".to_string(),
        url: "https://example.com/".to_string(),
        final_url: "https://example.com/".to_string(),
        title: "例".to_string(),
        description: String::new(),
        host: "example.com".to_string(),
        mode: "snapshot".to_string(),
        status: 200,
        content_type: "text/html".to_string(),
        size: 1234,
        created_at: 1_793_894_400, // 2026-11-05T16:00:00Z = 2026-11-06 01:00 JST
        fetch_ms: 5,
        resource_count: 0,
        resource_bytes: 0,
        lang: "ja".to_string(),
        visibility: "public".to_string(),
    };
    let base = "http://127.0.0.1:8099";
    let root_style = "font-size: 62.5%; font-family: Roboto, Arial, sans-serif";
    let page = webfossil::service::render_page(&meta, "<p>本文</p>", "", "", root_style, base);
    // 現行の外枠なら何もしない（無駄な書き換えをしない）。
    assert!(webfossil::service::refresh_page_chrome(&page, &meta, base).is_none());
    // 原本 <html style> の宣言は、rem の基準になるので html と .g-page の両方に載る。
    // ここを落とすと 62.5% 指定のサイトが 16px 基準に戻り、見出しが倍近い大きさになる。
    assert!(page.contains(&format!(
        "<html lang=\"ja\" style=\"{root_style}\">"
    )));
    assert!(page.contains(&format!("<div class=\"g-page\" style=\"{root_style}\">")));
    // 配色テーマの data 属性はラッパーへ載せ直す（CSS の [data-bs-theme=dark] を効かせる）。
    let themed = webfossil::service::render_page(
        &meta,
        "<p>x</p>",
        "bg-light",
        " data-bs-theme=\"dark\"",
        "",
        base,
    );
    assert!(
        themed.contains("<div class=\"g-page bg-light\" data-bs-theme=\"dark\">"),
        "{themed}"
    );
    // 二重に実体参照化されていない（属性を読み直して組み直しても同じになる）。
    assert!(!page.contains("&amp;quot;"));
    // ヘッダーの1行フォーム（URL を貼ると魚拓にしてその魚拓へ送る）。
    // 幅190pxの入力欄が nav の隣に並び、押すと /archive へ POST する。
    assert!(page.contains("class=\"g-quick\""), "URL欄が無い");
    assert!(page.contains("action=\"/archive\""), "送信先が違う: {page}");
    assert!(page.contains("name=\"url\""), "URL欄の名前が無い");
    assert!(page.contains("name=\"go\" value=\"1\""), "作成頁を挟む設定が無い");
    assert!(page.contains(">魚拓</button>"), "ボタンの文言が違う");

    // 古い外枠（UTC ベタ書きの帯）でも、配信時に現行の外枠へ差し替わり本文は残る。
    let stale = page.replacen(
        "<div class=\"g-meta\">",
        "<div class=\"g-meta\"><span>2026-11-06T01:00:08Z</span>",
        1,
    );
    assert!(stale.contains("2026-11-06T01:00:08Z"));
    let fixed = webfossil::service::refresh_page_chrome(&stale, &meta, base).expect("外枠を差し替える");
    assert!(!fixed.contains("2026-11-06T01:00:08Z"), "古い帯は消える");
    assert!(fixed.contains("2026-11-06 01:00 JST"), "現行の帯になる");
    assert!(fixed.contains("<p>本文</p>"), "本文は保たれる");
    assert!(fixed.contains("<main class=\"g-content\">"), "本文の境界は保たれる");
    // 外枠を持たない断片には触らない。
    assert!(webfossil::service::refresh_page_chrome("<p>only</p>", &meta, base).is_none());
}

#[test]
fn created_page_links_original_and_copy() {
    // 作成完了ページの「元のURL」「複製」は素のテキストだと踏めない。実リンクにする。
    let meta = webfossil::db::ArchiveMeta {
        id: "abcdefghijklmnopqrstuv".to_string(),
        url: "https://example.com/a?b=1&c=2".to_string(),
        final_url: "https://example.com/a?b=1&c=2".to_string(),
        title: "例".to_string(),
        description: String::new(),
        host: "example.com".to_string(),
        mode: "snapshot".to_string(),
        status: 200,
        content_type: "text/html".to_string(),
        size: 1234,
        created_at: 1_793_894_400,
        fetch_ms: 5,
        resource_count: 0,
        resource_bytes: 0,
        lang: "ja".to_string(),
        visibility: "public".to_string(),
    };
    let base = "http://127.0.0.1:8099";
    let page = webfossil::templates::created(&meta, "tok", base, None);
    assert!(
        page.contains("href='https://example.com/a?b=1&amp;c=2' target='_blank' rel='noopener noreferrer nofollow'"),
        "元のURL がリンクになっていない: {page}"
    );
    assert!(
        page.contains("href='/a/abcdefghijklmnopqrstuv' target='_blank' rel='noopener'>http://127.0.0.1:8099/a/abcdefghijklmnopqrstuv</a>"),
        "複製 がリンクになっていない: {page}"
    );
}


#[test]
fn prepare_flattens_nested_buttons_so_siblings_stay_inside() {
    // html5ever は button の入れ子で外側を閉じ、内側を兄弟へ昇格させる。
    // その結果それ以降の兄弟が親の外へ押し出される（YouTube の #secondary が #columns の外へ落ちた）。
    let html = concat!(
        "<!DOCTYPE html><html><body>",
        "<div id='columns'><div id='primary'>",
        "<button class='outer'><div><button class='inner'>x</button></div></button>",
        "</div><div id='secondary'>right</div></div>",
        "</body></html>"
    );
    let url = Url::parse("https://example.com/watch").unwrap();
    let prepared = sanitize::prepare(html, &url).expect("prepare");
    let secondary = prepared
        .doc
        .select_first("#secondary")
        .expect("#secondary が消えた");
    let inside = secondary
        .as_node()
        .ancestors()
        .any(|a| {
            a.as_element()
                .and_then(|e| e.attributes.borrow().get("id").map(|s| s.to_string()))
                .map(|id| id == "columns")
                .unwrap_or(false)
        });
    assert!(inside, "#secondary が #columns の外へ押し出されている");
    // 内側の button は span へ置き換わり、外側は button のまま残る。
    let tags: Vec<String> = prepared
        .doc
        .select("button, span")
        .expect("select")
        .map(|n| n.name.local.to_string())
        .collect();
    assert_eq!(tags.iter().filter(|t| *t == "button").count(), 1, "外側の button は残る: {tags:?}");
    assert!(tags.iter().any(|t| t == "span"), "内側は span になる: {tags:?}");
}

#[test]
fn flatten_nested_buttons_keeps_script_and_style_intact() {
    // script / style の中身はタグではないので、中の `<button` 文字列に反応してはいけない。
    let html = concat!(
        "<button><script>var s = '<button>';</script><style>a{color:red}</style>",
        "<div><button>in</button></div></button>"
    );
    let out = sanitize::flatten_nested_buttons(html);
    assert!(out.contains("var s = '<button>'"), "script の中身が書き換わった: {out}");
    assert!(out.contains("a{color:red}"), "style の中身が書き換わった: {out}");
    assert!(out.contains("<span>in</span>"), "入れ子の button が span になっていない: {out}");
}

#[test]
fn vue_scoped_css_anchor_attributes_survive() {
    // Vue のスコープ付き CSS は data-v-<hash> を目印に当たる。落とすと
    // `.menu[data-v-…]{display:none}` が外れ、閉じたメニューが全部開く
    //（2026-12-23 vite.dev で実測）。
    let html = concat!(
        r#"<html><body><div class="menu" data-v-d6711eca="" data-track-id="t1">"#,
        r#"<span>x</span></div></body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    let div = p.doc.select_first("div").expect("div が消えた");
    assert_eq!(
        div.attributes.borrow().get("data-v-d6711eca"),
        Some(""),
        "Vue のスコープ CSS の目印まで捨てている"
    );
    assert!(
        div.attributes.borrow().get("data-track-id").is_none(),
        "追跡用の data 属性が残っている"
    );
}

#[test]
fn theme_data_attributes_survive_but_tracking_ones_do_not() {
    // Bootstrap 5.3 以降は `data-bs-theme="dark"` が色の変数を切り替える。
    // これを落とすと暗いナビの文字だけ既定の黒へ戻る（m22347 の実例）。
    let html = concat!(
        r#"<html><body><nav class="navbar bg-dark" data-bs-theme="dark" data-track-id="t1">"#,
        r#"<a class="navbar-brand" href="/">brand</a></nav>"#,
        r#"<div data-theme="solarized" data-analytics="x">y</div></body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    let nav = p.doc.select_first("nav").expect("nav が消えた");
    assert_eq!(
        nav.attributes.borrow().get("data-bs-theme"),
        Some("dark"),
        "配色テーマの属性まで捨てている"
    );
    assert!(
        nav.attributes.borrow().get("data-track-id").is_none(),
        "追跡用の data 属性が残っている"
    );
    let div = p.doc.select_first("div").expect("div が消えた");
    assert_eq!(
        div.attributes.borrow().get("data-theme"),
        Some("solarized"),
        "別名のテーマ属性が落ちている"
    );
    assert!(div.attributes.borrow().get("data-analytics").is_none());
}

#[test]
fn a_canvas_baked_into_a_data_image_keeps_its_place_and_size() {
    // 取得のときに焼き付けた絵は、inline style で置き場所と大きさを持つ。
    // clean_attributes が style を落とすと、幅 0 の親の中で見えなくなる
    // （実測: Google マップの地図が真っ黒のまま小さく表示された）。
    let html = concat!(
        "<html><head><title>t</title></head><body><div style=\"width:0\">",
        r#"<img alt="" loading="eager" decoding="sync" src="data:image/webp;base64,AAAA" "#,
        r#"style="position:absolute;left:0;top:0;width:100%;height:100%;object-fit:cover;pointer-events:none">"#,
        "</div></body></html>"
    );
    let base = Url::parse("https://example.com/").expect("base");
    let p = sanitize::prepare(html, &base).expect("prepare");
    let img = p.doc.select_first("img").expect("焼き付けた絵が消えた");
    let attrs = img.attributes.borrow();
    let style = attrs.get("style").unwrap_or_default();
    assert!(style.contains("object-fit:cover"), "置き方の指定が落ちている: {style}");
    assert!(style.contains("position:absolute"), "重ね方の指定が落ちている: {style}");
    assert_eq!(
        attrs.get("loading"),
        Some("eager"),
        "幅 0 の箱では遅延読み込みのまま読まれない"
    );
    assert!(
        attrs.get("src").unwrap_or_default().starts_with("data:image/webp"),
        "絵そのものが消えた"
    );
}

#[test]
fn tab_contents_taken_at_capture_survive_the_cleaner() {
    // 押しても切り替わらないタブ（Google マップの概要/クチコミ/基本情報）は、
    // 取得のうちに各タブを開いて data-gy-tabstore の器へ控える。目印ごと
    // 落とすと配信側の差し替えが空振りする。
    let html = concat!(
        r#"<html><body><div class="host" data-gy-tabhost="g0">"#,
        r#"<div role="tablist"><button role="tab">概要</button><button role="tab">クチコミ</button></div>"#,
        r#"<div class="body">summary</div></div>"#,
        r#"<div data-gy-tabstore="g0" style="display:none" data-gtm-imp="9">"#,
        r#"<div data-gy-tabstate="0">summary</div>"#,
        r#"<div data-gy-tabstate="1">reviews</div></div>"#,
        r#"<span data-gy-tabpane="g0"></span><i data-gy-tab="g0:1"></i>"#,
        r#"<span data-gy-tabhostx="nope">z</span></body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    let host = p.doc.select_first(".host").expect("差し替え先が消えた");
    assert_eq!(
        host.attributes.borrow().get("data-gy-tabhost"),
        Some("g0"),
        "差し替え先の目印が落ちている"
    );
    let store = p
        .doc
        .select_first("div[data-gy-tabstore]")
        .expect("控えた中身が消えた");
    assert_eq!(store.attributes.borrow().get("data-gy-tabstore"), Some("g0"));
    assert!(
        store.attributes.borrow().get("data-gtm-imp").is_none(),
        "目印以外の data 属性まで残している"
    );
    assert_eq!(
        p.doc
            .select("div[data-gy-tabstate]")
            .expect("セレクタ")
            .count(),
        2,
        "控えたタブの状態が欠けている"
    );
    assert_eq!(
        p.doc
            .select_first("[data-gy-tabpane]")
            .expect("器の目印が消えた")
            .attributes
            .borrow()
            .get("data-gy-tabpane"),
        Some("g0"),
        "中身が入れ替わる器の目印が落ちている"
    );
    assert_eq!(
        p.doc
            .select_first("[data-gy-tab]")
            .expect("タブの札が消えた")
            .attributes
            .borrow()
            .get("data-gy-tab"),
        Some("g0:1"),
        "タブの札が落ちている"
    );
    assert!(
        p.doc.select_first("[data-gy-tabhostx]").is_err(),
        "前方一致で無関係な属性まで残している"
    );
}

#[test]
fn state_attributes_marked_at_capture_are_restored_but_the_marker_is_not() {
    // サイトは hydration のあと `data-is-visible="true"` を付けて
    // `.ContentsPickupContainer{display:none}` から表示へ切り替える（m26555 の実例）。
    // data-* をまとめて捨てると既定の display:none に落ちて中身が 0x0 になる。
    let html = concat!(
        r#"<html><body>"#,
        r#"<div class="pickup" data-is-visible="true" data-gy-keep="data-is-visible" data-gtm-imp="9">a</div>"#,
        r#"<div class="plain" data-is-visible="true" data-analytics="x">b</div>"#,
        r#"</body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    sanitize::strip_keep_markers(&p.doc);
    let divs: Vec<_> = p.doc.select("div").expect("div が消えた").collect();
    assert_eq!(divs.len(), 2, "div の数が変わった");
    let kept = &divs[0];
    assert_eq!(
        kept.attributes.borrow().get("data-is-visible"),
        Some("true"),
        "取得のときに控えた状態属性まで捨てている"
    );
    assert!(
        kept.attributes.borrow().get("data-gy-keep").is_none(),
        "目印の data-gy-keep が保存物に残っている"
    );
    assert!(
        kept.attributes.borrow().get("data-gtm-imp").is_none(),
        "控えていない data 属性が残っている"
    );
    let plain = &divs[1];
    assert!(
        plain.attributes.borrow().get("data-is-visible").is_none(),
        "控えの無い要素の data 属性まで残している"
    );
}

#[test]
fn round3_headless_ui_attributes_survive_plain_html_prepare() {
    // 第3ラウンド検証（2026-12-24）: fixture-headless-ui.html と同じ構造を
    // 素の HTML 保存パス（sanitize::prepare）に通す。Headless UI v2 の状態
    // 属性は常時保持リスト入りしたので落ちないこと。無関係な data 属性は
    // 従来どおり落ちること。
    let html = concat!(
        r#"<html><body>"#,
        r#"<div class="disclosure" data-closed><div class="panel">閉</div></div>"#,
        r#"<div class="disclosure" data-open><div class="panel">開</div></div>"#,
        r#"<span class="check" data-checked>同意</span>"#,
        r#"<span class="check" data-disabled>無効</span>"#,
        r#"<li class="option" data-selected data-active data-highlighted>候補</li>"#,
        r#"<div class="misc" data-tracking-id="abc123">x</div>"#,
        r#"</body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    let disclosures: Vec<_> = p.doc.select(".disclosure").expect("disclosure").collect();
    assert_eq!(disclosures.len(), 2);
    assert!(
        disclosures[0].attributes.borrow().contains("data-closed"),
        "data-closed が素の HTML パスで落ちた"
    );
    assert!(
        disclosures[1].attributes.borrow().contains("data-open"),
        "data-open が素の HTML パスで落ちた"
    );
    let checks: Vec<_> = p.doc.select(".check").expect("check").collect();
    assert!(checks[0].attributes.borrow().contains("data-checked"), "data-checked が落ちた");
    assert!(checks[1].attributes.borrow().contains("data-disabled"), "data-disabled が落ちた");
    let option = p.doc.select_first(".option").expect("option");
    for name in ["data-selected", "data-active", "data-highlighted"] {
        assert!(option.attributes.borrow().contains(name), "{name} が落ちた");
    }
    let misc = p.doc.select_first(".misc").expect("misc");
    assert!(
        misc.attributes.borrow().get("data-tracking-id").is_none(),
        "常時保持でも復元対象でもない data 属性が残っている"
    );
}

#[test]
fn round3_gy_keep_restores_grid_and_descendant_state_attributes() {
    // 第3ラウンド検証（2026-12-24）: 描画パスの見た目判定（SIG_SUBTREE 化で
    // 子孫・擬似要素まで対象）が「保持」と控えた属性は、sanitize 側で復元
    // されること。対象は fixture-grid-toggle.html の data-view（器の段組み）と
    // fixture-spa-tabs.html の data-current（子孫セレクタで効く属性）。
    let html = concat!(
        r#"<html><body>"#,
        r#"<div class="items" data-view="grid" data-gy-keep="data-view" data-gtm-x="1">"#,
        r#"<div class="card">1</div></div>"#,
        r#"<div class="tabs" data-current="b" data-gy-keep="data-current">"#,
        r#"<section class="panel panel-b">B</section></div>"#,
        r#"</body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    sanitize::strip_keep_markers(&p.doc);
    let items = p.doc.select_first(".items").expect("items");
    assert_eq!(
        items.attributes.borrow().get("data-view"),
        Some("grid"),
        "器の段組みを決める data-view が復元されていない"
    );
    assert!(
        items.attributes.borrow().get("data-gtm-x").is_none(),
        "控えていない data 属性が残っている"
    );
    let tabs = p.doc.select_first(".tabs").expect("tabs");
    assert_eq!(
        tabs.attributes.borrow().get("data-current"),
        Some("b"),
        "子孫に効く data-current が復元されていない"
    );
}

#[test]
fn comments_empty_sees_loaded_threads_only() {
    // 器だけある状態。YouTube は 12000ms の描画ではこの形で返る。
    let shell = r#"<html><body><div id="comments"><div id="sections"></div></div></body></html>"#;
    assert!(
        webfossil::render::comments_empty(shell),
        "コメント欄が空なのに描画済みと判定した"
    );

    // 1 件でも読み上がっていれば空ではない。
    let loaded = r#"<html><body><div id="comments"><ytd-comment-thread-renderer></ytd-comment-thread-renderer></div></body></html>"#;
    assert!(
        !webfossil::render::comments_empty(loaded),
        "コメントが載っているのに空と判定した"
    );

    // コメント欄そのものが無い頁は、これとは別の話（殻判定に任せる）。
    let no_section = r#"<html><body><div id="primary"><h1>記事</h1></div></body></html>"#;
    assert!(
        !webfossil::render::comments_empty(no_section),
        "コメント欄の無い頁を空のコメント欄と誤認した"
    );
}

#[test]
fn attach_media_seed_marks_video_and_clears_unavailable() {
    // 元のプレイヤーが「再生できません」を出している状態を再現する。
    let html = concat!(
        r#"<html><body><ytd-watch-flexy player-unavailable>"#,
        r#"<div class="html5-video-container"><video src="blob:https://www.youtube.com/x"></video></div>"#,
        r#"</ytd-watch-flexy></body></html>"#
    );
    use kuchiki::traits::TendrilSink;
    let doc = kuchiki::parse_html().one(html);
    let seed = "https://media.example.invalid/extracted.mp4";
    assert!(sanitize::attach_media_seed(&doc, seed), "video が無いと判定された");

    let video = doc.select_first("video").expect("video が消えた");
    let attrs = video.attributes.borrow();
    assert_eq!(attrs.get("src"), Some(seed), "差し込んだ src が入っていない");
    assert!(
        attrs.get("data-gyotaku-src").is_some(),
        "素材化の印が付いていない"
    );
    assert!(
        attrs.get("data-gyotaku-media").is_some(),
        "外枠 CSS が見る目印が付いていない"
    );
    drop(attrs);

    let flexy = doc.select_first("ytd-watch-flexy").expect("祖先が消えた");
    assert!(
        flexy.attributes.borrow().get("player-unavailable").is_none(),
        "再生できない印が残っている"
    );
}
#[test]
fn viewer_script_is_injected_before_body_end_once() {
    let mut html = String::from("<html><body><p>x</p></body></html>");
    let nonce = webfossil::viewer::nonce();
    assert_eq!(nonce.len(), 22, "nonce が 22 桁でない: {nonce}");
    assert!(webfossil::viewer::inject(&mut html, &nonce), "挿入できなかった");
    assert!(html.contains("data-gy-viewer-script"), "目印が無い");
    assert!(html.contains(&format!("nonce=\"{nonce}\"")), "nonce が付いていない");
    let script_at = html.find("data-gy-viewer-script").expect("mark");
    let body_at = html.rfind("</body>").expect("body");
    assert!(script_at < body_at, "script が </body> の後ろにある");
    // 2 回目は挿入しない（本文へ二重に入ると同じ操作が 2 回走る）。
    assert!(!webfossil::viewer::inject(&mut html, &nonce), "二重に挿入された");
}

#[test]
fn viewer_inject_declines_without_body_end() {
    // 断片や本文末の無い頁では、どこに置くか決められないので挿入しない。
    let mut html = String::from("<div>断片</div>");
    assert!(!webfossil::viewer::inject(&mut html, "abcdefghijklmnopqrstuv"));
    assert_eq!(html, "<div>断片</div>", "本文が書き換わった");
    // nonce が空なら何もしない（CSP と食い違う script を置かない）。
    let mut html2 = String::from("<html><body>x</body></html>");
    assert!(!webfossil::viewer::inject(&mut html2, ""));
    assert!(!html2.contains("data-gy-viewer-script"));
}

#[test]
fn viewer_csp_relaxes_script_and_same_origin_connect() {
    let base = "default-src 'none'; img-src 'self' data:; script-src 'none'; connect-src 'none'";
    let out = webfossil::viewer::csp(base, "abc123");
    assert!(out.contains("script-src 'nonce-abc123'"), "nonce 許可になっていない: {out}");
    assert!(!out.contains("script-src 'none'"), "'none' が残っている: {out}");
    // 外部リンクを魚拓にするため、自前の配信元への取得だけは許す。
    // 外部への通信は引き続き塞ぐ（connect-src 'self'）。
    assert!(out.contains("connect-src 'self'"), "取得 API を叩けない: {out}");
    assert!(!out.contains("connect-src 'none'"), "取得が塞がれたまま: {out}");
    assert!(out.contains("default-src 'none'"), "default-src が消えた: {out}");
    assert!(out.contains("img-src 'self' data:"), "img-src が消えた: {out}");
    // nonce 空なら素の CSP をそのまま返す。
    assert_eq!(webfossil::viewer::csp(base, ""), base);
}

#[test]
fn viewer_leaves_stalled_player_state_to_capture() {
    // 「N 秒後に次の動画」の案内は、取得のうちにプレイヤーを代表フレームへ戻して片付ける。
    // 配信時に display:none で隠すと保存物と見た目が食い違うので、ビューアは隠さない。
    let mut html = String::from("<html><body><p>x</p></body></html>");
    let nonce = webfossil::viewer::nonce();
    assert!(webfossil::viewer::inject(&mut html, &nonce));
    assert!(!html.contains("data-gy-stalled"), "配信時に隠す実装が残っている");
    assert!(!html.contains("clearStalled"), "配信時に隠す実装が残っている");
}

#[test]
fn viewer_never_enables_native_controls() {
    // ブラウザ標準の操作子を出しながらサイト純正の操作バーも残すと、再生バーが
    // 2 本に見える。配線に失敗しても controls は立てず、video のクリックで
    // 再生させる（data-gy-viewer="fallback"）。
    let mut html = String::from("<html><body><video data-gyotaku-media></video></body></html>");
    let nonce = webfossil::viewer::nonce();
    assert!(webfossil::viewer::inject(&mut html, &nonce));
    assert!(!html.contains("controls = true"), "native controls を立てる実装が残っている");
    assert!(!html.contains("data-gy-viewer', 'native'"), "native 分岐が残っている");
    assert!(html.contains("data-gy-viewer', 'fallback'"), "失敗時の経路が無い");
    assert!(html.contains("controls = false"), "controls を落としていない");
}

#[test]
fn unfilled_images_counts_only_tags_without_source() {
    // 遅延読み込みの途中は src も srcset も無い <img> が残る。
    let html = concat!(
        r#"<div id="comments">"#,
        r#"<img class="ytCoreImageHost" loading="lazy">"#,
        r#"<img src="/r/abc" loading="lazy">"#,
        r#"<img srcset="/r/def 1x">"#,
        r#"</div>"#
    );
    assert_eq!(webfossil::cdp::unfilled_images(html), 1, "src 無しの数え方が違う");
    assert_eq!(webfossil::cdp::unfilled_images("<p>画像なし</p>"), 0);
}

#[test]
fn needs_interaction_follows_lazy_loading_and_collapsed_replies() {
    let bare = r#"<div id="comments"><img loading="lazy"></div>"#;
    assert!(webfossil::cdp::needs_interaction(bare), "src 無し画像を見落とした");

    let filled = r#"<div id="comments"><img src="/r/abc"></div>"#;
    assert!(!webfossil::cdp::needs_interaction(filled), "埋まっているのに操作しようとした");

    // 返信が畳まれているだけでも、押して開く価値がある。
    let folded = r#"<div id="comments"><img src="/r/abc"><div id="more-replies"></div></div>"#;
    assert!(webfossil::cdp::needs_interaction(folded), "畳まれた返信を見落とした");

    // コメント欄が無くても、遅延画像は画面外スクロールで実体化させる。
    // Google の検索結果 favicon は <img> だけ先に描かれ、src は後から入る。
    let no_comments = r#"<div id="primary"><img loading="lazy"></div>"#;
    assert!(webfossil::cdp::needs_interaction(no_comments), "遅延画像の頁を素通りさせた");

    // 画像もコメントも動画も無い頁は、これまで通り素の取得でよい。
    let plain = r#"<div id="primary"><p>本文だけ</p></div>"#;
    assert!(!webfossil::cdp::needs_interaction(plain), "操作の要らない頁で時間を使った");
}

#[test]
fn decode_body_sniffs_shift_jis_when_the_header_says_nothing() {
    // 価格.com は Content-Type: text/html（charset 無し）で、本文は Shift_JIS。
    // 先頭 4 KiB が UTF-8 として不正なので、旧実装は sniff を飛ばして U+FFFD を焼いていた。
    let html = "<html><head><meta charset=\"shift_jis\"><title>価格.com - 「買ってよかった」</title></head><body>本文</body></html>";
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(html);
    let out = util::decode_body(&bytes, "text/html");
    assert!(out.contains("価格.com"), "Shift_JIS を復号できていない: {out}");
    assert!(!out.contains('\u{fffd}'), "復号で文字が壊れた: {out}");

    // http-equiv 形（ITmedia）も同じ経路で拾う。
    let old = "<html><head><meta http-equiv=\"content-type\" content=\"text/html; charset=shift_jis\"><title>ITmedia</title></head></html>";
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode(old);
    assert!(util::decode_body(&bytes, "text/html").contains("ITmedia"));

    // Content-Type に charset があれば、そちらが優先（meta より transport が上）。
    let (bytes, _, _) = encoding_rs::SHIFT_JIS.encode("<p>日本語</p>");
    assert_eq!(util::decode_body(&bytes, "text/html; charset=shift_jis"), "<p>日本語</p>");

    // UTF-8 の頁は今まで通り。
    assert_eq!(util::decode_body("<p>日本語</p>".as_bytes(), "text/html"), "<p>日本語</p>");
}
#[test]
fn refused_tells_the_operator_why_the_site_said_no() {
    // 素の取得が 403 で弾かれる頁は多い（実測: Google マップはヘッダを Chrome に
    // 揃えても HTTP/1.1 に落としても拒否される）。運用者が「サイト側の判断」だと
    // 分かるように、状態コードだけを裸で返さない。
    let url = Url::parse("https://www.google.com/maps/place/x").unwrap();
    let forbidden = Refused { status: 403, url: url.clone() };
    assert_eq!(
        forbidden.to_string(),
        "upstream returned HTTP 403（サイト側が自動取得を拒否しました。Cloudflare などのボット対策がある頁は保存できません）"
    );
    // 429 / 503 も、待てば通るのか別の手が要るのかが分かる文言を添える。
    let throttled = Refused { status: 429, url: url.clone() };
    assert!(throttled.to_string().contains("サイト側がアクセスを絞っています"));
    let unavailable = Refused { status: 503, url: url.clone() };
    assert!(unavailable.to_string().contains("サイト側が一時的に応答を拒否しています"));
    // それ以外の状態コードには余計な説明を足さない（サーバ側の不具合と混同しないため）。
    let missing = Refused { status: 404, url };
    assert_eq!(missing.to_string(), "upstream returned HTTP 404");
}

#[test]
fn a_page_without_html_is_still_drawn_in_the_browser() {
    // 素の取得が拒否されると、中身が空のまま描画段へ回る。空文字を looks_thin に
    // 通すと「要素が 60 未満＝器が小さい→描画不要」に落ちるので、描画を強制する
    // 一打ちが要る（無いと 403 の頁を空のまま保存しようとする）。
    let src = include_str!("../src/service.rs");
    assert!(src.contains("let forced = source.is_empty();"), "空の HTML を描画対象にする");
    assert!(src.contains("let want_render = forced"), "強制の一打ちが描画条件に入る");
    assert!(src.contains("素の取得が拒否されたのでブラウザで取り直します"), "取り直しをログに残す");
    assert!(src.contains("if let Some(err) = refusal.take()"), "描けなければ元の拒否を返す");
    assert!(src.contains("Some(401 | 403 | 429 | 500 | 502 | 503 | 504)"), "取り直すのは拒否されたときだけ（5xx は Amazon の実測で追加）");
}

#[test]
fn round4_flattened_shadow_content_survives_prepare() {
    // 第4ラウンド検証（2026-12-24）: shadow DOM を light DOM へ焼き付けた
    // 後の形（ホストに gy-sh の目印＋書き換え済み style＋中身）を
    // sanitize::prepare に通しても、本文と style が残ること。
    let html = concat!(
        r#"<html><body>"#,
        r#"<x-card class="gy-sh" data-gy-shadow="x-card">"#,
        r#"<style>x-card.gy-sh .shadow-title{color:rgb(0,0,200)}</style>"#,
        r#"<div class="shadow-title">SHADOW_TITLE_TEXT</div>"#,
        r#"<p class="shadow-body">SHADOW_BODY_TEXT</p>"#,
        r#"</x-card>"#,
        r#"</body></html>"#
    );
    let base = Url::parse("https://example.com/").unwrap();
    let p = sanitize::prepare(html, &base).expect("prepare");
    let text = p.doc.text_contents();
    assert!(text.contains("SHADOW_TITLE_TEXT"), "shadow の本文が prepare で落ちた");
    assert!(text.contains("SHADOW_BODY_TEXT"), "shadow の本文が prepare で落ちた");
    let styles: Vec<String> = p
        .doc
        .select("style")
        .expect("style")
        .map(|s| s.text_contents())
        .collect();
    assert!(
        styles.iter().any(|s| s.contains("shadow-title")),
        "書き換え済みの shadow style が prepare で落ちた"
    );
}

#[test]
fn round5_resource_cap_covers_picture_heavy_portals() {
    // Guardian のトップは picture の source 667 本＋img の src 等で unique
    // 約800本の素材を並べる。素材本数の上限がこれを下回ると、枠を超えた
    // 分が URL の辞書順で切られ、本文の写真が無作為に src を失う
    // （実測: 122枚中43枚が空欄。第5ラウンド）。
    assert!(
        webfossil::fetch::MAX_RESOURCES >= 1024,
        "素材本数の上限が画像多用ポータルの実測（約800本）を下回っている"
    );
}
