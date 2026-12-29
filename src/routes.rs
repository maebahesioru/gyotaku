
use crate::{agent, ledger, package, service, templates, util, viewer};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxPath, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get, post};
use axum::{Form, Router};
use futures::FutureExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

// 魚拓の中に置く枠は、地図の純正埋め込みだけを許す（保存した頁の素材はすべて自前配信）。
const ARCHIVE_CSP: &str = "default-src 'none'; img-src 'self' data:; media-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; script-src 'none'; connect-src 'none'; frame-src https://www.google.com; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
const UI_CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; script-src 'none'; connect-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

pub fn router(state: Arc<service::AppState>) -> Router {
    // 拡張から届く描画済み HTML は大きいので、この受け口だけ上限を広げる。
    let capture = Router::new()
        .route("/api/v1/capture", post(capture_api))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(state.clone());
    Router::new()
        .route("/", get(home))
        .route("/style.css", get(style_css))
        .route("/archive", post(create_form))
        .route("/search", get(search_page))
        .route("/recent", get(recent_page))
        .route("/chain", get(chain_page))
        .route("/compare", get(compare_page))
        .route("/rules", get(rules_page))
        .route("/rules/en", get(rules_en_page))
        .route("/rules/zh", get(rules_zh_page))
        .route("/guide", get(guide_page))
        .route("/guide/en", get(guide_en_page))
        .route("/deletion-request", get(deletion_request_page).post(deletion_request_submit))
        .route("/deletion-request/en", get(deletion_request_en_page))
        .route("/deletion-request/zh", get(deletion_request_zh_page))
        .route("/api/v1/deletion-requests", post(deletion_request_api))
        .route("/host/{host}", get(host_page))
        .route("/url/{url}", get(url_page))
        .route("/a/{id}", get(read_html))
        .route("/a/{id}/markdown", get(read_markdown))
        .route("/a/{id}/text", get(read_text))
        .route("/a/{id}/package.zip", get(read_package))
        .route("/a/{id}/delete", get(delete_page).post(delete_submit))
        .route("/r/{hash}", get(read_blob))
        .route("/api/v1/archives", get(list_api).post(create_api))
        .route("/api/v1/jobs/{job_id}", get(job_api))
        .route("/jobs/{job_id}", get(job_page))
        .route("/api/v1/search", get(search_api))
        .route("/api/v1/archives/{id}", get(get_api).delete(delete_api))
        .route("/api/v1/archives/{id}/resources", get(resources_api))
        .route("/api/v1/ledger", get(ledger_api))
        .route("/api/v1/verify", get(verify_api))
        .route("/llms.txt", get(llms_txt))
        .route("/llms-full.txt", get(llms_full))
        .route("/auth.md", get(auth_md))
        .route("/robots.txt", get(robots))
        .route("/openapi.json", get(openapi))
        .route("/.well-known/security.txt", get(security_txt))
        .route("/.well-known/api-catalog", get(api_catalog))
        .route("/.well-known/ai-catalog.json", get(ai_catalog))
        .route("/.well-known/mcp/server-card.json", get(mcp_card_legacy))
        .route("/mcp/server-card", get(mcp_card))
        .route("/.well-known/agent-card.json", get(agent_card))
        .route("/.well-known/agent-skills/index.json", get(skills_index))
        .route("/.well-known/agent-skills/webfossil-archive/SKILL.md", get(skill_md))
        .route("/webfossil-archive/SKILL.md", get(skill_md))
        .route("/sitemap.xml", get(sitemap))
        .route("/contact.txt", get(contact_txt))
        .route("/security-policy.txt", get(security_policy))
        .route("/mcp", any(mcp))
        .route("/a2a", post(a2a))
        .route("/healthz", get(health))
        .merge(capture)
        .fallback(catch_all)
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(middleware::from_fn(no_panic))
        .layer(middleware::from_fn_with_state(state.clone(), harden))
        .with_state(state)
}

/// 検索にもAIにも読ませてよい面。ここだけ noindex を付けない（魚拓の本文は付け続ける）。
fn is_public_agent_surface(path: &str) -> bool {
    if path.starts_with("/.well-known/") {
        return true;
    }
    matches!(
        path,
        "/llms.txt"
            | "/llms-full.txt"
            | "/openapi.json"
            | "/auth.md"
            | "/robots.txt"
            | "/sitemap.xml"
            | "/contact.txt"
            | "/security-policy.txt"
            | "/mcp/server-card"
    )
}

async fn harden(
    State(st): State<Arc<service::AppState>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let reveal = is_public_agent_surface(&path);
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    if !reveal {
        h.insert("x-robots-tag", HeaderValue::from_static("noindex, nofollow, noarchive, noimageindex"));
    }
    // ホームと API には発見用の Link を付ける（llms.txt v2 の rel=alternate/describedby と RFC 9727）。
    if path == "/" || path.starts_with("/api/v1/") {
        let links = format!(
            "<{base}/llms.txt>; rel=\"describedby\", <{base}/openapi.json>; rel=\"service-desc\", <{base}/.well-known/api-catalog>; rel=\"api-catalog\"",
            base = st.base
        );
        if let Ok(v) = HeaderValue::from_str(&links) {
            h.insert(header::LINK, v);
        }
    }
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert("cross-origin-opener-policy", HeaderValue::from_static("same-origin"));
    h.insert("cross-origin-resource-policy", HeaderValue::from_static("same-origin"));
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("geolocation=(), microphone=(), camera=(), payment=(), usb=()"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    res
}

/// ハンドラ内の panic で接続が空応答のまま切れる（ブラウザに ERR_EMPTY_RESPONSE が出る）のを防ぐ。
/// 捕まえたら 500 と短い本文を返し、原因はログに残す。
pub async fn no_panic(req: axum::extract::Request, next: Next) -> Response {
    match std::panic::AssertUnwindSafe(next.run(req))
        .catch_unwind()
        .await
    {
        Ok(res) => res,
        Err(payload) => {
            eprintln!(
                "webfossil: ハンドラが panic しました: {}",
                panic_message(&payload)
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                "内部エラー: この要求の処理中に問題が起きました。少し待ってからもう一度試してください。\n",
            )
                .into_response()
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "理由不明".to_string()
    }
}


fn text_body(ct: &'static str, body: String) -> Response {
    ([(header::CONTENT_TYPE, HeaderValue::from_static(ct))], body).into_response()
}

fn page_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8")), (header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(UI_CSP))],
        html,
    )
        .into_response()
}

/// 作成レート制限の送信元キー。本番は Cloudflare 経由なので CF-Connecting-IP を最優先し、
/// 無ければ X-Forwarded-For の先頭、それも無ければ unknown にまとめる（値はログに出さない）。
fn client_source(headers: &HeaderMap) -> String {
    if let Some(v) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
        let v = v.trim();
        if !v.is_empty() {
            return format!("ip:{v}");
        }
    }
    if let Some(v) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = v.split(',').next() {
            let first = first.trim();
            if !first.is_empty() {
                return format!("ip:{first}");
            }
        }
    }
    "ip:unknown".to_string()
}

/// 作成エラーを HTTP 応答に変える共通処理。レート超過は 429 + Retry-After で返す。
/// それ以外は呼び出し側の従来どおり（JSON は error_code、HTML はエラー頁）。
fn create_error_response(e: &anyhow::Error, json_error_code: Option<&str>, fallback_body: String) -> Response {
    if let Some(rl) = e.downcast_ref::<service::RateLimited>() {
        let retry = rl.retry_after.max(1);
        let msg = format!("作成が集中しています。{retry} 秒ほど待ってから再試行してください。");
        let mut res = if json_error_code.is_some() {
            (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "rate_limited", "message": msg, "retry_after": retry })),
            )
                .into_response()
        } else {
            page_response(
                StatusCode::TOO_MANY_REQUESTS,
                templates::error("429 Too Many Requests", &msg),
            )
        };
        if let Ok(v) = HeaderValue::from_str(&retry.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, v);
        }
        return res;
    }
    match json_error_code {
        Some(code) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": code, "message": fallback_body })),
        )
            .into_response(),
        None => page_response(
            StatusCode::BAD_GATEWAY,
            templates::error("取得できませんでした", &fallback_body),
        ),
    }
}

#[derive(Deserialize)]
struct ListQ {
    limit: Option<usize>,
    offset: Option<usize>,
    q: Option<String>,
    host: Option<String>,
    url: Option<String>,
}

fn clamp_page(limit: Option<usize>, offset: Option<usize>) -> (usize, usize) {
    (limit.unwrap_or(20).clamp(1, 100), offset.unwrap_or(0).min(1_000_000))
}

async fn home(State(st): State<Arc<service::AppState>>) -> Response {
    // トップの一覧ではテスト・検証用を除いて10件見せる。
    // テスト・検証用が新しい側に固まると、固定件数だけ取って絞る従来方式では
    // 通常の魚拓が数件しか残らない（実測で YouTube 1件だけになった）。
    // 非テストが10件そろうまでページを繰って最大500件まで走査し、リストを痩せさせない。
    let mut total = 0u64;
    let mut recent: Vec<crate::db::ArchiveMeta> = Vec::new();
    for page in 0..5 {
        match st.db.list_with_total(100, page * 100).await {
            Ok((t, items)) => {
                total = t;
                let got = items.len();
                recent.extend(items);
                let visible = recent
                    .iter()
                    .filter(|m| {
                        !crate::util::is_test_archive_url(&m.url)
                            && !crate::util::archive_kind(&m.url).demoted()
                    })
                    .count();
                if got < 100 || visible >= 10 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    page_response(StatusCode::OK, templates::index(&recent, total))
}

/// Museチェーン専用状態ページ（/chain）。数値は台帳の実データだけから作り、
/// 取得できない項目はテンプレート側で「未対応」と明記する。
async fn chain_page(State(st): State<Arc<service::AppState>>) -> Response {
    let dir = st.data.clone();
    let read = tokio::task::spawn_blocking(move || -> anyhow::Result<(ledger::Chain, Vec<ledger::Entry>)> {
        let entries = ledger::read_entries(&dir)?;
        let chain = ledger::chain(&dir)?;
        Ok((chain, entries))
    })
    .await;
    match read {
        Ok(Ok((chain, entries))) => {
            let tombstones = entries.iter().filter(|e| e.html_sha256.is_empty()).count();
            let distinct: std::collections::HashSet<&str> =
                entries.iter().map(|e| e.id.as_str()).collect();
            let status = templates::ChainStatus {
                ledger_entries: entries.len(),
                distinct_archives: distinct.len(),
                chain_ok: chain.ok,
                broken_at: chain.broken_at,
                last_hash: chain.last_hash,
                last_captured_at: entries.last().map(|e| e.captured_at),
                tombstones,
            };
            page_response(StatusCode::OK, templates::chain_page(&status))
        }
        Ok(Err(e)) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("台帳を読み出せませんでした: {e}")),
        ),
        Err(e) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("台帳を読み出せませんでした: {e}")),
        ),
    }
}

async fn recent_page(State(st): State<Arc<service::AppState>>, Query(q): Query<ListQ>) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    match st.db.list_with_total(limit, offset).await {
        Ok((total, items)) => {
            page_response(StatusCode::OK, templates::recent_page(&items, total, limit, offset))
        }
        Err(e) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("履歴を読み出せませんでした: {e}")),
        ),
    }
}

async fn host_page(
    State(st): State<Arc<service::AppState>>,
    AxPath(host): AxPath<String>,
    Query(q): Query<ListQ>,
) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    // 保存時の host は util::host_of の小文字に揃っているので、入力も同じに落とす。
    let host = host.trim().to_ascii_lowercase();
    match st.db.list_by_host_with_total(&host, limit, offset).await {
        Ok((total, items)) => page_response(
            StatusCode::OK,
            templates::host_page(&host, &items, total, limit, offset),
        ),
        Err(e) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("履歴を読み出せませんでした: {e}")),
        ),
    }
}

async fn url_page(
    State(st): State<Arc<service::AppState>>,
    AxPath(url): AxPath<String>,
    Query(q): Query<ListQ>,
) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    let url = url.trim().to_string();
    if url.is_empty() {
        return page_response(StatusCode::NOT_FOUND, templates::error("404 Not Found", "URL が空です。"));
    }
    // 照合は正規化キーで行い、表示には入力（デコード済み）のURLを使う。
    let key = util::url_key(&url);
    match st.db.list_by_url_with_total(&key, limit, offset).await {
        Ok((total, items)) => page_response(
            StatusCode::OK,
            templates::url_page(&url, &items, total, limit, offset),
        ),
        Err(e) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("履歴を読み出せませんでした: {e}")),
        ),
    }
}

async fn search_page(State(st): State<Arc<service::AppState>>, Query(q): Query<ListQ>) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    let query = q.q.unwrap_or_default().trim().to_string();
    match st.db.search_archives(&query, limit, offset).await {
        Ok(hits) => page_response(StatusCode::OK, templates::search_page(&query, &hits, limit, offset)),
        Err(e) => page_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            templates::error("500 Internal Server Error", &format!("検索できませんでした: {e}")),
        ),
    }
}

async fn rules_page() -> Response {
    page_response(StatusCode::OK, templates::rules_page())
}

async fn rules_en_page() -> Response {
    page_response(StatusCode::OK, templates::rules_en_page())
}

async fn rules_zh_page() -> Response {
    page_response(StatusCode::OK, templates::rules_zh_page())
}

async fn compare_page() -> Response {
    page_response(StatusCode::OK, templates::compare_page())
}

async fn guide_page() -> Response {
    page_response(StatusCode::OK, templates::guide_page())
}

async fn guide_en_page() -> Response {
    page_response(StatusCode::OK, templates::guide_en_page())
}

#[derive(Deserialize)]
struct DeletionRequestIn {
    #[serde(default)]
    archive_ref: String,
    #[serde(default)]
    target_url: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    contact: String,
    /// 送信元フォームの言語（"en" のとき英語テンプレートで返す）。
    #[serde(default)]
    lang: String,
    /// ハニーポット（人間は触らない隠し欄）。埋まっていたら受け付けたふりをして保存しない。
    #[serde(default)]
    website: String,
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// 削除依頼の検証と保存。戻り値は受付番号。エラーは (HTTP状態, 利用者向け文)。
async fn store_deletion_request(
    st: &Arc<service::AppState>,
    headers: &HeaderMap,
    f: &DeletionRequestIn,
) -> Result<String, (StatusCode, String)> {
    let archive_ref = truncate_chars(f.archive_ref.trim(), 300);
    let target_url = truncate_chars(f.target_url.trim(), 1000);
    let detail = truncate_chars(f.detail.trim(), 2000);
    let contact = truncate_chars(f.contact.trim(), 300);
    let reason = match f.reason.as_str() {
        "権利侵害" | "個人情報" | "サイトの除外" | "その他" => f.reason.as_str(),
        _ => "その他",
    };
    if archive_ref.is_empty() && target_url.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "魚拓のID（またはURL）と対象ページのURLのどちらかは必要です。".to_string()));
    }
    if detail.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "該当箇所と理由を書いてください。".to_string()));
    }
    let source = client_source(headers);
    let now = util::now_ts();
    match st.db.count_recent_deletion_requests(&source, now - 3600).await {
        Ok(n) if n >= 5 => {
            return Err((StatusCode::TOO_MANY_REQUESTS, "短時間に多くの依頼が送られています。時間を置いてから送り直してください。".to_string()));
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("[webfossil] deletion request count failed: {e:#}");
            return Err((StatusCode::INTERNAL_SERVER_ERROR, "受け付けに失敗しました。時間を置いて送り直してください。".to_string()));
        }
    }
    match st.db.insert_deletion_request(&archive_ref, &target_url, reason, &detail, &contact, &source).await {
        Ok(id) => {
            eprintln!("[webfossil] deletion request received: {id}");
            Ok(id)
        }
        Err(e) => {
            eprintln!("[webfossil] deletion request insert failed: {e:#}");
            Err((StatusCode::INTERNAL_SERVER_ERROR, "受け付けに失敗しました。時間を置いて送り直してください。".to_string()))
        }
    }
}

async fn deletion_request_page() -> Response {
    page_response(StatusCode::OK, templates::deletion_request_form(None))
}

async fn deletion_request_en_page() -> Response {
    page_response(StatusCode::OK, templates::deletion_request_form_en(None))
}

async fn deletion_request_zh_page() -> Response {
    page_response(StatusCode::OK, templates::deletion_request_form_zh(None))
}

async fn deletion_request_submit(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    Form(f): Form<DeletionRequestIn>,
) -> Response {
    let en = f.lang == "en";
    let zh = f.lang == "zh";
    if !f.website.trim().is_empty() {
        // ハニーポットに触れた送信は保存せず、受け付けたふりをする。
        let id = util::new_id();
        return if en {
            page_response(StatusCode::OK, templates::deletion_request_done_en(&id))
        } else if zh {
            page_response(StatusCode::OK, templates::deletion_request_done_zh(&id))
        } else {
            page_response(StatusCode::OK, templates::deletion_request_done(&id))
        };
    }
    match store_deletion_request(&st, &headers, &f).await {
        Ok(id) => {
            if en {
                page_response(StatusCode::OK, templates::deletion_request_done_en(&id))
            } else if zh {
                page_response(StatusCode::OK, templates::deletion_request_done_zh(&id))
            } else {
                page_response(StatusCode::OK, templates::deletion_request_done(&id))
            }
        }
        Err((status, msg)) => {
            if en {
                page_response(status, templates::deletion_request_form_en(Some(&msg)))
            } else if zh {
                page_response(status, templates::deletion_request_form_zh(Some(&msg)))
            } else {
                page_response(status, templates::deletion_request_form(Some(&msg)))
            }
        }
    }
}

async fn deletion_request_api(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    Json(f): Json<DeletionRequestIn>,
) -> Response {
    if !f.website.trim().is_empty() {
        return (StatusCode::OK, Json(json!({"id": util::new_id(), "status": "received"}))).into_response();
    }
    match store_deletion_request(&st, &headers, &f).await {
        Ok(id) => (StatusCode::OK, Json(json!({"id": id, "status": "received"}))).into_response(),
        Err((status, msg)) => (status, Json(json!({"error": msg}))).into_response(),
    }
}

async fn style_css() -> Response {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/css; charset=utf-8"))],
        templates::CSS,
    )
        .into_response()
}

async fn health() -> Response {
    text_body("text/plain; charset=utf-8", "ok\n".to_string())
}

async fn not_found() -> Response {
    page_response(
        StatusCode::NOT_FOUND,
        templates::error("404 Not Found", "その場所には何もありません。"),
    )
}

/// 貼り付けた URL をそのまま魚拓にする経路。
///
/// /<url> は毎回取り直し、/a/<url> は同じ URL の魚拓が既にあれば最新へ送る
/// （/a/{id} と同じ「開く」意味になる）。成功時はどちらも /a/{id} へ 302。
async fn catch_all(State(st): State<Arc<service::AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    let self_origin = origin_of(&st.base);
    let (url, wants_existing) = match unwrap_pasted_url(uri.path(), uri.query(), &self_origin) {
        Some(v) => v,
        None => return not_found().await,
    };
    if wants_existing {
        let key = util::url_key(&url);
        if let Ok((_, items)) = st.db.list_by_url_with_total(&key, 1, 0).await {
            if let Some(meta) = items.first() {
                return redirect_to(&format!("/a/{}", meta.id));
            }
        }
    }
    let source = client_source(&headers);
    match service::create_archive(&st, &source, &url, "snapshot", "public").await {
        Ok(out) => redirect_to(&format!("/a/{}", out.meta.id)),
        Err(e) => {
            // 失敗の理由を後から追えるように必ず1行残す（403 の原因調査が毎回盲探しになる）。
            eprintln!("[webfossil] 取得できませんでした: {url} — {e:#}");
            create_error_response(&e, None, format!("{e:#}"))
        }
    }
}

fn redirect_to(loc: &str) -> Response {
    match HeaderValue::from_str(loc) {
        Ok(v) => (StatusCode::FOUND, [(header::LOCATION, v)]).into_response(),
        Err(_) => page_response(
            StatusCode::BAD_REQUEST,
            templates::error("URL が不正です", "移動先を作れませんでした。"),
        ),
    }
}

/// 自分の配信元（例 127.0.0.1:8099）。base は http://127.0.0.1:8099 形式。
fn origin_of(base: &str) -> String {
    let rest = base.trim().trim_end_matches('/');
    match rest.split_once("://") {
        Some((_, after)) => after.split('/').next().unwrap_or("").to_ascii_lowercase(),
        None => rest.to_ascii_lowercase(),
    }
}

/// 貼り付けられたパスから、取得すべき URL を取り出す。
///
/// 受け付ける形（self_origin は自分の配信元 host:port）:
///   /https://example.com/x
///   /a/https://example.com/x
///   /http://127.0.0.1:8099/https://example.com/x      （自分の origin を挟んだ形）
///   /a/http://127.0.0.1:8099/https://example.com/x    （二重ネスト。何段でも剥がす）
/// 戻り値の bool は「/a/ 付きだったか」＝既存の魚拓を優先するかどうか。
fn unwrap_pasted_url(path: &str, query: Option<&str>, self_origin: &str) -> Option<(String, bool)> {
    let mut rest = percent_decode(path);
    let mut wants_existing = false;
    // 自分の origin を剥がすたびに段が減る。念のため上限を置く。
    for _ in 0..6 {
        rest = rest.trim_start_matches('/').to_string();
        if let Some(t) = rest.strip_prefix("a/") {
            if is_http_url(t) {
                wants_existing = true;
                rest = t.to_string();
                continue;
            }
        }
        match strip_self_origin(&rest, self_origin) {
            Some(t) => rest = t,
            None => break,
        }
    }
    if !is_http_url(&rest) {
        return None;
    }
    let mut url = rest;
    if let Some(q) = query {
        // パス側に ? が残るのは二重エンコードの取りこぼしくらいなので、その時だけ足す。
        if !q.is_empty() && !url.contains('?') {
            url.push('?');
            url.push_str(q);
        }
    }
    Some((url, wants_existing))
}

fn is_http_url(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.starts_with("http://") || l.starts_with("https://")
}

/// rest が「自分の配信元 + /...」の形なら、その後ろを返す。
fn strip_self_origin(rest: &str, self_origin: &str) -> Option<String> {
    if self_origin.is_empty() {
        return None;
    }
    let (scheme, after) = rest.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let end = after.find('/').unwrap_or(after.len());
    if !same_origin(&after[..end], self_origin) {
        return None;
    }
    Some(after[end..].to_string())
}

/// host:port の比較。127.0.0.1 / localhost / [::1] は同じ配信元とみなす。
fn same_origin(host_port: &str, self_origin: &str) -> bool {
    if host_port.eq_ignore_ascii_case(self_origin) {
        return true;
    }
    let (a_host, a_port) = split_host_port(host_port);
    let (b_host, b_port) = split_host_port(self_origin);
    a_port == b_port && is_loopback_host(a_host) && is_loopback_host(b_host)
}

fn split_host_port(s: &str) -> (&str, &str) {
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(idx) = rest.find(']') {
            let host = &rest[..idx];
            return (host, rest[idx + 1..].trim_start_matches(':'));
        }
    }
    match s.rfind(':') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    }
}

fn is_loopback_host(h: &str) -> bool {
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1"
}

/// percent-encode を戻す（不正な並びはそのまま残す）。貼り付けた URL の受け取り用。
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex_val(b[i + 1]), hex_val(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[derive(Deserialize)]
struct FormIn {
    url: String,
    #[serde(default)]
    mode: String,
    /// ヘッダーの1行フォームから送られたとき "1"。作成頁を挟まず魚拓へ送る。
    #[serde(default)]
    go: String,
    /// 非同期作成のチェックが入ったとき "1"。受け付けだけ返して状態頁へ送る。
    #[serde(default, rename = "async")]
    async_create: String,
    /// 作成前の確認チェック（トップの作成フォーム）が入ったとき "1"。
    /// 入っていない送信は受け付けない。ヘッダーの1行フォーム（go=1）は
    /// 確認欄を置く場所がなく、魚拓頁の帯に公開注記が常時出ているため対象外。
    #[serde(default)]
    confirm: String,
    /// 公開範囲: "public"（一覧・検索に載る）か "unlisted"（リンクを知る人だけ）。
    /// 欠けていたら "public"。
    #[serde(default)]
    visibility: String,
}

/// ヘッダーの1行フォームから来たか（作成頁を挟まず、そのまま魚拓へ送る）。
/// 取得に失敗したときは転送しない（失敗の理由を頁で見せる）。
fn wants_redirect(go: &str) -> bool {
    go == "1"
}

async fn create_form(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    Form(f): Form<FormIn>,
) -> Response {
    // 作成前の確認チェック（公開されることの確認）が無い送信は受け付けない。
    // ヘッダーの1行フォーム（go=1）は対象外（FormIn の confirm の注記参照）。
    if f.go != "1" && f.confirm != "1" {
        return page_response(
            StatusCode::BAD_REQUEST,
            templates::error(
                "作成前の確認が必要です",
                "作った魚拓は、選んだ公開範囲に応じて扱われます（公開なら「最近の魚拓」一覧と全文検索に載ります。unlisted なら一覧・検索に出ず、リンクを知っている人だけが見られます）。トップページの作成フォームで、確認チェックを入れてから送信してください。",
            ),
        );
    }
    let mode = if f.mode.is_empty() { "snapshot" } else { &f.mode };
    let source = client_source(&headers);
    // 非同期指定: 受け付けだけ返し、自動更新される状態頁へ送る
    // （100秒超の作成でも公開経由の応答上限に切られない）。
    if f.async_create == "1" {
        return match service::start_create_job(&st, &source, &f.url, mode, &f.visibility).await {
            Ok(job_id) => redirect_to(&format!("/jobs/{job_id}")),
            Err(e) => {
                eprintln!("[webfossil] 取得できませんでした: {} — {e:#}", f.url);
                create_error_response(&e, None, format!("{e:#}"))
            }
        };
    }
    match service::create_archive(&st, &source, &f.url, mode, &f.visibility).await {
        // クールダウンで既存の魚拓が返り、指定した公開範囲と食い違っていた
        // 場合は、その魚拓へ送らず、結果画面でその場で警告する
        // （ヘッダーの1行フォーム（go=1）は従来どおり送る）。
        Ok(out) if out.visibility_mismatch.is_some() && !wants_redirect(&f.go) => page_response(
            StatusCode::OK,
            templates::created(&out.meta, &out.token, &st.base, out.visibility_mismatch.as_ref()),
        ),
        // クールダウンで既存の魚拓が返った場合（トークンなし）は、その魚拓へ送る。
        Ok(out) if wants_redirect(&f.go) || out.token.is_empty() => {
            redirect_to(&format!("/a/{}", out.meta.id))
        }
        Ok(out) => page_response(
            StatusCode::CREATED,
            templates::created(&out.meta, &out.token, &st.base, None),
        ),
        Err(e) => {
            eprintln!("[webfossil] 取得できませんでした: {} — {e:#}", f.url);
            create_error_response(&e, None, format!("{e:#}"))
        }
    }
}

/// 表現形式の交渉結果。既定は HTML。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Repr {
    Html,
    Markdown,
    Text,
}

fn media_q(accept: &str, wanted: &str) -> f32 {
    let (wtype, _) = wanted.split_once('/').unwrap_or((wanted, ""));
    let mut best: (u8, f32) = (0, 0.0);
    for item in accept.split(',') {
        let mut parts = item.split(';');
        let range = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        if range.is_empty() {
            continue;
        }
        let mut q = 1.0f32;
        for p in parts {
            let p = p.trim();
            if let Some(v) = p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")) {
                q = v.trim().parse::<f32>().unwrap_or(1.0).clamp(0.0, 1.0);
            }
        }
        let spec = if range == wanted {
            3u8
        } else if range == format!("{wtype}/*") {
            2u8
        } else if range == "*/*" {
            1u8
        } else {
            0u8
        };
        if spec > best.0 || (spec == best.0 && spec > 0 && q > best.1) {
            best = (spec, q);
        }
    }
    if best.0 == 0 {
        0.0
    } else {
        best.1
    }
}

/// Accept ヘッダから返す表現を選ぶ。同点は HTML を優先（ブラウザの既定を壊さない）。
fn negotiate(accept: Option<&str>) -> Repr {
    let raw = match accept {
        Some(a) if !a.trim().is_empty() => a,
        _ => "*/*",
    };
    let lower = raw.to_ascii_lowercase();
    let qh = media_q(&lower, "text/html").max(media_q(&lower, "application/xhtml+xml"));
    let qm = media_q(&lower, "text/markdown");
    let qt = media_q(&lower, "text/plain");
    if qm > qh && qm >= qt {
        Repr::Markdown
    } else if qt > qh && qt > qm {
        Repr::Text
    } else {
        Repr::Html
    }
}

async fn read_html(
    State(st): State<Arc<service::AppState>>,
    AxPath(id): AxPath<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    // `/a/{id}.zip` は経路の都合で `/a/{id}` に落ちてくる（パラメータが段の末尾でないと
    // 登録できない）。拡張子だけ剥がして、同じ組み立てへ回す。
    if let Some(base_id) = id.strip_suffix(".zip") {
        let base_id = base_id.trim_end_matches('/').to_string();
        if !base_id.is_empty() {
            return read_package(State(st), AxPath(base_id)).await;
        }
    }
    let repr = negotiate(headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()));
    match service::load_page(&st, &id).await {
        Ok(Some(page)) => {
            let is_html = matches!(repr, Repr::Html);
            let body = match repr {
                Repr::Html => service::page_with_history(&st, &page).await,
                Repr::Markdown => page.md.clone(),
                Repr::Text => page.text.clone(),
            };
            let ct = match repr {
                Repr::Html => "text/html; charset=utf-8",
                Repr::Markdown => "text/markdown; charset=utf-8",
                Repr::Text => "text/plain; charset=utf-8",
            };
            // ビューア側スクリプトは nonce でだけ許可する。サイト由来の script は
            // inert のままなので、ここで script-src を緩めても実行されるのは
            // こちらの差し込んだ1本だけ（nonce は応答ごとに作り直す）。
            let mut policy = HeaderValue::from_static(ARCHIVE_CSP);
            let body = if is_html {
                let nonce = viewer::nonce();
                // 標準の操作子はサイト純正のバーと二重になるので、配信時にも外す。
                let mut html = service::strip_video_controls(&body).into_owned();
                if viewer::inject(&mut html, &nonce) {
                    if let Ok(v) = HeaderValue::try_from(viewer::csp(ARCHIVE_CSP, &nonce)) {
                        policy = v;
                    }
                }
                html
            } else {
                body
            };
            // 魚拓の HTML は配信のたびに中身が変わる（履歴の帯・ビューア側の
            // スクリプト・クローム版数）。ブラウザが古い写しを抱えたまま
            // 表示すると、直したはずの不具合が残って見えるので持たせない。
            // 素材（/r/{sha256}）は内容アドレスなので別扱いで長期キャッシュする。
            (
                [
                    (header::CONTENT_TYPE, HeaderValue::from_static(ct)),
                    (header::VARY, HeaderValue::from_static("accept")),
                    (header::CONTENT_SECURITY_POLICY, policy),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
                body,
            )
                .into_response()
        }
        Ok(None) => page_response(StatusCode::NOT_FOUND, templates::error("404 Not Found", "その魚拓は存在しません。")),
        Err(e) => page_response(StatusCode::INTERNAL_SERVER_ERROR, templates::error("500", &format!("{e}"))),
    }
}

/// 1 魚拓を 1 ファイルで持ち出せる ZIP。保存物はそのまま、パッケージの中だけ
/// /r/<sha256> を実体ファイルへの相対参照に直す（展開して index.html を開けば読める）。
async fn read_package(State(st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    let stored = match st.db.get_archive(&id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            return page_response(
                StatusCode::NOT_FOUND,
                templates::error("404 Not Found", "その魚拓は存在しません。"),
            )
        }
        Err(e) => {
            return page_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                templates::error("500", &format!("{e}")),
            )
        }
    };
    // 配信時の補正（履歴の帯・配色の固定）は掛けない。保存したままの HTML を入れる。
    let html = match tokio::fs::read_to_string(st.page_path(&id, "html")).await {
        Ok(html) => html,
        Err(e) => {
            return page_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                templates::error("500", &format!("保存した HTML を読めません: {e}")),
            )
        }
    };
    let entries = match st.db.resources_of(&id).await {
        Ok(v) => v,
        Err(e) => {
            return page_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                templates::error("500", &format!("素材の一覧を読めません: {e}")),
            )
        }
    };
    let mut items: Vec<(String, String, Vec<u8>)> = Vec::with_capacity(entries.len());
    let mut missing = 0usize;
    for entry in entries {
        match tokio::fs::read(st.blob_path(&entry.hash)).await {
            Ok(bytes) => items.push((entry.hash, entry.mime, bytes)),
            Err(e) => {
                missing += 1;
                eprintln!("[webfossil] パッケージに入れられない素材: {e}");
            }
        }
    }
    let mut extras: Vec<(String, Vec<u8>)> = Vec::new();
    // ビューアの体裁は自前の CSS なので、素材ではなく同梱物として入れる。
    extras.push(("style.css".to_string(), templates::CSS.as_bytes().to_vec()));
    for (name, ext) in [("page.md", "md"), ("text.txt", "txt")] {
        if let Ok(text) = tokio::fs::read_to_string(st.page_path(&id, ext)).await {
            extras.push((name.to_string(), text.into_bytes()));
        }
    }
    let self_url = format!("{}/a/{}", st.base, id);
    let built = match package::build(&stored.meta, &html, items, extras, &self_url, false) {
        Ok(built) => built,
        Err(e) => {
            return page_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                templates::error("500", &format!("パッケージを組み立てられません: {e}")),
            )
        }
    };
    eprintln!(
        "[webfossil] パッケージを組み立てました: {} 件 / {} バイト / 参照切れ {} / 読めなかった素材 {}",
        built.entries,
        built.bytes.len(),
        built.dangling,
        missing
    );
    let file_name = format!("webfossil-{id}.zip");
    let disposition = format!("attachment; filename={:?}", file_name);
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("application/zip")),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::try_from(disposition)
                    .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
            ),
            (
                header::HeaderName::from_static("x-webfossil-sha256"),
                HeaderValue::try_from(built.sha256.as_str())
                    .unwrap_or_else(|_| HeaderValue::from_static("")),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            ),
        ],
        built.bytes,
    )
        .into_response()
}

async fn read_markdown(State(st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    match service::load_page(&st, &id).await {
        Ok(Some(page)) => text_body("text/markdown; charset=utf-8", page.md.clone()),
        Ok(None) => (StatusCode::NOT_FOUND, "not found\n").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}\n")).into_response(),
    }
}

async fn read_text(State(st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    match service::load_page(&st, &id).await {
        Ok(Some(page)) => text_body("text/plain; charset=utf-8", page.text.clone()),
        Ok(None) => (StatusCode::NOT_FOUND, "not found\n").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}\n")).into_response(),
    }
}

/// 素材の配信。単一 Range に 206 で応じる（動画・音声のシーク用）。
async fn read_blob(
    State(st): State<Arc<service::AppState>>,
    AxPath(hash): AxPath<String>,
    headers: HeaderMap,
) -> Response {
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    match service::read_resource(&st, &hash).await {
        Ok(Some((info, bytes))) => {
            let ct = HeaderValue::from_str(&info.mime)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
            let len = bytes.len() as u64;
            let mut base = HeaderMap::new();
            base.insert(header::CONTENT_TYPE, ct);
            base.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            base.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            match util::parse_range(range, len) {
                util::RangeSpec::Satisfiable(a, b) => {
                    let slice = bytes[a as usize..=b as usize].to_vec();
                    let cr = HeaderValue::from_str(&format!("bytes {a}-{b}/{len}"))
                        .unwrap_or_else(|_| HeaderValue::from_static("bytes */0"));
                    base.insert(header::CONTENT_RANGE, cr);
                    (StatusCode::PARTIAL_CONTENT, base, slice).into_response()
                }
                util::RangeSpec::Unsatisfiable => {
                    let cr = HeaderValue::from_str(&format!("bytes */{len}"))
                        .unwrap_or_else(|_| HeaderValue::from_static("bytes */0"));
                    (
                        StatusCode::RANGE_NOT_SATISFIABLE,
                        [
                            (header::ACCEPT_RANGES, HeaderValue::from_static("bytes")),
                            (header::CONTENT_RANGE, cr),
                        ],
                        "",
                    )
                        .into_response()
                }
                util::RangeSpec::Full => (base, bytes).into_response(),
            }
        }
        Ok(None) => (StatusCode::NOT_FOUND, "not found\n").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}\n")).into_response(),
    }
}

async fn delete_page(State(_st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    page_response(StatusCode::OK, templates::delete_form(&id))
}

#[derive(Deserialize)]
struct DeleteForm {
    token: String,
}

async fn delete_submit(
    State(st): State<Arc<service::AppState>>,
    AxPath(id): AxPath<String>,
    Form(f): Form<DeleteForm>,
) -> Response {
    match service::remove_archive(&st, &id, &f.token).await {
        Ok(service::RemoveOutcome::Deleted) => page_response(StatusCode::OK, templates::deleted(&id)),
        Ok(service::RemoveOutcome::NotFound) => page_response(StatusCode::NOT_FOUND, templates::error("404 Not Found", "その魚拓は存在しません。")),
        Ok(service::RemoveOutcome::InvalidToken) => page_response(StatusCode::FORBIDDEN, templates::error("403 Forbidden", "削除トークンが一致しません。")),
        Err(e) => page_response(StatusCode::INTERNAL_SERVER_ERROR, templates::error("500", &format!("{e}"))),
    }
}

#[derive(Deserialize)]
struct ApiIn {
    url: String,
    #[serde(default)]
    mode: String,
    /// true なら非同期作成: 受け付け（202 + job_id）だけ返し、実作業は裏で走る。
    #[serde(default, rename = "async")]
    async_create: bool,
    /// 公開範囲: "public"（既定、一覧・検索に載る）か "unlisted"（リンクを知る人だけ）。
    #[serde(default)]
    visibility: String,
}

/// Prefer: respond-async が付いているか（RFC 7240）。
fn prefers_async(headers: &HeaderMap) -> bool {
    headers
        .get(header::HeaderName::from_static("prefer"))
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .any(|t| t.trim().eq_ignore_ascii_case("respond-async"))
        })
        .unwrap_or(false)
}

async fn create_api(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    Json(input): Json<ApiIn>,
) -> Response {
    let mode = if input.mode.is_empty() { "snapshot" } else { &input.mode };
    let source = client_source(&headers);
    // 非同期指定: 作成が100秒を超えても公開経由の応答上限（約125秒）に
    // 切られないよう、受け付けだけを 202 で返し、完了は /api/v1/jobs/{id} で見る。
    if input.async_create || prefers_async(&headers) {
        return match service::start_create_job(&st, &source, &input.url, mode, &input.visibility).await {
            Ok(job_id) => (
                StatusCode::ACCEPTED,
                Json(json!({
                    "job_id": job_id,
                    "status": "queued",
                    "url": input.url,
                    "status_url": format!("{}/api/v1/jobs/{}", st.base, job_id),
                })),
            )
                .into_response(),
            Err(e) => {
                eprintln!("[webfossil] 取得できませんでした: {} — {e:#}", input.url);
                create_error_response(&e, Some("fetch_failed"), format!("{e:#}"))
            }
        };
    }
    match service::create_archive(&st, &source, &input.url, mode, &input.visibility).await {
        Ok(out) => {
            let meta = &out.meta;
            let mut body = json!({
                "id": meta.id,
                "url": meta.url,
                "final_url": meta.final_url,
                "title": meta.title,
                "mode": meta.mode,
                "visibility": meta.visibility,
                "status": meta.status,
                "size": meta.size,
                "resources": meta.resource_count,
                "created_at": util::rfc3339(meta.created_at),
                "archive_url": format!("{}/a/{}", st.base, meta.id),
                "markdown_url": format!("{}/a/{}/markdown", st.base, meta.id),
                "text_url": format!("{}/a/{}/text", st.base, meta.id),
                "delete_token": out.token,
            });
            if let Some((requested, existing)) = &out.visibility_mismatch {
                body["visibility_mismatch"] =
                    json!({ "requested": requested, "existing": existing });
                body["warning"] = json!("指定した公開範囲は反映されていません。30分以内の再取得のため、既存の魚拓を返しました。公開範囲は既存の魚拓のままです。");
            }
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Err(e) => {
            // 失敗の理由を後から追えるように必ず1行残す（403 の原因調査が毎回盲探しになる）。
            eprintln!("[webfossil] 取得できませんでした: {} — {e:#}", input.url);
            create_error_response(&e, Some("fetch_failed"), format!("{e:#}"))
        }
    }
}

/// ジョブの状態を JSON にする。完了時は同期作成の応答と同じ形で魚拓を含める。
fn job_json(st: &service::AppState, job: &service::CreateJob) -> Value {
    let mut body = json!({
        "job_id": job.id,
        "url": job.url,
        "mode": job.mode,
        "status": job.status.as_str(),
        "created_at": util::rfc3339(job.created_at),
        "status_url": format!("{}/api/v1/jobs/{}", st.base, job.id),
    });
    if let Some(fin) = job.finished_at {
        body["finished_at"] = Value::String(util::rfc3339(fin));
    }
    match job.status {
        service::JobStatus::Done => {
            if let Some(meta) = &job.meta {
                body["archive"] = json!({
                    "id": meta.id,
                    "url": meta.url,
                    "final_url": meta.final_url,
                    "title": meta.title,
                    "mode": meta.mode,
                    "visibility": meta.visibility,
                    "status": meta.status,
                    "size": meta.size,
                    "resources": meta.resource_count,
                    "created_at": util::rfc3339(meta.created_at),
                    "archive_url": format!("{}/a/{}", st.base, meta.id),
                    "markdown_url": format!("{}/a/{}/markdown", st.base, meta.id),
                    "text_url": format!("{}/a/{}/text", st.base, meta.id),
                    "delete_token": job.token,
                });
                if let Some((requested, existing)) = &job.visibility_mismatch {
                    body["visibility_mismatch"] =
                        json!({ "requested": requested, "existing": existing });
                    body["warning"] = Value::String("指定した公開範囲は反映されていません。30分以内の再取得のため、既存の魚拓を返しました。公開範囲は既存の魚拓のままです。".to_string());
                }
            }
        }
        service::JobStatus::Failed => {
            body["error"] = Value::String("fetch_failed".to_string());
            body["message"] = Value::String(
                job.error.clone().unwrap_or_else(|| "取得に失敗しました".to_string()),
            );
        }
        _ => {}
    }
    body
}

async fn job_api(State(st): State<Arc<service::AppState>>, AxPath(job_id): AxPath<String>) -> Response {
    match service::get_job(&st, &job_id) {
        Some(job) => Json(job_json(&st, &job)).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "message": "そのジョブは存在しません。" })),
        )
            .into_response(),
    }
}

/// ブラウザ向けのジョブ状態頁。未完了なら自動更新（meta refresh）で
/// 完了まで追い、完了したら魚拓と削除トークンを出す。
async fn job_page(State(st): State<Arc<service::AppState>>, AxPath(job_id): AxPath<String>) -> Response {
    match service::get_job(&st, &job_id) {
        Some(job) => page_response(StatusCode::OK, templates::job_status(&job, &st.base)),
        None => page_response(
            StatusCode::NOT_FOUND,
            templates::error("404 Not Found", "そのジョブは存在しません。"),
        ),
    }
}

#[derive(Deserialize)]
struct UploadIn {
    url: String,
    html: String,
    #[serde(default)]
    cookies: Vec<service::UpCookie>,
    /// 公開範囲: "public"（既定）か "unlisted"。
    #[serde(default)]
    visibility: String,
}

/// ボランティアの拡張が、自分のログイン済みブラウザで描いた頁をそのまま送ってくる受け口。
/// cookie は素材取得のその場限りでしか使わず、保存もログ出力もしない。
async fn capture_api(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    Json(input): Json<UploadIn>,
) -> Response {
    let source = client_source(&headers);
    match service::create_from_upload(&st, &source, &input.url, input.html, input.cookies, &input.visibility).await {
        Ok(out) => {
            let meta = &out.meta;
            let mut body = json!({
                "id": meta.id,
                "url": meta.url,
                "final_url": meta.final_url,
                "title": meta.title,
                "mode": meta.mode,
                "visibility": meta.visibility,
                "status": meta.status,
                "size": meta.size,
                "resources": meta.resource_count,
                "created_at": util::rfc3339(meta.created_at),
                "archive_url": format!("{}/a/{}", st.base, meta.id),
                "markdown_url": format!("{}/a/{}/markdown", st.base, meta.id),
                "text_url": format!("{}/a/{}/text", st.base, meta.id),
                "delete_token": out.token,
            });
            if let Some((requested, existing)) = &out.visibility_mismatch {
                body["visibility_mismatch"] =
                    json!({ "requested": requested, "existing": existing });
                body["warning"] = json!("指定した公開範囲は反映されていません。30分以内の再取得のため、既存の魚拓を返しました。公開範囲は既存の魚拓のままです。");
            }
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Err(e) => {
            eprintln!("[webfossil] 拡張からの取り込みに失敗しました: {} — {e:#}", input.url);
            create_error_response(&e, Some("capture_failed"), format!("{e:#}"))
        }
    }
}

async fn get_api(State(st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    match service::load_page(&st, &id).await {
        Ok(Some(page)) => Json(agent::archive_json(&page.meta, &st.base)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "message": "その魚拓は存在しません。" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
    }
}

fn bearer(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim())
        .and_then(|s| {
            let lower = s.to_ascii_lowercase();
            if lower.starts_with("bearer ") {
                Some(s[7..].trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_default()
}

async fn delete_api(
    State(st): State<Arc<service::AppState>>,
    AxPath(id): AxPath<String>,
    headers: axum::http::HeaderMap,
) -> Response {
    let token = bearer(&headers);
    match service::remove_archive(&st, &id, &token).await {
        Ok(service::RemoveOutcome::Deleted) => StatusCode::NO_CONTENT.into_response(),
        Ok(service::RemoveOutcome::NotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "message": "その魚拓は存在しません。" })),
        )
            .into_response(),
        Ok(service::RemoveOutcome::InvalidToken) => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "invalid_token", "message": "削除トークンが一致しません。" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
    }
}

async fn list_api(State(st): State<Arc<service::AppState>>, Query(q): Query<ListQ>) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    let host = q.host.unwrap_or_default().trim().to_ascii_lowercase();
    let url = q.url.unwrap_or_default().trim().to_string();
    let listed = if !url.is_empty() {
        let key = util::url_key(&url);
        st.db.list_by_url_with_total(&key, limit, offset).await
    } else if host.is_empty() {
        st.db.list_with_total(limit, offset).await
    } else {
        st.db.list_by_host_with_total(&host, limit, offset).await
    };
    match listed {
        Ok((total, items)) => {
            let archives: Vec<Value> = items.iter().map(|m| agent::archive_json(m, &st.base)).collect();
            let mut body = json!({
                "total": total,
                "limit": limit,
                "offset": offset,
                "count": archives.len(),
                "archives": archives,
            });
            if let Value::Object(ref mut m) = body {
                if !host.is_empty() {
                    m.insert("host".to_string(), Value::String(host.clone()));
                }
                if !url.is_empty() {
                    m.insert("url".to_string(), Value::String(url.clone()));
                }
            }
            Json(body).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
    }
}

async fn search_api(State(st): State<Arc<service::AppState>>, Query(q): Query<ListQ>) -> Response {
    let (limit, offset) = clamp_page(q.limit, q.offset);
    let query = q.q.unwrap_or_default().trim().to_string();
    match st.db.search_archives(&query, limit, offset).await {
        Ok(hits) => {
            let results: Vec<Value> = hits
                .iter()
                .map(|h| {
                    let mut v = agent::archive_json(&h.meta, &st.base);
                    if let Value::Object(ref mut m) = v {
                        m.insert("snippet".to_string(), Value::String(h.snippet.clone()));
                    }
                    v
                })
                .collect();
            Json(json!({
                "query": query,
                "limit": limit,
                "offset": offset,
                "count": results.len(),
                "results": results,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
    }
}

async fn resources_api(State(st): State<Arc<service::AppState>>, AxPath(id): AxPath<String>) -> Response {
    match st.db.get_archive(&id).await {
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "not_found", "message": "その魚拓は存在しません。" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
        Ok(Some(_)) => match st.db.resources_of(&id).await {
            Ok(items) => {
                let resources: Vec<Value> = items
                    .iter()
                    .map(|r| {
                        json!({
                            "hash": r.hash,
                            "mime": r.mime,
                            "size": r.size,
                            "url": format!("{}{}", st.base, r.path),
                        })
                    })
                    .collect();
                Json(json!({ "id": id, "count": resources.len(), "resources": resources })).into_response()
            }
            Err(e) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "internal", "message": format!("{e}") })),
            )
                .into_response(),
        },
    }
}

/// 固定性の台帳を新しい順に返す。
#[derive(Deserialize)]
struct LedgerQ {
    limit: Option<usize>,
}

async fn ledger_api(State(st): State<Arc<service::AppState>>, Query(q): Query<LedgerQ>) -> Response {
    let limit = q.limit.unwrap_or(20).clamp(1, 500);
    let dir = st.data.clone();
    let read = tokio::task::spawn_blocking(move || -> anyhow::Result<(ledger::Chain, Vec<ledger::Entry>)> {
        let entries = ledger::read_entries(&dir)?;
        let chain = ledger::chain(&dir)?;
        Ok((chain, entries))
    })
    .await;
    match read {
        Ok(Ok((chain, entries))) => {
            let total = entries.len();
            let base = st.base.trim_end_matches('/').to_string();
            let items: Vec<Value> = entries
                .iter()
                .rev()
                .take(limit)
                .map(|e| {
                    json!({
                        "id": e.id,
                        "url": e.url,
                        "final_url": e.final_url,
                        "captured_at": e.captured_at,
                        "html_sha256": e.html_sha256,
                        "resources": e.resources,
                        "resource_bytes": e.resource_bytes,
                        "prev": e.prev,
                        "hash": e.hash,
                        "archive": format!("{base}/a/{}", e.id),
                    })
                })
                .collect();
            Json(json!({
                "total": total,
                "limit": limit,
                "count": items.len(),
                "chain": chain,
                "entries": items,
            }))
            .into_response()
        }
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e:#}") })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e}") })),
        )
            .into_response(),
    }
}

/// 台帳・保存物・素材を突き合わせる。?blobs=1 で素材の中身まで検算する。
#[derive(Deserialize)]
struct VerifyQ {
    blobs: Option<String>,
}

async fn verify_api(State(st): State<Arc<service::AppState>>, Query(q): Query<VerifyQ>) -> Response {
    let deep = matches!(q.blobs.as_deref(), Some("1" | "true" | "yes" | "deep"));
    match service::verify_data(&st.data, &st.db, deep).await {
        Ok(report) => {
            let healthy = report.healthy();
            let code = if healthy { StatusCode::OK } else { StatusCode::CONFLICT };
            (code, Json(json!({ "healthy": healthy, "deep": deep, "report": report }))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "internal", "message": format!("{e:#}") })),
        )
            .into_response(),
    }
}

async fn llms_txt(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::llms_txt(&st.base))
}

async fn llms_full(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::llms_full_txt(&st.base))
}

async fn auth_md(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/markdown; charset=utf-8", agent::auth_md(&st.base))
}

async fn robots(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::robots_txt(&st.base))
}

async fn openapi(State(st): State<Arc<service::AppState>>) -> Response {
    Json(agent::openapi(&st.base)).into_response()
}

async fn security_txt(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::security_txt(&st.base))
}

async fn api_catalog(State(st): State<Arc<service::AppState>>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static(
                "application/linkset+json; profile=\"https://www.rfc-editor.org/info/rfc9727\"",
            ),
        )],
        Json(agent::api_catalog(&st.base)),
    )
        .into_response()
}

async fn ai_catalog(State(st): State<Arc<service::AppState>>) -> Response {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static("application/ai-catalog+json"))],
        Json(agent::ai_catalog(&st.base)),
    )
        .into_response()
}

async fn mcp_card(State(st): State<Arc<service::AppState>>) -> Response {
    let body = agent::mcp_card(&st.base);
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    let etag = format!("\"{}\"", util::sha256_hex(&bytes));
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("application/mcp-server-card+json")),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*")),
            (header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=3600")),
            (
                header::ETAG,
                HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
            ),
        ],
        Json(body),
    )
        .into_response()
}

/// 旧 .well-known の置き場。SEP-2127 は <mcp-url>/server-card を推奨するので恒久リダイレクトで寄せる。
async fn mcp_card_legacy() -> Response {
    (
        StatusCode::PERMANENT_REDIRECT,
        [(header::LOCATION, HeaderValue::from_static("/mcp/server-card"))],
    )
        .into_response()
}

async fn sitemap(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("application/xml; charset=utf-8", agent::sitemap(&st.base))
}

async fn contact_txt(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::contact_txt(&st.base))
}

async fn security_policy(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/plain; charset=utf-8", agent::security_policy_txt(&st.base))
}

async fn agent_card(State(st): State<Arc<service::AppState>>) -> Response {
    Json(agent::agent_card(&st.base)).into_response()
}

async fn skills_index(State(st): State<Arc<service::AppState>>) -> Response {
    Json(agent::skills_index(&st.base)).into_response()
}

async fn skill_md(State(st): State<Arc<service::AppState>>) -> Response {
    text_body("text/markdown; charset=utf-8", agent::skill_md(&st.base))
}

/// Origin が付いているのに Host と食い違う要求は弾く（DNS rebinding 対策。MCP 2026-07-28 は 403 を要求）。
fn origin_mismatch(headers: &HeaderMap) -> Option<&'static str> {
    let origin = match headers.get(header::ORIGIN) {
        Some(v) => match v.to_str() {
            Ok(s) => s.trim(),
            Err(_) => return Some("Origin ヘッダを解釈できません。\n"),
        },
        None => return None,
    };
    if origin.is_empty() || origin == "null" {
        return Some("Origin が null の要求は受け付けません。\n");
    }
    let host = match headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        Some(h) => h.trim(),
        None => return Some("Host が無いため Origin を検証できません。\n"),
    };
    let origin_host = origin
        .split("://")
        .nth(1)
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or("")
        .trim();
    if origin_host.eq_ignore_ascii_case(host) {
        None
    } else {
        Some("Origin がこのホストと一致しません。\n")
    }
}

async fn mcp(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, HeaderValue::from_static("POST"))],
            "このエンドポイントは POST のみ受け付けます。\n",
        )
            .into_response();
    }
    if let Some(reason) = origin_mismatch(&headers) {
        return (StatusCode::FORBIDDEN, reason).into_response();
    }
    // streamable HTTP の MCP-Protocol-Version。未知の版は 400 で明示的に落とす。
    if let Some(v) = headers.get("mcp-protocol-version").and_then(|v| v.to_str().ok()) {
        let v = v.trim();
        if v != agent::MCP_VERSION && v != agent::MCP_VERSION_LEGACY {
            return (
                StatusCode::BAD_REQUEST,
                format!("未対応の MCP-Protocol-Version: {v}\n"),
            )
                .into_response();
        }
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": format!("JSONとして解釈できません: {e}") }
            }))
            .into_response()
        }
    };
    let source = client_source(&headers);
    if let Some(items) = parsed.as_array() {
        if items.is_empty() {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32600, "message": "空のバッチです。" }
            }))
            .into_response();
        }
        let mut out: Vec<Value> = Vec::new();
        for item in items {
            if let Some(resp) = agent::mcp_handle(&st, item, &source).await {
                out.push(resp);
            }
        }
        if out.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return Json(Value::Array(out)).into_response();
    }
    match agent::mcp_handle(&st, &parsed, &source).await {
        Some(resp) => Json(resp).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn a2a(
    State(st): State<Arc<service::AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(reason) = origin_mismatch(&headers) {
        return (StatusCode::FORBIDDEN, reason).into_response();
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": format!("JSONとして解釈できません: {e}") }
            }))
            .into_response()
        }
    };
    let source = client_source(&headers);
    Json(agent::a2a_handle(&st, &parsed, &source).await).into_response()
}

#[cfg(test)]
mod tests {
    use super::{negotiate, unwrap_pasted_url, wants_redirect, Repr};

    #[test]
    fn header_form_goes_straight_to_the_archive() {
        // ヘッダーの1行フォームは go=1。作成頁（削除トークンを見せる頁）を挟まない。
        assert!(wants_redirect("1"));
        // 素のフォーム（/archive の作成頁）や、チェックボックス由来の値では転送しない。
        assert!(!wants_redirect(""));
        assert!(!wants_redirect("on"));
        assert!(!wants_redirect("true"));
    }

    #[test]
    fn browser_accept_keeps_html() {
        let a = "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8";
        assert_eq!(negotiate(Some(a)), Repr::Html);
        assert_eq!(negotiate(Some("*/*")), Repr::Html);
        assert_eq!(negotiate(None), Repr::Html);
    }

    const SELF_ORIGIN: &str = "127.0.0.1:8099";
    const TARGET: &str = "https://www.luft.co.jp/cgi/randam.php";

    fn unwrap(path: &str) -> Option<(String, bool)> {
        unwrap_pasted_url(path, None, SELF_ORIGIN)
    }

    #[test]
    fn pasted_url_is_taken_as_is() {
        let got = unwrap("/https://www.luft.co.jp/cgi/randam.php");
        assert_eq!(got, Some((TARGET.to_string(), false)));
    }

    #[test]
    fn a_prefixed_pasted_url_prefers_an_existing_archive() {
        let got = unwrap("/a/https://www.luft.co.jp/cgi/randam.php");
        assert_eq!(got, Some((TARGET.to_string(), true)));
    }

    #[test]
    fn own_origin_in_the_middle_is_peeled_off() {
        let one = "/http://127.0.0.1:8099/https://www.luft.co.jp/cgi/randam.php";
        assert_eq!(unwrap(one), Some((TARGET.to_string(), false)));
        let two = "/a/http://127.0.0.1:8099/https://www.luft.co.jp/cgi/randam.php";
        assert_eq!(unwrap(two), Some((TARGET.to_string(), true)));
        let loopback_alias = "/http://localhost:8099/https://www.luft.co.jp/cgi/randam.php";
        assert_eq!(unwrap(loopback_alias), Some((TARGET.to_string(), false)));
    }

    #[test]
    fn plain_paths_are_not_urls() {
        assert_eq!(unwrap("/style.css"), None);
        assert_eq!(unwrap("/"), None);
        assert_eq!(unwrap("/a/"), None);
        assert_eq!(unwrap("/recent"), None);
    }

    #[test]
    fn pasted_query_survives() {
        let got = unwrap_pasted_url("/https://example.com/s", Some("q=1"), SELF_ORIGIN);
        assert_eq!(got, Some(("https://example.com/s?q=1".to_string(), false)));
        let nested = unwrap_pasted_url(
            "/http://127.0.0.1:8099/https://example.com/s",
            Some("q=1"),
            SELF_ORIGIN,
        );
        assert_eq!(nested, Some(("https://example.com/s?q=1".to_string(), false)));
    }

    #[test]
    fn percent_encoded_paste_is_decoded() {
        let got = unwrap("/https%3A%2F%2Fwww.luft.co.jp%2Fcgi%2Frandam.php");
        assert_eq!(got, Some((TARGET.to_string(), false)));
    }
    #[test]
    fn the_archive_page_only_frames_the_map_embed() {
        // 保存した頁の中に枠を置くのは地図の純正埋め込みだけ。他の出所はすべて塞ぐ。
        use super::ARCHIVE_CSP;
        assert!(
            ARCHIVE_CSP.contains("frame-src https://www.google.com"),
            "地図の埋め込みが枠として許されていない: {ARCHIVE_CSP}"
        );
        assert!(!ARCHIVE_CSP.contains("frame-src 'none'"), "{ARCHIVE_CSP}");
        assert!(!ARCHIVE_CSP.contains("frame-src *"), "{ARCHIVE_CSP}");
        // 枠の中の頁は自前の script を実行しない（魚拓の頁側の禁止は保つ）。
        assert!(ARCHIVE_CSP.contains("script-src 'none'"), "{ARCHIVE_CSP}");
    }
}
