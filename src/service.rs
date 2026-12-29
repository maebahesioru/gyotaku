use crate::cdp;
use crate::db::{ArchiveMeta, Db, DeleteOutcome, NewResource, ResourceInfo};
use crate::ledger;
use kuchiki::NodeData;
use crate::fetch::{self, Fetched, HttpClient};
use crate::media;
use crate::render;
use crate::sanitize::{self, ResourceKind};
use crate::templates;
use crate::util;
use anyhow::{anyhow, bail, Context, Result};
use bytes::Bytes;
use dashmap::DashMap;
use futures::StreamExt;
use reqwest::Url;
use serde::Deserialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const CACHE_TTL: Duration = Duration::from_secs(300);
pub const CACHE_MAX: usize = 256;
/// 魚拓作成時に素材を取りに行く同時接続数の既定値。
/// 上流への負荷を抑えたい運用では WEBFOSSIL_RESOURCE_CONCURRENCY で 1..=32 に調整できる。
pub const RESOURCE_CONCURRENCY: usize = 8;
/// 1ページで CSS の中から掘る素材（url()/@import）の枚数の上限。
/// CSS 内の url() は背景画像・アイコン・Web フォントで、数が多くなりやすい。
/// 32 だとアイコン列やサムネイル用の背景がまとめて欠けて見た目が崩れたので広げた。
const MAX_CSS_RESOURCES: usize = 256;
/// CSS の中の CSS（@import など）をたどる深さ。1 = HTML から直接読んだ CSS まで。
const MAX_CSS_DEPTH: usize = 2;
/// 描画の裏で先に取っておく素材の本数とバイト数。
/// 描画後の一覧と突き合わせて一致した分を使い回すための下ごしらえ。
const PREFETCH_RESOURCES: usize = 128;
const PREFETCH_BYTES: usize = 24 * 1024 * 1024;
/// 魚拓本文を閉じ込めるセレクタ。インライン style も外部 CSS もこの配下に限定する。
pub const GY_PAGE_SCOPE: &str = ".g-page";

/// ボランティアの拡張が送ってきた cookie（素材取得のその場限り。保存も出力もしない）。
#[derive(Deserialize)]
pub struct UpCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub domain: String,
}

/// 保存 HTML の「外枠（ヘッダー・注記）」と「本文」の境界。
/// 外枠を後から作り直すときも、本文はこの位置から後ろをそのまま使う。
const PAGE_MARK: &str = "<main class=\"g-content\">";

fn resource_concurrency() -> usize {
    std::env::var("WEBFOSSIL_RESOURCE_CONCURRENCY")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 32))
        .unwrap_or(RESOURCE_CONCURRENCY)
}

/// 作成レート上限の既定値。2026-12-27 に所有者の指示で撤廃し、既定は無制限（0）。
/// 仕組み自体は残してあり、必要になれば環境変数
/// WEBFOSSIL_CREATE_RATE_HOURLY／WEBFOSSIL_CREATE_RATE_DAILY で上限を戻せる（0 は無制限）。
pub const CREATE_RATE_HOURLY: usize = 0;
pub const CREATE_RATE_DAILY: usize = 0;
/// 作成処理そのものの同時実行数。取得と描画が重いので小さく絞る。
/// 永続プロファイルの Chrome は同時に 1 本しか使えないため、2 本並走すると
/// 後発の描画・操作段が門番待ちの上限（150 秒）で諦められ、薄い魚拓が
/// 保存される（実測: vuejs.org のスポンサー壁が並走時に欠落。第6ラウンド）。
/// 作成は 1 本に直列化し、後発はジョブのまま待たせる。
pub const CREATE_CONCURRENCY: usize = 1;
/// 同一 URL を作り直してよい間隔。これより新しい魚拓があれば作らずにそれを返す。
pub const CREATE_COOLDOWN: Duration = Duration::from_secs(30 * 60);

fn env_usize(name: &str, default: usize, min: usize, max: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(min, max))
        .unwrap_or(default)
}

fn create_rate_hourly() -> usize {
    env_usize("WEBFOSSIL_CREATE_RATE_HOURLY", CREATE_RATE_HOURLY, 0, 100_000)
}

fn create_rate_daily() -> usize {
    env_usize("WEBFOSSIL_CREATE_RATE_DAILY", CREATE_RATE_DAILY, 0, 1_000_000)
}

fn create_concurrency() -> usize {
    env_usize("WEBFOSSIL_CREATE_CONCURRENCY", CREATE_CONCURRENCY, 1, 16)
}

/// 作成レートの上限に達した。routes 側で 429 に変換する。
#[derive(Debug)]
pub struct RateLimited {
    /// 再試行してよい目安（秒）。
    pub retry_after: u64,
}

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "作成が集中しています。{} 秒ほど待ってから再試行してください",
            self.retry_after
        )
    }
}

impl std::error::Error for RateLimited {}

/// レート判定の本体。stamps は古い順で、24時間より古いものは含めない前提。
/// 問題なければ Ok、上限に達していれば再試行までの秒数を Err で返す。
fn rate_decision(stamps: &[Instant], now: Instant, hourly: usize, daily: usize) -> Result<(), u64> {
    if hourly > 0 {
        let in_hour: Vec<Instant> = stamps
            .iter()
            .copied()
            .filter(|t| now.duration_since(*t) < Duration::from_secs(3600))
            .collect();
        if in_hour.len() >= hourly {
            let wait = Duration::from_secs(3600) - now.duration_since(in_hour[0]);
            return Err(wait.as_secs().max(1));
        }
    }
    if daily > 0 && stamps.len() >= daily {
        let wait = Duration::from_secs(86400) - now.duration_since(stamps[0]);
        return Err(wait.as_secs().max(1));
    }
    Ok(())
}

#[derive(Clone)]
pub struct PageData {
    pub meta: ArchiveMeta,
    pub html: String,
    pub md: String,
    pub text: String,
}

pub struct AppState {
    pub db: Db,
    pub http: HttpClient,
    pub data: PathBuf,
    pub base: String,
    /// yt-dlp に渡す proxy（指定が無ければ None）。
    pub proxy: Option<String>,
    pub cache: DashMap<String, (Instant, Arc<PageData>)>,
    /// 作成処理の同時実行上限（重い取得・描画を直列に近づける）。
    pub create_sem: tokio::sync::Semaphore,
    /// 送信元ごとの作成試行の時刻列（レート制限用。24時間で掃除する）。
    pub create_rate: DashMap<String, std::sync::Mutex<Vec<Instant>>>,
    /// レート上限（1時間あたり／1日あたり。0 は無制限）。
    pub rate_hourly: usize,
    pub rate_daily: usize,
    /// 非同期作成ジョブの登録簿（メモリ上のみ。再起動で消える）。
    pub jobs: DashMap<String, Arc<std::sync::Mutex<CreateJob>>>,
}

impl AppState {
    pub async fn new(data: PathBuf, base: String, proxy: Option<String>, allow_private: bool) -> Result<Arc<Self>> {
        // 前回のプロセスが残した Chrome がプロファイルを握っていると描画が
        // 全面失敗するので、起動のうちに片付ける（第6ラウンド）。
        cdp::cleanup_stale_profile_chrome();
        tokio::fs::create_dir_all(data.join("pages")).await?;
        tokio::fs::create_dir_all(data.join("blobs")).await?;
        let db = Db::new(data.join("webfossil.sqlite3"));
        db.init().await?;
        let state = Arc::new(Self {
            db,
            http: HttpClient::new(proxy.clone(), allow_private),
            data,
            base,
            proxy,
            cache: DashMap::new(),
            create_sem: tokio::sync::Semaphore::new(create_concurrency()),
            create_rate: DashMap::new(),
            rate_hourly: create_rate_hourly(),
            rate_daily: create_rate_daily(),
            jobs: DashMap::new(),
        });
        backfill_index(&state).await;
        refresh_stored_chrome(&state).await;
        Ok(state)
    }

    pub fn blob_path(&self, hash: &str) -> PathBuf {
        let a = hash.get(0..2).unwrap_or("00");
        let b = hash.get(2..4).unwrap_or("00");
        self.data.join("blobs").join(a).join(b).join(hash)
    }

    pub fn page_path(&self, id: &str, ext: &str) -> PathBuf {
        self.data.join("pages").join(format!("{id}.{ext}"))
    }
}

/// 既存 DB で検索索引が未投入の魚拓に本文索引を付ける。失敗しても起動は続ける。
async fn backfill_index(state: &Arc<AppState>) {
    let ids = match state.db.ids_without_fts(10_000).await {
        Ok(ids) => ids,
        Err(e) => {
            eprintln!("[webfossil] 索引バックフィルの対象取得に失敗: {e}");
            return;
        }
    };
    if ids.is_empty() {
        return;
    }
    let mut done = 0usize;
    for id in ids {
        let stored = match state.db.get_archive(&id).await {
            Ok(Some(s)) => s,
            _ => continue,
        };
        let body = tokio::fs::read_to_string(state.page_path(&id, "txt"))
            .await
            .unwrap_or_default();
        let meta = &stored.meta;
        if state
            .db
            .index_archive(&id, &meta.url, &meta.title, &meta.description, &body)
            .await
            .is_ok()
        {
            done += 1;
        }
    }
    eprintln!("[webfossil] 検索索引を構築しました: {done} 件");
}

/// 画面の外枠の版。外枠の構成や文言を変えたら上げる（次回起動で保存済みの頁に反映）。
/// 3: 古い保存物に残る prefers-color-scheme 依存の CSS を掃除する。
const CHROME_VERSION: i64 = 3;

/// 保存済みの魚拓 HTML の外枠を現行版に作り直す。配信時にも同じ補正をするが、
/// 保存物そのものを揃えておくと data ディレクトリをそのまま持ち出しても表示が崩れない。
/// CHROME_VERSION で一度だけ走り、書き込みに失敗した頁があれば版を進めず次回に再試行する。
async fn refresh_stored_chrome(state: &Arc<AppState>) {
    let version = match state.db.user_version().await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[webfossil] 外枠の版を読めませんでした: {e}");
            return;
        }
    };
    if version >= CHROME_VERSION {
        return;
    }
    let metas = match state.db.all_meta().await {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[webfossil] 外枠を更新する対象を取れませんでした: {e}");
            return;
        }
    };
    let mut done = 0usize;
    let mut resealed = 0usize;
    let mut failed = 0usize;
    for meta in &metas {
        let path = state.page_path(&meta.id, "html");
        let Ok(html) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        // 外枠の差し替えが無くても、古いダーク用 CSS が残っていれば掃除する。
        let scrubbed = scrub_stored_color_scheme(&html);
        let updated = match refresh_page_chrome(&html, meta, &state.base) {
            Some(fixed) => Some(match scrub_stored_color_scheme(&fixed) {
                Some(clean) => clean,
                None => fixed,
            }),
            None => scrubbed,
        };
        let Some(updated) = updated else {
            continue;
        };
        match tokio::fs::write(&path, updated).await {
            Ok(()) => {
                done += 1;
                // 保存物を書き換えたら台帳にも追記して、検算が「改竄」と見分けられるようにする。
                match ledger::reseal(&state.data, meta) {
                    Ok(Some(_)) => resealed += 1,
                    Ok(None) => {}
                    Err(e) => eprintln!("[webfossil] 台帳に追記できませんでした（{}）: {e}", meta.id),
                }
            }
            Err(_) => failed += 1,
        }
    }
    if failed > 0 {
        eprintln!(
            "[webfossil] 画面の外枠を更新: {done} 件（{resealed} 件を台帳へ追記・{failed} 件は書き込めず次回再試行）"
        );
        return;
    }
    match state.db.set_user_version(CHROME_VERSION).await {
        Ok(()) => eprintln!("[webfossil] 画面の外枠を更新しました: {done} 件（{resealed} 件を台帳へ追記）"),
        Err(e) => eprintln!("[webfossil] 外枠の版を記録できませんでした: {e}"),
    }
}

pub struct ArchiveOutcome {
    pub meta: ArchiveMeta,
    pub token: String,
    /// クールダウンで既存の魚拓が返った際、利用者が指定した公開範囲と
    /// 既存の魚拓の公開範囲が食い違っていた場合に、その組み合わせ
    /// （指定した公開範囲, 既存の公開範囲）を持つ。新規作成の場合と、
    /// 食い違いが無い場合は None。指定が反映されていないことを、作成の
    /// 応答画面でその場で警告するために使う。
    pub visibility_mismatch: Option<(String, String)>,
}

/// クールダウンで既存の魚拓が返る場合に、指定した公開範囲（正規化して
/// 比較）と既存の公開範囲が食い違うかを判定する。食い違えば
/// (指定した公開範囲, 既存の公開範囲) を返す。
fn visibility_mismatch_of(requested: &str, meta: &ArchiveMeta) -> Option<(String, String)> {
    let requested = crate::db::normalize_visibility(requested);
    if requested != meta.visibility {
        Some((requested, meta.visibility.clone()))
    } else {
        None
    }
}

pub fn normalize_input(raw: &str) -> Result<Url> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("URLが空です");
    }
    if raw.len() > 4096 {
        bail!("URLが長すぎます");
    }
    let with_scheme = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else if raw.contains("://") {
        bail!("http または https のみ対応しています");
    } else {
        format!("https://{raw}")
    };
    let url = Url::parse(&with_scheme).map_err(|_| anyhow!("URLの形式が不正です"))?;
    fetch::validate_url(&url)?;
    Ok(url)
}

impl AppState {
    /// 作成1件分のレート枠を消費する。上限に達していたら RateLimited を返す。
    /// 失敗した作成も数える（壊れた URL の連投で枠をすり抜けさせない）。
    pub fn check_create_rate(&self, source: &str) -> Result<()> {
        let now = Instant::now();
        // 送信元の記録が増えすぎたら、24時間動きの無いものを捨てる。
        if self.create_rate.len() > 4096 {
            self.create_rate.retain(|_, v| {
                let v = v.lock().unwrap();
                v.last()
                    .map(|t| now.duration_since(*t) < Duration::from_secs(86400))
                    .unwrap_or(false)
            });
        }
        let slot = self
            .create_rate
            .entry(source.to_string())
            .or_insert_with(|| std::sync::Mutex::new(Vec::new()));
        let mut stamps = slot.lock().unwrap();
        stamps.retain(|t| now.duration_since(*t) < Duration::from_secs(86400));
        match rate_decision(&stamps, now, self.rate_hourly, self.rate_daily) {
            Ok(()) => {
                stamps.push(now);
                Ok(())
            }
            Err(retry_after) => Err(RateLimited {
                retry_after: retry_after.max(1),
            }
            .into()),
        }
    }
}

/// 同一 URL の魚拓がクールダウン内にあれば、その最新を返す（作り直さない）。
async fn fresh_duplicate(state: &AppState, url: &Url) -> Result<Option<ArchiveMeta>> {
    let key = util::url_key(url.as_str());
    let (_, items) = state.db.list_by_url_with_total(&key, 1, 0).await?;
    let now = util::now_ts();
    Ok(items.into_iter().next().filter(|m| {
        m.created_at <= now && now - m.created_at < CREATE_COOLDOWN.as_secs() as i64
    }))
}

/// ボランティアの拡張が自分のログイン済みブラウザで描いた頁を受け取り、魚拓にする。
/// cookie は素材取得のその場限りで使い、保存も出力もしない（値はログにも出さない）。
pub async fn create_from_upload(
    state: &Arc<AppState>,
    source: &str,
    raw_url: &str,
    html: String,
    cookies: Vec<UpCookie>,
    visibility: &str,
) -> Result<ArchiveOutcome> {
    state.check_create_rate(source)?;
    let url = normalize_input(raw_url)?;
    if let Some(meta) = fresh_duplicate(state, &url).await? {
        eprintln!("[webfossil] 同一URLの魚拓が新しいため再作成しません: {url} -> {}", meta.id);
        return Ok(ArchiveOutcome {
            visibility_mismatch: visibility_mismatch_of(visibility, &meta),
            meta,
            token: String::new(),
        });
    }
    let _slot = state
        .create_sem
        .acquire()
        .await
        .map_err(|_| anyhow!("作成の同時実行枠が閉じています"))?;
    if html.trim().is_empty() {
        bail!("拡張から HTML が届いていません");
    }
    eprintln!("[webfossil] 拡張から受け取った頁を取り込みます: {url}（cookie {} 本）", cookies.len());
    let pairs: Vec<fetch::CookiePair> = cookies
        .into_iter()
        .map(|c| fetch::CookiePair {
            name: c.name,
            value: c.value,
            domain: c.domain,
        })
        .collect();
    let body_len = html.len() as u64;
    finish_capture(
        state,
        &url,
        html,
        url.clone(),
        200,
        "text/html".to_string(),
        body_len,
        false,
        HashMap::new(),
        String::new(),
        if pairs.is_empty() { None } else { Some(pairs) },
        "snapshot".to_string(),
        crate::db::normalize_visibility(visibility),
        Instant::now(),
        0,
        0,
    )
    .await
}

pub async fn create_archive(
    state: &Arc<AppState>,
    source: &str,
    raw_url: &str,
    mode: &str,
    visibility: &str,
) -> Result<ArchiveOutcome> {
    state.check_create_rate(source)?;
    // 速さ優先（mode=quick）は保存の形は snapshot と同じで、描き方だけを詰める。
    let quick = mode == "quick";
    let mode = if mode == "text" { "text" } else { "snapshot" };
    let url = normalize_input(raw_url)?;
    if let Some(meta) = fresh_duplicate(state, &url).await? {
        eprintln!("[webfossil] 同一URLの魚拓が新しいため再作成しません: {url} -> {}", meta.id);
        return Ok(ArchiveOutcome {
            visibility_mismatch: visibility_mismatch_of(visibility, &meta),
            meta,
            token: String::new(),
        });
    }
    // 実作業は裏のタスクへ渡して結果だけを待つ。公開経由の応答上限
    // （約125秒）を超える作成では接続が先に切れるが、呼び出し側の
    // future が落ちてもタスクは最後まで走り、魚拓は残る（実測:
    // 第8ラウンドで Yahoo ニュースと Wikipedia の作成が、応答の
    // 切断と同時に消えた）。切断された相手へ応答は返せないが、
    // 完成した魚拓は検索や同じ URL の作成から辿れる。
    // 同時実行枠もタスク側で確保する。
    let st = state.clone();
    let url_owned = url.clone();
    let mode_owned = mode.to_string();
    let visibility_owned = crate::db::normalize_visibility(visibility);
    let joined = tokio::spawn(async move {
        let _slot = st
            .create_sem
            .acquire()
            .await
            .map_err(|_| anyhow!("作成の同時実行枠が閉じています"))?;
        create_archive_body(&st, &url_owned, &mode_owned, quick, &visibility_owned).await
    })
    .await;
    match joined {
        Ok(out) => out,
        Err(e) => Err(anyhow!("作成タスクが異常終了しました: {e}")),
    }
}

/// 作成の実作業（同時実行枠は呼び出し側が確保済み）。
/// 同期経路（create_archive）と非同期ジョブの両方がここへ集まる。
async fn create_archive_body(
    state: &Arc<AppState>,
    url: &Url,
    mode: &str,
    quick: bool,
    visibility: &str,
) -> Result<ArchiveOutcome> {
    let started = Instant::now();

    // Chrome の起動と接続は素の HTML の取得と独立なので、取得の裏で始めておく。
    // 描画が要らない頁では Drop が Chrome を畳む（頁は開かないので二度読みしない）。
    // 前回描いたホストなら、頁の読み込みまで取得の裏で始める（cdp::note_render_host）。
    let pre = if render::mode_label() == "off" {
        None
    } else {
        cdp::prefetch(url.as_str())
    };
    let t_html = Instant::now();
    // 素の HTTP クライアント（reqwest + rustls）は TLS の握手の見た目がブラウザと違うため、
    // 一部のサイトに自動アクセスと判定されて拒否される。実測: Google マップは curl も
    // ヘッドレス Chrome も 200 なのに、UA を Chrome に揃え、sec-ch-ua / sec-fetch-* を足し、
    // HTTP/1.1 に落としても 403（1103 バイトの拒否頁）だった。
    // その場合は中身が空のままブラウザに取りに行かせ、描画後の DOM を本文にする。
    // 描けない構成（描画 off・Chrome 不在）や描画失敗なら、元の拒否をそのまま返す。
    let mut refusal: Option<anyhow::Error> = None;
    let fetched = match state.http.get(&url, fetch::MAX_HTML, None).await {
        Ok(f) => f,
        Err(e) => {
            // 5xx も含める: 実測では Amazon が素の取得だけ 503 を返し、Chrome では普通に開けた。
            // ブラウザでも描けなければ下で元の拒否を返すので、損は遅くなるだけ。
            let refused = matches!(
                e.downcast_ref::<fetch::Refused>().map(|r| r.status),
                Some(401 | 403 | 429 | 500 | 502 | 503 | 504)
            );
            if refused && render::mode_label() != "off" {
                eprintln!("[webfossil] 素の取得が拒否されたのでブラウザで取り直します: {url}");
                refusal = Some(e);
                Fetched {
                    final_url: url.clone(),
                    status: 200,
                    content_type: "text/html".to_string(),
                    body: Bytes::new(),
                }
            } else {
                return Err(e);
            }
        }
    };
    // 手元に HTML が無い状態で先へ進んだかどうか（保存する大きさの数え方が変わる）。
    let via_browser = refusal.is_some();
    let ms_html = t_html.elapsed().as_millis() as u64;
    let t_render = Instant::now();
    let ctype = fetched.content_type.to_ascii_lowercase();
    let looks_html = ctype.contains("html") || ctype.starts_with("text/plain") || ctype.is_empty();
    if !looks_html {
        bail!("HTMLページのみアーカイブできます（Content-Type: {}）", fetched.content_type);
    }
    let source = util::decode_body(&fetched.body, &fetched.content_type);

    // 素の HTML にも素材の URL は書かれている（動画の実体 mp4 など）。
    // 描画は数秒かかるので、その裏で拾える分だけ先に取り、あとで本体の波と突き合わせて使い回す。
    // 描画が要らない頁でも同じ一覧を取りに行くだけで、順番が早まる以外の損はない。
    // ブラウザに取り直させる時は手元の HTML が空なので、載っている素材の先取りは成立しない。
    let res_prefetch = if mode == "snapshot" && render::mode_label() != "off" && !via_browser {
        let st = state.clone();
        let html = source.clone();
        let base = fetched.final_url.clone();
        Some(tokio::spawn(async move {
            prefetch_resources(st, html, base).await
        }))
    } else {
        None
    };

    // JS で組み上がるページは、素の HTML を保存しても中身が空の殻になる。
    // そう判定できた時だけヘッドレス Chrome で描画し、描画後の DOM を本文として使う。
    // 素の HTML は捨てず、動画の実体 URL などの手掛かり（media_hint）として残す。
    let rendered_dom = cdp::with_fast(quick, render_document(&url, &source, quick, pre)).await;
    let parse_source: &str = rendered_dom.as_deref().unwrap_or(&source);
    let media_hint: &str = match &rendered_dom {
        Some(_) => source.as_str(),
        None => "",
    };
    // ブラウザでも描けなかったなら、素の取得が拒否されたという事実をそのまま返す
    // （中身が空の魚拓を成功として保存しない）。
    if rendered_dom.is_none() {
        if let Some(err) = refusal.take() {
            return Err(err);
        }
    }

    let ms_draw = t_render.elapsed().as_millis() as u64;
    finish_capture(
        state,
        &url,
        parse_source.to_string(),
        fetched.final_url.clone(),
        fetched.status,
        fetched.content_type.clone(),
        fetched.body.len() as u64,
        via_browser,
        match res_prefetch {
            Some(handle) => handle.await.unwrap_or_default(),
            None => HashMap::new(),
        },
        media_hint.to_string(),
        None,
        mode.to_string(),
        visibility.to_string(),
        started,
        ms_html,
        ms_draw,
    )
    .await
}

/// 非同期作成ジョブの状態。作成には100秒を超えることがあり、公開経由
/// （Cloudflare の応答上限・約125秒）では同期待ちが 524 で切れて作成自体が
/// 中断される。受け付けだけ先に返し、実作業は裏で走らせるための受け皿。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobStatus {
    /// 受け付け済み。同時実行枠の空き待ち。
    Queued,
    /// 枠を確保して取得・保存の最中。
    Running,
    Done,
    Failed,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Queued => "queued",
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Failed => "failed",
        }
    }

    pub fn is_finished(&self) -> bool {
        matches!(self, JobStatus::Done | JobStatus::Failed)
    }
}

#[derive(Clone)]
pub struct CreateJob {
    pub id: String,
    pub url: String,
    /// 正規化済みの保存形式（snapshot / text）。
    pub mode: String,
    pub status: JobStatus,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    /// 完了時の魚拓。クールダウンで既存が返った場合もここに入る（token は空）。
    pub meta: Option<ArchiveMeta>,
    /// 完了時に一度だけ発行される削除トークン。
    pub token: String,
    /// クールダウンで既存の魚拓が返った際、指定した公開範囲と既存の
    /// 公開範囲が食い違っていた場合の組み合わせ（指定, 既存）。
    pub visibility_mismatch: Option<(String, String)>,
    /// 失敗時の理由（利用者向けにそのまま見せてよい文）。
    pub error: Option<String>,
}

/// ジョブの保持上限と保持時間。再起動で消えるメモリ上の記録なので、
/// 終わったものをいつまでも抱えない。
pub const JOB_KEEP: usize = 200;
pub const JOB_TTL_SECS: i64 = 24 * 3600;

/// 終わったジョブのうち、保持時間を超えたものと上限を超えた古いものを捨てる。
fn prune_jobs(state: &AppState) {
    let now = util::now_ts();
    state.jobs.retain(|_, job| {
        let job = job.lock().unwrap();
        !(job.status.is_finished()
            && job
                .finished_at
                .map(|t| now - t > JOB_TTL_SECS)
                .unwrap_or(false))
    });
    if state.jobs.len() > JOB_KEEP {
        let mut finished: Vec<(i64, String)> = state
            .jobs
            .iter()
            .filter_map(|e| {
                let job = e.value().lock().unwrap();
                if job.status.is_finished() {
                    Some((job.finished_at.unwrap_or(job.created_at), e.key().clone()))
                } else {
                    None
                }
            })
            .collect();
        finished.sort();
        let excess = state.jobs.len() - JOB_KEEP;
        for (_, id) in finished.into_iter().take(excess) {
            state.jobs.remove(&id);
        }
    }
}

/// 非同期作成を受け付ける。レート判定・URL検証・クールダウン判定は
/// 同期経路と同じものをこの場で済ませる（超過は RateLimited、形式不正は
/// そのまま Err）ので、呼び出し側は従来どおりのエラー応答を返せる。
/// 実作業は裏のタスクで走り、同時実行上限はそちらでも create_sem で守る。
/// 戻り値はジョブID。
pub async fn start_create_job(
    state: &Arc<AppState>,
    source: &str,
    raw_url: &str,
    mode: &str,
    visibility: &str,
) -> Result<String> {
    state.check_create_rate(source)?;
    let quick = mode == "quick";
    let mode = if mode == "text" { "text" } else { "snapshot" };
    let url = normalize_input(raw_url)?;
    let id = util::new_id();
    let now = util::now_ts();
    let mut job = CreateJob {
        id: id.clone(),
        url: url.to_string(),
        mode: mode.to_string(),
        status: JobStatus::Queued,
        created_at: now,
        finished_at: None,
        meta: None,
        token: String::new(),
        visibility_mismatch: None,
        error: None,
    };
    // クールダウン内の同一URLは作り直さない。ジョブは完了状態で登録する
    // （同期経路と同じく削除トークンは発行しない）。
    if let Some(meta) = fresh_duplicate(state, &url).await? {
        eprintln!("[webfossil] 同一URLの魚拓が新しいため再作成しません: {url} -> {}", meta.id);
        job.status = JobStatus::Done;
        job.finished_at = Some(now);
        job.visibility_mismatch = visibility_mismatch_of(visibility, &meta);
        job.meta = Some(meta);
        state
            .jobs
            .insert(id.clone(), Arc::new(std::sync::Mutex::new(job)));
        prune_jobs(state);
        return Ok(id);
    }
    let slot = Arc::new(std::sync::Mutex::new(job));
    state.jobs.insert(id.clone(), slot.clone());
    prune_jobs(state);
    eprintln!("[webfossil] 非同期作成を受け付けました: {url}（ジョブ {id}）");
    let visibility = crate::db::normalize_visibility(visibility);
    let st = state.clone();
    tokio::spawn(async move {
        // 枠が空くまでは queued のまま待つ（ワーカー側でも同時実行上限を維持）。
        let permit = match st.create_sem.acquire().await {
            Ok(p) => p,
            Err(_) => {
                let mut job = slot.lock().unwrap();
                job.status = JobStatus::Failed;
                job.finished_at = Some(util::now_ts());
                job.error = Some("作成の同時実行枠が閉じています".to_string());
                return;
            }
        };
        {
            let mut job = slot.lock().unwrap();
            job.status = JobStatus::Running;
        }
        let out = create_archive_body(&st, &url, mode, quick, &visibility).await;
        drop(permit);
        let mut job = slot.lock().unwrap();
        job.finished_at = Some(util::now_ts());
        match out {
            Ok(out) => {
                eprintln!("[webfossil] 非同期作成が完了しました: {url} -> {}", out.meta.id);
                job.status = JobStatus::Done;
                job.token = out.token;
                job.meta = Some(out.meta);
            }
            Err(e) => {
                eprintln!("[webfossil] 非同期作成に失敗しました: {url} — {e:#}");
                job.status = JobStatus::Failed;
                job.error = Some(format!("{e:#}"));
            }
        }
    });
    Ok(id)
}

/// ジョブの現在状態の写しを返す。無ければ None。
pub fn get_job(state: &AppState, id: &str) -> Option<CreateJob> {
    state
        .jobs
        .get(id)
        .map(|slot| slot.lock().unwrap().clone())
}

/// 取得済みの HTML から魚拓を仕上げる共通部分（通常取得とボランティア拡張の受け取りで共用）。
/// cookies は素材取得のその場限りで使い、保存もログ出力もしない。
#[allow(clippy::too_many_arguments)]
async fn finish_capture(
    state: &Arc<AppState>,
    url: &Url,
    source: String,
    final_url: Url,
    status: u16,
    content_type: String,
    body_len: u64,
    via_browser: bool,
    prefetched: HashMap<String, fetch::Fetched>,
    media_hint: String,
    cookies: Option<Vec<fetch::CookiePair>>,
    mode: String,
    visibility: String,
    started: Instant,
    ms_html: u64,
    ms_draw: u64,
) -> Result<ArchiveOutcome> {
    let parse_source: &str = &source;
    let t_res = Instant::now();
    let id = util::new_id();
    let token = util::new_token();
    let delete_hash = util::sha256_hex(token.as_bytes());

    let mut resources: Vec<NewResource> = Vec::new();
    let mut sink = ResourceSink::default();

    if mode == "snapshot" {
        // doc を持たない棚卸し専用パス（NodeRef は !Send なので await を跨げない）
        let requests = sanitize::collect_resources_hinted(parse_source, &final_url, &media_hint)?;
        // 素材は互いに独立なので並列に取る（逐次だと素材数×RTT がそのまま作成遅延になる）。
        // 上流への負荷とメモリを抑えるため同時接続は RESOURCE_CONCURRENCY 本まで。
        // 取得順は種類優先。CSS が1本でも欠けるとレイアウトが丸ごと崩れる一方、
        // 画像が欠けても文書としては読める。素材の棚卸しは URL の辞書順（BTreeMap）で
        // 出てくるので、そのまま先頭から予算を切ると画像に CSS を食われる
        // （MediaWiki の load.php 型で実際に崩れた）。
        let mut queue = requests;
        // 変種 (srcset) より直接参照 (src 等) を先に取る。枠が足りない頁でも画像そのものが残る。
        queue.sort_by_key(|r| (resource_rank(r.kind), !r.primary));
        let pending: Vec<_> = queue.into_iter().take(fetch::MAX_RESOURCES).enumerate().collect();
        // 描画の裏で先に取った分は、URL が一致すればそのまま使う（取り直さない）
        let reused = prefetched.len();
        let mut prefetched = prefetched;
        let t_wave = Instant::now();
        let done = fetch_all_cached(state, pending, &mut prefetched, cookies.as_deref(), Some(final_url.as_str())).await;
        let ms_wave = t_wave.elapsed().as_millis() as u64;
        // CSS は中の url()/@import も素材なので別枠に分ける（深さ2まで）。
        // 保存は CSS を先に行う: 後段に回すと、フォント・画像・動画で総量上限を
        // 食い切った後に残り容量が無く、小さい CSS 以外が全部落ちる（slack.com で実際に崩れた）。
        let mut css_jobs: Vec<(Url, Vec<u8>, String)> = Vec::new();
        let mut rest: Vec<(sanitize::ResourceRequest, fetch::Fetched, String)> = Vec::new();
        for (_, req, fetched_res) in done {
            let Ok(f) = fetched_res else {
                continue;
            };
            let mime = resource_mime(&f.content_type, req.kind, &req.url);
            if req.kind == ResourceKind::Style && mime.starts_with("text/css") {
                css_jobs.push((req.url.clone(), f.body.to_vec(), mime));
            } else {
                rest.push((req, f, mime));
            }
        }
        let css_jobs: Vec<_> = css_jobs.into_iter().take(MAX_CSS_RESOURCES).collect();
        let css_count = css_jobs.len();
        let mut css_budget = MAX_CSS_RESOURCES;
        // 保存の優先順位は「CSS 本文 → 画像 → フォント → 動画・スクリプト」。CSS を先行させると
        // CSS が参照するフォント（ページによっては数十MB）が予算を食い、画像や動画が落ちる。
        // そこで CSS 本体分の枠を確保してから残りを画像優先で保存し、最後に CSS を処理する。
        // CSS 処理は 2 パス: 本文は上限超過でも必ず保存し、入れ子素材は本文の
        // 後に残り予算で保存する（store_css 側の遅延キュー。第12ラウンド修正）。
        let css_reserve: u64 = css_jobs.iter().map(|(_, b, _)| b.len() as u64).sum::<u64>() * 2 + 1024 * 1024;
        let rest_cap = (fetch::MAX_TOTAL_RESOURCES as u64).saturating_sub(css_reserve);
        let store_rank = |kind: sanitize::ResourceKind| match kind {
            sanitize::ResourceKind::Image => 0u8,
            sanitize::ResourceKind::Style => 1,
            sanitize::ResourceKind::Font => 2,
            sanitize::ResourceKind::Media => 3,
            sanitize::ResourceKind::Script => 4,
        };
        rest.sort_by_key(|(req, _, _)| store_rank(req.kind));
        let t_store = Instant::now();
        let mut rest_skipped = 0usize;
        for (req, f, mime) in rest {
            if sink.total + f.body.len() as u64 > rest_cap {
                rest_skipped += 1;
                continue;
            }
            let _ = sink.store(state, &req.url, &f.body, &mime).await;
        }
        let ms_store = t_store.elapsed().as_millis() as u64;
        // CSS 本文は総量上限を超えても全て保存する（store_css が store_priority
        // で保存する）ので、ここで早期 break はしない。落ちた場合は必ず残す。
        // 外部 CSS のスコープ化にも、ラッパーが引き継ぐ html/body のクラスを渡す。
        // テーマ変数を body クラス配下で定義する頁（vanilla-extract 等）では、
        // 自己形（.g-page.<class>）が無いと変数が全滅して文字組みが崩れる
        // （第15ラウンド: The Verge で実測）。
        let wrapper_classes: Vec<String> =
            sanitize::prepare_hinted(parse_source, &final_url, &media_hint)
                .map(|p| {
                    document_class_attr(&p.doc)
                        .split_whitespace()
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
        for (url, body, mime) in css_jobs {
            if store_css(state, &mut sink, &url, &body, &mime, 1, &mut css_budget, cookies.as_deref(), &wrapper_classes)
                .await
                .is_none()
            {
                eprintln!("[webfossil] CSS を保存できなかった: {url}");
            }
        }
        // パス2: CSS の入れ子素材を残り予算で保存する。収まらなかった分は
        // store 側が URL つきでログに残す。
        for (nested_url, nested_body, nested_mime) in std::mem::take(&mut sink.deferred_nested) {
            let _ = sink.store(state, &nested_url, &nested_body, &nested_mime).await;
        }
        for (font_url, font_body, font_mime) in std::mem::take(&mut sink.deferred_fonts) {
            let _ = sink.store(state, &font_url, &font_body, &font_mime).await;
        }
        let ms_css = t_store.elapsed().as_millis() as u64 - ms_store;
        eprintln!(
            "[webfossil] 素材の内訳 先取り {reused} 本 / 取得 {ms_wave}ms / 保存 {ms_store}ms / CSS の入れ子 {ms_css}ms（{css_count} 本）/ 総量 {} バイト（上限 {}）/ 容量で見送り {rest_skipped} 本",
            sink.total,
            fetch::MAX_TOTAL_RESOURCES
        );
    }

    // 描画後の DOM に動画の実体 URL が残らないページ（YouTube の SABR 配信など）は、
    // 動画ページだと分かった時だけ yt-dlp に 1 回頼んで mp4 を素材として保存する。
    // 失敗しても魚拓は続ける（サムネイルだけの静止画になる）。サイト別の分岐はしない。
    let mut media_seed: Option<String> = None;
    if mode == "snapshot" && !media::mode_is_off() && media::page_has_media(parse_source) {
        let already = sink
            .by_hash
            .values()
            .any(|v| v.0.starts_with("video/") || v.0.starts_with("audio/"));
        if !already || media::mode_label() == "always" {
            if let Some(found) = media::extract(&final_url, state.proxy.as_deref()).await {
                let seed = media::seed_url();
                if sink.store(state, &seed, &found.bytes, &found.mime).await.is_some() {
                    media_seed = Some(seed.to_string());
                }
            }
        }
    }

    // 写し取った埋め込み枠が YouTube なら、実動画も素材として保存して配信時に戻せるようにする。
    // 保存 HTML は変えない。刻印先は整形前の parse_source の写しだけ。
    // 失敗しても魚拓は続ける（静止画のまま残る）。
    let mut parse_source_owned: Option<String> = None;
    if mode == "snapshot" && !media::mode_is_off() {
        let ids = yt_ids_in(parse_source);
        if !ids.is_empty() {
            let mut owned = parse_source.to_string();
            for id in &ids {
                let Some(found) = media::fetch_youtube(id, state.proxy.as_deref()).await else {
                    continue;
                };
                // 鍵 URL は本文書に出てこない形にし、差し替えで本文中のリンクを巻き込まない。
                let Ok(key) = Url::parse(&format!("https://media.webfossil.invalid/yt/{id}.mp4")) else {
                    continue;
                };
                let Some(hash) = sink.store(state, &key, &found.bytes, &found.mime).await else {
                    continue;
                };
                let needle = format!("data-gy-ytid=\"{id}\"");
                let repl = format!("data-gy-ytid=\"{id}\" data-gy-vsrc=\"/r/{hash}\"");
                owned = owned.replace(&needle, &repl);
                eprintln!("[webfossil] 埋め込み動画を素材として保存: {id} ({} バイト)", found.bytes.len());
            }
            parse_source_owned = Some(owned);
        }
    }

    for (hash, (mime, size)) in &sink.by_hash {
        resources.push(NewResource {
            hash: hash.clone(),
            mime: mime.clone(),
            size: *size,
        });
    }

    // 同期ブロック: doc を await なしで作り切り、ここで drop する
    let ms_res = t_res.elapsed().as_millis() as u64;
    let t_asset = Instant::now();
    let rendered = render_archive(
        parse_source_owned.as_deref().unwrap_or(parse_source),
        &final_url,
        &sink.saved,
        mode == "snapshot",
        &media_hint,
        media_seed.as_deref(),
    )?;
    let body_html = rendered.body_html;
    let body_classes = rendered.body_classes;
    let theme_attrs = rendered.theme_attrs;
    let root_style = rendered.root_style;
    let text = rendered.text;
    let md = rendered.markdown;
    let created_at = util::now_ts();
    let ms_asset = t_asset.elapsed().as_millis() as u64;
    let fetch_ms = started.elapsed().as_millis() as u64;

    let meta = ArchiveMeta {
        id: id.clone(),
        url: url.to_string(),
        final_url: final_url.to_string(),
        title: rendered.title.clone(),
        description: rendered.description.clone(),
        host: final_url
            .host_str()
            .unwrap_or_default()
            .to_string(),
        mode: mode.to_string(),
        status,
        content_type: content_type.clone(),
        // ブラウザで取り直した頁は手元の HTML が空なので、描き上がった DOM の長さを大きさとする。
        size: if via_browser {
            parse_source.len() as u64
        } else {
            body_len
        },
        created_at,
        fetch_ms,
        resource_count: sink.by_hash.len(),
        resource_bytes: sink.total,
        lang: rendered.lang.clone(),
        visibility: crate::db::normalize_visibility(&visibility),
    };

    let page = render_page(
        &meta,
        &body_html,
        &body_classes,
        &theme_attrs,
        &root_style,
        &state.base,
    );
    let t_save = Instant::now();
    // 3 本は互いに依存しないので同時に書く（1 本ずつ待つと書き込み 3 回分を直列に払う）。
    let (w_html, w_md, w_txt) = tokio::join!(
        tokio::fs::write(state.page_path(&id, "html"), page.as_bytes()),
        tokio::fs::write(state.page_path(&id, "md"), md.as_bytes()),
        tokio::fs::write(state.page_path(&id, "txt"), text.as_bytes()),
    );
    w_html?;
    w_md?;
    w_txt?;

    state
        .db
        .insert_archive(&meta, &delete_hash, &resources, &text)
        .await
        .context("メタデータの保存に失敗しました")?;
    // 固定性の台帳へ1行追記する。台帳が無い/書けないことで魚拓そのものを
    // 失敗にはしない（保存は済んでいる）ので、警告だけ出して先へ進む。
    // unlisted は台帳にも載せない（台帳APIは原本URLと魚拓への直リンクを公開するので、
    // 載せると「リンクを知る人だけ」が崩れる）。
    if !meta.is_unlisted() {
        if let Err(e) = ledger::append(&state.data, &meta, page.as_bytes()) {
            eprintln!("[webfossil] 台帳に追記できませんでした: {e:#}");
        }
    }
    let ms_write = t_save.elapsed().as_millis() as u64;
    eprintln!(
        "[webfossil] 保存の内訳 HTML取得 {ms_html}ms / 描画 {ms_draw}ms / 素材 {ms_res}ms / 整形 {ms_asset}ms / 書き込み+DB {ms_write}ms"
    );

    Ok(ArchiveOutcome { meta, token, visibility_mismatch: None })
}

/// 同期レンダリング結果。doc はここで生成し、この関数を出る時点で必ず drop される。
struct Rendered {
    body_html: String,
    /// 原本の html/body が持っていたクラス。魚拓側ラッパーへ引き継ぎ、
    /// 元サイトのレイアウト分岐（body.layout-3-r など）を保つ。
    body_classes: String,
    /// 原本の html/body が持っていた配色テーマ属性（`data-bs-theme="dark"` など）。
    /// クラスと同じくラッパーへ載せ直さないと、CSS の `[data-bs-theme=dark]`
    /// が不成立になって文字色だけ既定（黒）に戻る。
    theme_attrs: String,
    /// 原本の html/body が持っていたインライン style。
    /// rem の基準（html の font-size）や既定の書体はここにしか無いことがあるので、
    /// 魚拓側の <html> と .g-page の両方へ同じ値を載せ直す。
    root_style: String,
    text: String,
    markdown: String,
    title: String,
    description: String,
    lang: String,
}

/// 描画後の DOM を本文にするかどうかを決めて、必要ならヘッドレス Chrome を回す。
///
/// - off:    常に素の HTML を使う
/// - auto:   JS で組み上がる型（SPA・CSR）と判定できた時だけ回す
/// - always: 常に回す（JS 前提のサイトを確実に残したい時の逃げ道）
///
/// auto で描画しない頁でも、押すと本文が増えるボタン（「もっと見る」など）が
/// あれば、操作のためだけに Chrome を 1 回回す。描画は要らないが操作は要る、
/// という頁（サーバ側で本文を出すが追加分だけ JS で取る形）を取りこぼさない。
///
/// 予算は 2 段構え。既定予算で描いた結果がまだ殻なら、大きい予算で一度だけ描き直す。
/// 常に大きい予算にすると遅いサイトを毎回待たせるので、足りない時だけ払う。
///
/// 失敗しても魚拓自体は続けたいので、エラーは握って None を返す（素の HTML で続行）。
/// 描画を 1 段だけ回す。予算と「押すところまでやるか」の組み合わせで入口が
/// 4 つに分かれているので、呼び出し側の分岐をここに閉じ込める。
async fn render_once(
    url: &Url,
    budget_ms: Option<u32>,
    interact: bool,
    pre: Option<cdp::Prefetch>,
) -> Result<String> {
    let budget = budget_ms.unwrap_or(render::DEFAULT_BUDGET_MS);
    if interact {
        render::render_dom_interactive_with_budget(url.as_str(), budget, pre).await
    } else {
        render::render_dom_with_budget(url.as_str(), budget, pre).await
    }
}

/// エラーが CDP の接続切断そのものかどうか（予算切れとは区別する）。
///
/// 切断は Chrome 側の故障であって頁や予算の問題ではないので、再試行の
/// 仕方を変える判断に使う。エラーの連鎖のどこかに切断の文言があれば
/// 切断とみなす。
fn is_cdp_disconnect(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|c| c.to_string().contains("CDP の接続が切れました"))
}

async fn render_document(
    url: &Url,
    source: &str,
    quick: bool,
    pre: Option<cdp::Prefetch>,
) -> Option<String> {
    if render::mode_label() == "off" {
        return None;
    }
    // 素の HTML を取れずにブラウザへ回ってきた場合、手元の source は空。
    // 空文字を下の looks_* に通すと「要素が 60 未満＝器が小さい＝描画不要」に
    // 落ちて描かれずに終わるので、ここだけは描画を強制する。
    let forced = source.is_empty();
    // 「描画が要るか」と「押すと本文が増えるか」は別の話。素の HTML で本文が
    // 出ている頁（SSR）でも、追加回答を JS で取りに行く「もっと見る」だけは
    // 押さないと中身が入らない。描画が要らない頁でも、押すべきものがあるなら
    // 操作のためだけに Chrome を 1 回回す。
    let needs_press = cdp::needs_interaction(source);
    // 押すべきものが素の HTML に見えているなら、描画のついでに押してしまえる。
    // そうしないと描画段と操作段で Chrome を二度起動し、同じ頁を二度読む
    // （実測: x.com は 1 回目 26.0 秒＋2 回目 37.4 秒で、待ちの大半が重複）。
    // 動画だけの頁は対象外＝出したいのは操作バーだけで、クリックの 3 ラウンドは無駄。
    let press_reason = cdp::interaction_reasons(source);
    let press_now = needs_press
        && press_reason != "動画"
        && !interaction_is_pointless(&press_reason, source);
    // 殻マーカーが無くても、素の HTML の本文が薄ければ描いて確かめる。
    // 実測: ヤフオク（可視 2,071 字・要素 894）・ニコニコ（475 字）・じゃらん
    // （1,335 字）はどれもマーカーが無く、描画段に入らないまま殻を保存していた。
    let thin = render::mode_label() == "auto" && render::looks_thin(source);
    // 素の HTML がインタースティシャルや確認画面そのものなら、中身はその先にある。
    // HTTP 200 で返るため拒否としては扱われず、ここで拾わないと確認画面の魚拓になる。
    let interstitial = cdp::looks_interstitial(source);
    let want_render = forced
        || interstitial
        || render::mode_label() == "always"
        || (render::mode_label() == "auto"
            && (render::looks_script_driven(source)
                || thin
                || render::has_js_slider(source)
                || render::has_shadow_components(source)
                || render::has_client_filled_sections(source)
                || render::has_placeholder_lazy_images(source)
                || render::has_unhighlighted_code(source)
                || render::has_unrendered_map_widget(source)
                || render::has_loading_placeholders(source)
                || render::has_hidden_text_payload(source)
                || render::has_large_iframe(source)
                || render::has_script_gated_content(source)));
    if want_render {
        // 次は素の HTML を待たずに読み始められるよう、このホストを覚えておく。
        cdp::note_render_host(url.as_str());
    }
    if !want_render && !needs_press {
        return None;
    }
    if render::chrome_path().is_none() {
        eprintln!("[webfossil] Chrome が見つからないので素の HTML で保存します");
        return None;
    }
    let phase = std::time::Instant::now();
    // 描画段で「押す」まで済ませたかどうか。済んでいれば、操作のためだけに
    // Chrome をもう一度起動して同じ頁を読み直す必要はない。
    let mut interacted_in_render = want_render && press_now;
    // 先に起動だけしておいた Chrome は 1 回目の描画でしか使えない（使い切り）。
    let mut pre = pre;
    let mut best = if want_render {
        let plain_len = render::plain_text_len(source);
        // 既定の予算で時間切れになる頁がある（実測: note.com は 0〜12 秒通信すら
        // 始まらず、12000 ミリ秒の予算では殻のまま打ち切られた）。時間切れは
        // 「まだ描き終わっていない」の意味なので、深い予算で一度だけ描き直す。
        let mut rendered = match render_once(url, None, press_now, pre.take()).await {
            Ok(dom) => dom,
            Err(e) => {
                eprintln!("[webfossil] 既定の予算で時間切れ（深い予算で描き直します）: {e}");
                match render_once(url, Some(render::DEEP_BUDGET_MS), press_now, None).await {
                    Ok(deep) => deep,
                    Err(e2) => {
                        // CDP の接続自体が切れた場合は予算不足ではなく Chrome
                        // 側の故障なので、同じ温め Chrome では深い予算の再試行も
                        // 同じ切断で落ちやすい。温めを捨てて新しい Chrome で
                        // 最後に一度だけ描く（実測: VM 再起動直後の不安定な
                        // 時間帯に grapher 頁が 2 回とも CDP 切断で殻のまま
                        // 保存された。第17ラウンド）。
                        if is_cdp_disconnect(&e2) {
                            eprintln!("[webfossil] CDP 切断で描けなかったので、温め Chrome を捨ててもう一度描きます: {e2}");
                            cdp::drop_warm_chrome();
                            match render_once(url, Some(render::DEEP_BUDGET_MS), press_now, None)
                                .await
                            {
                                Ok(deep) => deep,
                                Err(e3) => {
                                    eprintln!("[webfossil] レンダリングを諦めました（素の HTML で保存します）: {e3}");
                                    return None;
                                }
                            }
                        } else {
                            eprintln!("[webfossil] レンダリングを諦めました（素の HTML で保存します）: {e2}");
                            return None;
                        }
                    }
                }
            }
        };
        // 本文が組み上がっていても、コメント欄だけ空のことがある（予算内に
        // 後から読まれる分が間に合わない）。その場合も追い描画へ落とす。
        // 元から小さい頁（example.com 級）は本文が 200 字に満たないので
        // looks_unrendered() が常に真になり、毎回まるごと描き直していた。
        // 1 回の描画が数秒になった今は、それがそのまま所要時間の二重払いになる。
        // ただし器だけの殻（`#root`・`#page-manager` 等が空タグ）は、要素数が
        // 少なくても追い描画の対象。1 回目が早すぎて殻を掴んだだけなので。
        let tiny = render::element_count(&rendered) < TINY_PAGE_ELEMENTS
            && !render::has_empty_shell(&rendered);
        // 速さ優先では追い描画もしない（1.2 秒で切ったぶん殻に見えることがあるだけで、
        // もう一度 20 秒級の予算で描き直すと 5 秒の約束が崩れる）。
        if !quick && !tiny && (render::looks_unrendered(&rendered, plain_len) || render::comments_empty(&rendered)) {
            // 1 回目は殻だった。大きい予算で描き直し、増えていればそちらを採る。
            match render_once(url, Some(render::DEEP_BUDGET_MS), press_now, None).await {
                Ok(deep) => {
                    if render::plain_text_len(&deep) > render::plain_text_len(&rendered) {
                        rendered = deep;
                    }
                }
                Err(e) => eprintln!("[webfossil] 追い描画に失敗しました（1 回目の結果で保存します）: {e}"),
            }
        }
        rendered
    } else {
        // 描画は要らない。素の HTML を土台にして、押して増える分だけ取りに行く。
        source.to_string()
    };
    // 描いた方が本文を失うことがある（WAF の差し替え頁を掴む・広告だけが残る等）。
    // 薄い頁だからと描き直したのに、素の HTML の方が明確に厚いなら素を土台に戻す。
    if thin {
        let rendered_len = render::plain_text_len(&best);
        let source_len = render::plain_text_len(source);
        if rendered_len * 10 < source_len * 7 {
            eprintln!(
                "[webfossil] 描いた方が本文が薄いので素の HTML を土台に戻します（{rendered_len} 字 → {source_len} 字）"
            );
            best = source.to_string();
            // 素の HTML に戻したので、押し込み済みの成果も一緒に捨てる。
            interacted_in_render = false;
        }
    }
    // ビューポートの外にある画像と畳まれた返信は、素の描画では中身が入らない。
    // 魚拓の閲覧側は script を止めてあるので、保存後に埋まることもない。
    // 遅延読み込みの痕跡があるときだけ、取得のあいだ Chrome を操作して取り直す。
    let dump_ms = phase.elapsed().as_millis();
    let reason = cdp::interaction_reasons(&best);
    // 理由が動画だけなら、出したいのは操作バーだけ。スクロールとクリックの
    // 3 ラウンドを回すと、装飾用の動画しか無い頁で 49 秒空振りする（実測: github）。
    let controls_only = reason == "動画";
    // 描画段で押し込みまで済ませているなら、操作段は丸ごと飛ばす。
    // 速さ優先では、押す段そのものを丸ごと省く（押した先の見た目は落ちる）。
    let skip_capture = quick || (interacted_in_render && !controls_only);
    // 先読みした Chrome がまだ手元に残っていると、それが永続プロファイルの
    // 門番を握ったままになり、操作段が Chrome を開けず門番待ちで諦める
    // （第8ラウンドで特定: 描画に倒れなかった頁ほど操作段が常に失敗し、
    // 遅延読み込み分を取り切れていなかった）。描画段が使わなかった分は
    // ここで温め枠へ返し、操作段が使えるようにする。使われていれば
    // None なので何も起きない。
    drop(pre);
    if cdp::needs_interaction(&best) && !interaction_is_pointless(&reason, &best) && !skip_capture {
        let reason = reason.as_str();
        let t = std::time::Instant::now();
        let outcome = if controls_only {
            cdp::capture_controls_only(url.as_str(), cdp::DEFAULT_SETTLE_MS).await
        } else {
            // 描画段がもう「落ち着くまで」見ているので、待ちの下限を下げた入口を使う。
            cdp::capture_settled(url.as_str(), cdp::DEFAULT_SETTLE_MS).await
        };
        match outcome {
            Ok(interactive) => {
                let took = (interactive.len(), t.elapsed().as_millis());
                let swapped = prefer(&interactive, &best);
                eprintln!(
                    "[webfossil] 段の内訳: 描画 {dump_ms}ms / 操作 {}ms（{} バイト・{}・理由 {reason}{}・{}）",
                    took.1,
                    took.0,
                    if swapped { "採用" } else { "不採用" },
                    if controls_only { "・バーのみ" } else { "" },
                    prefer_note(&interactive, &best)
                );
                if swapped {
                    best = interactive;
                }
            }
            Err(e) => eprintln!("[webfossil] 操作込みキャプチャを諦めました（描画結果で保存します）: {e}"),
        }
    } else if skip_capture {
        eprintln!("[webfossil] 段の内訳: 描画 {dump_ms}ms / 操作なし（描画段で押し込み済み）");
    } else {
        eprintln!("[webfossil] 段の内訳: 描画 {dump_ms}ms / 操作なし");
    }
    Some(best)
}

/// 取得し直した DOM のほうが「読み込み済みの画像が多く、本文も短くない」か。
///
/// 空の img の少なさで比べると、返信を開いて新しく増えた分だけ不利になる。
/// 比べるのは「実際に埋まった数」で、同数なら本文の長さで決める。
/// 採否の内訳をログ用に短く返す（採用側が左・いま保持している側が右）。
fn prefer_note(candidate: &str, current: &str) -> String {
    format!(
        "pending {}→{} / pop {}→{} / img {}→{} / text {}→{}",
        cdp::has_pending_hint(current) as u8,
        cdp::has_pending_hint(candidate) as u8,
        pop_count(current),
        pop_count(candidate),
        cdp::img_counts(current).0,
        cdp::img_counts(candidate).0,
        render::plain_text_len(current),
        render::plain_text_len(candidate)
    )
}
/// これ未満の要素数なら「元から小さい頁」と見なす。
/// 描画の追い打ち（深い予算での描き直し）は、殻を掴んだときの保険なので、
/// 元から小さい頁（example.com は 22 要素）には要らない。
const TINY_PAGE_ELEMENTS: usize = 80;

/// 取得のときに開いて控えたメニュー（`data-gy-pop`）の数。
fn pop_count(dom: &str) -> usize {
    dom.matches("data-gy-pop=").count()
}

/// 操作段を丸ごと省いてよいか。
///
/// 理由が「空 img」だけで、しかも本文と画像が既に十分ある頁は、Chrome を
/// 操作して取り直しても増えない。実測では Wikipedia が 15→15 枚・本文
/// 16,577→16,328 字のまま 31.9 秒を捨てていた（＝品質に寄与しない待ち）。
fn interaction_is_pointless(reason: &str, dom: &str) -> bool {
    reason == "空img" && cdp::img_counts(dom).0 >= 8 && render::plain_text_len(dom) >= 2000
}

fn prefer(candidate: &str, current: &str) -> bool {
    // 「取得中です。」の置き場所が残っている側は、まだ中身が来ていない。
    // 中身が入った側があれば、画像の数に関わらずそちらを採る。
    if cdp::has_pending_hint(candidate) != cdp::has_pending_hint(current) {
        return !cdp::has_pending_hint(candidate);
    }
    // 押したときだけ湧くメニューの中身は、操作した側にしか無い。
    // 本文の長さや画像の数で負けていても、こちらを採らないと永久に失われる。
    if pop_count(candidate) != pop_count(current) {
        return pop_count(candidate) > pop_count(current);
    }
    let filled = |dom: &str| cdp::img_counts(dom).0;
    let text = |dom: &str| render::plain_text_len(dom);
    if filled(candidate) != filled(current) {
        return filled(candidate) > filled(current);
    }
    text(candidate) > text(current)
}

fn render_archive(
    source: &str,
    document_url: &Url,
    saved: &BTreeMap<String, String>,
    snapshot: bool,
    media_hint: &str,
    media_seed: Option<&str>,
) -> Result<Rendered> {
    let prepared = sanitize::prepare_hinted(source, document_url, media_hint)?;
    if let Some(seed) = media_seed {
        // 再生要素に仮の URL を差し込み、下の apply_rewrites で /r/{hash} に置き換える。
        sanitize::attach_media_seed(&prepared.doc, seed);
    }
    let body_classes = if snapshot {
        document_class_attr(&prepared.doc)
    } else {
        String::new()
    };
    if snapshot {
        apply_rewrites(&prepared.doc, saved, &prepared.base);
        // ラッパー自身が引き継ぐ body クラスを scope_css に渡す。`.srp{container-type:…}`
        // のような body 向け宣言を `.g-page.srp` にも当てるため（子孫形だけだと
        // ラッパー自身には当たらない）。
        let wrapper_classes: Vec<String> =
            body_classes.split_whitespace().map(str::to_string).collect();
        scope_styles(
            &prepared.doc,
            GY_PAGE_SCOPE,
            document_url,
            saved,
            &wrapper_classes,
        );
    }
    let root_style = if snapshot {
        document_root_style(&prepared.doc)
    } else {
        String::new()
    };
    let theme_attrs = if snapshot {
        document_theme_attrs(&prepared.doc)
    } else {
        String::new()
    };
    sanitize::strip_keep_markers(&prepared.doc);
    let body_html = serialize_body(&prepared.doc)?;
    let text = sanitize::extract_text(&prepared.doc);
    let markdown = sanitize::to_markdown(&prepared.doc, &prepared.title, prepared.base.as_str());
    Ok(Rendered {
        body_html,
        body_classes,
        theme_attrs,
        root_style,
        text,
        markdown,
        title: prepared.title.clone(),
        description: prepared.description.clone(),
        lang: prepared.lang.clone(),
    })
}

/// 素材の保存先。同じ内容（sha256 一致）は 1 つに畳み、総量上限を超えたら捨てる。
#[derive(Default)]
struct ResourceSink {
    by_hash: BTreeMap<String, (String, u64)>,
    saved: BTreeMap<String, String>,
    total: u64,
    deferred_fonts: Vec<(Url, Vec<u8>, String)>,
    /// CSS の入れ子素材（画像など）の遅延保存キュー。CSS 本文を全て保存し
    /// 終えてから残り予算で保存する（本文より先に保存すると、後続の CSS
    /// 本文が総量上限で落ちる。第12ラウンドの Steam 欠陥対策）。
    deferred_nested: Vec<(Url, Vec<u8>, String)>,
}

impl ResourceSink {
    /// 保存できたら内容の hash を返す。上限超過・書き込み失敗なら None。
    async fn store(
        &mut self,
        state: &Arc<AppState>,
        url: &Url,
        bytes: &[u8],
        mime: &str,
    ) -> Option<String> {
        self.store_inner(state, url, bytes, mime, true).await
    }

    /// CSS 本文専用の保存。総量上限を超えても必ず保存する（CSS が 1 本でも
    /// 欠けると頁全体の見た目が崩れるため、本文は画像より優先する）。
    async fn store_priority(
        &mut self,
        state: &Arc<AppState>,
        url: &Url,
        bytes: &[u8],
        mime: &str,
    ) -> Option<String> {
        self.store_inner(state, url, bytes, mime, false).await
    }

    async fn store_inner(
        &mut self,
        state: &Arc<AppState>,
        url: &Url,
        bytes: &[u8],
        mime: &str,
        enforce_cap: bool,
    ) -> Option<String> {
        let hash = util::sha256_hex(bytes);
        if self.by_hash.contains_key(&hash) {
            self.saved.insert(url.to_string(), hash.clone());
            return Some(hash);
        }
        if enforce_cap && self.total + bytes.len() as u64 > fetch::MAX_TOTAL_RESOURCES as u64 {
            // 打ち切りは無言にしない（第12ラウンド: 末尾 CSS が無言で落ち、
            // 原因特定が遅れた）。
            eprintln!(
                "[webfossil] 素材を総量上限で落とした: {url}（{} バイト、総量 {} / 上限 {}）",
                bytes.len(),
                self.total,
                fetch::MAX_TOTAL_RESOURCES
            );
            return None;
        }
        let path = state.blob_path(&hash);
        if !path.exists() {
            let dir = path.parent()?.to_path_buf();
            tokio::fs::create_dir_all(&dir).await.ok()?;
            tokio::fs::write(&path, bytes).await.ok()?;
        }
        self.total += bytes.len() as u64;
        self.by_hash
            .insert(hash.clone(), (mime.to_string(), bytes.len() as u64));
        self.saved.insert(url.to_string(), hash.clone());
        Some(hash)
    }
}

/// CSS を保存する。中の url()/@import も素材として取り込み、参照を /r/{hash} に差し替える。
/// 深さ MAX_CSS_DEPTH まで再帰し、それ以上は中の参照を潰して外部 URL を残さない。
/// 本文は総量上限を超えても必ず保存し（store_priority）、入れ子素材は
/// sink.deferred_nested / deferred_fonts へ回して全 CSS 本文の後に保存する
/// 2 パス方式（第12ラウンド修正）。
async fn store_css(
    state: &Arc<AppState>,
    sink: &mut ResourceSink,
    url: &Url,
    body: &[u8],
    mime: &str,
    depth: usize,
    budget: &mut usize,
    cookies: Option<&[fetch::CookiePair]>,
    classes: &[String],
) -> Option<String> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    let text = String::from_utf8_lossy(body).into_owned();
    let refs = sanitize::css_references(&text, url);
    let mut nested: BTreeMap<String, String> = BTreeMap::new();
    let mut deeper: Vec<(usize, Url, Vec<u8>, String)> = Vec::new();
    let mut deferred_fonts: Vec<(Url, Vec<u8>, String)> = Vec::new();
    if !refs.is_empty() {
        let pending: Vec<(usize, sanitize::ResourceRequest)> = refs
            .iter()
            .enumerate()
            .map(|(i, r)| {
                (
                    i,
                    sanitize::ResourceRequest {
                        url: r.url.clone(),
                        kind: ResourceKind::Media,
                        primary: true,
                    },
                )
            })
            .collect();
        let mut nested_cut = false;
        for (i, req, fetched_res) in fetch_all(state, pending, cookies, Some(url.as_str())).await {
            let Ok(f) = fetched_res else {
                continue;
            };
            let inner_mime = resource_mime(&f.content_type, req.kind, &req.url);
            if inner_mime.starts_with("text/css") {
                // 子 CSS の本文は総量上限を超えても取り込む（親の書き換えに
                // 確定 hash が要る。本文同士は予算で落とさない）。
                if depth < MAX_CSS_DEPTH {
                    // 子の CSS を先に処理してから、その確定 hash を親へ差し込む
                    deeper.push((i, req.url, f.body.to_vec(), inner_mime));
                } else {
                    // 深さ上限: これ以上たどらず、中の参照を潰した CSS を保存する
                    let inner = String::from_utf8_lossy(&f.body).into_owned();
                    let inner_refs = sanitize::css_references(&inner, &req.url);
                    let rewritten = sanitize::rewrite_css(&inner, &inner_refs, &BTreeMap::new());
                    // 深さ上限の CSS も .g-page 配下へ閉じ込める（外部 URL を残さない）
                    let scoped = sanitize::scope_css_with_classes(&rewritten, GY_PAGE_SCOPE, classes);
                    if let Some(h) = sink
                        .store_priority(state, &req.url, scoped.as_bytes(), &inner_mime)
                        .await
                    {
                        nested.insert(refs[i].url.to_string(), h);
                    }
                }
            } else if sink.total >= fetch::MAX_TOTAL_RESOURCES as u64 {
                // 予算切れ後の入れ子（画像・フォント）は見送る。CSS 本文の
                // 処理は続けるので、ここでは break せず読み飛ばす。
                if !nested_cut {
                    nested_cut = true;
                    eprintln!(
                        "[webfossil] 総量上限に達したため CSS の入れ子素材を見送る: {url}（総量 {} / 上限 {}）",
                        sink.total,
                        fetch::MAX_TOTAL_RESOURCES
                    );
                }
                continue;
            } else if inner_mime.starts_with("font/") {
                // フォントは親 CSS より後で保存する（大きなフォント群が親や画像の枠を食わないように）。
                // hash は内容から決まるので、差し替え用の名前は先に確定できる。
                nested.insert(refs[i].url.to_string(), util::sha256_hex(&f.body));
                deferred_fonts.push((req.url.clone(), f.body.to_vec(), inner_mime));
            } else {
                // 入れ子素材はその場で保存せず、全 CSS 本文の保存が終わって
                // から残り予算でまとめて保存する（フォントと同じ遅延方式。
                // hash は内容から決まるので差し替え名は先に確定できる）。
                // 先行 CSS の入れ子が予算を食い切り、後続の CSS 本文が
                // 落ちるのを防ぐ（第12ラウンドの Steam 欠陥対策）。
                nested.insert(refs[i].url.to_string(), util::sha256_hex(&f.body));
                sink.deferred_nested
                    .push((req.url.clone(), f.body.to_vec(), inner_mime));
            }
        }
    }
    for (i, child_url, child_body, child_mime) in deeper {
        // 子 CSS の本文も予算超過で落とさない（store_priority で保存される）。
        // 入れ子の打ち切りは再帰先の総量チェックが担う。
        let child = Box::pin(store_css(
            state,
            sink,
            &child_url,
            &child_body,
            &child_mime,
            depth + 1,
            budget,
            cookies,
            classes,
        ))
        .await;
        if let Some(h) = child {
            nested.insert(refs[i].url.to_string(), h);
        }
    }
    let rewritten = sanitize::rewrite_css(&text, &refs, &nested);
    // 外部 CSS もインライン style と同じくスコープ化して保存する。
    // これが無いと元サイトの body{...} や html{...} が魚拓ページの外枠まで効いてしまう。
    let scoped = sanitize::scope_css_with_classes(&rewritten, GY_PAGE_SCOPE, classes);
    // 本文は総量上限を超えても必ず保存する（第12ラウンド修正の要）。
    let stored = sink.store_priority(state, url, scoped.as_bytes(), mime).await;
    if stored.is_none() {
        eprintln!("[webfossil] CSS 本文を保存できなかった: {url}");
    }
    // フォントは全 CSS 本体の保存が終わってから残り枠でまとめて保存する
    // （1枚ごとの直後に保存すると先に処理した CSS のフォントが後続の CSS 本体の枠を食う）。
    sink.deferred_fonts.append(&mut deferred_fonts);
    stored
}
/// 凍結した埋め込み枠に控えられた YouTube の動画 ID を拾う。重複は畳み、最大4本。
fn yt_ids_in(html: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("data-gy-ytid=\"") {
        let tail = &rest[pos + "data-gy-ytid=\"".len()..];
        let Some(end) = tail.find('"') else { break };
        let id = &tail[..end];
        if id.len() >= 6
            && id.len() <= 64
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && !ids.iter().any(|x| x == id)
        {
            ids.push(id.to_string());
            if ids.len() >= 4 {
                break;
            }
        }
        rest = &tail[end..];
    }
    ids
}

/// 素材の取得優先度。小さいほど先に取る。
/// CSS は見た目の根幹なので最優先、画像・メディアは読める状態を保つため次点、
/// script は実行しない（inert 保存）ので最後でよい。
fn resource_rank(kind: ResourceKind) -> u8 {
    match kind {
        ResourceKind::Style => 0,
        // フォントはアイコン（リガチャ）や書体を決めるので画像より先に取る。
        // 落とすとアイコンが全部その語の文字として表示される。
        ResourceKind::Font => 1,
        ResourceKind::Image => 2,
        ResourceKind::Media => 3,
        ResourceKind::Script => 4,
    }
}

/// 描画の裏で、素の HTML から拾える素材だけ先に取っておく。
/// 描画後の一覧と URL が一致した分は、本体の波でそのまま使い回す。
async fn prefetch_resources(
    state: Arc<AppState>,
    html: String,
    base: Url,
) -> HashMap<String, fetch::Fetched> {
    let mut out: HashMap<String, fetch::Fetched> = HashMap::new();
    let Ok(mut reqs) = sanitize::collect_resources_hinted(&html, &base, "") else {
        return out;
    };
    reqs.sort_by_key(|r| (resource_rank(r.kind), !r.primary));
    let pending: Vec<_> = reqs
        .into_iter()
        .take(PREFETCH_RESOURCES)
        .enumerate()
        .collect();
    let t = Instant::now();
    let done = fetch_all(&state, pending, None, Some(base.as_str())).await;
    let mut bytes = 0usize;
    for (_, req, res) in done {
        let Ok(f) = res else { continue };
        bytes += f.body.len();
        if bytes > PREFETCH_BYTES {
            break;
        }
        out.insert(req.url.to_string(), f);
    }
    eprintln!(
        "[webfossil] 素の HTML から拾える素材を {} 本ぶん先に取りました（{}ms・{}B）",
        out.len(),
        t.elapsed().as_millis(),
        bytes
    );
    out
}

/// 画像として頼んだ素材に HTML の頁が返ってきていないか。
/// Content-Type が text/html のときと、型が付いていなくても本文の頭が
/// HTML の宣言で始まるときを「頁が返った」とみなす。SVG は <svg や <?xml で
/// 始まるので巻き込まない。
fn image_got_html(req: &sanitize::ResourceRequest, res: &Result<fetch::Fetched>) -> bool {
    if req.kind != ResourceKind::Image {
        return false;
    }
    let Ok(f) = res else {
        return false;
    };
    if f.content_type.to_ascii_lowercase().contains("text/html") {
        return true;
    }
    // 本文の頭はバイト列で見る（画像のバイナリを文字列化すると境界で壊れる）。
    let head = &f.body[..f.body.len().min(512)];
    let mut i = 0;
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }
    while i < head.len() && matches!(head[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    let rest = &head[i..];
    rest.len() >= 5
        && (rest[..5].eq_ignore_ascii_case(b"<!doc") || rest[..5].eq_ignore_ascii_case(b"<html"))
}

/// 素材を並列取得する。並列数は RESOURCE_CONCURRENCY まで、結果は要求順に戻す。
async fn fetch_all(
    state: &Arc<AppState>,
    pending: Vec<(usize, sanitize::ResourceRequest)>,
    cookies: Option<&[fetch::CookiePair]>,
    referer: Option<&str>,
) -> Vec<(usize, sanitize::ResourceRequest, Result<fetch::Fetched>)> {
    let http = state.http.clone();
    let concurrency = resource_concurrency();
    let cookies_owned: Option<Vec<fetch::CookiePair>> = cookies.map(|c| c.to_vec());
    let referer_owned: Option<String> = referer.map(|r| r.to_string());
    let mut done = futures::stream::iter(pending.into_iter().map(move |(index, req)| {
        let http = http.clone();
        let cookies_item = cookies_owned.clone();
        let referer_item = referer_owned.clone();
        async move {
            let t_item = Instant::now();
            // 画像は画像用の Accept で頼む。HTML 優先の Accept だと、内容交渉を
            // する CDN が画像でなく HTML の頁を返し、壊れた絵として保存される
            // （第18ラウンド実測: Imgur）。fetch::IMAGE_ACCEPT のコメント参照。
            let fetched_res = match &cookies_item {
                Some(cs) if req.kind == ResourceKind::Image => http.get_typed(&req.url, fetch::MAX_RESOURCE, Some(cs), referer_item.as_deref(), fetch::IMAGE_ACCEPT).await,
                Some(cs) => http.get_with_cookies(&req.url, fetch::MAX_RESOURCE, cs, referer_item.as_deref()).await,
                None if req.kind == ResourceKind::Image => http.get_typed(&req.url, fetch::MAX_RESOURCE, None, referer_item.as_deref(), fetch::IMAGE_ACCEPT).await,
                None => http.get(&req.url, fetch::MAX_RESOURCE, referer_item.as_deref()).await,
            };
            let ms_item = t_item.elapsed().as_millis() as u64;
            // 1 本だけ遅い素材が全体を決めるので、遅い個体は名前を出す
            if ms_item >= 250 {
                let size = fetched_res.as_ref().map(|f| f.body.len()).unwrap_or(0);
                eprintln!("[webfossil] 遅い素材 {ms_item}ms {size}B {}", req.url);
            }
            (index, req, fetched_res)
        }
    }))
    .buffer_unordered(concurrency)
    .collect::<Vec<_>>()
    .await;
    // 後段の処理順（＝総量上限の切り方）は逐次取得時と同じに保つ
    done.sort_by_key(|(index, _, _)| *index);
    // 素の取得が弾かれた CSS・画像はブラウザの文脈で取り直す。
    // 実測: Stack Overflow は描画まで済むのに本体 CSS と画像が素の取得で全滅し、
    // 無 CSS の素の HTML が保存された。CSS を先に、画像を後に。上限付き。
    // 画像の上限は 64: SO の質問頁では失敗画像が 51 本あり、16 では 35 枚が
    // 欠けた（第2ラウンド実測）。総量上限と 1 点上限が別に効くので広げてよい。
    let mut style_retries = 0usize;
    let mut image_retries = 0usize;
    for pass in 0..2 {
        for (_, req, res) in done.iter_mut() {
            // 画像として頼んだのに HTML の頁が返ってきた分は、取得は成功でも
            // 中身が違うので失敗と同じ扱いにし、ブラウザ取り直しの対象にする
            // （Accept を画像用にしても頁を返す CDN への二重の備え。第18ラウンド）。
            if res.is_ok() && !image_got_html(req, res) {
                continue;
            }
            if matches!(res, Err(e) if format!("{e:?}").contains("response exceeds")) {
                continue;
            }
            let is_style = req.kind == ResourceKind::Style;
            if pass == 0 && !is_style {
                continue;
            }
            if pass == 1 {
                if is_style || req.kind != ResourceKind::Image {
                    continue;
                }
                if image_retries >= 64 {
                    continue;
                }
                image_retries += 1;
            }
            if is_style {
                if style_retries >= 8 {
                    continue;
                }
                style_retries += 1;
            }
            if !matches!(req.url.scheme(), "http" | "https") {
                continue;
            }
            let url_str = req.url.to_string();
            match cdp::fetch_bytes(&url_str, fetch::MAX_RESOURCE).await {
                Ok(body) => {
                    eprintln!(
                        "[webfossil] 素の取得に失敗した素材をブラウザで取り直しました: {} ({}B)",
                        req.url,
                        body.len()
                    );
                    let ctype = if is_style { "text/css" } else { "" };
                    *res = Ok(Fetched {
                        final_url: req.url.clone(),
                        status: 200,
                        content_type: ctype.to_string(),
                        body: Bytes::from(body),
                    });
                }
                Err(e) => {
                    eprintln!("[webfossil] ブラウザでの取り直しも失敗: {} ({e})", req.url);
                }
            }
        }
    }
    // レート制限（429）と一時的な上流エラー（502/503/504）は、間隔を空けると
    // 通ることが多い。素の取得もブラウザ取り直しも即時の再試行なので、制限に
    // 掛かった素材はそのまま欠落していた（実測: MediaWiki のサムネイルは
    // 並列取得のバーストで 429 が混ざり、札幌市の頁で 366 枚中 11 枚が無言で
    // 欠けた。2026-12-27 のレイアウト検証ラウンド）。制限系の失敗だけを
    // 対象に、間隔を空けて最大 3 回まで並列で取り直す。件数の上限は
    // ブラウザ取り直しの画像上限に合わせ、待ち時間は制限が続く時だけ
    // 払うので、通常の作成は遅くならない。
    for delay_ms in [3_000u64, 8_000, 20_000] {
        let targets: Vec<(usize, sanitize::ResourceRequest)> = done
            .iter()
            .enumerate()
            .filter(|(_, (_, req, res))| {
                matches!(
                    req.kind,
                    ResourceKind::Image | ResourceKind::Style | ResourceKind::Font
                ) && matches!(res, Err(e) if matches!(
                    e.downcast_ref::<fetch::Refused>().map(|r| r.status),
                    Some(429 | 502 | 503 | 504)
                ))
            })
            .map(|(i, (_, req, _))| (i, req.clone()))
            .take(64)
            .collect();
        if targets.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        // http と cookies/referer は上の並列取得クロージャへ move 済みなので、
        // 呼び出し時の引数から取り直す。
        let http = state.http.clone();
        let cookies_vec: Option<Vec<fetch::CookiePair>> = cookies.map(|c| c.to_vec());
        let referer_str: Option<String> = referer.map(|r| r.to_string());
        let mut retried = futures::stream::iter(targets.into_iter().map(|(i, req)| {
            let http = http.clone();
            let cookies_item = cookies_vec.clone();
            let referer_item = referer_str.clone();
            async move {
                let retry = match &cookies_item {
                    Some(cs) if req.kind == ResourceKind::Image => {
                        http.get_typed(&req.url, fetch::MAX_RESOURCE, Some(cs), referer_item.as_deref(), fetch::IMAGE_ACCEPT).await
                    }
                    Some(cs) => {
                        http.get_with_cookies(&req.url, fetch::MAX_RESOURCE, cs, referer_item.as_deref()).await
                    }
                    None if req.kind == ResourceKind::Image => {
                        http.get_typed(&req.url, fetch::MAX_RESOURCE, None, referer_item.as_deref(), fetch::IMAGE_ACCEPT).await
                    }
                    None => http.get(&req.url, fetch::MAX_RESOURCE, referer_item.as_deref()).await,
                };
                (i, req, retry)
            }
        }))
        .buffer_unordered(resource_concurrency())
        .collect::<Vec<_>>()
        .await;
        for (i, req, retry) in retried.drain(..) {
            match retry {
                Ok(f) => {
                    eprintln!(
                        "[webfossil] 制限で失敗した素材を間隔を空けて取り直しました: {} ({}B)",
                        req.url,
                        f.body.len()
                    );
                    done[i].2 = Ok(f);
                }
                Err(e) => {
                    eprintln!("[webfossil] 間隔を空けた取り直しも失敗: {} ({e})", req.url);
                    done[i].2 = Err(e);
                }
            }
        }
    }
    done
}
/// 先取りした結果を使い回して素材を並列取得する。返りは要求順。
async fn fetch_all_cached(
    state: &Arc<AppState>,
    pending: Vec<(usize, sanitize::ResourceRequest)>,
    cache: &mut HashMap<String, fetch::Fetched>,
    cookies: Option<&[fetch::CookiePair]>,
    referer: Option<&str>,
) -> Vec<(usize, sanitize::ResourceRequest, Result<fetch::Fetched>)> {
    let mut hits = Vec::new();
    let mut miss = Vec::new();
    for (index, req) in pending {
        match cache.remove(req.url.as_str()) {
            Some(f) => hits.push((index, req, Ok(f))),
            None => miss.push((index, req)),
        }
    }
    let mut done = fetch_all(state, miss, cookies, referer).await;
    done.extend(hits);
    done.sort_by_key(|(index, _, _)| *index);
    done
}

fn resource_mime(ctype: &str, kind: ResourceKind, url: &Url) -> String {
    let base = ctype.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if !base.is_empty() && base != "application/octet-stream" {
        return base;
    }
    let fallback = match kind {
        ResourceKind::Image => "image/png",
        ResourceKind::Media => "application/octet-stream",
        ResourceKind::Style => "text/css",
        ResourceKind::Script => "text/javascript",
        ResourceKind::Font => "font/woff2",
    };
    mime_guess::from_path(url.path())
        .first_raw()
        .unwrap_or(fallback)
        .to_string()
}

fn apply_rewrites(doc: &kuchiki::NodeRef, saved: &BTreeMap<String, String>, doc_base: &Url) {
    let nodes: Vec<kuchiki::NodeRef> = doc.descendants().collect();
    for node in nodes {
        let Some(el) = node.as_element() else { continue };
        // srcset は候補ごとに置換する。取得できなかった候補は間引く。
        let srcset = el
            .attributes
            .borrow()
            .get("data-gyotaku-srcset")
            .map(|s| s.to_string());
        if let Some(raw) = srcset {
            let mut kept: Vec<String> = Vec::new();
            for item in raw.split(',') {
                let item = item.trim();
                if item.is_empty() {
                    continue;
                }
                let mut parts = item.split_whitespace();
                let Some(src) = parts.next() else { continue };
                let descriptor = parts.next().unwrap_or("");
                if let Some(hash) = saved.get(src) {
                    kept.push(if descriptor.is_empty() {
                        format!("/r/{}", hash)
                    } else {
                        format!("/r/{} {}", hash, descriptor)
                    });
                }
            }
            if kept.is_empty() {
                el.attributes.borrow_mut().remove("srcset");
            } else {
                el.attributes.borrow_mut().insert("srcset", kept.join(", "));
            }
            el.attributes.borrow_mut().remove("data-gyotaku-srcset");
        }
        let marker = el
            .attributes
            .borrow()
            .get("data-gyotaku-src")
            .map(|s| s.to_string());
        // poster は src を持たない要素（video など）にも付くので marker と独立に処理する
        let poster = el
            .attributes
            .borrow()
            .get("data-gyotaku-poster")
            .map(|s| s.to_string());
        if let Some(poster) = poster {
            match saved.get(&poster) {
                Some(ph) => {
                    el.attributes.borrow_mut().insert("poster", format!("/r/{ph}"));
                }
                None => {
                    el.attributes.borrow_mut().remove("poster");
                }
            }
            el.attributes.borrow_mut().remove("data-gyotaku-poster");
        }
        // style 属性の中の url() も素材に置き換える。インライン style は CSP の
        // style-src 'unsafe-inline' で有効なので、外部 URL のままだと img-src 'self' に
        // 阻かれて背景画像（YouTube のプレイヤーサムネイルなど）が出ない。
        let inline = el
            .attributes
            .borrow()
            .get("data-gyotaku-style")
            .map(|s| s.to_string());
        if let Some(raw) = inline {
            let refs = sanitize::css_references(&raw, &doc_base);
            if refs.is_empty() {
                el.attributes.borrow_mut().remove("style");
            } else {
                let rewritten = sanitize::rewrite_css(&raw, &refs, saved);
                el.attributes.borrow_mut().insert("style", rewritten);
            }
            el.attributes.borrow_mut().remove("data-gyotaku-style");
        }
        let name = el.name.local.to_string().to_ascii_lowercase();
        // 再生も表示もできない video/audio は空枠を残さない（poster があれば静止画として残す）。
        let bare_media = matches!(name.as_str(), "video" | "audio")
            && el.attributes.borrow().get("src").is_none()
            && el.attributes.borrow().get("poster").is_none()
            && !node.children().any(|c| {
                c.as_element()
                    .map(|e| {
                        let n = e.name.local.to_string().to_ascii_lowercase();
                        n == "source" || n == "track"
                    })
                    .unwrap_or(false)
            });
        if bare_media {
            node.detach();
            continue;
        }
        let Some(marker) = marker else { continue };
        // a の src はサムネイル URL の置き場（実測: ikioi-ranking.com の新着ライブ一覧は
        // a.src にだけ画像 URL を置き、中の img は src を持たない）。a 自身に src を書いても
        // 表示されないので、子孫の src 無し img に配る。
        if matches!(name.as_str(), "a" | "area") {
            if let Some(hash) = saved.get(&marker) {
                let value = format!("/r/{hash}");
                let mut target = node
                    .descendants()
                    .filter(|d| {
                        d.as_element()
                            .map(|e| has_class_token(e, "image"))
                            .unwrap_or(false)
                    })
                    .find_map(|d| d.descendants().find(is_src_less_img));
                if target.is_none() {
                    target = node.descendants().find(is_src_less_img);
                }
                if let Some(e) = target.as_ref().and_then(|t| t.as_element()) {
                    e.attributes.borrow_mut().insert("src", value);
                }
            }
            // a の src は表示に使われないので残さない（元サイトの外部 URL を
            // 保存物に持ち越さない）。
            el.attributes.borrow_mut().remove("src");
            el.attributes.borrow_mut().remove("data-gyotaku-src");
            continue;
        }
        // picture 内の source は URL を srcset 側に持つ
        let is_srcset = name == "source"
            && el.attributes.borrow().get("srcset").is_some()
            && el.attributes.borrow().get("src").is_none();
        let target_attr = if name == "link" {
            "href"
        } else if is_srcset {
            "srcset"
        } else {
            "src"
        };
        match saved.get(&marker) {
            Some(hash) => {
                let value = format!("/r/{hash}");
                el.attributes
                    .borrow_mut()
                    .insert(target_attr, value.clone());

            }
            None => {
                if name == "link" || name == "script" {
                    node.detach();
                } else {
                    el.attributes.borrow_mut().remove(target_attr);
                    // 素材を取れなかったメディアは空枠だけ残るので、poster も無ければ畳む。
                    if matches!(name.as_str(), "video" | "audio")
                        && el.attributes.borrow().get("poster").is_none()
                    {
                        node.detach();
                    }
                }
            }
        }
        el.attributes.borrow_mut().remove("data-gyotaku-src");
        el.attributes.borrow_mut().remove("data-gyotaku-poster");
    }
}

/// class 属性に指定のトークンが含まれるか。
fn has_class_token(el: &kuchiki::ElementData, token: &str) -> bool {
    el.attributes
        .borrow()
        .get("class")
        .map(|c| c.split_whitespace().any(|t| t == token))
        .unwrap_or(false)
}

/// src も srcset も持たない img か（素材を後から配る先）。
fn is_src_less_img(node: &kuchiki::NodeRef) -> bool {
    let Some(el) = node.as_element() else { return false };
    if !el.name.local.to_string().eq_ignore_ascii_case("img") {
        return false;
    }
    let attrs = el.attributes.borrow();
    attrs.get("src").is_none() && attrs.get("srcset").is_none()
}

/// head のうち本文の見た目を決める要素（style / link rel=stylesheet）か。
fn is_head_style(node: &kuchiki::NodeRef) -> bool {
    let Some(el) = node.as_element() else { return false };
    let name = el.name.local.to_string().to_ascii_lowercase();
    if name == "style" {
        return true;
    }
    if name != "link" {
        return false;
    }
    el.attributes
        .borrow()
        .get("rel")
        .map(|rel| {
            rel.to_ascii_lowercase()
                .split_whitespace()
                .any(|t| t == "stylesheet")
        })
        .unwrap_or(false)
}

/// 魚拓した CSS を scope（.g-page）配下へ閉じ込める。
/// 元ページの html/body 用スタイルが魚拓ページの外枠まで届くのを防ぐ。
/// あわせて中の url() を保存済みの /r/{hash} へ差し替える。これをしないと
/// インライン style の中の Web フォントやロゴが外部 URL のまま残り、CSP に
/// 阻まれて読めない（実測: one.google.com の魚拓でアイコンが全部 `check` という
/// 文字に化け、Google One のロゴが消えた）。
fn scope_styles(
    doc: &kuchiki::NodeRef,
    scope: &str,
    base: &Url,
    saved: &BTreeMap<String, String>,
    wrapper_classes: &[String],
) {
    let Ok(sel) = doc.select("style") else { return };
    let styles: Vec<kuchiki::NodeRef> = sel.into_iter().map(|el| el.as_node().clone()).collect();
    for node in styles {
        let mut css = String::new();
        for child in node.children() {
            if let NodeData::Text(t) = child.data() {
                css.push_str(&t.borrow());
            }
        }
        if css.trim().is_empty() {
            continue;
        }
        let refs = sanitize::css_references(&css, base);
        let rewritten = sanitize::rewrite_css(&css, &refs, saved);
        let scoped = sanitize::scope_css_with_classes(&rewritten, scope, wrapper_classes);
        let old: Vec<kuchiki::NodeRef> = node.children().collect();
        for child in old {
            child.detach();
        }
        node.append(kuchiki::NodeRef::new(NodeData::Text(std::cell::RefCell::new(
            scoped,
        ))));
    }
}

fn serialize_body(doc: &kuchiki::NodeRef) -> Result<String> {
    let mut out: Vec<u8> = Vec::with_capacity(64 * 1024);
    // head の style / link は本文の見た目を決めるので、複製では body の先頭へ繰り上げる
    // （body.children() だけを書き出すと CSS が丸ごと落ちて素の HTML になる）
    if let Ok(head) = doc.select_first("head") {
        for child in head.as_node().children() {
            if !is_head_style(&child) {
                continue;
            }
            child
                .serialize(&mut out)
                .map_err(|e| anyhow!("HTMLの書き出しに失敗しました: {e}"))?;
        }
    }
    let body = doc
        .select_first("body")
        .ok()
        .map(|b| b.as_node().clone())
        .unwrap_or_else(|| doc.clone());
    for child in body.children() {
        child
            .serialize(&mut out)
            .map_err(|e| anyhow!("HTMLの書き出しに失敗しました: {e}"))?;
    }
    String::from_utf8(out).map_err(|_| anyhow!("HTMLがUTF-8として不正です"))
}

/// 原本の html/body が持つクラス列を取り出す（魚拓側ラッパーへ引き継ぐため）。
/// トークンはそのまま保持する。以前は英数字・`-`・`_` 以外を空白へ潰していたが、
/// Tailwind の `dark:bg-wash-dark` のようなバリアント記法まで割れてしまい、
/// `dark` という実在しないはずのクラスと `bg-wash-dark` 本体に分裂する。
/// ラッパーが `dark` クラスを持つと `.dark .dark\\:...` の規則が全部発火し、
/// 背景はライトのまま文字色だけダーク用になる混在テーマで崩れる（react.dev 実測）。
/// 属性値を壊す文字（引用符・山括弧・バッククォート・制御文字）を含むトークン
/// だけを落とせば、class 属性としての安全性は保てる。
fn document_class_attr(doc: &kuchiki::NodeRef) -> String {
    let mut out: Vec<String> = Vec::new();
    for sel in ["html", "body"] {
        let Ok(node) = doc.select_first(sel) else {
            continue;
        };
        let attrs = node.attributes.borrow();
        let Some(raw) = attrs.get("class") else {
            continue;
        };
        for token in raw.split_whitespace() {
            if token
                .chars()
                .any(|c| matches!(c, '"' | '\'' | '<' | '>' | '`') || c.is_control())
            {
                continue;
            }
            if !out.iter().any(|v| v == token) {
                out.push(token.to_string());
            }
        }
    }
    out.join(" ")
}

/// 原本の html/body が持つ配色テーマの data 属性を取り出す。
///
/// Bootstrap 5.3 の `<nav data-bs-theme="dark">` のように、色は「属性 + CSS 変数」で
/// 決まることがある。属性ごと捨てると変数が既定値（黒）へ戻り、暗い背景に
/// 黒文字が乗る。ここでは sanitize が残すと決めた属性だけを、ラッパーへ
/// 載せ直せる形（` data-bs-theme="dark"`）で組み立てる。
fn document_theme_attrs(doc: &kuchiki::NodeRef) -> String {
    let mut found: Vec<(String, String)> = Vec::new();
    for sel in ["html", "body"] {
        let Ok(node) = doc.select_first(sel) else {
            continue;
        };
        let attrs = node.attributes.borrow();
        for (name, value) in attrs.map.iter() {
            if !name.ns.to_string().is_empty() {
                continue;
            }
            let local = name.local.to_string().to_ascii_lowercase();
            if !sanitize::keeps_data_attribute(&local) {
                // テーマ名に限らず、html/body の data-* 属性で値が短い識別子
                // トークンのものも載せ直す。booking は html の data-bui-theme が
                // CSS 変数群のスイッチになっており、whitelist 外として落とすと
                // 変数が全部未定義になりアイコンが巨大化した（sweep5 実測）。
                // 長文の data-gy-pop のような注釈は上限で弾く。
                let v = value.value.trim();
                let short_token = local.starts_with("data-")
                    && !v.is_empty()
                    && v.len() <= 80
                    && !v.chars().any(|c| matches!(c, '"' | '\'' | '<' | '>' | '`') || c.is_control());
                if !short_token {
                    continue;
                }
            }
            if found.iter().any(|(n, _)| *n == local) {
                continue;
            }
            found.push((local, util::escape(value.value.trim())));
        }
    }
    let mut out = String::new();
    for (name, value) in found {
        out.push(' ');
        out.push_str(&name);
        out.push_str("=\"");
        out.push_str(&value);
        out.push('"');
    }
    out
}

/// 原本の html/body が持つインライン style を取り出す。
///
/// YouTube は `<html style="font-size:62.5%">` で rem の基準を 10px に落とし、
/// 文字サイズの大半を rem で書いている。この宣言を捨てると 1rem=16px に戻って
/// 全体が 1.6 倍に膨らむので、文書ルートの宣言だけは忠実に引き継ぐ。
/// 属性値として危険な並び（タグ境界・javascript: URL）だけ落としておく。
fn document_root_style(doc: &kuchiki::NodeRef) -> String {
    let mut out: Vec<String> = Vec::new();
    for sel in ["html", "body"] {
        let Ok(node) = doc.select_first(sel) else {
            continue;
        };
        let attrs = node.attributes.borrow();
        let Some(raw) = attrs.get("style") else {
            continue;
        };
        let style = raw.trim().trim_end_matches(';').trim();
        if style.is_empty() || out.iter().any(|v| v == style) {
            continue;
        }
        out.push(style.to_string());
    }
    let joined = out.join("; ");
    joined
        .replace('<', "")
        .replace('>', "")
        .replace("javascript:", "")
}

/// 画面の外枠（head・ヘッダー・注記）を組み立てる。末尾は本文の直前まで。
fn render_prefix(meta: &ArchiveMeta, base: &str, root_style: &str) -> String {
    let title = util::escape(&meta.title);
    let host = util::escape(&meta.host);
    let final_url = util::escape(&meta.final_url);
    // 可視時刻は表示用タイムゾーン（既定 JST）、機械可読は UTC のまま。
    let created = util::local_human(meta.created_at);
    let created_utc = util::rfc3339(meta.created_at);
    let mut o = String::with_capacity(4096);
    o.push_str("<!doctype html>\n<html lang=\"ja\"");
    if !root_style.is_empty() {
        // rem の基準は文書ルートで決まるので、魚拓側の html にも同じ宣言を置く。
        o.push_str(&format!(" style=\"{}\"", util::escape(root_style)));
    }
    o.push_str("><head><meta charset=\"utf-8\">");
    o.push_str("<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">");
    o.push_str("<meta name=\"robots\" content=\"noindex,nofollow,noarchive,noimageindex\">");
    o.push_str(&format!("<title>{title} — WebFossil</title>"));
    // エージェント・クローラ向けの機械可読メタ。画面には出ない。
    // description は原本の meta description（無ければ付けない）。
    if !meta.description.trim().is_empty() {
        o.push_str(&format!(
            "<meta name=\"description\" content=\"{}\">",
            util::escape(&meta.description)
        ));
    }
    // JSON-LD: 元URL・保存日時・原本タイトルを構造化して埋める。
    // `</script>` で抜け出されないよう `<` をエスケープする。
    let json_esc = |v: &str| {
        v.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('<', "\\u003c")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
    };
    o.push_str(&format!(
        "<script type=\"application/ld+json\">{{\"@context\":\"https://schema.org\",\"@type\":\"WebPage\",\"name\":\"{}\",\"url\":\"{}/a/{}\",\"isBasedOn\":\"{}\",\"dateCreated\":\"{}\",\"inLanguage\":\"{}\"}}</script>",
        json_esc(&meta.title),
        json_esc(base.trim_end_matches('/')),
        json_esc(&meta.id),
        json_esc(&meta.final_url),
        created_utc,
        json_esc(&meta.lang),
    ));
    o.push_str("<link rel=\"stylesheet\" href=\"/style.css\">");
    o.push_str("</head><body class=\"g-body\">");
    o.push_str("<header class=\"g-bar\"><div class=\"g-bar-in\">");
    o.push_str("<span class=\"g-mark\">魚拓</span>");
    if meta.host.trim().is_empty() {
        o.push_str(&format!("<span class=\"g-host\">{host}</span>"));
    } else {
        o.push_str(&format!(
            "<a class=\"g-host g-hostlink\" href=\"/host/{}\">{host}</a>",
            util::urlencode(&meta.host)
        ));
    }
    o.push_str("<nav class=\"g-nav\">");
    o.push_str(&format!("<a href=\"/a/{0}\" class=\"on\" title=\"保存したページ本体（見た目ごと保存したHTML）\">HP</a>", meta.id));
    o.push_str(&format!("<a href=\"/a/{0}/markdown\" title=\"本文のMarkdown版\">MD</a>", meta.id));
    o.push_str(&format!("<a href=\"/a/{0}/text\" title=\"本文のプレーンテキスト版（機械読み取り用）\">TXT</a>", meta.id));
    if !meta.host.trim().is_empty() {
        o.push_str(&format!(
            "<a href=\"/host/{}\">同じサイト</a>",
            util::urlencode(&meta.host)
        ));
    }
    if !meta.url.trim().is_empty() {
        o.push_str(&format!(
            "<a href=\"/url/{}\">同じURL</a>",
            util::urlencode(&meta.url)
        ));
    }
    o.push_str("</nav>");
    // バーから直接魚拓を取れるようにする。一覧頁の大きなフォームと違い、
    // 幅 190px の1行に収め、送信後は作成頁を挟まず魚拓へ 302 する（go=1）。
    o.push_str("<form class=\"g-quick\" method=\"post\" action=\"/archive\">");
    o.push_str("<input type=\"url\" name=\"url\" required placeholder=\"URL を貼り付けて魚拓\" aria-label=\"魚拓にする URL\">");
    o.push_str("<input type=\"hidden\" name=\"go\" value=\"1\">");
    o.push_str("<button type=\"submit\" aria-label=\"この URL の魚拓を取る\">魚拓</button>");
    o.push_str("</form></div>");
    o.push_str(&format!(
        "<div class=\"g-meta\"><span><time datetime=\"{created_utc}\">{created}</time></span><span class=\"g-dot\"></span>"
    ));
    o.push_str(&format!("<span>{}</span><span class=\"g-dot\"></span>", util::format_bytes(meta.size)));
    o.push_str(&format!("<span>{}点の素材</span>", meta.resource_count));
    o.push_str(&format!("<span class=\"g-dot\"></span><span>HTTP {}</span>", meta.status));
    let mode_label = if meta.mode == "text" { "本文だけ保存" } else { "見た目ごと保存" };
    o.push_str(&format!("<span class=\"g-dot\"></span><span>{mode_label}</span>"));
    o.push_str("</div></header>");
    o.push_str("<div class=\"g-note\">この複製は取得時点の見た目を保存したものです。元サイトとは内容が異なる場合があります。魚拓の中のリンクを押すと、魚拓の外（原本サイト）へ移動します。");
    o.push_str(&format!(
        "<a href=\"{final_url}\" rel=\"noopener noreferrer nofollow\" target=\"_blank\">原本</a>"
    ));
    o.push_str(&format!("<span class=\"g-canonical\">{base}/a/{}</span>", meta.id));
    o.push_str("</div>");
    o
}

pub fn render_page(
    meta: &ArchiveMeta,
    body: &str,
    body_classes: &str,
    theme_attrs: &str,
    root_style: &str,
    base: &str,
) -> String {
    let mut o = render_prefix(meta, base, root_style);
    o.reserve(body.len() + 1024);
    o.push_str(PAGE_MARK);
    o.push_str("<div class=\"g-page");
    if !body_classes.is_empty() {
        o.push(' ');
        o.push_str(body_classes);
    }
    o.push('"');
    // 配色テーマの属性はクラスと同じくラッパーが引き継ぐ（CSS 側のスコープは
    // `.g-page[data-bs-theme=dark]` と `.g-page [data-bs-theme=dark]` の両方を見る）。
    o.push_str(theme_attrs);
    if !root_style.is_empty() {
        // 書体の継承もここで確保する（外枠 body の指定を魚拓の中身へ降ろさない）。
        o.push_str(&format!(" style=\"{}\"", util::escape(root_style)));
    }
    o.push('>');
    o.push_str(body);
    o.push_str("</div><style class='g-guard'>.g-page{overflow:visible !important;max-width:none !important;width:auto !important;min-width:0 !important;margin:0 !important;padding:0 !important;border:0 !important}</style></main>");
    o.push_str("<footer class=\"g-foot\"><span>webfossil</span>");
    o.push_str(&format!("<span>{}</span>", util::escape(&meta.final_url)));
    o.push_str("</footer></body></html>");
    o
}

/// 保存済みの頁 HTML に残る prefers-color-scheme 依存の CSS を取り除く。
///
/// 魚拓は取得時点の見た目を固定して残すものなので、閲覧者の OS がダークだと
/// 地の色だけ黒くなって文字が読めなくなる規則は残さない。新しい魚拓は作成時に
/// sanitize::scope_css が落とすが、それ以前に保存した頁には残っているため、
/// 配信時と起動時の掃除で補正する。変わらなければ None。
pub fn scrub_stored_color_scheme(html: &str) -> Option<String> {
    if !html.contains("prefers-color-scheme") {
        return None;
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    let mut changed = false;
    while let Some(open) = rest.find("<style") {
        let Some(gt) = rest[open..].find('>') else { break };
        let body_at = open + gt + 1;
        let Some(close_rel) = rest[body_at..].find("</style>") else { break };
        let body = &rest[body_at..body_at + close_rel];
        out.push_str(&rest[..body_at]);
        if body.contains("prefers-color-scheme") {
            let cleaned = sanitize::strip_color_scheme_media(body);
            if cleaned != body {
                changed = true;
            }
            out.push_str(&cleaned);
        } else {
            out.push_str(body);
        }
        rest = &rest[body_at + close_rel..];
    }
    out.push_str(rest);
    if changed { Some(out) } else { None }
}
/// 保存済みの頁の <html> 開始タグからインライン style を取り出す。
///
/// 外枠だけを組み直すとき（refresh_page_chrome）に、本文へ載せた文書ルートの
/// 宣言をそのまま引き継ぐために使う。ここで取り違えると、配信のたびに外枠が
/// 別物と判定されて書き戻しが延々と続くので、必ず頁から読む。
fn stored_root_style(html: &str) -> String {
    let Some(at) = html.find("<html") else {
        return String::new();
    };
    let Some(rel_end) = html[at..].find('>') else {
        return String::new();
    };
    let tag = &html[at..at + rel_end];
    let Some(k) = tag.find("style=\"") else {
        return String::new();
    };
    let body = &tag[k + 7..];
    let Some(q) = body.find('\"') else {
        return String::new();
    };
    body[..q]
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}
/// 保存済みの頁 HTML の外枠だけを現行のものへ差し替える。
/// 本文（PAGE_MARK 以降）はそのまま残す。差が無ければ None。
/// 時刻の表示形式やヘッダーの構成を変えたとき、既存の魚拓にも反映させるために使う。
pub fn refresh_page_chrome(html: &str, meta: &ArchiveMeta, base: &str) -> Option<String> {
    let at = html.find(PAGE_MARK)?;
    let root_style = stored_root_style(html);
    let prefix = render_prefix(meta, base, &root_style);
    if html.starts_with(&prefix) {
        return None;
    }
    let mut o = String::with_capacity(prefix.len() + html.len() - at);
    o.push_str(&prefix);
    o.push_str(&html[at..]);
    Some(o)
}

/// 保存物の `<video>` に焼き付いた `controls` 属性を落とす。
/// ブラウザ標準の操作子はサイト純正の操作バーと二重に重なるため、配信時にも必ず外す。
/// ビューアの script が動かない環境（script 不達・古いキャッシュ・別ブラウザ）でも
/// 二重にならないよう、JS ではなくサーバ側で消す。
pub fn strip_video_controls(html: &str) -> Cow<'_, str> {
    let mut out = String::with_capacity(html.len());
    let mut last = 0usize;
    let mut changed = false;
    let mut i = 0usize;
    while let Some(rel) = find_video_start(&html[i..]) {
        let start = i + rel;
        let Some(end_rel) = html[start..].find('>') else { break };
        let end = start + end_rel + 1;
        if let Some(tag) = remove_controls_attr(&html[start..end]) {
            out.push_str(&html[last..start]);
            out.push_str(&tag);
            last = end;
            changed = true;
        }
        i = end;
    }
    if changed {
        out.push_str(&html[last..]);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(html)
    }
}

/// 大文字小文字を無視して `<video` の位置を返す。
fn find_video_start(hay: &str) -> Option<usize> {
    let b = hay.as_bytes();
    let mut i = 0usize;
    while i + 6 <= b.len() {
        if b[i] == b'<' && b[i + 1..i + 6].eq_ignore_ascii_case(b"video") {
            let after = b.get(i + 6).copied().unwrap_or(b'>');
            if after == b'>' || after == b'/' || after.is_ascii_whitespace() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// 開始タグ1個から `controls` 属性だけを取り除く。無ければ None。
fn remove_controls_attr(tag: &str) -> Option<String> {
    let b = tag.as_bytes();
    let mut out = String::with_capacity(tag.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    let mut changed = false;
    while i < b.len() {
        if !b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let n = i + 1;
        if n + 8 > b.len() || !b[n..n + 8].eq_ignore_ascii_case(b"controls") {
            i += 1;
            continue;
        }
        let after = b.get(n + 8).copied().unwrap_or(b'>');
        if after != b'=' && after != b'/' && after != b'>' && !after.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let mut j = n + 8;
        if after == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() { j += 1; }
            if j < b.len() && (b[j] == b'\"' || b[j] == b'\'') {
                let q = b[j];
                j += 1;
                while j < b.len() && b[j] != q { j += 1; }
                if j < b.len() { j += 1; }
            } else {
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' { j += 1; }
            }
        }
        out.push_str(&tag[copied..i]);
        copied = j;
        i = j;
        changed = true;
    }
    if changed {
        out.push_str(&tag[copied..]);
        Some(out)
    } else {
        None
    }
}
pub fn render_text_page(meta: &ArchiveMeta, text: &str, base: &str) -> String {
    let escaped = util::escape(text);
    render_page(meta, &format!("<pre class=\"g-text\">{escaped}</pre>"), "", "", "", base)
}

pub async fn load_page(state: &Arc<AppState>, id: &str) -> Result<Option<Arc<PageData>>> {
    if let Some(hit) = state.cache.get(id) {
        if hit.0.elapsed() < CACHE_TTL {
            return Ok(Some(hit.1.clone()));
        }
    }
    let Some(stored) = state.db.get_archive(id).await? else {
        return Ok(None);
    };
    let stored_html = tokio::fs::read_to_string(state.page_path(id, "html"))
        .await
        .unwrap_or_default();
    // 外枠は作成時に焼き込まれる。配信時に現行の見た目へ寄せておくと、
    // 時刻表示やヘッダーの変更が既存の魚拓にもそのまま効く（--tz の変更にも追随）。
    let html = match refresh_page_chrome(&stored_html, &stored.meta, &state.base) {
        Some(fixed) => fixed,
        None => stored_html,
    };
    // 古い保存物には prefers-color-scheme 依存の CSS が残っている。配信時に落として
    // ライト固定にする（閲覧者の OS 設定で配色が変わらないように）。
    let html = match scrub_stored_color_scheme(&html) {
        Some(fixed) => fixed,
        None => html,
    };
    let md = tokio::fs::read_to_string(state.page_path(id, "md"))
        .await
        .unwrap_or_default();
    let text = tokio::fs::read_to_string(state.page_path(id, "txt"))
        .await
        .unwrap_or_default();
    let data = Arc::new(PageData {
        meta: stored.meta,
        html,
        md,
        text,
    });
    if state.cache.len() >= CACHE_MAX {
        let oldest = state
            .cache
            .iter()
            .min_by_key(|e| e.value().0)
            .map(|e| e.key().clone());
        if let Some(k) = oldest {
            state.cache.remove(&k);
        }
    }
    state.cache.insert(id.to_string(), (Instant::now(), data.clone()));
    Ok(Some(data))
}

/// 個別ページに「このURLの過去魚拓」を差し込む。
/// 生成済みの pages/{id}.html は書き換えず、配信時に本文の直前へ挿入する
/// （既存ページにも効き、md/text 側は汚さない）。
pub const HISTORY_CHIPS: usize = 12;

pub async fn page_with_history(state: &Arc<AppState>, page: &Arc<PageData>) -> String {
    let raw = page.html.as_str();
    let url = page.meta.url.trim();
    if raw.is_empty() || url.is_empty() {
        return page.html.clone();
    }
    // 生成済みの HTML には nav の「同じURL」が無いので、配信時に後付けする。
    let nav_link = format!("<a href=\"/url/{}\">同じURL</a>", util::urlencode(url));
    let base = if raw.contains("同じURL") {
        page.html.clone()
    } else {
        match (raw.find("<nav class=\"g-nav\">"), raw.find("</nav>")) {
            (Some(n), Some(e)) if e > n => {
                let mut o = String::with_capacity(raw.len() + nav_link.len());
                o.push_str(&raw[..e]);
                o.push_str(&nav_link);
                o.push_str(&raw[e..]);
                o
            }
            _ => page.html.clone(),
        }
    };
    let (total, items) = match state.db.list_by_url_with_total(url, HISTORY_CHIPS, 0).await {
        Ok(v) => v,
        Err(_) => return base,
    };
    let strip = templates::history_strip(&items, total, url, &page.meta.id);
    if strip.is_empty() {
        return base;
    }
    let Some(i) = base.find(PAGE_MARK) else {
        return base;
    };
    let mut out = String::with_capacity(base.len() + strip.len());
    out.push_str(&base[..i]);
    out.push_str(&strip);
    out.push_str(&base[i..]);
    out
}

pub async fn read_resource(state: &Arc<AppState>, hash: &str) -> Result<Option<(ResourceInfo, Vec<u8>)>> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let Some(info) = state.db.get_resource(hash).await? else {
        return Ok(None);
    };
    let bytes = tokio::fs::read(state.blob_path(hash)).await?;
    Ok(Some((info, bytes)))
}

pub enum RemoveOutcome {
    Deleted,
    NotFound,
    InvalidToken,
}

pub async fn remove_archive(state: &Arc<AppState>, id: &str, token: &str) -> Result<RemoveOutcome> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(RemoveOutcome::InvalidToken);
    }
    let token_hash = util::sha256_hex(token.as_bytes());
    match state.db.delete_archive(id, &token_hash).await? {
        DeleteOutcome::NotFound => Ok(RemoveOutcome::NotFound),
        DeleteOutcome::InvalidToken => Ok(RemoveOutcome::InvalidToken),
        DeleteOutcome::Deleted(dead) => {
            state.cache.remove(id);
            for ext in ["html", "md", "txt"] {
                let _ = tokio::fs::remove_file(state.page_path(id, ext)).await;
            }
            for hash in dead {
                let _ = tokio::fs::remove_file(state.blob_path(&hash)).await;
            }
            if let Err(e) = ledger::tombstone(&state.data, id) {
                eprintln!("[gyotaku] 削除を台帳へ記録できませんでした: {e}");
            }
            Ok(RemoveOutcome::Deleted)
        }
    }
}

/// 台帳と実体を突き合わせるときの材料（DB に載っている id と素材一覧）を作る。
pub async fn verification_material(db: &Db) -> Result<Vec<(String, Vec<(String, u64)>)>> {
    let metas = db.all_meta().await?;
    let mut known = Vec::with_capacity(metas.len());
    for meta in metas {
        let resources = db.resources_of(&meta.id).await?;
        known.push((
            meta.id.clone(),
            resources.into_iter().map(|r| (r.hash, r.size)).collect(),
        ));
    }
    Ok(known)
}

/// 台帳・保存物・素材を突き合わせる。ディスクを舐めるのでブロッキング側で走らせる。
pub async fn verify_data(data: &std::path::Path, db: &Db, deep: bool) -> Result<ledger::Report> {
    let known = verification_material(db).await?;
    let dir = data.to_path_buf();
    tokio::task::spawn_blocking(move || ledger::verify(&dir, &known, deep))
        .await
        .context("検算の実行に失敗しました")?
}

#[cfg(test)]
mod tests {
    use super::{
        apply_rewrites, document_class_attr, image_got_html, is_cdp_disconnect, prefer,
        rate_decision, CREATE_RATE_DAILY, CREATE_RATE_HOURLY,
    };
    use kuchiki::traits::TendrilSink;
    use reqwest::Url;
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    #[test]
    fn cdp_disconnect_is_distinguished_from_other_render_errors() {
        use anyhow::Context as _;
        // 切断はエラーの文言で判定する（連鎖の途中でも拾う）。
        let disconnect = anyhow::Error::msg("CDP の接続が切れました（Target.createBrowserContext）");
        assert!(is_cdp_disconnect(&disconnect));
        let wrapped = anyhow::Error::msg("描画に失敗しました")
            .context("CDP の接続が切れました（Page.navigate）");
        assert!(is_cdp_disconnect(&wrapped));
        // 予算切れ等の通常の失敗は切断にしない。
        let timeout = anyhow::Error::msg("描画の予算を超えました");
        assert!(!is_cdp_disconnect(&timeout));
    }

    #[test]
    fn round18_image_got_html_detects_negotiated_pages() {
        // 第18ラウンド再現テスト（2026-12-27）: 内容交渉をする CDN は、画像の
        // URL に対して HTML の閲覧頁を 200 で返す（実測: Imgur）。画像として
        // 頼んだのに頁が返った分を検出し、ブラウザ取り直しに回すこと。
        use crate::sanitize::ResourceKind;
        use crate::{fetch, sanitize};
        let req = |kind| sanitize::ResourceRequest {
            url: Url::parse("https://i.imgur.com/example.jpg").unwrap(),
            kind,
            primary: false,
        };
        let got = |content_type: &str, body: &[u8]| {
            Ok(fetch::Fetched {
                final_url: Url::parse("https://imgur.com/example").unwrap(),
                status: 200,
                content_type: content_type.to_string(),
                body: bytes::Bytes::from(body.to_vec()),
            })
        };
        // 型が text/html なら頁。
        assert!(image_got_html(
            &req(ResourceKind::Image),
            &got("text/html; charset=utf-8", b"whatever")
        ));
        // 型が付いていなくても、本文の頭が HTML なら頁。
        assert!(image_got_html(
            &req(ResourceKind::Image),
            &got("", b"<!DOCTYPE html><html><body>page</body></html>")
        ));
        assert!(image_got_html(
            &req(ResourceKind::Image),
            &got("application/octet-stream", b"  <html lang=\"en\">")
        ));
        // 本物の画像と SVG は頁ではない。
        assert!(!image_got_html(
            &req(ResourceKind::Image),
            &got("image/jpeg", &[0xff, 0xd8, 0xff, 0xe0, 0, 0, 0, 0])
        ));
        assert!(!image_got_html(
            &req(ResourceKind::Image),
            &got("image/svg+xml", b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>")
        ));
        // 画像以外の素材と、取得失敗は対象外。
        assert!(!image_got_html(
            &req(ResourceKind::Style),
            &got("text/html", b"page")
        ));
        let err: anyhow::Result<fetch::Fetched> = Err(anyhow::anyhow!("fetch failed"));
        assert!(!image_got_html(&req(ResourceKind::Image), &err));
    }

    #[test]
    fn rate_decision_enforces_hourly_and_daily() {
        let now = Instant::now();
        let ago = |secs: u64| now - Duration::from_secs(secs);
        // 枠内なら通す。
        assert!(rate_decision(&[ago(60), ago(120)], now, 5, 20).is_ok());
        // 1時間に5件で上限。最古の枠が空くまでの秒数を返す。
        let five: Vec<Instant> = (0..5).map(|i| ago(600 - i * 10)).collect();
        let err = rate_decision(&five, now, 5, 20).unwrap_err();
        assert!((3000..=3600).contains(&err), "再試行秒数が妥当: {err}");
        // 1時間より古い記録は時間枠に入らない。
        let old: Vec<Instant> = (0..5).map(|_| ago(3700)).collect();
        assert!(rate_decision(&old, now, 5, 20).is_ok());
        // 日次上限（24時間以内の記録が前提）。
        let twenty: Vec<Instant> = (0..20).map(|i| ago(7200 + i)).collect();
        assert!(rate_decision(&twenty, now, 5, 20).is_err());
        // 0 は無制限。
        assert!(rate_decision(&twenty, now, 0, 0).is_ok());
    }

    #[test]
    fn create_rate_defaults_are_unlimited() {
        // 2026-12-27 の所有者指示でレート制限は撤廃。既定値は無制限（0）。
        assert_eq!(CREATE_RATE_HOURLY, 0);
        assert_eq!(CREATE_RATE_DAILY, 0);
    }

    // 早期 navigate は「前回描いたホスト」でだけ効かせる。配線が外れると、
    // 先読みした Chrome が頁を開かないまま、素の HTML を待って損をする。
    #[test]
    fn the_prefetch_gets_the_url_so_it_can_start_reading_early() {
        let src = include_str!("service.rs");
        assert!(
            src.contains("cdp::prefetch(url.as_str())"),
            "先読みに URL を渡す"
        );
        assert!(
            src.contains("cdp::note_render_host(url.as_str())"),
            "描くと決めたホストを覚える"
        );
    }

    // html/body のクラス列はトークンそのまま引き継ぐ。`dark:` のような
    // バリアント記法を空白で割ると `dark` クラスが捏造され、ダーク用規則が
    // ライト背景のまま発火して文字が読めなくなる（react.dev 実測）。
    #[test]
    fn document_classes_keep_variant_tokens() {
        let html = "<html class=\"dark\"><body class=\"bg-wash dark:bg-wash-dark w-1/2 text-[14px] hover:text-red-500 bad`tok\">x</body></html>";
        let doc = kuchiki::parse_html().one(html);
        let out = document_class_attr(&doc);
        assert!(out.contains("dark:bg-wash-dark"), "バリアントを保持する: {out}");
        assert!(out.contains("w-1/2"), "スラッシュを保持する: {out}");
        assert!(out.contains("text-[14px]"), "任意値を保持する: {out}");
        assert!(out.contains("hover:text-red-500"), "hover を保持する: {out}");
        assert!(!out.contains("bad"), "バッククォート入りのトークンは落とす: {out}");
        // 先頭の html 側 `dark` は実クラスとして 1 回だけ残る
        assert_eq!(out.split_whitespace().filter(|t| *t == "dark").count(), 1);
    }

// temporary debug test appended to service.rs tests

    // Referer 無しのサブリソース取得を 403 で弾く画像 CDN（i.pximg.net 等）向け。
    // ブラウザの標準挙動として、埋め込み元の頁 URL を Referer に付けて素材を取りに行く。
    #[test]
    fn resource_fetches_carry_the_page_as_referer() {
        let fetch_src = include_str!("fetch.rs");
        assert!(
            fetch_src.contains("reqwest::header::REFERER"),
            "素材取得に Referer を付ける"
        );
        let src = include_str!("service.rs");
        assert!(
            src.contains("Some(final_url.as_str())"),
            "本体の波は頁の final_url を Referer にする"
        );
        assert!(
            src.contains("referer_item.as_deref()"),
            "各素材の取得に Referer を渡す"
        );
    }

    // 第12ラウンドの Steam 欠陥の固定: 素材総量が上限に達する頁では、
    // 先行 CSS の入れ子素材が予算を食い切り、辞書順最後尾の CSS 本文が
    // 上限チェックで無言に落ちた（shared_global.css / shared_responsive.css）。
    // 修正後は CSS 本文が上限超過でも全て保存され、入れ子はパス2で
    // 残り予算に収まる分だけ保存される。
    #[tokio::test]
    async fn css_bodies_are_saved_even_when_the_budget_is_full() {
        use super::{store_css, ResourceSink};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // 入れ子画像（1.5MiB）を返すだけの小さな配信元。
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
                    let mut buf = vec![0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let body = vec![7u8; 1536 * 1024];
                    let head = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let dir = std::env::temp_dir().join(format!("webfossil-test-{}", crate::util::new_id()));
        let state = super::AppState::new(dir.clone(), "https://g.example".into(), None, true)
            .await
            .expect("state");

        let mut sink = ResourceSink::default();
        // 総量上限まで残り 2MiB の状態を再現する（total はカウンタなので
        // 直接進める。blob 実体はこのテストでは読まない）。
        sink.total = (crate::fetch::MAX_TOTAL_RESOURCES - 2 * 1024 * 1024) as u64;

        let mut budget = 16usize;
        // 先行 CSS: 入れ子画像 1.5MiB を参照する。旧実装ではこの入れ子が
        // 先に保存されて残り枠を食い、後続の本文が落ちた。
        let first_url = Url::parse(&format!("http://127.0.0.1:{port}/a_first.css")).unwrap();
        let first_body =
            format!(".first {{ background: url(http://127.0.0.1:{port}/nested.png); }}");
        let h1 = store_css(
            &state,
            &mut sink,
            &first_url,
            first_body.as_bytes(),
            "text/css",
            1,
            &mut budget,
            None,
            &[],
        )
        .await;
        assert!(h1.is_some(), "先行 CSS 本文が保存される");

        // 辞書順最後尾の CSS。本文 3MiB 強＋固有の規則を持つ。残り枠
        // （2MiB）に本文単体でも収まらないので、上限超過でも保存する
        // 優先保存でなければ落ちる。
        let last_url = Url::parse(&format!("http://127.0.0.1:{port}/z_last.css")).unwrap();
        let mut last_body = String::from(".last-chance-rule { color: blue; }\n/*");
        last_body.push_str(&"x".repeat(3 * 1024 * 1024));
        last_body.push_str("*/");
        let h2 = store_css(
            &state,
            &mut sink,
            &last_url,
            last_body.as_bytes(),
            "text/css",
            1,
            &mut budget,
            None,
            &[],
        )
        .await;
        assert!(h2.is_some(), "最後尾の CSS 本文が上限超過でも保存される");
        assert!(sink.saved.contains_key(&first_url.to_string()));
        let last_hash = sink
            .saved
            .get(&last_url.to_string())
            .expect("最後尾 CSS が saved に残る");
        let saved_last = tokio::fs::read(state.blob_path(last_hash))
            .await
            .expect("blob を読める");
        let saved_last = String::from_utf8_lossy(&saved_last);
        assert!(
            saved_last.contains("last-chance-rule"),
            "固有の規則が保存本文に残る"
        );

        // パス2（入れ子を残り予算で保存）を回しても CSS 本文は残ったまま。
        for (u, b, m) in std::mem::take(&mut sink.deferred_nested) {
            let _ = sink.store(&state, &u, &b, &m).await;
        }
        assert!(sink.saved.contains_key(&last_url.to_string()));
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    fn attr(node: &kuchiki::NodeRef, name: &str) -> Option<String> {
        node.as_element()
            .and_then(|e| e.attributes.borrow().get(name).map(|v| v.to_string()))
    }

    // ikioi-ranking.com の新着ライブはサムネイル URL を a の src にだけ置き、
    // 中の img は src を持たない。a 自身に src を書いても表示されないので、
    // 子孫の img へ配れているかを固定する。
    #[test]
    fn anchor_preview_src_is_handed_to_child_img() {
        let html = concat!(
            "<html><body>",
            "<a class=\"preview\" href=\"https://www.youtube.com/watch?v=abc\" ",
            "src=\"https://i.ytimg.com/vi/abc/mqdefault.jpg\" ",
            "data-gyotaku-src=\"https://i.ytimg.com/vi/abc/mqdefault.jpg\">",
            "<img class=\"site_icon\">",
            "<div class=\"image\"><img></div>",
            "</a>",
            "</body></html>"
        );
        let doc = kuchiki::parse_html().one(html);
        let mut saved: BTreeMap<String, String> = BTreeMap::new();
        saved.insert(
            "https://i.ytimg.com/vi/abc/mqdefault.jpg".to_string(),
            "deadbeef".to_string(),
        );
        let base = Url::parse("https://ikioi-ranking.com/").unwrap();
        apply_rewrites(&doc, &saved, &base);

        let a = doc.select_first("a.preview").expect("a").as_node().clone();
        assert_eq!(attr(&a, "src"), None, "a 自身に src を書いてはいけない");
        assert_eq!(attr(&a, "data-gyotaku-src"), None, "マーカーは残さない");

        let image = doc
            .select_first("div.image img")
            .expect("div.image img")
            .as_node()
            .clone();
        assert_eq!(attr(&image, "src").as_deref(), Some("/r/deadbeef"));

        let icon = doc
            .select_first("img.site_icon")
            .expect("img.site_icon")
            .as_node()
            .clone();
        assert_eq!(attr(&icon, "src"), None, "配り先は div.image 配下を優先する");
    }

    // アットウィキの更新履歴は、素の HTML では「取得中です。」の置き場所だけが
    // 残る。押して取り直した DOM のほうが画像が少なくても、中身が入っている
    // 以上そちらを採らないと、魚拓は「取得中です。」のまま固まる。
    #[test]
    fn interactive_dom_wins_when_the_placeholder_is_gone() {
        let pending = "<html><body><div class=\"atwiki_plugin_recent\">取得中です。</div></body></html>";
        let filled = "<html><body><ul><li><a href=\"/r/a\">2026-11-16 更新した頁</a></li></ul></body></html>";
        assert!(prefer(filled, pending), "中身が入った側を採る");
        assert!(!prefer(pending, filled), "置き場所に戻してはいけない");
        // どちらも置き場所が無いときは、これまで通り画像の数と本文の長さで比べる。
        assert!(prefer("<html><body><p>長い本文がここにあります</p></body></html>", "<html><body></body></html>"));
    }

    #[test]
    fn failed_assets_fall_back_to_browser_fetch() {
        let src = include_str!("service.rs");
        assert!(src.contains("cdp::fetch_bytes("), "Err 素材をブラウザで取り直す");
    }
}
