use anyhow::{bail, Context, Result};
use bytes::Bytes;
use dashmap::DashMap;
use futures::StreamExt;
use reqwest::{redirect::Policy, Client, StatusCode, Url};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::lookup_host;

pub const MAX_HTML: usize = 8 * 1024 * 1024;
/// 素材1点のバイト上限。以前は 3 MiB だったが、Google の製品ロゴ SVG が
/// 3.18 MiB あり（one.google.com の Gemini アイコン）、これを超えると
/// 保存できずに img の src が落ちてアイコンだけ欠けた。総量は
/// MAX_TOTAL_RESOURCES で抑えているので、1点の上限はここまで緩めてよい。
pub const MAX_RESOURCE: usize = 8 * 1024 * 1024;
/// 1ページで取る素材の本数。srcset の解像度候補も1本として数えるため、
/// 画像が多いページ（MediaWiki など）ではあっさり上限に届く。
/// 以前は 48 本だったが、ランキング／一覧系のサイトは1ページに数百枚の
/// サムネイルを並べるため、半分以上の img が src を失って空欄になっていた
/// （ikioi-ranking.com は unique 439枚で 919/964 が空 img になった）。
/// 実質的な歯止めは下の総バイト上限なので、本数はここまで緩めてよい。
/// 512 ではまだ足りない頁がある: Guardian のトップは picture の source が
/// 667 本あり、img の src と合わせると unique 約800本。枠を超えた分は
/// URL の辞書順で切られるため、本文の写真が無作為に欠けた（実測: 122枚中
/// 43枚が src/srcset を失い空欄。第5ラウンド）。2048 まで緩める。
pub const MAX_RESOURCES: usize = 2048;
/// 1ページの素材の総バイト上限。本数上限よりこちらが実質の予算で、
/// 超えた分は保存せずに打ち切る（HTML と CSS は先に取るので残る）。
pub const MAX_TOTAL_RESOURCES: usize = 64 * 1024 * 1024;

const MAX_REDIRECTS: usize = 5;
const CACHE_TTL: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);
// 取得も描画と同じ Chrome の見え方に揃える。
// `webfossil/0.1 …` の独自 UA は丁寧だが、Cloudflare 等のボット判定で
// 弾かれる頁があり、描画経路（CDP は render::UA）と結果が食い違う。
const USER_AGENT: &str = crate::render::UA;

#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Inner>,
}

struct Inner {
    proxy: Option<String>,
    allow_private: bool,
    clients: DashMap<String, (Instant, Client)>,
    dns: DashMap<String, (Instant, Vec<SocketAddr>)>,
}

pub struct Fetched {
    pub final_url: Url,
    pub status: u16,
    pub content_type: String,
    pub body: Bytes,
}

/// 頁取得で送る Accept（従来どおり HTML を優先する）。
const PAGE_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// 画像素材で送る Accept。ブラウザが <img> の取得で送るものに合わせる。
/// HTML を優先する Accept のままだと、内容交渉をする CDN（Imgur 等）が
/// 画像の代わりに HTML の閲覧頁へ飛ばし、その頁が「画像」として保存されて
/// 壊れた絵になる（第18ラウンド実測: i.imgur.com が 200 text/html を返した）。
pub const IMAGE_ACCEPT: &str = "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8";

/// 拡張（ログイン中のブラウザ）から渡される cookie 1点。
/// 素材取得のその場限りで使い、保存もログ出力もしない。
#[derive(Clone)]
pub struct CookiePair {
    pub name: String,
    pub value: String,
    pub domain: String,
}

/// そのホストへ送ってよい cookie だけを Cookie ヘッダに組む。
/// ドメインは末尾一致（leading dot は除く）。空ドメインは送らない。
fn cookie_header(url: &Url, cookies: &[CookiePair]) -> Option<String> {
    let host = url.host_str()?.to_ascii_lowercase();
    let parts: Vec<String> = cookies
        .iter()
        .filter_map(|c| {
            let d = c.domain.trim().trim_start_matches('.').to_ascii_lowercase();
            if d.is_empty() {
                return None;
            }
            if host == d || host.ends_with(&format!(".{d}")) {
                Some(format!("{}={}", c.name, c.value))
            } else {
                None
            }
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

/// 上流が素の HTTP クライアントを拒否したことを表す型付きエラー。
/// 呼び出し側はこれを見分けて、ブラウザ（Chrome）側の取得へ切り替える。
///
/// 実測: Google マップは curl（OpenSSL）も Chrome（BoringSSL）も 200 を返すのに、
/// reqwest + rustls だと Chrome 相当の sec-ch-ua / sec-fetch-* を付けても
/// HTTP/1.1 に落としても 403（1103 バイトの拒否頁）だった。UA でもヘッダでも
/// プロトコルでもなく TLS の見た目で弾かれているので、ヘッダを足す対処では届かない。
#[derive(Debug, Clone)]
pub struct Refused {
    pub status: u16,
    pub url: Url,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hint = match self.status {
            401 | 403 => "（サイト側が自動取得を拒否しました。Cloudflare などのボット対策がある頁は保存できません）",
            429 => "（サイト側がアクセスを絞っています。少し待ってから試してください）",
            503 => "（サイト側が一時的に応答を拒否しています。時間を置いて試してください）",
            _ => "",
        };
        write!(f, "upstream returned HTTP {}{hint}", self.status)
    }
}

impl std::error::Error for Refused {}

struct Once {
    status: StatusCode,
    location: Option<String>,
    content_type: String,
    body: Bytes,
}

impl HttpClient {
    pub fn new(proxy: Option<String>, allow_private: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                proxy,
                allow_private,
                clients: DashMap::new(),
                dns: DashMap::new(),
            }),
        }
    }

    pub fn allow_private(&self) -> bool {
        self.inner.allow_private
    }

    /// Fetch with manual redirects. Every hop is re-resolved and re-checked so a
    /// public host cannot bounce us into the private network.
    pub async fn get(
        &self,
        url: &Url,
        limit: usize,
        referer: Option<&str>,
    ) -> Result<Fetched> {
        self.get_inner(url, limit, None, referer, PAGE_ACCEPT).await
    }

    /// 素材取得用。ボランティア拡張が渡した cookie を、この取得の間だけ使う。
    /// 保存もログ出力もしない（呼び出し側の責任で破棄する）。
    pub async fn get_with_cookies(
        &self,
        url: &Url,
        limit: usize,
        cookies: &[CookiePair],
        referer: Option<&str>,
    ) -> Result<Fetched> {
        self.get_inner(url, limit, Some(cookies), referer, PAGE_ACCEPT).await
    }

    /// 素材取得用。送る Accept を呼び出し側が選ぶ版。
    /// 画像は IMAGE_ACCEPT で頼む（理由は定数のコメント参照）。
    pub async fn get_typed(
        &self,
        url: &Url,
        limit: usize,
        cookies: Option<&[CookiePair]>,
        referer: Option<&str>,
        accept: &str,
    ) -> Result<Fetched> {
        self.get_inner(url, limit, cookies, referer, accept).await
    }

    async fn get_inner(
        &self,
        url: &Url,
        limit: usize,
        cookies: Option<&[CookiePair]>,
        referer: Option<&str>,
        accept: &str,
    ) -> Result<Fetched> {
        let mut current = url.clone();
        for hop in 0..=MAX_REDIRECTS {
            let once = self.once(&current, limit, cookies, referer, accept).await?;
            if once.status.is_redirection() {
                if hop == MAX_REDIRECTS {
                    bail!("too many redirects");
                }
                let location = once.location.context("redirect without Location header")?;
                let next = current.join(&location).context("invalid redirect target")?;
                validate_url(&next)?;
                current = next;
                continue;
            }
            if !once.status.is_success() {
                // 文言は Refused の Display が持つ。型を分けているのは、
                // 呼び出し側が「拒否された」だけを拾ってブラウザ取得へ
                // 切り替えられるようにするため。
                return Err(anyhow::Error::new(Refused {
                    status: once.status.as_u16(),
                    url: current.clone(),
                }));
            }
            return Ok(Fetched {
                final_url: current,
                status: once.status.as_u16(),
                content_type: once.content_type,
                body: once.body,
            });
        }
        bail!("too many redirects")
    }

    async fn once(
        &self,
        url: &Url,
        limit: usize,
        cookies: Option<&[CookiePair]>,
        referer: Option<&str>,
        accept: &str,
    ) -> Result<Once> {
        validate_url(url)?;
        let host = url.host_str().context("missing host")?.to_string();
        let port = url.port_or_known_default().context("missing port")?;
        let addrs = self.resolve(&host, port).await?;
        let client = self.client_for(url, &host, port, &addrs)?;

        let mut req = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, accept)
            .header(reqwest::header::ACCEPT_LANGUAGE, "ja,en;q=0.7");
        if let Some(cookies) = cookies {
            if let Some(value) = cookie_header(url, cookies) {
                req = req.header(reqwest::header::COOKIE, value);
            }
        }
        // サブリソース取得では埋め込み元の頁を Referer に付けるのがブラウザの標準挙動。
        // Referer 無しの取得を 403 で弾く画像 CDN（i.pximg.net 等）でも素材が入るよう、常時付ける。
        if let Some(value) = referer {
            req = req.header(reqwest::header::REFERER, value);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("fetch failed: {e}"))?;
        let status = resp.status();
        let location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        // Content-Length があるなら、本文を読み始める前に上限を判定する。
        // 8 MiB を超える素材（X の動画 mp4 など）は、読み切ってから捨てると
        // 数 MB の転送を丸ごと無駄にするうえ、その1本が素材段の末尾を決めてしまう。
        if let Some(len) = resp.content_length() {
            if len as usize > limit {
                bail!("response exceeds {} bytes", limit);
            }
        }

        let mut body: Vec<u8> = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| anyhow::anyhow!("read failed: {e}"))?;
            if body.len() + chunk.len() > limit {
                bail!("response exceeds {} bytes", limit);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Once {
            status,
            location,
            content_type,
            body: Bytes::from(body),
        })
    }

    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        let key = format!("{host}:{port}");
        if let Some(e) = self.inner.dns.get(&key) {
            if e.0.elapsed() < CACHE_TTL {
                return Ok(e.1.clone());
            }
        }
        let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            let it = lookup_host((host, port))
                .await
                .with_context(|| format!("DNS lookup failed for {host}"))?;
            it.collect()
        };
        if addrs.is_empty() {
            bail!("no addresses for {host}");
        }
        if !self.inner.allow_private {
            for a in &addrs {
                if !is_public_ip(&a.ip()) {
                    bail!("blocked non-public address for {host}");
                }
            }
        }
        self.inner.dns.insert(key, (Instant::now(), addrs.clone()));
        Ok(addrs)
    }

    fn client_for(
        &self,
        url: &Url,
        host: &str,
        port: u16,
        addrs: &[SocketAddr],
    ) -> Result<Client> {
        let key = format!("{}://{}:{}", url.scheme(), host, port);
        if let Some(e) = self.inner.clients.get(&key) {
            if e.0.elapsed() < CACHE_TTL {
                return Ok(e.1.clone());
            }
        }
        let mut b = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            // 素材は RESOURCE_CONCURRENCY（既定 8、常設は 24）で並列に取る。
            // 同じ画像 CDN へ同時に 20 本以上出るのに idle を 4 本しか持たないと、
            // 波ごとに接続を作り直して TLS ハンドシェイクを払い直す（X の素材 56 点で実測 1044ms）。
            .pool_max_idle_per_host(32)
            .https_only(false);
        match &self.inner.proxy {
            Some(p) => {
                b = b.proxy(reqwest::Proxy::all(p).context("invalid proxy URL")?);
            }
            None => {
                b = b.no_proxy();
            }
        }
        if host.parse::<IpAddr>().is_err() {
            b = b.resolve_to_addrs(host, addrs);
        }
        let client = b.build().context("build http client")?;
        if self.inner.clients.len() > 128 {
            self.inner.clients.clear();
        }
        self.inner.clients.insert(key, (Instant::now(), client.clone()));
        Ok(client)
    }
}

pub fn validate_url(url: &Url) -> Result<()> {
    match url.scheme() {
        "http" | "https" => {}
        s => bail!("unsupported scheme: {s}"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("credentials in URL are not allowed");
    }
    let host = url.host_str().context("missing host")?;
    if host.is_empty() {
        bail!("empty host");
    }
    if url.port() == Some(0) {
        bail!("port 0 is not allowed");
    }
    Ok(())
}

pub fn is_public_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(*v4),
        IpAddr::V6(v6) => is_public_v6(*v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    if o[0] == 0 || o[0] == 10 || o[0] == 127 {
        return false;
    }
    if o[0] == 100 && (o[1] & 0xc0) == 64 {
        return false;
    }
    if o[0] == 169 && o[1] == 254 {
        return false;
    }
    if o[0] == 172 && (o[1] & 0xf0) == 16 {
        return false;
    }
    if o[0] == 192 && o[1] == 168 {
        return false;
    }
    if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        return false;
    }
    if o[0] == 192 && o[1] == 0 && o[2] == 2 {
        return false;
    }
    if o[0] == 198 && (o[1] & 0xfe) == 18 {
        return false;
    }
    if o[0] == 198 && o[1] == 51 && o[2] == 100 {
        return false;
    }
    if o[0] == 203 && o[1] == 0 && o[2] == 113 {
        return false;
    }
    if o[0] == 192 && o[1] == 88 && o[2] == 99 {
        return false;
    }
    if o[0] >= 224 {
        return false;
    }
    true
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_v4(v4);
    }
    let s = ip.segments();
    if (s[0] & 0xe000) != 0x2000 {
        return false;
    }
    if s[0] == 0x2001 && s[1] == 0x0db8 {
        return false;
    }
    if s[0] == 0x2001 && s[1] == 0x0000 {
        return false;
    }
    if s[0] == 0x2002 {
        return false;
    }
    if s[0] == 0x0064 && s[1] == 0xff9b {
        return false;
    }
    true
}
