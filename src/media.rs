//! 動画の実体を取り出す: yt-dlp に一度だけ頼む。
//!
//! JS で組み上がる動画ページは、描画後の DOM に実体の URL が残らない。
//! YouTube は serverAbrStreamingUrl（SABR 配信）だけで、streamingData の
//! adaptiveFormats にも url / signatureCipher が無い。署名付き URL は JS の中だけで
//! 作られ、DOM には出てこない。そこで動画ページだと分かった時だけ yt-dlp を 1 回
//! 起動し、動画と音声をまとめた mp4 を素材として保存する（YouTube の progressive
//! itag 18 は既に配られておらず、動画と音声が別々にしか取れないので merge が要る）。
//! 失敗しても魚拓は続ける（サムネイルだけの静止画になる）。
//!
//! 非開示の方針: yt-dlp のキャッシュは切って（--no-cache-dir）作業ディレクトリは
//! 呼び出しごとに作り直して必ず消すので、見に行った URL はディスクに残らない。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use reqwest::Url;
use tokio::process::Command;

/// 保存する動画の上限。魚拓 1 枚が数百 MB にならないための歯止め。
pub const MAX_BYTES: u64 = 24 * 1024 * 1024;
/// 取り出しの上限時間。実測は 720p で 6〜20 秒（通信次第）。
pub const TIMEOUT: Duration = Duration::from_secs(90);
/// 画質の指定。720p までの mp4 を優先し、無ければ素直に最良を取る。
const FORMAT: &str = "bv*[height<=720][ext=mp4]+ba[ext=m4a]/b[ext=mp4]/b";
/// 背景埋め込み動画の取り方。360p までの無音 mp4（音声は要らないので混ぜない）。
const HERO_FORMAT: &str = "bv*[height<=360][ext=mp4]/b[ext=mp4][height<=360]/b[height<=360]";
/// 背景埋め込み動画の上限。360p 無音で数MB〜十数MBが目安（併せて総量上限が効く）。
const HERO_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// これより長い背景動画は全長を取らない（360p でも数十MB・数十秒かかる）。
const HERO_FULL_MAX_SECONDS: u64 = 120;
/// 仮の素材 URL。実在しないドメイン（.invalid は RFC 2606 で予約）なので、
/// 置換前に外へ出ることはない。
const SEED: &str = "https://media.webfossil.invalid/extracted.mp4";

const MODE_OFF: u8 = 0;
const MODE_AUTO: u8 = 1;
const MODE_ALWAYS: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(MODE_AUTO);

/// CLI の --media を受け取る。auto|off|always 以外は auto。
pub fn set_mode(spec: &str) {
    let mode = match spec.trim().to_ascii_lowercase().as_str() {
        "off" | "none" | "never" => MODE_OFF,
        "always" | "on" | "force" => MODE_ALWAYS,
        _ => MODE_AUTO,
    };
    MODE.store(mode, Ordering::Relaxed);
}

pub fn mode_is_off() -> bool {
    MODE.load(Ordering::Relaxed) == MODE_OFF
}

pub fn mode_label() -> &'static str {
    match MODE.load(Ordering::Relaxed) {
        MODE_OFF => "off",
        MODE_ALWAYS => "always",
        _ => "auto",
    }
}

/// 本文に動画・音声の再生要素があるか。
///
/// JS で描いた後の DOM を見るので、プレイヤーを JS で作るサイトでも拾える。
pub fn page_has_media(html: &str) -> bool {
    contains_ci(html, "<video") || contains_ci(html, "<audio") || contains_ci(html, "og:video")
}

/// 抽出した動画に付ける仮の URL。
pub fn seed_url() -> Url {
    Url::parse(SEED).expect("固定の URL 文字列")
}

#[derive(Clone, Debug)]
pub struct Extracted {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// ページから動画を 1 本取り出す。取れなければ None（呼び出し側は魚拓を続ける）。
pub async fn extract(page: &Url, proxy: Option<&str>) -> Option<Extracted> {
    let bin = binary();
    let dir = work_dir();
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        eprintln!("[webfossil] 動画の作業ディレクトリを作れない: {e}");
        return None;
    }
    let found = run(&bin, page, proxy, &dir, FORMAT, MAX_BYTES, &[]).await;
    // URL をディスクに残さないため、成功しても失敗しても必ず消す。
    if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
        eprintln!("[webfossil] 動画の作業ディレクトリを消せない: {e}");
    }
    found
}

/// 埋め込み枠の動画（YouTube）を 1 本だけ、最大 360p・無音の mp4 で取り出す。
/// 背景動画の差し替え用なので音声は要らない。長すぎるものは全長を取らず、
/// 先頭 30 秒だけを切り出してループ再生用の素材にする（数MB・数秒で済む）。
pub async fn fetch_youtube(video_id: &str, proxy: Option<&str>) -> Option<Extracted> {
    let page = youtube_watch_url(video_id)?;
    let bin = binary();
    let dir = work_dir();
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        eprintln!("[webfossil] 動画の作業ディレクトリを作れない: {e}");
        return None;
    }
    let duration = probe_duration(&bin, &page, proxy).await;
    let extra = hero_download_args(duration);
    let found = run(&bin, &page, proxy, &dir, HERO_FORMAT, HERO_MAX_BYTES, &extra).await;
    if let Err(e) = tokio::fs::remove_dir_all(&dir).await {
        eprintln!("[webfossil] 動画の作業ディレクトリを消せない: {e}");
    }
    found
}

/// 動画の長さを秒で探る。取れなければ None（全長をそのまま取りに行く）。
async fn probe_duration(bin: &str, page: &Url, proxy: Option<&str>) -> Option<u64> {
    let mut cmd = Command::new(bin);
    cmd.arg("--no-warnings")
        .arg("--no-playlist")
        .arg("--no-cache-dir")
        .arg("--socket-timeout")
        .arg("8")
        .arg("--print")
        .arg("%(duration)s")
        .arg("-s");
    if let Some(p) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        cmd.arg("--proxy").arg(p);
    }
    cmd.arg("--")
        .arg(page.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = cmd.spawn().ok()?;
    let out = tokio::time::timeout(TIMEOUT, child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .parse::<f64>()
        .ok()
        .map(|v| v as u64)
}

/// 長い背景動画は先頭だけ切り出してループ素材にする（全長 360p は数十MBになり得る）。
fn hero_download_args(duration: Option<u64>) -> Vec<&'static str> {
    match duration {
        Some(d) if d > HERO_FULL_MAX_SECONDS => vec!["--download-sections", "*0-30"],
        _ => Vec::new(),
    }
}

fn youtube_watch_url(video_id: &str) -> Option<Url> {
    if video_id.is_empty()
        || video_id.len() > 64
        || !video_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Url::parse(&format!("https://www.youtube.com/watch?v={video_id}")).ok()
}

/// yt-dlp の場所。WEBFOSSIL_YTDLP で差し替えられる。
fn binary() -> String {
    match std::env::var("WEBFOSSIL_YTDLP") {
        Ok(v) if !v.trim().is_empty() => return v.trim().to_string(),
        _ => {}
    }
    // systemd のユーザーサービスなど、ログインシェルの PATH が効かない
    // 起動環境では素の "yt-dlp" が見つからず、動画の取り出しが黙って
    // 死ぬ（実測: 本番サービスで No such file or directory）。
    // 置き場所の定番である ~/.local/bin を素の名前より先に見る。
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = PathBuf::from(home).join(".local/bin/yt-dlp");
        if candidate.is_file() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "yt-dlp".to_string()
}

fn work_dir() -> PathBuf {
    std::env::temp_dir().join(format!("webfossil-media-{}", crate::util::new_id()))
}

async fn run(
    bin: &str,
    page: &Url,
    proxy: Option<&str>,
    dir: &Path,
    format: &str,
    max_bytes: u64,
    extra: &[&str],
) -> Option<Extracted> {
    let mut cmd = Command::new(bin);
    cmd.arg("--no-warnings")
        .arg("--no-playlist")
        .arg("--no-progress")
        .arg("--no-cache-dir")
        .arg("--socket-timeout")
        .arg("8")
        .arg("--retries")
        .arg("1")
        .arg("--max-filesize")
        .arg(max_bytes.to_string())
        .arg("--merge-output-format")
        .arg("mp4")
        .arg("-f")
        .arg(format);
    for a in extra {
        cmd.arg(a);
    }
    if let Some(p) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        cmd.arg("--proxy").arg(p);
    }
    cmd.arg("-o")
        .arg(dir.join("v.%(ext)s"))
        .arg("--")
        .arg(page.as_str())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            eprintln!("[webfossil] 動画の取り出しを始められない ({bin}): {e}");
            return None;
        }
    };
    let output = match tokio::time::timeout(TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            eprintln!("[webfossil] 動画の取り出しに失敗: {e}");
            return None;
        }
        Err(_) => {
            eprintln!("[webfossil] 動画の取り出しが {} 秒で終わらないので諦めた", TIMEOUT.as_secs());
            return None;
        }
    };
    if !output.status.success() {
        let note = String::from_utf8_lossy(&output.stderr);
        let last = note.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        eprintln!("[webfossil] yt-dlp が異常終了 ({:?}): {last}", output.status.code());
        return None;
    }
    let (path, name) = pick_output(dir)?;
    let bytes = tokio::fs::read(&path).await.ok()?;
    if bytes.is_empty() || bytes.len() as u64 > max_bytes {
        return None;
    }
    Some(Extracted {
        bytes,
        mime: mime_for(&name),
    })
}

/// 作業ディレクトリに落ちた成果物のうち一番大きいものを選ぶ。
fn pick_output(dir: &Path) -> Option<(PathBuf, String)> {
    let mut best: Option<(PathBuf, String, u64)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("v.") || name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        if best.as_ref().map(|(_, _, s)| size > *s).unwrap_or(true) {
            best = Some((entry.path(), name, size));
        }
    }
    best.map(|(path, name, _)| (path, name))
}

fn mime_for(name: &str) -> String {
    mime_guess::from_path(name)
        .first_raw()
        .unwrap_or("video/mp4")
        .to_string()
}

/// 大文字小文字を無視した部分一致。1.3MB の本文でも余計な複製を作らない。
fn contains_ci(hay: &str, needle: &str) -> bool {
    let hay = hay.as_bytes();
    let needle = needle.as_bytes();
    if needle.is_empty() || hay.len() < needle.len() {
        return false;
    }
    hay.windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_has_media_finds_players() {
        assert!(page_has_media("<div><VIDEO controls></VIDEO></div>"));
        assert!(page_has_media("<audio src=x>"));
        assert!(page_has_media("<meta property=\"og:video\" content=\"x\">"));
        assert!(!page_has_media("<div>動画はありません</div>"));
    }

    #[test]
    fn youtube_watch_url_rejects_garbage() {
        assert!(youtube_watch_url("ZCAnLxRvNNc").is_some());
        assert!(youtube_watch_url("../etc/passwd").is_none());
        assert!(youtube_watch_url("").is_none());
        assert!(youtube_watch_url("a b").is_none());
    }

    #[test]
    fn hero_download_args_excerpt_only_long_videos() {
        assert_eq!(hero_download_args(Some(1305)), vec!["--download-sections", "*0-30"]);
        assert!(hero_download_args(Some(30)).is_empty());
        assert!(hero_download_args(None).is_empty());
    }

    #[test]
    fn seed_url_is_round_trip_stable() {
        // 保存した鍵（Url::to_string）と差し込む src が同じ文字列でなければ
        // apply_rewrites が素材を見つけられない。
        assert_eq!(seed_url().as_str(), SEED);
        assert_eq!(seed_url().to_string(), SEED);
    }
}
