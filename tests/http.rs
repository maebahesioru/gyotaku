use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use webfossil::{routes, service, util};
use tower::ServiceExt;

async fn app() -> (axum::Router, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("webfossil-test-{}", util::new_id()));
    let st = service::AppState::new(dir.clone(), "https://g.example".into(), None, true)
        .await
        .expect("state");
    (routes::router(st), dir)
}

async fn send(
    app: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app.clone().oneshot(req).await.expect("response");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
        .await
        .expect("body");
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn post_json(uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn health_and_hardening_headers() {
    let (app, dir) = app().await;
    let (status, headers, body) = send(&app, get("/healthz")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("ok"));
    let robots = headers.get("x-robots-tag").unwrap().to_str().unwrap();
    assert!(robots.contains("noindex"), "{robots}");
    assert!(robots.contains("noarchive"));
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(headers.get("referrer-policy").unwrap(), "no-referrer");
    let _ = std::fs::remove_dir_all(dir);
}

/// ハンドラの panic は空応答ではなく 500 として返る（ブラウザに ERR_EMPTY_RESPONSE を出さない）。
#[tokio::test]
async fn a_panicking_handler_returns_500_instead_of_an_empty_response() {
    async fn boom() -> StatusCode {
        panic!("kaboom")
    }
    let app = axum::Router::new()
        .route("/boom", axum::routing::get(boom))
        .layer(axum::middleware::from_fn(routes::no_panic));
    let (status, _headers, body) = send(&app, get("/boom")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.contains("内部エラー"), "本文: {body}");
}

#[tokio::test]
async fn agent_surface_is_served() {
    let (app, dir) = app().await;
    let (s, h, body) = send(&app, get("/llms.txt")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h.get(header::CONTENT_TYPE).unwrap().to_str().unwrap().starts_with("text/plain"));
    assert!(body.contains("https://g.example/llms-full.txt"), "{body}");

    let (s, _, body) = send(&app, get("/openapi.json")).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["openapi"], "3.1.0");

    // A2A 1.0.0 は supportedInterfaces に URL を持つ（トップレベル url は廃止）
    let (s, _, body) = send(&app, get("/.well-known/agent-card.json")).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["supportedInterfaces"][0]["url"], "https://g.example/a2a");
    assert_eq!(v["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
    assert_eq!(v["capabilities"]["streaming"], false);
    assert!(v["url"].is_null(), "旧 url キーは載せない: {v}");

    let (s, h, _) = send(&app, get("/.well-known/api-catalog")).await;
    assert_eq!(s, StatusCode::OK);
    let ct = h.get(header::CONTENT_TYPE).unwrap().to_str().unwrap();
    assert!(ct.starts_with("application/linkset+json"), "{ct}");
    assert!(ct.contains("rfc9727"), "{ct}");

    let (s, _, body) = send(&app, get("/.well-known/security.txt")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Expires: "));

    let (s, _, body) = send(&app, get("/robots.txt")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Disallow: /a/"));

    // auth.md の agent_auth は参照実装（WorkOS auth.md）の必須キーを一通り持つ
    let (s, _, body) = send(&app, get("/auth.md")).await;
    assert_eq!(s, StatusCode::OK);
    for key in [
        "\"skill\"",
        "\"identity_endpoint\"",
        "\"claim_endpoint\"",
        "\"events_endpoint\"",
        "\"identity_types_supported\"",
        "\"assertion_types_supported\"",
    ] {
        assert!(body.contains(key), "agent_auth に {key} がない: {body}");
    }
    assert!(body.contains("https://g.example/.well-known/agent-skills/webfossil-archive/SKILL.md"));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn discovery_surface_follows_2026_specs() {
    let (app, dir) = app().await;

    // MCP サーバーカード: 新版の置き場・媒体型・CORS・ETag
    let (s, h, body) = send(&app, get("/mcp/server-card")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get(header::CONTENT_TYPE).unwrap(),
        "application/mcp-server-card+json"
    );
    assert_eq!(h.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(), "*");
    assert!(h.get(header::ETAG).is_some());
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(v["$schema"].as_str().unwrap().contains("server-card.schema.json"));
    assert_eq!(v["name"], "example.g/webfossil");
    assert_eq!(v["version"], "1.0.0");
    assert!(v["description"].as_str().unwrap().chars().count() <= 100);
    assert_eq!(v["remotes"][0]["type"], "streamable-http");
    assert_eq!(v["remotes"][0]["url"], "https://g.example/mcp");

    // 旧 .well-known は 308 で新パスへ
    let (s, h, _) = send(&app, get("/.well-known/mcp/server-card.json")).await;
    assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(h.get(header::LOCATION).unwrap(), "/mcp/server-card");

    // ai-catalog は specVersion + entries
    let (s, h, body) = send(&app, get("/.well-known/ai-catalog.json")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "application/ai-catalog+json");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["specVersion"], "1.0");
    assert_eq!(v["entries"][0]["type"], "application/mcp-server-card+json");
    assert_eq!(v["entries"][0]["url"], "https://g.example/mcp/server-card");

    // agent-skills 0.2.0 の必須キー
    let (s, _, body) = send(&app, get("/.well-known/agent-skills/index.json")).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["$schema"], "https://schemas.agentskills.io/discovery/0.2.0/schema.json");
    assert_eq!(v["skills"][0]["type"], "skill-md");
    let digest = v["skills"][0]["digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"), "{digest}");
    assert_eq!(digest.len(), "sha256:".len() + 64);

    // 新パスの SKILL.md が引ける
    let (s, _, body) = send(&app, get("/.well-known/agent-skills/webfossil-archive/SKILL.md")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("webfossil-archive"), "{body}");

    // sitemap / contact / security-policy が実在する
    let (s, h, body) = send(&app, get("/sitemap.xml")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(h.get(header::CONTENT_TYPE).unwrap().to_str().unwrap().starts_with("application/xml"));
    assert!(body.contains("<loc>https://g.example/llms.txt</loc>"), "{body}");
    let (s, _, body) = send(&app, get("/contact.txt")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("https://g.example/security-policy.txt"), "{body}");
    let (s, _, _) = send(&app, get("/security-policy.txt")).await;
    assert_eq!(s, StatusCode::OK);

    // エージェント面は noindex を外し、本文は維持
    let (_, h, _) = send(&app, get("/llms.txt")).await;
    assert!(h.get("x-robots-tag").is_none(), "llms.txt に noindex が残っている");
    let (_, h, _) = send(&app, get("/mcp/server-card")).await;
    assert!(h.get("x-robots-tag").is_none());
    let (_, h, _) = send(&app, get("/healthz")).await;
    assert!(h.get("x-robots-tag").is_some());

    // robots はエージェント面を許可し、検索にも出してよいと宣言する
    let (_, _, body) = send(&app, get("/robots.txt")).await;
    assert!(body.contains("Allow: /llms.txt"), "{body}");
    assert!(body.contains("search=yes"), "{body}");
    assert!(body.contains("Sitemap: https://g.example/sitemap.xml"), "{body}");

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn mcp_lifecycle() {
    let (app, dir) = app().await;

    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#;
    let (s, _, body) = send(&app, post_json("/mcp", init)).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["jsonrpc"], "2.0");
    assert_eq!(v["id"], 1);
    assert!(v["result"]["protocolVersion"].is_string());
    assert_eq!(v["result"]["serverInfo"]["name"], "webfossil");

    let (s, _, body) = send(
        &app,
        post_json("/mcp", r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let tools = v["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4, "{tools:?}");
    for t in tools {
        assert!(t["inputSchema"]["type"] == "object", "missing inputSchema: {t}");
        assert!(t["description"].is_string());
    }

    // 通知（id なし）は 202 で本文なし
    let (s, _, body) = send(
        &app,
        post_json("/mcp", r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    assert!(body.is_empty());

    // 未知の method は -32601
    let (s, _, body) = send(
        &app,
        post_json("/mcp", r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32601);

    // server/discover（2026-07-28 は MUST）
    let (s, _, body) = send(
        &app,
        post_json(
            "/mcp",
            r#"{"jsonrpc":"2.0","id":4,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["resultType"], "complete");
    assert_eq!(v["result"]["supportedVersions"][0], "2026-07-28");
    assert_eq!(
        v["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "webfossil"
    );

    // _meta で 2026-07-28 を要求すると initialize も新リビジョンを返す
    let (_, _, body) = send(
        &app,
        post_json(
            "/mcp",
            r#"{"jsonrpc":"2.0","id":5,"method":"initialize","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"},"clientInfo":{"name":"t","version":"1"}}}"#,
        ),
    )
    .await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2026-07-28");

    // Origin が Host と食い違う要求は 403（DNS rebinding 対策）
    let evil = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::HOST, "g.example")
        .body(Body::from(r#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#))
        .unwrap();
    let (s, _, _) = send(&app, evil).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // GET /mcp は 405 + Allow
    let (s, h, _) = send(&app, get("/mcp")).await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(h.get(header::ALLOW).unwrap(), "POST");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a2a_and_not_found_paths() {
    let (app, dir) = app().await;
    let msg = r#"{"jsonrpc":"2.0","id":7,"method":"message/send","params":{"message":{"kind":"message","messageId":"m1","role":"user","parts":[{"kind":"text","text":"使い方を教えて"}]}}}"#;
    let (s, _, body) = send(&app, post_json("/a2a", msg)).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["result"]["kind"], "message");
    assert_eq!(v["result"]["role"], "agent");
    assert!(v["result"]["parts"][0]["text"].as_str().unwrap().len() > 10);

    let (s, _, _) = send(&app, get("/a/doesnotexist")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = send(&app, get("/api/v1/archives/doesnotexist")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // 空トークンは id の存在より先に弾く（存在推測をさせないため一律 403）
    let req = Request::builder()
        .method("DELETE")
        .uri("/api/v1/archives/doesnotexist")
        .body(Body::empty())
        .unwrap();
    let (s, _, body) = send(&app, req).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(body.contains("invalid_token"), "{body}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn protocol_errors_are_not_tool_errors() {
    let (app, dir) = app().await;

    // 必須引数の欠落は JSON-RPC の Invalid params（ツール実行結果の isError ではない）
    let (s, _, body) = send(
        &app,
        post_json(
            "/mcp",
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"get_archive","arguments":{}}}"#,
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{body}");
    assert!(v.get("result").is_none(), "{body}");
    assert!(v["error"]["message"].as_str().unwrap().contains("id"), "{body}");

    // arguments がオブジェクトでない場合も同じ
    let (_, _, body) = send(
        &app,
        post_json(
            "/mcp",
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"get_archive","arguments":[]}}"#,
        ),
    )
    .await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{body}");

    // 未知の MCP-Protocol-Version は 400
    let bad = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header("mcp-protocol-version", "1999-01-01")
        .body(Body::from(r#"{"jsonrpc":"2.0","id":12,"method":"ping"}"#))
        .unwrap();
    let (s, _, body) = send(&app, bad).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(body.contains("1999-01-01"), "{body}");

    // 既知の版なら通る
    let ok = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header("mcp-protocol-version", "2026-07-28")
        .body(Body::from(r#"{"jsonrpc":"2.0","id":13,"method":"ping"}"#))
        .unwrap();
    let (s, _, _) = send(&app, ok).await;
    assert_eq!(s, StatusCode::OK);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn a2a_rejects_stream_and_invalid_params() {
    let (app, dir) = app().await;

    // streaming:false を宣言しているので message/stream は -32601
    let stream = r#"{"jsonrpc":"2.0","id":20,"method":"message/stream","params":{"message":{"kind":"message","messageId":"m1","role":"user","parts":[{"kind":"text","text":"hi"}]}}}"#;
    let (s, _, body) = send(&app, post_json("/a2a", stream)).await;
    assert_eq!(s, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32601, "{body}");
    assert!(v.get("result").is_none(), "{body}");

    // parts 欠落は -32602（成功 Message を返さない）
    let missing = r#"{"jsonrpc":"2.0","id":21,"method":"message/send","params":{"message":{"kind":"message","messageId":"m2","role":"user"}}}"#;
    let (_, _, body) = send(&app, post_json("/a2a", missing)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{body}");

    // parts 空も同じ
    let empty = r#"{"jsonrpc":"2.0","id":22,"method":"message/send","params":{"message":{"kind":"message","messageId":"m3","role":"user","parts":[]}}}"#;
    let (_, _, body) = send(&app, post_json("/a2a", empty)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32602, "{body}");

    // 存在しない id の問い合わせは成功 Message にせず -32001
    let unknown = r#"{"jsonrpc":"2.0","id":23,"method":"message/send","params":{"message":{"kind":"message","messageId":"m4","role":"user","parts":[{"kind":"text","text":"id: aaaaaaaaaaaaaaaaaaaaa1"}]}}}"#;
    let (_, _, body) = send(&app, post_json("/a2a", unknown)).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], -32001, "{body}");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn link_headers_point_at_the_agent_surface() {
    let (app, dir) = app().await;
    for uri in ["/", "/api/v1/archives"] {
        let (s, h, _) = send(&app, get(uri)).await;
        assert!(s.is_success(), "{uri}: {s}");
        let link = h.get(header::LINK).and_then(|v| v.to_str().ok()).unwrap_or("");
        assert!(link.contains("https://g.example/llms.txt"), "{uri}: {link}");
        assert!(link.contains("rel=\"service-desc\""), "{uri}: {link}");
        assert!(link.contains("rel=\"api-catalog\""), "{uri}: {link}");
    }
    let _ = format!("{dir:?}");
    let _ = std::fs::remove_dir_all(dir);
}

// ---- 検索と履歴（DB へ直接2件入れて、一覧・検索・ページの見え方を確かめる）----

const APPLE_ID: &str = "aaaaaaaaaaaaaaaaaaaaaa";
const ORANGE_ID: &str = "bbbbbbbbbbbbbbbbbbbbbb";

fn meta(id: &str, title: &str, url: &str, created_at: i64) -> webfossil::db::ArchiveMeta {
    webfossil::db::ArchiveMeta {
        id: id.to_string(),
        url: url.to_string(),
        final_url: url.to_string(),
        title: title.to_string(),
        description: String::new(),
        host: "ex.example".to_string(),
        mode: "snapshot".to_string(),
        status: 200,
        content_type: "text/html; charset=utf-8".to_string(),
        size: 1234,
        created_at,
        fetch_ms: 12,
        resource_count: 0,
        resource_bytes: 0,
        lang: "ja".to_string(),
        visibility: "public".to_string(),
    }
}

/// 取得を伴わずに2件だけ入れた状態を作る（created_at は新しい方が ORANGE）。
async fn seeded() -> (
    axum::Router,
    std::sync::Arc<service::AppState>,
    std::path::PathBuf,
) {
    let dir = std::env::temp_dir().join(format!("webfossil-test-{}", util::new_id()));
    let st = service::AppState::new(dir.clone(), "https://g.example".into(), None, true)
        .await
        .expect("state");
    let app = routes::router(st.clone());
    let dh = "0".repeat(64);
    st.db
        .insert_archive(
            &meta(
                APPLE_ID,
                "りんごの収穫",
                "https://ex.example/apple",
                100,
            ),
            &dh,
            &[],
            "青森の畑でりんごを収穫した記録。",
        )
        .await
        .expect("seed apple");
    st.db
        .insert_archive(
            &meta(
                ORANGE_ID,
                "みかんの話",
                "https://ex.example/orange",
                200,
            ),
            &dh,
            &[],
            "愛媛のみかんは甘い。",
        )
        .await
        .expect("seed orange");
    (app, st, dir)
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("not json: {e}: {body}"))
}

#[tokio::test]
async fn archives_api_lists_newest_first_with_paging() {
    let (app, _st, dir) = seeded().await;

    let (s, _, body) = send(&app, get("/api/v1/archives")).await;
    assert_eq!(s, StatusCode::OK);
    let v = json(&body);
    assert_eq!(v["total"], 2);
    assert_eq!(v["count"], 2);
    assert_eq!(v["limit"], 20);
    assert_eq!(v["offset"], 0);
    // created_at の降順（新しいみかんが先頭）
    assert_eq!(v["archives"][0]["id"], ORANGE_ID);
    assert_eq!(v["archives"][0]["created_at_unix"], 200);
    assert_eq!(v["archives"][1]["id"], APPLE_ID);
    assert_eq!(
        v["archives"][0]["archive_url"],
        format!("https://g.example/a/{ORANGE_ID}")
    );

    // limit/offset
    let (_, _, body) = send(&app, get("/api/v1/archives?limit=1&offset=1")).await;
    let v = json(&body);
    assert_eq!(v["limit"], 1);
    assert_eq!(v["offset"], 1);
    assert_eq!(v["count"], 1);
    assert_eq!(v["total"], 2);
    assert_eq!(v["archives"][0]["id"], APPLE_ID);

    // limit は 1..=100 に丸める
    let (_, _, body) = send(&app, get("/api/v1/archives?limit=999&offset=999999999")).await;
    let v = json(&body);
    assert_eq!(v["limit"], 100);
    assert_eq!(v["offset"], 1_000_000);

    // 範囲外は空（total は母数として残る）
    let (_, _, body) = send(&app, get("/api/v1/archives?offset=50")).await;
    let v = json(&body);
    assert_eq!(v["count"], 0);
    assert_eq!(v["total"], 2);
    assert_eq!(v["archives"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn search_api_fts_for_bodies_and_like_for_short_queries() {
    let (app, _st, dir) = seeded().await;

    // 3文字以上は FTS（trigram）で本文も引く
    let q = util::urlencode("青森の畑");
    let (s, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    assert_eq!(s, StatusCode::OK);
    let v = json(&body);
    assert_eq!(v["query"], "青森の畑");
    assert_eq!(v["count"], 1);
    assert_eq!(v["results"][0]["id"], APPLE_ID);
    let snippet = v["results"][0]["snippet"].as_str().expect("snippet");
    assert!(snippet.contains("<<") && snippet.contains(">>"), "{snippet}");

    // url 列も FTS の対象
    let (_, _, body) = send(&app, get("/api/v1/search?q=apple")).await;
    let v = json(&body);
    assert_eq!(v["count"], 1);
    assert_eq!(v["results"][0]["id"], APPLE_ID);

    // 2文字は LIKE に落ち、対象は title/url/final_url だけ → 本文だけの一致は0件
    let q = util::urlencode("畑で");
    let (_, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    let v = json(&body);
    assert_eq!(v["count"], 0, "{v}");

    // 2文字でも title 一致なら拾う
    let q = util::urlencode("収穫");
    let (_, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    let v = json(&body);
    assert_eq!(v["count"], 1);
    assert_eq!(v["results"][0]["id"], APPLE_ID);
    assert_eq!(v["results"][0]["title"], "りんごの収穫");

    // 3文字以上で本文一致（タイトルには無い語）
    let q = util::urlencode("甘い");
    let (_, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    let v = json(&body);
    assert_eq!(v["count"], 0, "2文字の語は LIKE では本文を見ない: {v}");

    // 空クエリ・空白のみは 0 件
    let (_, _, body) = send(&app, get("/api/v1/search")).await;
    let v = json(&body);
    assert_eq!(v["query"], "");
    assert_eq!(v["count"], 0);
    let (_, _, body) = send(&app, get("/api/v1/search?q=%20%20")).await;
    let v = json(&body);
    assert_eq!(v["count"], 0);

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn search_ranks_title_matches_above_body_only_matches() {
    let (app, st, dir) = seeded().await;
    let dh = "0".repeat(64);
    // タイトルだけに語を含む頁。本文は短い。
    st.db
        .insert_archive(
            &meta(
                "tttttttttttttttttttttt",
                "りんごの値段",
                "https://ex.example/price",
                300,
            ),
            &dh,
            &[],
            "青果市場の週報。",
        )
        .await
        .expect("seed title hit");
    // 本文の末尾にだけ同じ語を含む頁。本文は長い。
    st.db
        .insert_archive(
            &meta(
                "uuuuuuuuuuuuuuuuuuuuuu",
                "果物について",
                "https://ex.example/fruit",
                400,
            ),
            &dh,
            &[],
            "果物についての長い記録。産地の話、輸送の話、値付けの話、季節の話を順に並べる。\
             春は気温の話、夏は水やりの話、秋は収穫の話、冬は保管の話になる。\
             そうした説明を延々と続けたうえで、最後の段落でようやくりんごに触れる。",
        )
        .await
        .expect("seed body-only hit");

    let q = util::urlencode("りんご");
    let (s, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    assert_eq!(s, StatusCode::OK);
    let v = json(&body);
    assert_eq!(v["count"], 3, "{v}");
    let ids: Vec<&str> = v["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap_or(""))
        .collect();
    let title_pos = ids.iter().position(|id| *id == "tttttttttttttttttttttt").expect("title hit present");
    let body_pos = ids.iter().position(|id| *id == "uuuuuuuuuuuuuuuuuuuuuu").expect("body hit present");
    assert!(
        title_pos < body_pos,
        "タイトル一致が本文だけの一致より先に来るべき: {ids:?}"
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn history_and_search_pages_render() {
    let (app, _st, dir) = seeded().await;

    let (s, h, body) = send(&app, get("/")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<p class='g-count'>全 2 件</p>"), "{body}");
    assert!(body.contains("りんごの収穫") && body.contains("みかんの話"));
    assert!(body.contains(&format!("/a/{ORANGE_ID}")));
    let csp = h
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("csp")
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("script-src 'none'"), "{csp}");

    // 履歴: limit=1 で新しい方だけ＋「次へ」
    let (s, _, body) = send(&app, get("/recent?limit=1")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<h2>魚拓の履歴</h2>"), "{body}");
    assert!(body.contains("みかんの話"));
    assert!(!body.contains("りんごの収穫"));
    assert!(body.contains("1 / 2 ページ"), "{body}");
    assert!(body.contains("次へ"));

    // 2ページ目は古い方＋「前へ」
    let (_, _, body) = send(&app, get("/recent?limit=1&offset=1")).await;
    assert!(body.contains("りんごの収穫"));
    assert!(body.contains("2 / 2 ページ"));
    assert!(body.contains("前へ"));

    // 検索ページ（3文字以上＝本文一致）
    let q = util::urlencode("青森の畑");
    let (s, _, body) = send(&app, get(&format!("/search?q={q}"))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<h2>検索結果</h2>"), "{body}");
    assert!(body.contains("「青森の畑」の一致"));
    assert!(body.contains("りんごの収穫"));

    // 空クエリは案内文
    let (_, _, body) = send(&app, get("/search")).await;
    assert!(body.contains("検索語を入力してください。"));

    // 検索語はエスケープされる（CSP の script-src 'none' と二重に守る）
    let evil = util::urlencode("<script>alert(1)</script>");
    let (_, _, body) = send(&app, get(&format!("/search?q={evil}"))).await;
    assert!(!body.contains("<script>alert(1)</script>"), "{body}");
    assert!(body.contains("&lt;script&gt;"));

    let _ = std::fs::remove_dir_all(dir);
}
#[tokio::test]
async fn archive_html_is_never_cached_by_the_browser() {
    let (app, st, dir) = seeded().await;
    // 実ファイルが無いと空ページになり、ビューアの注入も起きない。
    // 配信時の見た目（ビューア script・履歴帯）は保存物と違うので、写しを残させない。
    let path = st.page_path(APPLE_ID, "html");
    std::fs::create_dir_all(path.parent().expect("pages dir")).expect("mkdir");
    std::fs::write(
        &path,
        "<!doctype html><html lang=\"ja\"><head><title>りんご</title></head><body><main class=\"g-content\"><p>りんご</p></main></body></html>",
    )
    .expect("write page");

    let (s, h, body) = send(&app, get(&format!("/a/{APPLE_ID}"))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get(header::CACHE_CONTROL).expect("cache-control"), "no-store");
    assert!(body.contains("data-gy-viewer-script"), "{body}");
    let csp = h
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("csp")
        .to_str()
        .unwrap();
    assert!(csp.contains("script-src 'nonce-"), "{csp}");
    assert!(!csp.contains("script-src 'none'"), "{csp}");

    let _ = std::fs::remove_dir_all(dir);
}


/// 同一URLクールダウンの配線と、作成レート制限が既定で無制限であること。
/// クールダウン中は既存の魚拓を返し、削除トークンは発行しない。
#[tokio::test]
async fn create_cooldown_and_no_default_rate_limit() {
    let (app, dir) = app().await;
    let cap = |url: &str| {
        post_json(
            "/api/v1/capture",
            &serde_json::json!({
                "url": url,
                "html": "<html><head><title>t</title></head><body><p>hello</p></body></html>",
            })
            .to_string(),
        )
    };
    // 1件目は作れる。
    let (s, _, body) = send(&app, cap("https://example.com/rl-a")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v1: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(!v1["delete_token"].as_str().unwrap_or_default().is_empty(), "{body}");
    // 同一URLの再作成はクールダウン内: 既存を返し、トークンは空。
    let (s, _, body) = send(&app, cap("https://example.com/rl-a")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let v2: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v1["id"], v2["id"], "同じ魚拓が返る: {body}");
    assert_eq!(v2["delete_token"].as_str().unwrap_or_default(), "", "{body}");
    // レート制限は 2026-12-27 に撤廃済み（既定は無制限）。旧上限（5件/時）を
    // 超えて作っても 429 にならない。仕組み自体の判定は service の単体テスト
    // rate_decision_enforces_hourly_and_daily が引き続き担保する。
    for u in ["rl-b", "rl-c", "rl-d", "rl-e", "rl-f", "rl-g"] {
        let (s, _, body) = send(&app, cap(&format!("https://example.com/{u}"))).await;
        assert_eq!(s, StatusCode::CREATED, "{u}: {body}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 応答が遅い配信元。パスに /slow を含む要求だけ delay 待ってから返す
/// （100秒超の作成が公開経由の応答上限で切れる弱点の再現用に、短い遅延で模す）。
async fn slow_origin(delay: std::time::Duration) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                if req.contains("/slow") {
                    tokio::time::sleep(delay).await;
                }
                let html = "<html><head><title>slow page</title></head><body><p>のんびりした頁です</p></body></html>";
                let res = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = sock.write_all(res.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

fn post_form(uri: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// ジョブが終わるまで状態APIを引く。終わらなければ None。
async fn wait_job(app: &axum::Router, job_id: &str) -> Option<serde_json::Value> {
    for _ in 0..300 {
        let (s, _, body) = send(app, get(&format!("/api/v1/jobs/{job_id}"))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        if matches!(v["status"].as_str(), Some("done") | Some("failed")) {
            return Some(v);
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    None
}

/// 非同期作成: 遅い頁でも受け付けは即座に返り（202）、作成は裏で完走する。
/// 同期経路だと応答を待つ間に公開経由の上限で切れるケースの恒常対策。
#[tokio::test]
async fn async_create_accepts_immediately_and_completes_for_slow_page() {
    let (app, dir) = app().await;
    let port = slow_origin(std::time::Duration::from_secs(3)).await;
    let url = format!("http://127.0.0.1:{port}/slow");

    // 受け付けは配信元の遅延（3秒）を待たずに返る。
    let started = std::time::Instant::now();
    let (s, _, body) = send(
        &app,
        post_json(
            "/api/v1/archives",
            &serde_json::json!({ "url": url, "async": true }).to_string(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "受け付けが作成完了まで待っている"
    );
    let accepted: serde_json::Value = serde_json::from_str(&body).unwrap();
    let job_id = accepted["job_id"].as_str().expect("job_id").to_string();
    assert!(accepted["status_url"]
        .as_str()
        .unwrap_or_default()
        .contains(&job_id));

    // 状態APIで完了を確認する。魚拓と削除トークンが同期応答と同じ形で入る。
    let done = wait_job(&app, &job_id).await.expect("ジョブが終わらない");
    assert_eq!(done["status"], "done", "{done}");
    let archive_id = done["archive"]["id"].as_str().expect("archive id").to_string();
    assert!(
        !done["archive"]["delete_token"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{done}"
    );
    // できた魚拓が実際に読める。
    let (s, _, body) = send(&app, get(&format!("/a/{archive_id}"))).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("のんびりした頁です"), "{body}");

    // 同一URLの再受け付けはクールダウン: ジョブは即完了で既存を返し、トークンは空。
    let (s, _, body) = send(
        &app,
        post_json(
            "/api/v1/archives",
            &serde_json::json!({ "url": url, "async": true }).to_string(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let again: serde_json::Value = serde_json::from_str(&body).unwrap();
    let again_id = again["job_id"].as_str().expect("job_id").to_string();
    let done2 = wait_job(&app, &again_id).await.expect("ジョブが終わらない");
    assert_eq!(done2["status"], "done", "{done2}");
    assert_eq!(done2["archive"]["id"], archive_id, "{done2}");
    assert_eq!(
        done2["archive"]["delete_token"].as_str().unwrap_or_default(),
        "",
        "{done2}"
    );

    // 無いジョブは 404。
    let (s, _, _) = send(&app, get("/api/v1/jobs/no-such-job")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(dir);
}

/// フォームの非同期指定: 状態頁へ送られ、未完了の間は自動更新つきで表示される。
#[tokio::test]
async fn async_form_redirects_to_status_page() {
    let (app, dir) = app().await;
    let port = slow_origin(std::time::Duration::from_secs(3)).await;
    let form = format!(
        "url={}&async=1&confirm=1",
        urlencoding(&format!("http://127.0.0.1:{port}/slow-form"))
    );
    let (s, h, _) = send(&app, post_form("/archive", &form)).await;
    assert_eq!(s, StatusCode::FOUND);
    let loc = h
        .get(header::LOCATION)
        .expect("location")
        .to_str()
        .unwrap()
        .to_string();
    assert!(loc.starts_with("/jobs/"), "{loc}");
    // 作成中は自動更新つきの状態頁。
    let (s, _, body) = send(&app, get(&loc)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("作成中"), "{body}");
    assert!(body.contains("http-equiv='refresh'"), "{body}");
    // 完了後は状態頁が魚拓へのリンクを出す。
    let job_id = loc.trim_start_matches("/jobs/");
    let done = wait_job(&app, job_id).await.expect("ジョブが終わらない");
    assert_eq!(done["status"], "done", "{done}");
    let (s, _, body) = send(&app, get(&loc)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("保存しました"), "{body}");
    let _ = std::fs::remove_dir_all(dir);
}

/// 作成前の確認チェック: トップのフォームには確認チェックと30分再取得の
/// 警告が常時表示され、チェック無しのフォーム送信は 400 で断る。
/// ヘッダーの1行フォーム（go=1）は対象外で従来どおり作成できる。
#[tokio::test]
async fn form_requires_public_confirmation() {
    let (app, dir) = app().await;

    // トップ: 確認チェックがあり、30分再取得の警告がフォーム内（実務メモの
    // details より前）に常時表示されている。
    let (s, _, body) = send(&app, get("/")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("name='confirm'"), "{body}");
    let form_part = body.split("<details").next().unwrap_or("");
    assert!(
        form_part.contains("削除トークンは新規発行されません"),
        "フォーム近くに30分再取得の警告が無い: {form_part}"
    );

    // チェック無しの送信は 400（取得には進まない）。
    let port = slow_origin(std::time::Duration::ZERO).await;
    let form = format!(
        "url={}",
        urlencoding(&format!("http://127.0.0.1:{port}/plain"))
    );
    let (s, _, body) = send(&app, post_form("/archive", &form)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("作成前の確認が必要です"), "{body}");

    // チェック有りなら従来どおり作成できる。
    let form = format!(
        "url={}&confirm=1",
        urlencoding(&format!("http://127.0.0.1:{port}/plain"))
    );
    let (s, _, _) = send(&app, post_form("/archive", &form)).await;
    assert_eq!(s, StatusCode::CREATED);

    // ヘッダーの1行フォーム（go=1）はチェック無しでも作成でき、魚拓へ送られる。
    let form = format!(
        "url={}&go=1",
        urlencoding(&format!("http://127.0.0.1:{port}/quick"))
    );
    let (s, h, _) = send(&app, post_form("/archive", &form)).await;
    assert_eq!(s, StatusCode::FOUND);
    let loc = h
        .get(header::LOCATION)
        .expect("location")
        .to_str()
        .unwrap()
        .to_string();
    assert!(loc.starts_with("/a/"), "{loc}");

    let _ = std::fs::remove_dir_all(dir);
}

fn urlencoding(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// レート制限の撤廃後は、非同期作成も受け付け時点で 429 にならず受理される。
#[tokio::test]
async fn async_create_not_rate_limited_by_default() {
    let (app, dir) = app().await;
    let cap = |url: &str| {
        post_json(
            "/api/v1/capture",
            &serde_json::json!({
                "url": url,
                "html": "<html><head><title>t</title></head><body><p>hello</p></body></html>",
            })
            .to_string(),
        )
    };
    for u in ["aa", "ab", "ac", "ad", "ae"] {
        let (s, _, body) = send(&app, cap(&format!("https://example.com/{u}"))).await;
        assert_eq!(s, StatusCode::CREATED, "{u}: {body}");
    }
    let (s, _, body) = send(
        &app,
        post_json(
            "/api/v1/archives",
            &serde_json::json!({ "url": "https://example.com/af", "async": true }).to_string(),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{body}");
    let _ = std::fs::remove_dir_all(dir);
}

/// unlisted（リンクを知っている人だけ）: 一覧・検索・履歴・トップに出ず、
/// 直接URLとメタデータAPIでは開け、削除トークンで消せる。
#[tokio::test]
async fn unlisted_capture_is_hidden_from_lists_but_reachable_by_link() {
    let (app, dir) = app().await;
    let cap = |url: &str, title: &str, visibility: &str| {
        post_json(
            "/api/v1/capture",
            &serde_json::json!({
                "url": url,
                "html": format!("<html><head><title>{title}</title></head><body><p>{title}の本文です</p></body></html>"),
                "visibility": visibility,
            })
            .to_string(),
        )
    };
    // unlisted を1件、public を1件作る。
    let (s, _, body) = send(&app, cap("https://ex.example/himitsu", "ひみつの頁", "unlisted")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let vu: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(vu["visibility"], "unlisted", "{body}");
    let unlisted_id = vu["id"].as_str().unwrap().to_string();
    let unlisted_token = vu["delete_token"].as_str().unwrap().to_string();
    assert!(!unlisted_token.is_empty(), "{body}");

    let (s, _, body) = send(&app, cap("https://ex.example/koukai", "公開の頁", "public")).await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let vp: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(vp["visibility"], "public", "{body}");
    let public_id = vp["id"].as_str().unwrap().to_string();

    // API一覧: unlisted は出ない（total にも数えない）。
    let (_, _, body) = send(&app, get("/api/v1/archives")).await;
    let v = json(&body);
    assert_eq!(v["total"], 1, "{body}");
    assert!(!body.contains(&unlisted_id), "{body}");
    assert!(body.contains(&public_id), "{body}");

    // 検索（FTS・タイトル）: unlisted は出ない。
    let q = util::urlencode("ひみつの頁");
    let (_, _, body) = send(&app, get(&format!("/api/v1/search?q={q}"))).await;
    let v = json(&body);
    assert_eq!(v["count"], 0, "{body}");

    // トップと履歴: unlisted は出ない。
    let (_, _, body) = send(&app, get("/")).await;
    assert!(!body.contains(&unlisted_id), "トップに unlisted が出ている");
    assert!(body.contains(&public_id), "トップに public が出ていない");
    let (_, _, body) = send(&app, get("/recent")).await;
    assert!(!body.contains(&unlisted_id), "履歴に unlisted が出ている");

    // 直接URLとメタデータAPIでは開ける。
    let (s, _, body) = send(&app, get(&format!("/a/{unlisted_id}"))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert!(body.contains("ひみつの頁"), "{body}");
    let (s, _, body) = send(&app, get(&format!("/api/v1/archives/{unlisted_id}"))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let v = json(&body);
    assert_eq!(v["visibility"], "unlisted", "{body}");

    // 削除トークンで消せる（従来仕様どおり）。
    let req = Request::builder()
        .method("DELETE")
        .uri(format!("/api/v1/archives/{unlisted_id}"))
        .header(header::AUTHORIZATION, format!("Bearer {unlisted_token}"))
        .body(Body::empty())
        .unwrap();
    let (s, _, _) = send(&app, req).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = send(&app, get(&format!("/a/{unlisted_id}"))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let _ = std::fs::remove_dir_all(dir);
}
