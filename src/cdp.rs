//! 取得のときにだけ Chrome を操作して、遅延読み込みと折りたたみを開く。
//!
//! ビューポートの外にある画像は読み込まれず、返信は畳まれたまま DOM に本文が無い。
//! 魚拓の閲覧側は script を止めてあるので、保存したあとで埋まることはない。
//! そこで取得のときだけ CDP（--remote-debugging-pipe）でスクロールとクリックを
//! 済ませてから DOM を引き取る。合図は「コメント欄がある」「src の無い img がある」
//! 「#more-replies がある」「押すと本文が増えるボタンがある」という一般的な痕跡だけで、
//! サイトごとの分岐はしない。

use crate::render::chrome_path;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::collections::HashSet;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 操作込みキャプチャで読み込みが落ち着くのを待つ既定の時間。
///
/// 12 秒では足りない回線がある。note.com を実測すると 0〜12 秒は通信すら
/// 始まらず、13 秒でようやく描画、37 秒で完了した。22 秒まで待てば本文が入る。
pub const DEFAULT_SETTLE_MS: u64 = 22000;
/// 1 往復の応答待ちの上限（操作スクリプトは 20 秒ほど走る）。
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// 引き取る DOM の上限。暴走した頁でメモリを食い潰さないための歯止め。
const MAX_DOM_BYTES: usize = 24 * 1024 * 1024;
/// 「取得中です。」の置き場所が実体に変わるのを待つ上限。
const PENDING_WAIT_MS: u64 = 8000;
/// 画面に見えている「取得中」系の語の残り数を数える。0 なら実体化済み。
const PENDING_PROBE_JS: &str = r##"(() => {
  const t = document.body ? document.body.innerText : "";
  const hits = t.match(/取得中|読み込み中|読込中|ロード中/g);
  return hits ? hits.length : 0;
})()"##;


/// Chrome のプロファイル置き場と、永続するかどうか。
///
/// 以前は取得のたびに使い捨ての作業ディレクトリを作っていたため、cookie が
/// 一切残らず、どの頁も「初回訪問の知らないブラウザ」として開かれていた。
/// Cloudflare の確認を一度通っても cf_clearance が残らないので、次も確認画面に
/// 当たる。WebFossil 専用の永続プロファイルに変え、通った状態を持ち回る。
///
/// 環境変数 WEBFOSSIL_CHROME_PROFILE で置き場を上書きできる。"temp" を渡すと
/// 従来の使い捨てに戻る（切り分け用）。
fn profile_dir() -> (std::path::PathBuf, bool) {
    match std::env::var("WEBFOSSIL_CHROME_PROFILE") {
        Ok(v) => {
            let v = v.trim();
            if v.eq_ignore_ascii_case("temp") || v.eq_ignore_ascii_case("off") {
                (
                    std::env::temp_dir()
                        .join(format!("webfossil-cdp-{}", crate::util::new_id())),
                    false,
                )
            } else if v.is_empty() {
                (std::path::PathBuf::from("data/chrome-profile"), true)
            } else {
                (std::path::PathBuf::from(v), true)
            }
        }
        Err(_) => (std::path::PathBuf::from("data/chrome-profile"), true),
    }
}

/// 永続プロファイルを使う Chrome は同時に 1 本だけにする門番。
///
/// 同じ user-data-dir を 2 本の Chrome が同時に開くと、後発はプロファイルの
/// ロックで起動に失敗する。温め中の Chrome も含めて、プロファイルを使う間は
/// このロックを持ち続ける（Spawned が保持する）。
static PROFILE_GATE: OnceLock<ProfileGate> = OnceLock::new();

fn profile_gate() -> &'static ProfileGate {
    PROFILE_GATE.get_or_init(|| ProfileGate {
        busy: Mutex::new(false),
    })
}

/// 門番の実体。std の MutexGuard はスレッドを跨げない（!Send）ので、
/// 握る側は「使用中」の旗だけを持ち回り、解放は印を落とすことで行う。
struct ProfileGate {
    busy: Mutex<bool>,
}

/// 門番を握っている印。落とすと解放される。
struct GateHold;

impl ProfileGate {
    fn try_acquire(&self) -> Option<GateHold> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if *busy {
            None
        } else {
            *busy = true;
            Some(GateHold)
        }
    }

    fn is_busy(&self) -> bool {
        *self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn release(&self) {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        *busy = false;
    }
}

impl Drop for GateHold {
    fn drop(&mut self) {
        profile_gate().release();
    }
}

/// 永続プロファイルが使用中か（温め枠に戻るのを待つべきかの判断に使う）。
fn profile_busy() -> bool {
    profile_gate().is_busy()
}

/// 起動直後: 前回のプロセスが残した Chrome がプロファイルを握っていないか
/// 調べ、握っていれば終わらせる。
///
/// 温め Chrome はサービスを再起動しても生き残ることがあり、残ると新しい
/// Chrome が同じプロファイルを開けず、描画が全面失敗する（実測: 再起動の
/// たびに発生し、その間の魚拓が素の HTML だけになった。第6ラウンド）。
/// 起動直後なら、このプロファイルを使う Chrome は定義上すべて前回の残留。
/// ロックの指す PID の cmdline が、このプロファイルを使う Chrome の
/// ときだけ終わらせる（無関係なプロセスには触らない）。
pub fn cleanup_stale_profile_chrome() {
    let (dir, persistent) = profile_dir();
    if !persistent {
        return;
    }
    let target = match std::fs::read_link(dir.join("SingletonLock")) {
        Ok(t) => t.to_string_lossy().into_owned(),
        Err(_) => return,
    };
    let Some(pid) = stale_lock_pid(&target) else {
        return;
    };
    if pid == std::process::id() {
        return;
    }
    let cmdline = match std::fs::read_to_string(format!("/proc/{pid}/cmdline")) {
        Ok(c) => c.replace('\0', " "),
        Err(_) => return, // もう居ない
    };
    if !(cmdline.contains("chrome") || cmdline.contains("brave"))
        || !cmdline_uses_profile(&cmdline, &dir, pid)
    {
        return;
    }
    eprintln!(
        "[webfossil] 前回の Chrome がプロファイルを握ったまま残っていたので終わらせます（PID {pid}）"
    );
    let _ = std::process::Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status();
    for _ in 0..20 {
        if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let _ = std::process::Command::new("kill")
        .arg("-KILL")
        .arg(pid.to_string())
        .status();
}

/// SingletonLock のリンク先（"ホスト名-PID"）から PID を取り出す。
fn stale_lock_pid(target: &str) -> Option<u32> {
    target.rsplit('-').next()?.parse().ok()
}

/// そのプロセスの user-data-dir が、調べているプロファイルと同じか。
/// 相対指定はプロセスの CWD 基準で解決して比べる。
fn cmdline_uses_profile(cmdline: &str, dir: &std::path::Path, pid: u32) -> bool {
    let Some(udd) = cmdline
        .split_whitespace()
        .find_map(|a| a.strip_prefix("--user-data-dir="))
    else {
        return false;
    };
    let udd_path = std::path::PathBuf::from(udd);
    let resolved = if udd_path.is_absolute() {
        udd_path
    } else {
        match std::fs::read_link(format!("/proc/{pid}/cwd")) {
            Ok(cwd) => cwd.join(udd_path),
            Err(_) => return false,
        }
    };
    let canon = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canon(&resolved) == canon(dir)
}

/// headed で開くか。環境変数 WEBFOSSIL_CHROME_HEADED=1 のときだけ。
///
/// --headless=new は通常の利用と見え方が違い、ボット確認を出されやすい。
/// Xvfb のような仮想画面の上で headed で開くと、通常のブラウザと同じ描画になる。
fn chrome_headed() -> bool {
    std::env::var("WEBFOSSIL_CHROME_HEADED")
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            v == "1" || v == "true" || v == "on"
        })
        .unwrap_or(false)
}

/// 実際に起動する Chrome の版数に合わせた UA。
///
/// 固定の古い版数（Chrome/141）を名乗り続けると、実物（157）との食い違い自体が
/// 検出の手掛かりになる。起動前に `chrome --version` で実物を読み、取れなければ
/// 従来の固定 UA に落とす。
fn chrome_ua(chrome: &std::path::Path) -> String {
    static CACHE: OnceLock<String> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            if let Ok(out) = Command::new(chrome).arg("--version").output() {
                let text = String::from_utf8_lossy(&out.stdout);
                for tok in text.split_whitespace() {
                    let digit = tok
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_digit())
                        .unwrap_or(false);
                    if digit && tok.contains('.') {
                        return format!(
                            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{tok} Safari/537.36"
                        );
                    }
                }
            }
            crate::render::UA.to_string()
        })
        .clone()
}

/// 押すと本文が増える操作子の語。INTERACT_JS の EXPAND_WORDS と同じ並びを保つこと。
pub const EXPAND_WORDS: [&str; 10] = [
    "もっと見る",
    "もっと読む",
    "続きを読む",
    "すべて表示",
    "全て表示",
    "もっと表示",
    "その他の回答",
    "回答をもっと見る",
    "返信をすべて",
    "コメントをすべて",
];

/// 押してはいけない操作子の語。ログインや会員登録の導線は、押しても本文が増えず、
/// ログイン画面へ飛ばされるだけなので、展開の対象から外す。
pub const EXPAND_DENY_WORDS: [&str; 12] = [
    "ログイン",
    "ログオン",
    "サインイン",
    "ログアウト",
    "会員登録",
    "新規登録",
    "無料登録",
    "認証",
    "パスワード",
    "アカウント",
    "メールアドレス",
    "登録する",
];

fn has_expand_word(text: &str) -> bool {
    if EXPAND_DENY_WORDS.iter().any(|w| text.contains(w)) {
        return false;
    }
    EXPAND_WORDS.iter().any(|w| text.contains(w))
}

/// 押せそうな要素の中に展開の語が入っているか。
///
/// 本文の地の文や script の JSON に同じ語が出ていても、押せないものを操作しても
/// 何も増えない。ボタン・summary・role="button" の中だけを見る。
pub fn has_expand_hint(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    // 日本語の頁は 1 文字が複数バイトなので、文字境界を跨がないようバイト列で窓を切る。
    let hay = lower.as_bytes();
    for (open, close) in [
        (&b"<button"[..], &b"</button>"[..]),
        (&b"<summary"[..], &b"</summary>"[..]),
    ] {
        let mut from = 0usize;
        while from < hay.len() {
            let Some(p) = find_bytes(&hay[from..], open) else { break };
            let start = from + p;
            let end = match find_bytes(&hay[start..], close) {
                Some(e) => start + e + close.len(),
                None => (start + 4000).min(hay.len()),
            };
            if has_expand_word(&lossy(hay, start, end)) {
                return true;
            }
            from = start + open.len();
        }
    }
    // role="button" の div は閉じタグで括れないので、開始タグから 400 字だけを見る。
    let mut from = 0usize;
    while from < hay.len() {
        let Some(p) = find_bytes(&hay[from..], b"role=\"button\"") else { break };
        let start = from + p;
        let end = (start + 400).min(hay.len());
        if has_expand_word(&lossy(hay, start, end)) {
            return true;
        }
        from = start + 1;
    }
    false
}

/// バイト位置で切った窓を、文字境界を跨いでも落ちない形で読む。
fn lossy(hay: &[u8], start: usize, end: usize) -> String {
    let from = start.min(hay.len());
    let to = end.min(hay.len()).max(from);
    String::from_utf8_lossy(&hay[from..to]).into_owned()
}

/// サイトの JS が後から差し替える「取得中」の置き場所か。
///
/// サーバが返す HTML には「取得中です。」だけが入っていて、一覧の実体は
/// 読み込み後に AJAX で差し込まれる頁がある（アットウィキの更新履歴など）。
/// これを素の HTML のまま保存すると、魚拓では永久に「取得中です。」で止まる。
const PENDING_WORDS: [&str; 4] = ["取得中", "読み込み中", "読込中", "ロード中"];

pub fn has_pending_hint(dom: &str) -> bool {
    PENDING_WORDS.iter().any(|w| dom.contains(w))
}

/// SPA が API 失敗のままエラー表示で固まっていないか。
///
/// Misskey のノート頁は、ノート取得 API が失敗すると本文の場所に
/// 「問題が発生しました」のプレースホルダが出たまま固まり、その状態が
/// 魚拓になっていた（実測: 2026-12-22 の misskey.io ノート）。
/// エラー表示とみたら一度だけ開き直して取り直す印として使う。
/// 記事本文に同じ文言が現れる頁でも誤検知しうるが、取り直し側は
/// 「エラーが消えた方か、中身の多い方」だけを採用するので実害は待ち時間だけ。
pub fn has_app_error(dom: &str) -> bool {
    if dom.contains("問題が発生しました") || dom.contains("エラーが発生しました") {
        return true;
    }
    dom.to_ascii_lowercase().contains("something went wrong")
}

/// 素の HTML がインタースティシャルやボット確認画面そのものか。
///
/// Amazon の「ショッピングを続ける」や Cloudflare の確認画面は HTTP 200 で
/// 返ってくるため、状態コードでは見分けられない。素のまま保存すると中身の
/// 無い魚拓になるので、描画＋通常導線の通過へ回す印として使う。
pub fn looks_interstitial(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    if lower.contains("just a moment")
        || lower.contains("challenges.cloudflare.com")
        || lower.contains("__cf_chl")
        || lower.contains("ブラウザを確認しています")
        || lower.contains("接続の安全性を確認しています")
    {
        return true;
    }
    has_gate_hint(dom)
}

/// 「ショッピングを続ける」の関門が HTML にあるか。
///
/// 通常頁のナビにも同じ文言のリンクがあるため、語だけでは数えない。
/// validateCaptcha フォームがあるか、押せる要素の中に語があり頁全体が
/// 小さい（関門頁は数 KB、本編は数百 KB）ときだけ印とみる。
pub fn has_gate_hint(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    if lower.contains("validatecaptcha") || lower.contains("errors_page") {
        return true;
    }
    // Amazon のチェックボックス型チェックポイント（TMMS）。フォームは
    // ページ全体（ヘッダ・フッタ付き）で返ってくるため下のサイズ上限に
    // 掛かって素通りし、確認画面そのものが魚拓になっていた（検索頁で実測）。
    // 専用 ID は通常頁には現れないので、サイズに関係なく関門とみる。
    if lower.contains("tmms-challenge")
        || lower.contains("checkpointform")
        || lower.contains("continuecheck")
    {
        return true;
    }
    if dom.len() > 100_000 {
        return false;
    }
    let hay = dom.as_bytes();
    for (open, close) in [
        (&b"<button"[..], &b"</button>"[..]),
        (&b"<form"[..], &b"</form>"[..]),
    ] {
        let mut from = 0usize;
        while from < hay.len() {
            let Some(p) = find_bytes(&hay[from..], open) else {
                break;
            };
            let start = from + p;
            let end = match find_bytes(&hay[start..], close) {
                Some(e) => start + e + close.len(),
                None => (start + 4000).min(hay.len()),
            };
            if lossy(hay, start, end).contains("ショッピングを続ける") {
                return true;
            }
            from = start + open.len();
        }
    }
    // input の value 属性にボタン文言が入る型（<input type="submit" value="…" >）。
    let mut from = 0usize;
    while from < hay.len() {
        let Some(p) = find_bytes(&hay[from..], b"<input") else {
            break;
        };
        let start = from + p;
        let end = (start + 600).min(hay.len());
        if lossy(hay, start, end).contains("ショッピングを続ける") {
            return true;
        }
        from = start + 1;
    }
    false
}

/// 全画面を半透明で覆う告知モーダルが HTML に居るか。
///
/// 初訪問者向けのお知らせ（「新機能が実装されました。」など）は、素直に取得すると
/// 頁全体を暗く覆ったまま保存され、魚拓では本文が読めず押しても覆いに吸われる。
/// 覆いがある頁は操作つきの取得へ回して、取得のうちに閉じてから引き取る。
pub fn has_cover_layer(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    // 日本語の頁は 1 文字が複数バイトなので、文字境界を跨がないようバイト列で窓を切る。
    let hay = lower.as_bytes();
    let marker = b"z-index:";
    let mut from = 0usize;
    while let Some(p) = find_bytes(&hay[from..], marker) {
        let at = from + p;
        // 同じ style 属性の中に「固定・全画面・半透明」が揃っているかだけを見る。
        let start = at.saturating_sub(300);
        let end = (at + 40).min(hay.len());
        let near = String::from_utf8_lossy(&hay[start..end]);
        let fixed = near.contains("position: fixed") || near.contains("position:fixed");
        let dim = near.contains("rgba(0, 0, 0, 0.")
            || near.contains("rgba(0,0,0,0.")
            || near.contains("rgba(0, 0, 0,.5)")
            || near.contains("rgba(0,0,0,.5)");
        if fixed && dim {
            let tail_end = (at + marker.len() + 16).min(hay.len());
            let tail = String::from_utf8_lossy(&hay[at + marker.len()..tail_end]);
            let digits: String = tail.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.parse::<u32>().map(|n| n >= 1000).unwrap_or(false) {
                return true;
            }
        }
        from = at + marker.len();
    }
    false
}

/// ASCII のバイト列から探す。マルチバイト文字を含む頁でも安全に位置を返す。
fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 押すと中身が湧くメニューのボタンが、閉じたまま HTML に残っているか。
///
/// note.com のカテゴリの矢印のようなボタンは、押した瞬間に body の直下へ
/// 中身（リンクの並んだパネル）を作る。素の HTML には中身が無いので、
/// 操作つきの取得へ回さないと、魚拓では押しても何も起きない。
pub fn has_collapsed_menu(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    // ナビゲーションの中の「閉じている」ボタンだけを見る（本文のアコーディオンは対象外）。
    if !lower.contains("<nav") {
        return false;
    }
    let hay = lower.as_bytes();
    let mut closed = 0usize;
    for needle in [&b"aria-expanded=\"false\""[..], &b"aria-expanded='false'"[..]] {
        let mut from = 0usize;
        while let Some(at) = find_bytes(&hay[from..], needle) {
            closed += 1;
            if closed >= 2 {
                return true;
            }
            from += at + needle.len();
        }
    }
    false
}

/// 追いキャプチャが要るか。サイト名ではなく遅延読み込みの痕跡だけを見る。
pub fn needs_interaction(dom: &str) -> bool {
    let lower = dom.to_ascii_lowercase();
    // インタースティシャルや確認画面そのものは、通らないと中身が入らない。
    if looks_interstitial(dom) {
        return true;
    }
    // 再生が終わった直後のプレイヤーは「N 秒後に次の動画」の案内を出したまま固まる。
    // --dump-dom では JS を差し込めないので、動画を含む頁は操作つきの取得へ回して、
    // 代表フレームへ戻すところまでを取得のうちに済ませる（配信時に隠さない）。
    if lower.contains("<video") {
        return true;
    }
    // 全画面を半透明で覆う告知モーダルは、閉じないまま引き取ると魚拓が暗いままになる。
    if has_cover_layer(dom) {
        return true;
    }
    // 押すと body の直下に中身を湧かせるメニュー（カテゴリの矢印など）は、
    // 閉じたままの HTML には中身が無い。操作つきの取得で一度開いて控えないと、
    // 魚拓では押しても何も出ない。
    if has_collapsed_menu(dom) {
        return true;
    }
    // 遅延読み込みの画像は、コメント欄の有無に関係なく画面外のまま残る。
    // Google の検索結果のように favicon を後から差し込む頁は、ここで拾わないと
    // 空の img だけが保存されて「アイコンが欠けた」魚拓になる。
    if unfilled_images(dom) > 0 {
        return true;
    }
    // 「もっと見る」「その他の回答をもっと見る」のようなボタンは、押したときに
    // サイトの JS が本文を差し込む。コメント欄の無い頁（知恵袋の追加回答など）は
    // ここで拾わないと、増える前の本文だけが保存されて開けない魚拓になる。
    if has_expand_hint(dom) {
        return true;
    }
    // 「取得中です。」だけの置き場所は、読み込み後にサイトの JS が差し替える。
    // 操作つきの取得へ回さないと、置き場所だけが保存される。
    if has_pending_hint(dom) {
        return true;
    }
    let has_comments = lower.contains(r##"id="comments""##) || lower.contains(r##"id='comments'"##);
    if !has_comments {
        return false;
    }
    lower.contains(r##"id="more-replies""##) || lower.contains(r##"id='more-replies'"##)
}

/// `needs_interaction` が真になった理由を短く返す（ログ用。判定には使わない）。
///
/// 「なぜ操作つきの取得に回ったのか」がログに無いと、所要時間が伸びたときに
/// どの判定が効いたのかを実測から切り分けられない。
pub fn interaction_reasons(dom: &str) -> String {
    let lower = dom.to_ascii_lowercase();
    let mut why: Vec<&str> = Vec::new();
    if lower.contains("<video") {
        why.push("動画");
    }
    if has_cover_layer(dom) {
        why.push("覆い");
    }
    if unfilled_images(dom) > 0 {
        why.push("空img");
    }
    if has_expand_hint(dom) {
        why.push("展開");
    }
    if has_pending_hint(dom) {
        why.push("取得中");
    }
    if looks_interstitial(dom) {
        why.push("関門");
    }
    if has_collapsed_menu(dom) {
        why.push("カテゴリ");
    }
    let has_comments = lower.contains(r##"id="comments""##) || lower.contains(r##"id='comments'"##);
    let more_replies =
        lower.contains(r##"id="more-replies""##) || lower.contains(r##"id='more-replies'"##);
    if has_comments && more_replies {
        why.push("畳まれた返信");
    }
    if why.is_empty() {
        "なし".to_string()
    } else {
        why.join("+")
    }
}

/// src も srcset も持たない img の数。遅延読み込みで中身が入っていない印。
pub fn unfilled_images(dom: &str) -> usize {
    img_counts(dom).1
}

/// img を (中身が入っている数, 入っていない数) で返す。上限は各 512。
pub fn img_counts(dom: &str) -> (usize, usize) {
    let mut filled = 0usize;
    let mut empty = 0usize;
    let mut rest = dom;
    while let Some(pos) = rest.find("<img") {
        let tail = &rest[pos..];
        let end = tail.find('>').map(|e| e + 1).unwrap_or(tail.len());
        let tag = tail[..end].to_ascii_lowercase();
        if tag.contains(" src=") || tag.contains(" srcset=") {
            filled += 1;
        } else {
            empty += 1;
        }
        if filled > 512 && empty > 512 {
            break;
        }
        rest = &tail[end..];
    }
    (filled, empty)
}

/// Chrome を CDP で操作し、スクロールとクリックを済ませた DOM を返す。
pub async fn capture(url: &str, settle_ms: u64) -> Result<String> {
    capture_in_chrome(url, settle_ms, true, false, "操作込みキャプチャ", Duration::from_secs(150)).await
}

/// 操作段の取り直しは本命ではない（素の描画結果という受け皿がある）ので、
/// 門番が埋まっていたら長くは待たない。第8ラウンドの実測では、別の作成が
/// 門番を握っているあいだ操作段が上限 150 秒を待ち切って諦め、作成全体が
/// 公開経由の応答上限を超えた。短く諦めて描画結果で保存するほうが、
/// 魚拓の完成が速く、欠けるのも操作で増える分だけに留まる。
const RECAPTURE_GATE_BUDGET: Duration = Duration::from_secs(20);

/// 描画段が既に「落ち着くまで」見ている頁むけの操作込みキャプチャ。
///
/// 同じ下限をもう一度払うと待ちが二重になる（実測: X で 20 秒を二度払い、
/// 取得全体が 69 秒）。新しい Chrome で読み直すぶんだけは見るが、下限を下げる。
pub async fn capture_settled(url: &str, settle_ms: u64) -> Result<String> {
    capture_in_chrome(url, settle_ms, true, true, "操作込みキャプチャ", RECAPTURE_GATE_BUDGET).await
}

/// 動画の操作バーを出すだけの軽量キャプチャ。
///
/// スクロール・クリック・「取得中」の待ちをすべて飛ばす。装飾用の動画しか
/// 操作対象が無い頁（github の HeroSequence など）で操作段が 49 秒空振りしたため。
pub async fn capture_controls_only(url: &str, settle_ms: u64) -> Result<String> {
    capture_in_chrome(url, settle_ms, false, false, "軽量キャプチャ", RECAPTURE_GATE_BUDGET).await
}

/// 取得のための Chrome を用意し、操作まで済ませて DOM を返す共通部分。
async fn capture_in_chrome(
    url: &str,
    settle_ms: u64,
    full: bool,
    settled: bool,
    what: &str,
    gate_budget: Duration,
) -> Result<String> {
    let chrome = chrome_path().ok_or_else(|| anyhow!("Chrome が見つかりません"))?;
    // spawn_blocking には task_local が渡らない。ここで読んで引数にする。
    let fast = fast_mode();
    let url_owned = url.to_string();
    let joined = tokio::task::spawn_blocking(move || {
        let (eng, session) = open_engine_within(&chrome, &url_owned, gate_budget)?;
        capture_blocking(eng, &session, &url_owned, settle_ms, full, settled, fast)
    })
    .await;
    match joined {
        Ok(result) => result,
        Err(e) => bail!("{what}の待ち合わせに失敗しました: {e}"),
    }
}

/// 接続済みの頁へ URL を読み込ませる。
/// url の origin（scheme://host）。前の取得の状態を消す範囲を決めるのに使う。
fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            if host.is_empty() {
                String::new()
            } else {
                format!("{scheme}://{host}")
            }
        }
        None => String::new(),
    }
}

fn navigate(conn: &mut Spawned, session: &str, url: &str) -> Result<()> {
    conn.call("Page.navigate", json!({ "url": url }), Some(session))?;
    Ok(())
}

/// 温めた Chrome を、次の取得まで取っておく時間。
const WARM_IDLE_TTL: Duration = Duration::from_secs(90);

/// 1 本の Chrome を使い回す上限。ここを超えたら捨てて起動し直す
/// （頁ごとのディスクキャッシュが溜まり続けないようにするため）。
const WARM_MAX_USES: u32 = 40;

/// 描画が要ると分かった頁のホスト。次は素の HTML を待たずに頁を読み始める。
///
/// 描く必要が無い頁でまで先に読み始めると、同じ頁を二度取りに行くことになる。
/// そこで「前回描いたホスト」だけを覚え、そのホストのときだけ先読みの頁を開く。
static RENDER_HOSTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn render_hosts() -> &'static Mutex<HashSet<String>> {
    RENDER_HOSTS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// このホストは描画が要ると覚える。次回からは素の HTML を待たずに読み始める。
pub fn note_render_host(url: &str) {
    let origin = origin_of(url);
    if origin.is_empty() {
        return;
    }
    let first = render_hosts()
        .lock()
        .map(|mut set| set.insert(origin))
        .unwrap_or(false);
    if first {
        eprintln!("[webfossil] このホストは描画が要ると覚えました（次は素の HTML を待たずに読み始めます）");
    }
}

/// 前回このホストで描画が要ったか（＝先に読み始めてよいか）。
fn host_needs_render(url: &str) -> bool {
    let origin = origin_of(url);
    if origin.is_empty() {
        return false;
    }
    render_hosts()
        .lock()
        .map(|set| set.contains(&origin))
        .unwrap_or(false)
}

/// 使い終わって、まだ捨てていない Chrome。
struct Warm {
    conn: Spawned,
    dir: std::path::PathBuf,
    since: Instant,
    uses: u32,
    page: Option<Page>,
}

impl Warm {
    /// Chrome を畳む。永続プロファイルは cookie を持ち回るため消さない。
    fn close(mut self) {
        let _ = self.conn.call("Browser.close", json!({}), None);
        if !self.conn.persistent {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

static WARM: OnceLock<Mutex<Option<Warm>>> = OnceLock::new();
static JANITOR: OnceLock<()> = OnceLock::new();

fn warm_slot() -> &'static Mutex<Option<Warm>> {
    WARM.get_or_init(|| Mutex::new(None))
}

/// 温め中の枠を取る。中の処理が panic しても Chrome を道連れにしない。
fn lock_warm() -> std::sync::MutexGuard<'static, Option<Warm>> {
    warm_slot().lock().unwrap_or_else(|e| e.into_inner())
}

/// 温め中の Chrome を捨てる。
///
/// 描画が CDP 切断で失敗したとき、半死にの Chrome が枠に残っていると
/// 次の描画も同じ切断を繰り返す。呼び出し側が「最後にもう一度描く」
/// 前にこれを呼ぶと、まっさらな Chrome で描き直せる（第17ラウンド）。
pub fn drop_warm_chrome() {
    if let Some(w) = lock_warm().take() {
        w.close();
    }
}

/// 温めた Chrome を取り出す。古すぎるものは畳んで None を返す。
fn warm_take() -> Option<Warm> {
    match lock_warm().take() {
        Some(w) => {
            if w.since.elapsed() <= WARM_IDLE_TTL {
                Some(w)
            } else {
                w.close();
                None
            }
        }
        None => None,
    }
}

/// 使い終わった Chrome を次の取得へ回す。
fn warm_put(mut w: Warm) {
    ensure_janitor();
    w.uses += 1;
    if w.uses >= WARM_MAX_USES {
        w.close();
        return;
    }
    w.since = Instant::now();
    let old = lock_warm().replace(w);
    if let Some(old) = old {
        old.close();
    }
}

/// 放置された温め Chrome を畳む掃除役。最初の 1 本を置いた時に起動する。
fn ensure_janitor() {
    JANITOR.get_or_init(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(15));
            let stale = {
                let mut guard = lock_warm();
                match guard.as_ref() {
                    Some(w) if w.since.elapsed() > WARM_IDLE_TTL => guard.take(),
                    _ => None,
                }
            };
            if let Some(w) = stale {
                w.close();
            }
        });
    });
}

/// 次の取得へ持ち回る頁。入れ物（browser context）ごと残す。
struct Page {
    context: String,
    session: String,
    origin: String,
}

/// 1 回の取得に使う Chrome と、その中の頁。
struct Engine {
    conn: Spawned,
    dir: std::path::PathBuf,
    page: Option<Page>,
}

impl Engine {
    /// 頁を用意して url を読ませる。戻りは接続のセッション id。
    ///
    /// 前の取得が残した頁があれば、cookie と localStorage を消してから
    /// 同じ頁に読み直させる。頁とレンダラを作り直す分（実測 0.15〜0.25 秒）と、
    /// Page.enable の往復が消える。消せなかったときだけ作り直す。
    fn begin(&mut self, url: &str) -> Result<String> {
        let t0 = Instant::now();
        if let Some(page) = self.page.take() {
            match self.reuse(page, url, t0) {
                Ok(session) => return Ok(session),
                Err(e) => eprintln!("[webfossil] 前の頁を使い回せなかったので開き直します: {e}"),
            }
        }
        let ctx = self.conn.call(
            "Target.createBrowserContext",
            json!({ "disposeOnDetach": false }),
            None,
        )?;
        let t_ctx = t0.elapsed().as_millis();
        let context = ctx
            .get("browserContextId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("頁の入れ物を作れませんでした"))?;
        let created = self.conn.call(
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": context.clone() }),
            None,
        )?;
        let target_id = created
            .get("targetId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("頁を作れませんでした"))?;
        let t_target = t0.elapsed().as_millis();
        let attached = self.conn.call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
        )?;
        let session = attached
            .get("sessionId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("CDP のセッションを張れませんでした"))?;
        let t_attach = t0.elapsed().as_millis();
        navigate(&mut self.conn, &session, url)?;
        self.page = Some(Page {
            context,
            session: session.clone(),
            origin: origin_of(url),
        });
        // 「開く段」のどこで時間が消えているかを出す。Chrome を温存しても
        // 起動が残る理由を、入れ物の生成か頁の生成かで切り分けるため。
        eprintln!(
            "[webfossil] 開く段: 入れ物 {t_ctx}ms / 頁 {}ms / 接続 {}ms / 遷移 {}ms",
            t_target - t_ctx,
            t_attach - t_target,
            t0.elapsed().as_millis() - t_attach
        );
        Ok(session)
    }

    /// 前の取得の頁を、cookie と localStorage を消してから読み直す。
    fn reuse(&mut self, page: Page, url: &str, t0: Instant) -> Result<String> {
        let t = Instant::now();
        if !page.origin.is_empty() {
            // 前の取得の状態（cookie・localStorage）は次の取得へ持ち越さない。
            let _ = self.conn.call(
                "Storage.clearDataForOrigin",
                json!({ "origin": page.origin, "storageTypes": "all" }),
                None,
            );
        }
        let _ = self
            .conn
            .call("Network.clearBrowserCookies", json!({}), None);
        let t_wipe = t.elapsed().as_millis();
        if let Err(e) = navigate(&mut self.conn, &page.session, url) {
            // 頁が壊れていたら入れ物ごと捨てて、呼び出し側に作り直させる。
            let _ = self.conn.call(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": page.context }),
                None,
            );
            return Err(e);
        }
        let session = page.session.clone();
        self.page = Some(Page {
            context: page.context,
            session: session.clone(),
            origin: origin_of(url),
        });
        eprintln!(
            "[webfossil] 開く段: 前の頁を使い回しました（消去 {t_wipe}ms / 遷移 {}ms / 合計 {}ms）",
            t.elapsed().as_millis() - t_wipe,
            t0.elapsed().as_millis()
        );
        Ok(session)
    }

    /// 頁ごと次の取得へ回す。入れ物を作り直す分（実測 0.07〜0.12 秒）が消える。
    fn finish(mut self) {
        if self.conn.call("Target.getTargets", json!({}), None).is_err() {
            self.discard();
            return;
        }
        let Engine { conn, dir, page } = self;
        eprintln!("[webfossil] Chrome を次の取得のために温存しました");
        warm_put(Warm {
            conn,
            dir,
            since: Instant::now(),
            uses: 0,
            page,
        });
    }

    /// 頁も Chrome も捨てる。永続プロファイルは消さない（cookie を持ち回る）。
    fn discard(mut self) {
        self.drop_page();
        let Engine { mut conn, dir, .. } = self;
        eprintln!("[webfossil] Chrome は畳みました");
        let persistent = conn.persistent;
        let _ = conn.call("Browser.close", json!({}), None);
        if !persistent {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn drop_page(&mut self) {
        if let Some(page) = self.page.take() {
            let _ = self.conn.call(
                "Target.disposeBrowserContext",
                json!({ "browserContextId": page.context }),
                None,
            );
        }
    }
}

/// 新しい Chrome を1本立てる。
fn start_engine(chrome: &std::path::Path) -> Result<Engine> {
    start_engine_within(chrome, Duration::from_secs(150))
}

/// `start_engine` の待ち上限つき版。門番が埋まっているとき、呼び出し側が
/// 許せる時間だけ待つ。
fn start_engine_within(chrome: &std::path::Path, budget: Duration) -> Result<Engine> {
    let (dir, persistent) = profile_dir();
    std::fs::create_dir_all(&dir).context("作業ディレクトリを作れませんでした")?;
    if !persistent {
        return match Spawned::start(chrome, &dir, false) {
            Ok(conn) => Ok(Engine {
                conn,
                dir,
                page: None,
            }),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        };
    }
    // 永続プロファイルは同時に 1 本だけ。門番が埋まっている間は、使っている
    // Chrome が温め枠に戻るのを待つ（戻ればそれを使い回す）。上限は、掃除役が
    // 放置された温めを畳むまでの時間（90 秒）より少し長く取る。
    let deadline = Instant::now() + budget;
    loop {
        if let Some(w) = warm_take() {
            eprintln!("[webfossil] 温めていた Chrome をそのまま使い回しました");
            return Ok(Engine {
                conn: w.conn,
                dir: w.dir,
                page: w.page,
            });
        }
        match Spawned::start(chrome, &dir, true) {
            Ok(conn) => {
                return Ok(Engine {
                    conn,
                    dir,
                    page: None,
                })
            }
            Err(e) => {
                if profile_busy() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                return Err(e);
            }
        }
    }
}

/// 取得に使う Chrome を用意し、対象の頁を開く。
///
/// 前回の取得が残した Chrome があればそれを使い回す（起動の 0.4〜0.6 秒が消える）。
/// 温めが無い・壊れていたときだけ、新しく起動する。
fn open_engine(chrome: &std::path::Path, url: &str) -> Result<(Engine, String)> {
    open_engine_within(chrome, url, Duration::from_secs(150))
}

/// `open_engine` の待ち上限つき版（上限は門番待ちにだけ効く）。
fn open_engine_within(
    chrome: &std::path::Path,
    url: &str,
    budget: Duration,
) -> Result<(Engine, String)> {
    if let Some(w) = warm_take() {
        let mut eng = Engine {
            conn: w.conn,
            dir: w.dir,
            page: w.page,
        };
        match eng.begin(url) {
            Ok(session) => {
                eprintln!("[webfossil] 温めていた Chrome をそのまま使い回しました");
                return Ok((eng, session));
            }
            Err(e) => {
                eprintln!("[webfossil] 温めていた Chrome では開けなかったので起動し直します: {e}");
                eng.discard();
            }
        }
    }
    let mut eng = start_engine_within(chrome, budget)?;
    match eng.begin(url) {
        Ok(session) => Ok((eng, session)),
        Err(e) => {
            eng.discard();
            Err(e)
        }
    }
}

/// 先読みした Chrome を待つ上限。これを過ぎたら自分で起動し直す。
const PREFETCH_WAIT_MS: u64 = 4000;

/// 先読みした Chrome と、そこで読み始めた頁のセッション id（None なら未読込）。
type Primed = (Warm, Option<String>);

/// 描画が要ると分かってから Chrome を起動すると、その分だけ待たされる。
/// 素の HTML を取りに行くのと同じ時間に「起動と頁への接続」を済ませておく取っ手。
/// 前回描いたホストなら、頁の読み込みまで先に始める（素の HTML の取得と重ねる）。
pub struct Prefetch {
    ready: Option<Primed>,
    rx: Option<Receiver<Result<Primed>>>,
}

/// 温めた Chrome で、対象の頁を先に読み始めておく（ブロッキング）。
///
/// 素の HTML の取得と並行して走らせるためのもの。戻りの Option<String> は
/// 「もう読み始めた頁のセッション id」で、Some なら受け取った側は頁を開き直さない。
fn open_early(warm: Warm, url: &str) -> Result<Primed> {
    let mut eng = Engine {
        conn: warm.conn,
        dir: warm.dir,
        page: warm.page,
    };
    let session = match eng.begin(url) {
        Ok(session) => session,
        Err(e) => {
            eng.discard();
            return Err(e);
        }
    };
    eprintln!("[webfossil] 素の HTML を待たずに頁を読み始めました");
    Ok((
        Warm {
            conn: eng.conn,
            dir: eng.dir,
            since: Instant::now(),
            uses: 0,
            page: eng.page,
        },
        Some(session),
    ))
}

/// Chrome の起動を、今の場で始める。準備は別スレッドで進む。
///
/// 前回の取得が残した Chrome があれば、起動せずにそれをそのまま渡す。
/// 前回描画が要ったホストなら、頁の読み込みまで先に始めて素の HTML の取得と重ねる。
pub fn prefetch(url: &str) -> Option<Prefetch> {
    let early = host_needs_render(url);
    if let Some(w) = warm_take() {
        if !early {
            eprintln!("[webfossil] 温めていた Chrome を先読みに回しました");
            return Some(Prefetch {
                ready: Some((w, None)),
                rx: None,
            });
        }
        // 温めた Chrome があるなら、素の HTML の取得と並行して読み始められる。
        let (tx, rx) = channel();
        let target = url.to_string();
        std::thread::spawn(move || {
            let primed = open_early(w, &target);
            if let Err(err) = tx.send(primed) {
                if let Ok((w, _)) = err.0 {
                    w.close();
                }
            }
        });
        return Some(Prefetch {
            ready: None,
            rx: Some(rx),
        });
    }
    let chrome = chrome_path()?;
    let (dir, persistent) = profile_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let (tx, rx) = channel();
    let target = url.to_string();
    std::thread::spawn(move || {
        let started = Spawned::start(&chrome, &dir, persistent).map(|conn| Warm {
            conn,
            dir: dir.clone(),
            since: Instant::now(),
            uses: 0,
            page: None,
        });
        let primed = match started {
            Ok(w) if early => open_early(w, &target),
            Ok(w) => Ok((w, None)),
            Err(e) => Err(e),
        };
        if let Err(err) = tx.send(primed) {
            // 受取手が居ないときは、起動した Chrome をここで畳む
            // （残すと、誰も使わない Chrome が居座る）。
            if let Ok((w, _)) = err.0 {
                w.close();
            }
        }
    });
    Some(Prefetch {
        ready: None,
        rx: Some(rx),
    })
}

impl Prefetch {
    /// 準備できた Chrome を受け取り、その場で頁を開く（ブロッキング）。
    ///
    /// 準備が間に合わなかった・失敗したときは None を返す。呼び出し側は
    /// 素直に自分で起動すればよい（先読みは当たれば得、外れても損をしない）。
    fn claim(mut self, url: &str) -> Option<(Engine, String)> {
        let (warm, early) = match self.ready.take() {
            Some(primed) => primed,
            None => {
                let rx = self.rx.take()?;
                let t_wait = Instant::now();
                match rx.recv_timeout(Duration::from_millis(PREFETCH_WAIT_MS)) {
                    Ok(Ok(primed)) => {
                        eprintln!(
                            "[webfossil] 先読みした Chrome を待って受け取りました（{}ms）",
                            t_wait.elapsed().as_millis()
                        );
                        primed
                    }
                    Ok(Err(e)) => {
                        eprintln!("[webfossil] 先読みした Chrome を用意できませんでした: {e}");
                        return None;
                    }
                    Err(_) => {
                        eprintln!(
                            "[webfossil] 先読みした Chrome が {PREFETCH_WAIT_MS}ms に間に合いませんでした"
                        );
                        return None;
                    }
                }
            }
        };
        let mut eng = Engine {
            conn: warm.conn,
            dir: warm.dir,
            page: warm.page,
        };
        if let Some(session) = early {
            eprintln!("[webfossil] 先に読み始めていた頁をそのまま引き取りました");
            return Some((eng, session));
        }
        match eng.begin(url) {
            Ok(session) => {
                eprintln!("[webfossil] 先読みした Chrome で頁を開きました");
                Some((eng, session))
            }
            Err(e) => {
                eprintln!("[webfossil] 先読みした Chrome で頁を開けませんでした: {e}");
                eng.discard();
                None
            }
        }
    }
}

impl Drop for Prefetch {
    fn drop(&mut self) {
        // 描く必要が無かったときは、先読みした Chrome を捨てずに次の取得へ回す。
        if let Some((w, _)) = self.ready.take() {
            warm_put(w);
        }
        if let Some(rx) = self.rx.take() {
            if let Ok(Ok((w, _))) = rx.try_recv() {
                warm_put(w);
            }
        }
    }
}

/// 取得のための描画で DOM を引き取る。押す・閉じるはしない（それは capture の役目）。
///
/// `--dump-dom` はヘッドレスのコマンドハンドラが頁を読むため、実行文脈によっては
/// `net::ERR_NETWORK_CHANGED` で何も返さない（systemd ユニットの中では常にそうなる）。
/// 同じ Chrome でも CDP 経由なら頁を読めるので、描画はこちらで行う。
pub async fn dump_dom(url: &str, budget_ms: u64) -> Result<String> {
    dump_dom_with(url, budget_ms, false, None).await
}

/// 押す・閉じるまでを描画段で済ませてから DOM を引き取る。
///
/// 素の HTML に「押すと増える」印がある頁は、これまで描画段で一度 Chrome を
/// 起動し、そのあと操作段でもう一度起動して同じ頁を読み直していた（実測: X で
/// 起動・遷移・待ちを二度払い、69 秒）。同じ Chrome の中で押してから引き取れば、
/// 二度目は要らない。
pub async fn dump_dom_interactive(url: &str, budget_ms: u64) -> Result<String> {
    dump_dom_with(url, budget_ms, true, None).await
}

/// 先読みした Chrome があればそれを使い、無ければ自分で起動して描く。
pub async fn dump_dom_with(
    url: &str,
    budget_ms: u64,
    interact: bool,
    pre: Option<Prefetch>,
) -> Result<String> {
    let chrome = chrome_path().ok_or_else(|| anyhow!("Chrome が見つかりません"))?;
    let fast = fast_mode();
    let mut pre = pre;
    let target = url.to_string();
    let joined = tokio::task::spawn_blocking(move || -> Result<String> {
        // 先読みが間に合っていれば、その Chrome をそのまま使う
        // （起動と接続の分だけ得をする。外れたら素直に起動し直す）。
        let t0 = Instant::now();
        let (mut eng, session) = match pre.take().and_then(|p| p.claim(&target)) {
            Some((eng, session)) => (eng, session),
            None => open_engine(&chrome, &target)?,
        };
        let t_start = t0.elapsed().as_millis();
        let result = dump_dom_ready(&mut eng.conn, &session, &target, budget_ms, interact, fast, t0, t_start);
        eng.finish();
        result
    })
    .await;
    match joined {
        Ok(result) => result,
        Err(e) => bail!("描画の待ち合わせに失敗しました: {e}"),
    }
}

/// 頁を開き終えた Chrome で、描き終わりを待ってから DOM を引き取る。
fn dump_dom_ready(
    conn: &mut Spawned,
    session: &str,
    url: &str,
    budget_ms: u64,
    interact: bool,
    fast: bool,
    t0: Instant,
    t_start: u128,
) -> Result<String> {
    if fast {
        mark_fast_page(conn, session)?;
    }
    let t_nav = t0.elapsed().as_millis();
    // 回線が遅いと、通信が始まるまで頁は無反応のまま止まって見える
    // （note.com は 12 秒沈黙してから描き始める）。固定で寝るのではなく、
    // 中身の量と通信の有無を見ながら、止まるまで待つ（谷で切れないよう下限あり）。
    let (cap, floor) = if fast {
        (budget_ms.clamp(FAST_FLOOR_MS, FAST_CAP_MS), FAST_FLOOR_MS)
    } else {
        (budget_ms.clamp(MIN_WAIT_MS, MAX_QUIET_WAIT_MS), MIN_WAIT_MS)
    };
    let (waited, state) = wait_for_content(conn, session, cap, floor, false)?;
    let t_wait = t0.elapsed().as_millis();
    // 何を見て「描き終わり」と判断したかは、あとで待ち条件を直す時の手掛かりになる。
    eprintln!("[webfossil] 描画が止まるまで {waited}ms 待ちました（{state}）");
    // インタースティシャル（Amazon の「ショッピングを続ける」）は押さないと本編に
    // 進まない。操作段（interact）を通らない描画でも、通常導線だけは通しておく。
    let mut pre_state = state;
    if !fast && pass_gate_and_return(conn, session, url) {
        let (w2, s2) = wait_for_content(conn, session, cap, floor, false)?;
        eprintln!("[webfossil] インタースティシャル通過後 {w2}ms 待ちました（{s2}）");
        pre_state = s2;
    }
    // 押して増える頁は、ここで一度だけ操作まで済ませる。あとで操作のためだけに
    // Chrome をもう一度起動すると、起動・遷移・待ちをもう一周払うことになる。
    // 速さ優先では、押す・スクロールする段そのものを省く（実測: X で 3.8 秒）。
    // 畳まれた中身や画面外の遅延画像は落ちるが、見出しの見た目は同じに取れる。
    let do_interact = interact && !fast;
    let mut recovered = false;
    if do_interact {
        interact_and_settle(conn, session, fast)?;
        // 止まったプレイヤーは操作バーが自動非表示のまま固まる（合成イベントでは
        // 解けない）。操作だけ別の Chrome で回す経路と同じ見た目で残すため、
        // trusted な入力でバーを出してから引き取る。
        show_player_controls(conn, session)?;
        // 操作が頁を壊すことがある（メルカリ実測: hydration 中の操作が検索の
        // 再実行と競合し、結果が空の状態で固まった）。操作前後の指紋を比べ、
        // 中身が崩れていたら操作なしで開き直して取り直す。
        if let Some(post) = eval_string(conn, session, CONTENT_SIG_JS) {
            if content_collapsed(&pre_state, &post) {
                eprintln!(
                    "[webfossil] 操作で頁が崩れました（{pre_state} → {post}）。操作なしで取り直します"
                );
                if navigate(conn, session, url).is_ok() {
                    let (w3, s3) = wait_for_content(conn, session, cap, floor, false)?;
                    eprintln!("[webfossil] 取り直しの描画待ち {w3}ms（{s3}）");
                    if pass_gate_and_return(conn, session, url) {
                        let _ = wait_for_content(conn, session, cap, floor, false);
                    }
                    recovered = true;
                }
            }
        }
    }
    let t_interact = t0.elapsed().as_millis();
    let label = if recovered {
        "操作で崩れたため操作なしで取り直し"
    } else if do_interact {
        "操作込みレンダリング"
    } else {
        "レンダリング"
    };
    let mut dom = take_dom(conn, session, label, fast)?;
    // SPA が API 失敗でエラー表示のまま固まることがある（Misskey 実測:
    // ノート頁が「問題が発生しました」のプレースホルダで保存された）。
    // エラー表示なら一度だけ開き直し、エラーが消えた方／中身の多い方を採用する。
    // ただし本文が厚い頁は、エラー文言が本文や埋め込み文言集に出てくるだけの
    // ことがある（GitHub の頁にその文言を含むコミット題名が載る等）ので、
    // 取り直しは「本文が薄い＝中身がエラーに置き換わっている」頁に限る。
    if has_app_error(&dom) {
        eprintln!("[webfossil] アプリのエラー表示を検知しました。本文の薄さを確認します");
        let text_len = eval_string(conn, session, CONTENT_SIG_JS)
            .and_then(|sig| sig.split('|').nth(1).and_then(|v| v.trim().parse::<u64>().ok()));
        if text_len.is_some_and(|n| n >= 4000) {
            eprintln!(
                "[webfossil] エラー文言はありますが本文が厚いため取り直しません（本文 {} 字）",
                text_len.unwrap_or(0)
            );
        } else if navigate(conn, session, url).is_ok() {
            let _ = wait_for_content(conn, session, cap, floor, false);
            if pass_gate_and_return(conn, session, url) {
                let _ = wait_for_content(conn, session, cap, floor, false);
            }
            if let Ok(dom2) = take_dom(conn, session, "エラー表示のため取り直し", fast) {
                if !has_app_error(&dom2) || dom2.len() > dom.len() {
                    dom = dom2;
                }
            }
        }
    }
    eprintln!(
        "[webfossil] 描画の内訳 起動 {t_start}ms / 遷移 {}ms / 待ち {}ms / 操作 {}ms / 引き取り {}ms",
        t_nav - t_start,
        t_wait - t_nav,
        t_interact - t_wait,
        t0.elapsed().as_millis() - t_interact
    );
    Ok(dom)
}

/// 黙って待つ上限。これを超える固定待機は、取れない頁のために待つだけになる。
const MAX_QUIET_WAIT_MS: u64 = 30000;

/// 取得の描画待ちで見る「中身の量」。要素数・本文の文字数・頁の高さ・画像の数・
/// 取りに行った資源の数。
///
/// 資源の数を足したのは、SPA の外側（ヘッダとフッタ）だけで本文の文字数が下限を
/// 超えてしまうサイトがあるため。実測（note.com）: 外側だけの間は要素 144・本文
/// 109 字・資源 0 本、本文が届くと要素 274・本文 296 字・資源 56 本。
const CONTENT_SIG_JS: &str = r##"(() => {
  const els = document.querySelectorAll("*").length;
  const txt = (document.body ? document.body.innerText : "").length;
  const h = document.documentElement.scrollHeight;
  const imgs = document.images.length;
  const res = performance.getEntriesByType("resource").length;
  return els + "|" + txt + "|" + h + "|" + imgs + "|" + res;
})()"##;

/// 2 つの指紋が「ほぼ同じ」か。要素は ±5%、本文は ±2%（最低 40 字）、高さは
/// ±1%（最低 40px）までを同じと見なす。
///
/// 完全一致を求めると、広告や時刻の入れ替えで数秒おきに ±30 要素・±40 字
/// 揺れる頁が永久に「静かでない」と判定される（実測: X は 1.0 秒で本文が
/// 揃ったあと 6.5 秒まで揺れ、待ちの上限まで空回りした）。
fn nearly_same(a: (u64, u64, u64), b: (u64, u64, u64)) -> bool {
    fn near(a: u64, b: u64, pct: u64, abs: u64) -> bool {
        let slack = (a.max(b) * pct / 100).max(abs);
        a.abs_diff(b) <= slack
    }
    near(a.0, b.0, 5, 5) && near(a.1, b.1, 2, 40) && near(a.2, b.2, 1, 40)
}

/// CONTENT_SIG_JS の指紋「要素|本文|高さ|画像|資源」から要素数と本文量を取る。
fn parse_sig(sig: &str) -> Option<(u64, u64)> {
    let mut parts = sig.split('|');
    let els = parts.next()?.trim().parse().ok()?;
    let txt = parts.next()?.trim().parse().ok()?;
    Some((els, txt))
}

/// 操作で頁の中身が崩れたか。本文が半分未満かつ要素が 7 割未満に落ちたら
/// 崩壊とみなす。元が薄い頁（本文 400 字未満）は対象外（誤検知で取り直す方が損）。
fn content_collapsed(before: &str, after: &str) -> bool {
    let (Some((be, bt)), Some((ae, at))) = (parse_sig(before), parse_sig(after)) else {
        return false;
    };
    bt >= 400 && at * 2 < bt && ae * 10 < be * 7
}

/// 頁の中で文字列を返す JS を評価する。失敗したら None。
fn eval_string(conn: &mut Spawned, session: &str, js: &str) -> Option<String> {
    conn.call(
        "Runtime.evaluate",
        json!({ "expression": js, "returnByValue": true }),
        Some(session),
    )
    .ok()
    .and_then(|v| {
        v.get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

/// ボット確認画面（Cloudflare のチャレンジ等）が出ているかを頁の中で見る。
/// マーカーは実測で確認画面に出たものだけ（実験スクリプトと同じ並び）。
const CHALLENGE_PROBE_JS: &str = r##"(() => {
  const txt = document.body ? document.body.innerText : "";
  const low = ((document.title || "") + " " + txt.slice(0, 400)).toLowerCase();
  return !!document.querySelector("iframe[src*='challenges.cloudflare.com'], #challenge-form, form[action*='__cf_chl'], #cf-please-wait")
    || low.indexOf("just a moment") >= 0
    || low.indexOf("ブラウザを確認しています") >= 0
    || low.indexOf("接続の安全性を確認しています") >= 0
    || low.indexOf("checking your browser") >= 0;
})()"##;

/// 確認画面が出ている間だけ、待ちの上限に足す深い予算（ミリ秒）。
/// 確認の JS が解けて本編へ遷移するまでには通常数秒だが、回線や混み具合で
/// 伸びることがある。通常頁の待ち上限（30 秒）とは別に払う。
const CHALLENGE_EXTRA_WAIT_MS: u64 = 45000;

/// 確認画面とみなす頁の薄さ。確認画面は殻だけなので要素も本文も少ない。
/// 確認部品を埋め込んだだけの通常頁（要素も本文も厚い）を巻き込まないための上限。
const CHALLENGE_MAX_ELEMENTS: u64 = 500;
const CHALLENGE_MAX_CHARS: u64 = 2000;

/// 頁の中で真偽だけを返す JS を評価する。遷移中で文脈が壊れたら偽とみる。
fn eval_flag(conn: &mut Spawned, session: &str, js: &str) -> bool {
    conn.call(
        "Runtime.evaluate",
        json!({ "expression": js, "returnByValue": true }),
        Some(session),
    )
    .ok()
    .and_then(|v| {
        v.get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_bool)
    })
    .unwrap_or(false)
}

/// 本文が入るまで待ち、量が止まったら抜ける。待った時間を返す。
///
/// 旧・固定待機の実装との違いは「まだ空に近いうちは、静止していても抜けない」こと。
/// 遅い回線では殻のまま数秒〜十数秒止まって見えるので、静止だけを終了条件にすると
/// 中身が届く前に引き取ってしまう。
fn wait_for_content(
    conn: &mut Spawned,
    session: &str,
    cap_ms: u64,
    floor_ms: u64,
    after_interact: bool,
) -> Result<(u64, String)> {
    let mut waited = 0u64;
    let mut still = 0u32;
    let mut blank = 0u32;
    let mut last = String::new();
    let mut last_core = (0u64, 0u64, 0u64);
    let mut challenge_seen = false;
    while waited < cap_ms || (challenge_seen && waited < cap_ms + CHALLENGE_EXTRA_WAIT_MS) {
        let sig = conn
            .call(
                "Runtime.evaluate",
                json!({ "expression": CONTENT_SIG_JS, "returnByValue": true }),
                Some(session),
            )?
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // 頁を移っている最中は評価の宛先が一瞬消えて空が返る。ここで抜けると、
        // まだ何も無い DOM を「描き終わり」として掴んでしまう（実測で 2 秒で抜けた）。
        if sig.is_empty() {
            blank += 1;
            if blank >= MAX_BLANK_SAMPLES {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            waited += 500;
            continue;
        }
        blank = 0;
        let parts: Vec<u64> = sig
            .split('|')
            .map(|v| v.trim().parse::<u64>().unwrap_or(0))
            .collect();
        let els = parts.first().copied().unwrap_or(0);
        let txt = parts.get(1).copied().unwrap_or(0);
        let imgs = parts.get(3).copied().unwrap_or(0);
        let res = parts.get(4).copied().unwrap_or(0);
        // 静けさは「見えている量」だけで見る。資源の本数（res）は広告や
        // ティッカーで増え続けるので、これを指紋に入れると頁が永久に
        // 静かにならず、待ちの上限まで空回りする（実測: ニュース系で 22 秒）。
        let h = parts.get(2).copied().unwrap_or(0);
        // 静けさは「完全に同じ」ではなく「ほぼ同じ」で見る。SPA は本文が
        // 出来上がったあとも広告や時刻の入れ替えで ±30 要素・±40 字ずつ揺れ
        // 続けるので、厳密一致ではいつまでも静かにならない（実測: X は 1.0 秒で
        // 本文が揃ったあと 6.5 秒まで揺れ続け、待ちの上限まで空回りしていた）。
        let now = (els, txt, h);
        // ボット確認画面が出ている間は、静かに見えても描き終わりとみなさない。
        // 通常のブラウザでは確認の JS が自動で解けて本編へ遷移するので、
        // 深い予算（CHALLENGE_EXTRA_WAIT_MS）まで待ち続ける。
        if els < CHALLENGE_MAX_ELEMENTS
            && txt < CHALLENGE_MAX_CHARS
            && eval_flag(conn, session, CHALLENGE_PROBE_JS)
        {
            if !challenge_seen {
                eprintln!("[webfossil] ボット確認画面が出ています。通過するまで待ちます");
            }
            challenge_seen = true;
            still = 0;
            std::thread::sleep(Duration::from_millis(500));
            waited += 500;
            continue;
        }
        if nearly_same(now, last_core) {
            still += 1;
        } else {
            still = 0;
            last_core = now;
            last = format!("{els}|{txt}|{h}");
        }
        // もう十分に厚い頁は、揺れが続いていても中身は来ている。下限も静けさの
        // 必要回数も短くして、装飾の入れ替えに付き合わずに抜ける。
        let rich = els >= RICH_ELEMENTS && txt >= RICH_CHARS;
        let floor = if rich { floor_ms.min(RICH_FLOOR_MS) } else { floor_ms };
        let quiet_needed = if rich { QUIET_SAMPLES_RICH } else { QUIET_SAMPLES };
        // 見えている量が増え続けている間は、まだ描いている最中と見る。
        // 静かになったのが「外側だけを描き終えた」のか「本文まで描き終えた」のかは
        // 文字数だけでは区別できない（note.com は外側だけで 281 字、本文が届くと
        // 2,527 字・画像 51 枚・要素 1,903）。そこで、静かになったうえで本文らしき
        // 量が入っていることを求め、さらに静けさを 4 秒ぶん確かめてから抜ける。
        // 2 秒で抜けていた時は、外側を描き終えた直後の谷で切れていた（実測）。
        let has_body = txt >= MIN_CONTENT_CHARS
            && (imgs >= MIN_CONTENT_IMAGES || els >= MIN_CONTENT_ELEMENTS);
        // 元から小さい頁（example.com のような 1 枚もの）は本文の量が下限に届かず、
        // 静かになっても has_body を満たさない。これを下限待ちで粘ると上限まで
        // 空回しする（実測 33 秒）ので、静かになった時点で「これで全部」と見る。
        let tiny_page = els < MIN_TINY_ELEMENTS && imgs < MIN_CONTENT_IMAGES;
        // 通信そのものが始まっていない頁は、外側だけ描けていても中身は来ていない。
        // note.com は 0〜12 秒まったく資源を取りに行かず、外側だけで本文 281 字・
        // 要素 274 になり下限を満たしてしまう（実測）。資源 0 本の間は粘る。
        let not_started = res == 0 && waited < MIN_NETWORK_START_MS;
        // 静かなのが 4 秒続いても、まだ下限までは抜けない。note.com は外側と最初の
        // 一画面を描いた直後に 4 秒以上止まり、そこで抜くと本文の大半を落とす
        // （実測: 14.2 秒で抜けて本文 2,510 字・高さ 1,421px。同じ頁は 6 秒時点で
        // 要素 6,616・本文 7,802 字・高さ 7,963px まで伸びる）。
        // 元から小さい頁（example.com 級）は待つ意味がないので下限を課さない。
        let past_min = waited >= floor || tiny_page;
        // 操作の直後だけは、上の JS 側（INTERACT_JS の settle）が本文の静けさを
        // すでに確かめ終えている。厚い頁でここでもう一度同じ静けさを数え直すのは
        // 二重払いで、実測ちょうど 500ms（rich の下限）を空費していた。中身が
        // 揃っているならそのまま引き取りへ進む（画像は引き取り段の
        // reveal_lazy_content が呼び起こし、素材は DOM の属性から取り直すので
        // ブラウザの読み込み完了を待つ必要はない）。
        if after_interact && rich && has_body && !tiny_page {
            break;
        }
        if still >= quiet_needed && !not_started && (tiny_page || (has_body && past_min)) {
            break;
        }
        // 厚い頁（もう中身が来ている）は刻みも細かくして、静けさの確認を
        // 待ち時間の足し算ではなく「短い窓で見る」へ変える。薄い頁は同じ
        // 刻みのまま（QUIET_SAMPLES 8 回＝4 秒の静けさを保つ）。
        // 厚い頁の刻みは実測で決めた。X は署名が最初から厚く、中身は 1 秒以内に
        // 揃うので、250ms 刻みだと確認だけで 0.5 秒を空費していた。150ms 刻みでも
        // 2 回続けて同じなら十分（保存物の要素数・文字数は 250ms 刻みと同一）。
        let tick = if rich { 150 } else { 500 };
        std::thread::sleep(Duration::from_millis(tick));
        waited += tick;
    }
    // 最後に見えた量をそのまま返す（まだ動いている途中で上限に当たった場合も含む）。
    if challenge_seen {
        Ok((waited, format!("{last}・確認画面を待機")))
    } else {
        Ok((waited, last))
    }
}

/// 「本文が入った」と見なす文字数の下限。
const MIN_CONTENT_CHARS: u64 = 200;
/// 「本文が入った」と見なす要素数の下限（画像の増えない頁むけ）。
const MIN_CONTENT_ELEMENTS: u64 = 200;
/// 「本文が入った」と見なす画像の下限。
const MIN_CONTENT_IMAGES: u64 = 1;
/// この回数だけ続けて見えている量が変わらなければ、描き終わったと見なす（500ms 刻み）。
const QUIET_SAMPLES: u32 = 8;
/// もう十分に厚い頁は、装飾の入れ替えで揺れ続けても中身は来ている。静けさの
/// 確認を短く切り上げる（150ms 刻みで 2 回＝0.3 秒）。
const QUIET_SAMPLES_RICH: u32 = 2;
/// 「もう厚い」と見なす要素数（本文の文字数と両方満たすこと）。
const RICH_ELEMENTS: u64 = 800;
/// 「もう厚い」と見なす本文の文字数。
const RICH_CHARS: u64 = 800;
/// 厚い頁に限った待ちの下限。描画が始まったばかりの谷で切らないよう 0 にはしない。
/// 下限だけを下げても効かなかったのは、退出条件が「静けさ 2 回」だから。刻みを
/// 150ms に詰めたうえで 450ms にすると、最小 0.45 秒で抜けられる。
const RICH_FLOOR_MS: u64 = 450;
/// 空の観測がこの回数だけ続いたら、頁を掴めていないと見て諦める（500ms 刻み）。
const MAX_BLANK_SAMPLES: u32 = 20;
/// これ未満の要素数で静かになった頁は「元から小さい頁」と見なす。
const MIN_TINY_ELEMENTS: u64 = 50;
/// 資源を 1 本も取りに行かないまま静かになった頁は、まだ通信が始まっていない。
/// 外側（ヘッダとフッタ）だけで下限を満たすことがあるので、この時間までは抜けない。
/// note.com の実測では 0〜12 秒まったく資源を取りに行かなかった。
const MIN_NETWORK_START_MS: u64 = 12000;
/// 適応待ちの下限。中身がまだ薄い頁（外側だけ・殻）はここまでは抜けない。
/// 厚い頁は `RICH_FLOOR_MS` まで短くなる（揺れに付き合わない）。
const MIN_WAIT_MS: u64 = 6000;
/// 操作のあと、増えた分（遅延画像・追加回答）が落ち着くまで待つ上限。
const INTERACT_SETTLE_MS: u64 = 10000;
/// 操作のあとの待ちの下限。押した直後はまだ静かなことが多いので、
/// 少しだけ様子を見てから「静かになったら抜ける」に任せる（実測: X で
/// 上限 10 秒 < 下限 20 秒となり、静かでも必ず 10 秒空回りしていた）。
const INTERACT_FLOOR_MS: u64 = 3000;
/// 描画段が既に落ち着きまで見ている頁の、描き直しの下限。
/// 同じ下限をもう一度払うと待ちが二重になる（実測: X で 20 秒を二度）。
/// 新しい Chrome で読み直すので 0 にはしない。薄い頁の下限（`MIN_WAIT_MS`）
/// より短くしておかないと、落ち着き済みでも本番の床をもう一度払ってしまう。
const SETTLED_FLOOR_MS: u64 = 5000;

/// 速さ優先（API の `mode=quick`）での中身の床。まず 0.4 秒は描かせる。
const FAST_FLOOR_MS: u64 = 400;
/// 速さ優先で許す待ちの上限。静かになればもっと早く抜ける
/// （実測: X の描画待ちは 2363ms かかっていたので 1.2 秒で切る）。
const FAST_CAP_MS: u64 = 1200;
/// 速さ優先の、押した直後の描画待ち。
const FAST_INTERACT_SETTLE_MS: u64 = 1500;
/// 速さ優先でも、押した直後の最初の反応だけは見る。
const FAST_INTERACT_FLOOR_MS: u64 = 400;

/// 素の HTTP 取得が弾かれた素材を、ブラウザの文脈で取り直す。
///
/// 実測: Stack Overflow は描画まで済むのに、本体 CSS (stacks.css 等) と
/// i.sstatic.net の画像が素の取得では全部 Err になり、無 CSS の素の HTML が
/// 保存された。同じ URL を Chrome で開けば普通に読める（curl も 200）。
/// 対象 URL 自身を開いて同オリジンで fetch するので CORS は問題にならない。
pub async fn fetch_bytes(url: &str, limit: usize) -> Result<Vec<u8>> {
    let chrome = chrome_path().ok_or_else(|| anyhow!("Chrome が見つかりません"))?;
    let url_owned = url.to_string();
    let joined = tokio::task::spawn_blocking(move || fetch_bytes_blocking(&chrome, &url_owned, limit)).await;
    match joined {
        Ok(result) => result,
        Err(e) => bail!("ブラウザ再取得の待ち合わせに失敗しました: {e}"),
    }
}

fn fetch_bytes_blocking(chrome: &std::path::Path, url: &str, limit: usize) -> Result<Vec<u8>> {
    let (mut eng, session) = open_engine(chrome, url)?;
    let js = FETCH_BYTES_JS.replace("__GY_LIMIT__", &limit.to_string());
    let result = (|| -> Result<Vec<u8>> {
        let mut last_err = String::new();
        for _ in 0..30 {
            match eng.conn.call(
                "Runtime.evaluate",
                json!({
                    "expression": js,
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
                Some(&session),
            ) {
                Ok(out) => {
                    if let Some(s) = out
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_str)
                    {
                        if let Some(st) = s.strip_prefix("ERR:") {
                            bail!("ブラウザ取得が弾かれました: {st}");
                        }
                        return b64_decode(s);
                    }
                    last_err = "結果が文字列でない".to_string();
                }
                Err(e) => {
                    last_err = format!("{e}");
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        bail!("ブラウザ取得の文脈が開きませんでした: {last_err}")
    })();
    eng.finish();
    result
}

const FETCH_BYTES_JS: &str = r##"(async () => {
  try {
    const r = await fetch(location.href, { credentials: "omit" });
    if (!r.ok) { return "ERR:" + r.status; }
    const buf = new Uint8Array(await r.arrayBuffer());
    if (buf.length > __GY_LIMIT__) { return "ERR:big"; }
    let s = "";
    for (let i = 0; i < buf.length; i += 32768) {
      s += btoa(String.fromCharCode.apply(null, buf.subarray(i, i + 32768)));
    }
    return s;
  } catch (e) { return "ERR:" + String(e); }
})()"##;

fn b64_decode(s: &str) -> Result<Vec<u8>> {
    fn val(c: u8) -> Result<u8> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => bail!("base64 の字が不正です"),
        }
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let chunk = &bytes[i..i + 4];
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let a = val(chunk[0])? as u32;
        let b = val(chunk[1])? as u32;
        let c2 = if pad < 2 { val(chunk[2])? as u32 } else { 0 };
        let d = if pad < 1 { val(chunk[3])? as u32 } else { 0 };
        let n = (a << 18) | (b << 12) | (c2 << 6) | d;
        out.push((n >> 16) as u8);
        if pad < 2 { out.push((n >> 8) as u8); }
        if pad < 1 { out.push(n as u8); }
        i += 4;
    }
    Ok(out)
}
tokio::task_local! {
    /// この取得だけ「速さ優先」で通すかどうか。頁を描く側の JS にも
    /// `window.__gyFast` として渡し、同じ判断を二重に持たない。
    static FAST: bool;
}

/// この future のあいだだけ速さ優先にする。
pub async fn with_fast<T>(on: bool, fut: T) -> T::Output
where
    T: std::future::Future,
{
    FAST.scope(on, fut).await
}

fn fast_mode() -> bool {
    FAST.try_with(|v| *v).unwrap_or(false)
}

/// 頁側の JS にも速さ優先を伝える（`window.__gyFast`）。
fn mark_fast_page(conn: &mut Spawned, session: &str) -> Result<()> {
    let _ = conn.call(
        "Runtime.evaluate",
        json!({ "expression": "window.__gyFast = true;", "returnByValue": true }),
        Some(session),
    )?;
    Ok(())
}

fn capture_blocking(
    mut eng: Engine,
    session: &str,
    url: &str,
    settle_ms: u64,
    full: bool,
    settled: bool,
    fast: bool,
) -> Result<String> {
    let result = capture_in_page(&mut eng, session, url, settle_ms, full, settled, fast);
    // 頁を閉じ、Chrome 自体は次の取得のために温存する（起動に 0.4〜0.6 秒かかる）。
    eng.finish();
    result
}

fn capture_in_page(
    eng: &mut Engine,
    session: &str,
    url: &str,
    settle_ms: u64,
    full: bool,
    settled: bool,
    fast: bool,
) -> Result<String> {
    let conn = &mut eng.conn;
    if fast {
        mark_fast_page(conn, session)?;
    }
    // 読み込みが落ち着くまで待つ。固定で待つと、もう描き終わっている頁まで
    // 同じだけ待つことになる（実測: 静的頁で 22 秒の空回し）。中身の量で抜ける。
    // 描画段が既に「落ち着くまで」見ている頁は、ここで同じ下限を二度払わない
    // （実測: X で 20 秒を二度払っていた）。新しい Chrome で読み直すので 0 にはしない。
    let floor = if fast {
        FAST_FLOOR_MS
    } else if settled {
        SETTLED_FLOOR_MS
    } else {
        MIN_WAIT_MS
    };
    let cap = settle_ms.max(floor);
    let (waited0, state0) = wait_for_content(conn, session, cap, floor, false)?;
    eprintln!("[webfossil] 操作前の描画待ち {waited0}ms（{state0}）");
    // インタースティシャルが残っていると、この後の操作が空振りする。通常導線だけ先に通す。
    if !fast && pass_gate_and_return(conn, session, url) {
        let (w1, s1) = wait_for_content(conn, session, cap, floor, false)?;
        eprintln!("[webfossil] インタースティシャル通過後 {w1}ms 待ちました（{s1}）");
    }
    if !full {
        // 動画の操作バーを出すだけの軽い経路。スクロール・クリック・取得中の
        // 待ちはしない（装飾の動画しか無い頁で 49 秒空振りした実測がある）。
        show_player_controls(conn, session)?;
        return take_dom(conn, session, "軽量キャプチャ", fast);
    }
    if fast {
        // 速さ優先では押す段を丸ごと省く（`dump_dom_blocking` と同じ判断）。
        return take_dom(conn, session, "速さ優先キャプチャ", fast);
    }
    interact_and_settle(conn, session, fast)?;
    // 停止したプレイヤーは操作バーが自動非表示のまま固まる。合成イベントでは
    // 解けないので、trusted な入力でバーを出してから DOM を引き取る。
    show_player_controls(conn, session)?;
    take_dom(conn, session, "操作込みキャプチャ", fast)
}

/// サイト自身の通常導線にある「続ける」ボタン（Amazon のインタースティシャル等）。
///
/// Amazon.co.jp は自動取得と見なした相手に、まず「ショッピングを続ける」ボタン
/// だけの頁を HTTP 200 で返す。人が踏むのと同じボタンを押せば本編に進む
/// （実測: 約2秒で本編表示、画像 CAPTCHA は出なかった）。CAPTCHA の解読ではなく
/// サイトの通常の導線を辿るだけなので、対象はこの語のボタンだけに限る。
const GATE_CLICK_JS: &str = r##"(() => {
  const norm = (s) => (s || "").replace(/\s+/g, "").trim();
  // Amazon のチェックボックス型チェックポイント: 先にチェックを入れて
  // 送信ボタンを有効化してから押す。チェックだけ済んでボタンがまだ
  // 無効なら "checked" を返し、呼び出し側が少し待って送信だけやり直す。
  const cpForm = document.querySelector("#checkpointForm");
  if (cpForm) {
    const cb = cpForm.querySelector("#continueCheck") || document.querySelector("#continueCheck");
    if (cb && !cb.checked) { try { cb.click(); } catch (e) {} }
    const btn = document.querySelector("#continueButton button, #checkpointForm button[type='submit'], #checkpointForm button");
    if (btn && !btn.disabled) { try { btn.click(); return "clicked"; } catch (e) { return false; } }
    return cb ? "checked" : false;
  }
  // 本物の関門は validateCaptcha フォームの中の送信ボタンだけ。
  // 通常頁のナビ（アカウントのフライアウト）にも同じ文言のリンクがあり、
  // 語だけで探すと本編の頁で誤って押してしまう（実測: 商品頁で発生）。
  const form = document.querySelector("form[action*='validateCaptcha'], form[action*='errors_page']");
  if (form) {
    const b = form.querySelector("button[type=submit], input[type=submit], button");
    if (b) { try { b.click(); return "clicked"; } catch (e) { return false; } }
    return false;
  }
  // フォームを持たない型は、頁そのものが関門（題名が関門）のときだけ対象にする。
  if ((document.title || "").indexOf("お買い物を続ける") >= 0) {
    const els = Array.from(document.querySelectorAll("button, a"));
    for (const el of els) {
      const t = norm(el.innerText || el.textContent);
      if (t && t.length <= 32 && t.indexOf("ショッピングを続ける") >= 0) {
        try { el.click(); return "clicked"; } catch (e) { return false; }
      }
    }
  }
  return false;
})()"##;

/// インタースティシャルの「続ける」ボタンがあれば押して、本編の読み込みを少し待つ。
/// 押したら真。遷移で評価の文脈が壊れた場合は、押せて遷移が始まった可能性が高い
/// ので真を返し、呼び出し側の再待機に任せる。
/// チェックポイントの送信ボタンだけを押す（チェック済み前提の二段目）。
const GATE_SUBMIT_JS: &str = r##"(() => {
  const btn = document.querySelector("#continueButton button, #checkpointForm button[type='submit'], #checkpointForm button");
  if (btn && !btn.disabled) { try { btn.click(); return true; } catch (e) { return false; } }
  return false;
})()"##;

fn pass_gate(conn: &mut Spawned, session: &str) -> bool {
    match conn.call(
        "Runtime.evaluate",
        json!({ "expression": GATE_CLICK_JS, "returnByValue": true }),
        Some(session),
    ) {
        Ok(out) => {
            let value = out
                .get("result")
                .and_then(|r| r.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            // 旧形式の true と新形式の "clicked" の両方を「押せた」とみる。
            let mut clicked = value.as_bool().unwrap_or(false)
                || value.as_str().is_some_and(|s| s == "clicked");
            if !clicked && value.as_str().is_some_and(|s| s == "checked") {
                // チェックは入ったが送信ボタンがまだ無効。有効化の伝播を
                // 待って、送信だけもう一度試す。
                std::thread::sleep(Duration::from_millis(800));
                if let Ok(out2) = conn.call(
                    "Runtime.evaluate",
                    json!({ "expression": GATE_SUBMIT_JS, "returnByValue": true }),
                    Some(session),
                ) {
                    clicked = out2
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                }
            }
            if clicked {
                eprintln!("[webfossil] インタースティシャルの「ショッピングを続ける」を押しました");
                std::thread::sleep(Duration::from_millis(1500));
            }
            clicked
        }
        Err(e) => {
            eprintln!("[webfossil] インタースティシャルの確認で評価が切れました（遷移中とみて続行）: {e}");
            std::thread::sleep(Duration::from_millis(1500));
            true
        }
    }
}

/// URL のパス部分だけを取り出す（戻り先の比較用）。
fn path_of(url: &str) -> String {
    match url.split_once("://") {
        Some((_, rest)) => match rest.find('/') {
            Some(i) => rest[i..]
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_string(),
            None => "/".to_string(),
        },
        None => String::new(),
    }
}

/// いま開いている頁のパス。遷移中で取れなければ空。
fn current_path(conn: &mut Spawned, session: &str) -> String {
    conn.call(
        "Runtime.evaluate",
        json!({ "expression": "location.pathname", "returnByValue": true }),
        Some(session),
    )
    .ok()
    .and_then(|v| {
        v.get("result")
            .and_then(|r| r.get("value"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    })
    .unwrap_or_default()
}

/// 関門を通し、戻り先が目標の頁でなければ元の URL へ戻る。
///
/// Amazon の関門フォームは戻り先（amzn-r）が "/" 固定で返ることがあり、
/// 商品頁から通ってもトップへ落とされる（実測）。人がやるのと同じく、
/// 落とされたら元の頁を開き直す。通過でセッションが通っているので、
/// 開き直した先は本編が返る。戻った先で関門が再び出たら一度だけ通し直す。
fn pass_gate_and_return(conn: &mut Spawned, session: &str, url: &str) -> bool {
    if !pass_gate(conn, session) {
        return false;
    }
    let target = path_of(url);
    let now = current_path(conn, session);
    if !target.is_empty() && target != "/" && !now.is_empty() && now != target {
        eprintln!(
            "[webfossil] 関門の戻り先が {now} で目標 {target} と違うので、元の頁へ戻ります"
        );
        if navigate(conn, session, url).is_ok() {
            std::thread::sleep(Duration::from_millis(800));
            pass_gate(conn, session);
        }
    }
    true
}

/// 概要欄を開き、コメント欄まで送って遅延画像を読ませ、畳まれた返信を開いたうえで、
/// 増えた分が落ち着くまで待つ。
///
/// 描画段から操作まで一度に済ませる経路（`dump_dom_interactive`）と、操作のため
/// だけに別の Chrome を回す経路（`capture_blocking`）の両方から呼ぶ。同じ手順を
/// 二度書くと、片方だけ直して食い違う（過去に待ち時間の下限で実際に食い違った）。
fn interact_and_settle(conn: &mut Spawned, session: &str, fast: bool) -> Result<()> {
    // インタースティシャル（Amazon の「ショッピングを続ける」）が残っていると、
    // この後の操作は全部その頁に対して空振りする。先に通常導線を通しておく。
    if !fast {
        pass_gate(conn, session);
    }
    // 押す前に器のスクロール位置を控えておく（復元は引き取り側。
    // snapshot_scroll_positions のコメント参照）。
    if !fast {
        snapshot_scroll_positions(conn, session)?;
    }
    // どの段が高いのかは勘で決めず、毎回ログに出す（5 秒化の当てどころ）。
    let t0 = std::time::Instant::now();
    let interacted = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": INTERACT_JS,
            "awaitPromise": true,
            "returnByValue": true,
        }),
        Some(session),
    )?;
    let eval_ms = t0.elapsed().as_millis();
    // 何をどれだけ開いたかは、あとで「取れ高」を比べる時の手掛かりになる。
    if let Some(report) = interacted
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
    {
        eprintln!("[webfossil] 操作込みキャプチャ: {report}");
        log_stage_marks(report);
    }
    // 操作で増えた分（遅延画像・追加回答・畳まれた返信）は、押した直後には
    // まだ読み込み中である。引き取る前に、増分が止まるまで待つ。
    let (settle, floor) = if fast {
        (FAST_INTERACT_SETTLE_MS, FAST_INTERACT_FLOOR_MS)
    } else {
        (INTERACT_SETTLE_MS, INTERACT_FLOOR_MS)
    };
    let (waited1, state1) = wait_for_content(conn, session, settle, floor, true)?;
    eprintln!("[webfossil] 操作後の描画待ち {waited1}ms（{state1}）");
    // 「取得中です。」だけの置き場所は、サイトの JS が後から AJAX で差し替える。
    // 12 秒待っても返らないことがあるので、消えるまで少しだけ粘る（消えなくても続行）。
    let mut pending_waited = 0u64;
    while pending_waited < PENDING_WAIT_MS {
        let left = conn
            .call(
                "Runtime.evaluate",
                json!({ "expression": PENDING_PROBE_JS, "returnByValue": true }),
                Some(session),
            )?
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if left == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(400));
        pending_waited += 400;
    }
    if pending_waited > 0 {
        eprintln!("[webfossil] 取得中の置き場所を {pending_waited}ms 待ちました");
    }
    eprintln!(
        "[webfossil] 操作の内訳: 押す {eval_ms}ms / 操作後の待ち {waited1}ms / 取得中 {pending_waited}ms"
    );
    Ok(())
}

/// 操作段のどこに時間が消えたかを、段の変わり目の時刻から出す。
fn log_stage_marks(report: &str) {
    let Ok(parsed) = serde_json::from_str::<Value>(report) else {
        return;
    };
    let Some(marks) = parsed.get("marks").and_then(Value::as_array) else {
        return;
    };
    let mut prev = 0u64;
    let mut parts: Vec<String> = Vec::new();
    for mark in marks {
        let label = mark.get(0).and_then(Value::as_str).unwrap_or("?");
        let at = mark.get(1).and_then(Value::as_u64).unwrap_or(prev);
        parts.push(format!("{label} {}ms", at.saturating_sub(prev)));
        prev = at;
    }
    if !parts.is_empty() {
        eprintln!("[webfossil] 操作の段内訳: {}", parts.join(" / "));
    }
}

/// いま描かれている DOM を引き取る（空・大きすぎは失敗にする）。
/// フォーカス中の入力にぶら下がる候補（検索候補など）は、取得の時点で閉じておく。
/// 開いたまま凍結すると、配信時にスクリプトの無い頁で候補箱だけが残って見える（YouTube 実測）。
fn dismiss_focus_ui(conn: &mut Spawned, session: &str) -> Result<()> {
    conn.call(
        "Runtime.evaluate",
        json!({ "expression": FOCUS_UI_JS, "returnByValue": true, "awaitPromise": true }),
        Some(session),
    )?;
    Ok(())
}

const FOCUS_UI_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
  const el = document.activeElement;
  const esc = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
  if (el && el !== document.body) {
    el.dispatchEvent(esc);
    if (el.blur) { el.blur(); }
  } else {
    document.dispatchEvent(esc);
  }
  await sleep(80);
  return "ok";
})()"##;
fn take_dom(conn: &mut Spawned, session: &str, label: &str, fast: bool) -> Result<String> {
    // 引き取りは 8 段（遅延画像・告知閉じ・絵の焼き付け・埋め込み枠・静止画・実行時 CSS・状態属性・タブ）＋ HTML 直列化。
    // どこが高いかは頁で変わるので、勘で定数をいじらず毎回ミリ秒で出す。
    let t0 = std::time::Instant::now();
    // フォーカス中の入力の候補箱は開いたまま凍結されないよう、先に閉じておく。
    dismiss_focus_ui(conn, session)?;
    // 速さ優先では頁の下まで通り抜けない（実測 2 秒）。その代わり、画面外の
    // 遅延読み込みは読まれないまま残る。
    if !fast {
        reveal_lazy_content(conn, session)?;
    }
    let t_lazy = t0.elapsed().as_millis() as u64;
    // 読み込みが済んでから初めて差し込まれる告知は、操作段の覆い閉じでは間に合わない。
    // 引き取りの直前に見て、閉じられるものは閉じる。
    dismiss_late(conn, session)?;
    // 読み込み中の覆い（全面 fixed・無文字）は操作段の覆い閉じでは拾えない場合がある。
    // 取得の時点で外しておかないと、保存物でも全面を覆い続ける。
    dismiss_loader_overlay(conn, session)?;
    // 頁全体に広がった半透明の覆い（ヒーローの暗転板の残骸）は以降の全節を薄暗く覆う。
    // 取得の時点で1画面分へ戻しておく（配信側にも同じ戻しがある）。
    clamp_oversized_veils(conn, session)?;
    let t_late = t0.elapsed().as_millis() as u64;
    freeze_canvases(conn, session)?;
    let t_canvas = t0.elapsed().as_millis() as u64;
    freeze_iframe_frames(conn, session)?;
    let t_frame = t0.elapsed().as_millis() as u64;
    freeze_thumbnails(conn, session)?;
    let t_thumb = t0.elapsed().as_millis() as u64;
    freeze_faded_images(conn, session)?;
    freeze_runtime_css(conn, session)?;
    let t_css = t0.elapsed().as_millis() as u64;
    freeze_state_attributes(conn, session)?;
    let t_attr = t0.elapsed().as_millis() as u64;
    freeze_tabs(conn, session)?;
    // 最前面（popover・モーダル）と shadow DOM は直列化だけでは残らない。
    // タブと同じ区画の時間として計る。
    freeze_top_layer(conn, session)?;
    freeze_shadow_dom(conn, session)?;
    freeze_scroll_positions(conn, session)?;
    let t_tabs = t0.elapsed().as_millis() as u64;
    let html = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": "document.documentElement.outerHTML",
            "returnByValue": true,
        }),
        Some(session),
    )?;
    let dom = html
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("DOM を引き取れませんでした"))?;
    if dom.trim().is_empty() {
        bail!("{label}の結果が空でした");
    }
    if dom.len() > MAX_DOM_BYTES {
        bail!("{label}の結果が大きすぎます");
    }
    let t_all = t0.elapsed().as_millis() as u64;
    eprintln!(
        "[webfossil] 引き取りの内訳 {label}: 遅延 {lazy}ms / 告知 {late}ms / 絵 {canvas}ms / 枠 {frame}ms / 静止画 {thumb}ms / CSS {css}ms / 属性 {attr}ms / タブ {tabs}ms / HTML {html}ms",
        lazy = t_lazy,
        late = t_late - t_lazy,
        canvas = t_canvas - t_late,
        frame = t_frame - t_canvas,
        thumb = t_thumb - t_frame,
        css = t_css - t_thumb,
        attr = t_attr - t_css,
        tabs = t_tabs - t_attr,
        html = t_all - t_tabs
    );
    Ok(with_doctype(dom))
}

/// 画面外にある遅延読み込みは、その場所までスクロールして初めて発火する。取得は
/// 900px 程度しか見ていないので、下の方のカードは SSR のプレースホルダ画像を
/// 着たまま保存される（実測: ニコニコのトップは描画後にスクロールしないと
/// サムネ 112 枚中 5 枚しか実画像になっておらず、最後まで送ると 138 枚中 102 枚に
/// 増えた）。引き取る前に一度だけ頁全体を送って、遅れて出る画像を出させる。
fn reveal_lazy_content(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": REVEAL_LAZY_JS, "returnByValue": true, "awaitPromise": true }),
        Some(session),
    )?;
    let v = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !v.is_empty() {
        eprintln!("[webfossil] 遅れて読まれる画像を呼び起こしました: {v}");
    }
    Ok(())
}

/// 頁全体を 1 画面ずつ送り、最後に先頭へ戻して固定ヘッダーが止まるまで待つ。
/// 短い頁（1 画面に収まる）では何もしない。1 巡は 9 秒で打ち切るが、
/// src 未割当の絵が減り続けている頁（Unsplash 型）では上に戻って降り直し、
/// 全体 30 秒まで付き合う（第11ラウンド）。
const REVEAL_LAZY_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const view = window.innerHeight || 900;
  const body = document.body || document.documentElement;
  // 無限スクロール型は降りる途中で頁が伸びる。開始時の高さで打ち切ると
  // 途中で追加された項目を取り切れない（実測: 12件中6件で停止）ので、
  // 段ごとに現在の高さを測り直す。伸び止まれば従来どおり底で終わる。
  let total = Math.min(body.scrollHeight || 0, 40000);
  const step = Math.round(view * 1.0);
  const t0 = performance.now();
  let pass = 0;
  // src も srcset も無い絵（＝サイトの JS がまだ URL を割り当てていない絵）の数。
  // 幅のあるものだけ数える（1px の計測画像などは対象外）。
  const countUnassigned = () => Array.from(document.images).filter((im) => {
    if (im.getAttribute('src') || im.getAttribute('srcset')) { return false; }
    return im.getBoundingClientRect().width >= 8;
  }).length;
  // いまの画面から 2 画面下までに残っている未割当の絵の数。
  const nearUnassigned = () => {
    const limit = window.scrollY + view * 2;
    return Array.from(document.images).filter((im) => {
      if (im.getAttribute('src') || im.getAttribute('srcset')) { return false; }
      const r = im.getBoundingClientRect();
      if (r.width < 8) { return false; }
      return r.top + window.scrollY < limit;
    }).length;
  };
  // 上から底まで 1 画面ずつ降りる。deadline（t0 からの絶対時刻）で打ち切る。
  const descend = async (deadline) => {
    let y = window.scrollY || 0;
    let n = 0;
    // 底に着いた時点では、無限スクロールの追加取得がまだ飛んでいる最中で、
    // 頁はこれから伸びる。従来はその伸びを待たずに降り終えたため、追加された
    // 項目を取り切れなかった（第18ラウンド実測: infinite-scroll のデモで
    // 初期表示分しか残らなかった）。底で高さが安定するまで待ち、伸びたら
    // 伸びた分を降り直す。伸び直しは 4 回まで、全体は deadline で打ち切る。
    for (let grow = 0; grow <= 4; grow++) {
    total = Math.min(body.scrollHeight || 0, 40000);
    while (step > 0 && y < total - view * 0.6) {
      y += step;
      window.scrollTo(0, y);
      n++;
      // 固定 220ms を払い切らず、その画面の遅延画像が読み込み終わったら次へ進む
      // （上限は従来どおり 220ms）。読み込み中の絵が残っている間は待つので画は落ちない。
      for (let tick = 0; tick < 4; tick++) {
        await sleep(35);
        // まだ下に控えている絵は、次の段で画面に入ってから読まれる。ここで
        // 全画像を待つと、行き先の見えていない絵のために毎段 180ms を払う。
        const limit = window.scrollY + view * 2;
        const pending = Array.from(document.images).some((im) => {
          // src も srcset も無い絵は、サイトの JS がまだ URL を割り当てていない
          // （実測: Unsplash。スクロールで画面に入ってから React が割り当てる。
          // complete は真になるので、従来の「読み込み中」判定では素通りし、
          // 割り当て前の空の img が大量に残った。第10ラウンド）。
          const unassigned = !im.getAttribute('src') && !im.getAttribute('srcset');
          if (im.complete && !unassigned) { return false; }
          const r = im.getBoundingClientRect();
          if (r.width < 8) { return false; }
          return r.top + window.scrollY < limit;
        });
        if (!pending) { break; }
      }
      // 未割当の絵が近くに残っている間は、割り当てが進むか止まるまで
      // 少し長く待つ（第11ラウンド: Unsplash 型は画面に入ってから React が
      // データを取りに行き、数百 ms 後に src を割り当てる。従来の 220ms では
      // 追いつかず、深部のタイルが割り当て前のまま凍った）。
      let lastNear = -1;
      let stillNear = 0;
      for (let tick = 0; tick < 14; tick++) {
        const near = nearUnassigned();
        if (near === 0) { break; }
        if (near === lastNear) { stillNear++; if (stillNear >= 4) { break; } }
        else { stillNear = 0; lastNear = near; }
        await sleep(50);
      }
      total = Math.min(body.scrollHeight || 0, 40000);
      if (performance.now() > deadline) { break; }
    }
    if (performance.now() > deadline) { break; }
    // 底で落ち着くのを待つ。高さが伸び続けている間は追加取得の最中なので
    // 待機を続け、安定（150ms × 4 回変化なし）したら降り直すか終える。
    let lastH = body.scrollHeight || 0;
    let stableTicks = 0;
    while (stableTicks < 4 && performance.now() <= deadline) {
      await sleep(150);
      const hNow = body.scrollHeight || 0;
      if (hNow > lastH + 8) { lastH = hNow; stableTicks = 0; } else { stableTicks++; }
    }
    total = Math.min(body.scrollHeight || 0, 40000);
    if (y >= total - view * 0.6) { break; }
    }
    return n;
  };
  // 割り当て済みの絵の数。未割当の数だけ見ると、降りる途中で新しいタイルが
  // 描画されて未割当が増える頁（Unsplash の現行実装）では「減っていない」
  // 判定になり、割り当てが進んでいても降り直しが止まる（第19ラウンド）。
  const countAssigned = () => Array.from(document.images).filter((im) => {
    return !!(im.getAttribute('src') || im.getAttribute('srcset'));
  }).length;
  let prevUnassigned = countUnassigned();
  let prevAssigned = countAssigned();
  pass += await descend(t0 + 20000);
  // 未割当の絵が減っている間は、上に戻ってもう一度降り直す。1 巡目で
  // データ取得が済んだ絵は、2 巡目で割り当てが追いつく（第11ラウンド）。
  // 第19ラウンド: 割り当て済みが増えている場合も「進んでいる」とみなす。
  // 大きな絵（数 MB の AVIF 等）を並べて落とす頁では 1 巡 9 秒・全体 30 秒
  // では割り当てが追いつかないため、1 巡 20 秒・全体 90 秒まで広げる。
  // 進まなくなったらそれ以上は付き合わない。
  for (let round = 0; round < 4; round++) {
    const nowUnassigned = countUnassigned();
    const nowAssigned = countAssigned();
    if (nowUnassigned === 0) { break; }
    if (nowUnassigned >= prevUnassigned && nowAssigned <= prevAssigned) { break; }
    prevUnassigned = nowUnassigned;
    prevAssigned = nowAssigned;
    if (performance.now() - t0 > 90000) { break; }
    window.scrollTo(0, 0);
    await sleep(120);
    pass += await descend(Math.min(performance.now() + 20000, t0 + 90000));
  }
  // 1 画面に収まる頁でも、固定ヘッダーの静止だけは見る（操作段の後に
  // ここが唯一の待ち場になるため）。上へ戻す動きは降りたときだけ。
  if (pass > 0) {
    window.scrollTo(0, 0);
    await sleep(80);
  }
  const chromeState = () => Array.from(document.querySelectorAll("header, nav, [id*=nav], [class*=nav], [class*=header], [class*=fixed], [class*=sticky]"))
    .filter((el) => { const cs = getComputedStyle(el); return cs.position === "fixed" || cs.position === "sticky"; })
    .map((el) => { const cs = getComputedStyle(el); return [cs.display, cs.opacity, cs.transform, cs.top, el.className].join("|"); });
  let last = "";
  let still = 0;
  let waited = 0;
  while (waited < 2500 && still < 2) {
    const now = chromeState().join(";");
    if (now === last) { still++; } else { still = 0; last = now; }
    await sleep(100);
    waited += 100;
  }
  return JSON.stringify({ pass: pass, y: window.scrollY || 0, waited: waited, unassigned: countUnassigned() });
})()"##;
/// CSS-in-JS（emotion / styled-components 等）は `insertRule` でスタイルシートへ規則を
/// 差し込むので、`<style>` 要素の本文は空のまま DOM の直列化から消える。
/// 実測（nicovideo）: `<style data-emotion="common-header"></style>` が空で保存され、
/// ヘッダーの SVG が自然サイズ 1401px に膨れて本文を覆った。
/// 引き取る直前に、いま効いている規則を `<style>` の本文へ書き戻す。
fn freeze_runtime_css(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": RUNTIME_CSS_JS,
            "returnByValue": true,
        }),
        Some(session),
    )?;
    if let Some(v) = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
    {
        eprintln!("[webfossil] 実行時に差し込まれた CSS を回収しました: {v}");
    }
    Ok(())
}

/// 見た目を data 属性で切り替える頁では、その属性が無いと既定の `display: none` へ
/// 落ちて中身ごと消える（実測: ニコニコの「運営のおすすめ」は JS が
/// `data-is-visible="true"` を付けて表示に切り替わるが、sanitize が data-* を
/// まとめて捨てるため魚拓では 5 枚とも 0x0 になった）。サイト名で分岐せず、
/// **外すと computed style が変わる属性だけ**を控え、`data-gy-keep` に名前を残す。
/// 実測では全 1077 属性を試して 125ms・命中 10 件だった。
fn freeze_state_attributes(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": STATE_ATTR_JS, "returnByValue": true }),
        Some(session),
    )?;
    let kept = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if kept > 0 {
        eprintln!("[webfossil] 見た目を決めている data 属性を {kept} 個控えました");
    }
    Ok(())
}

/// 押しても切り替わらないタブは、取得のうちに各タブを開いて中身を控えておき、
/// 配信時に差し替える。保存 HTML には 1 つの状態しか無いので、放っておくと
/// 概要しか読めない頁になる（実測: Google マップのクチコミ・基本情報）。
const LOADER_JS: &str = r##"(() => {
  let removed = 0;
  const vw = window.innerWidth || 1;
  const vh = window.innerHeight || 1;
  document.querySelectorAll('body *').forEach((el) => {
    const tag = el.tagName;
    if (tag === 'VIDEO' || tag === 'CANVAS' || tag === 'IMG' || tag === 'IFRAME') { return; }
    const cs = getComputedStyle(el);
    if (cs.position !== 'fixed') { return; }
    const r = el.getBoundingClientRect();
    if (r.width < vw * 0.9 || r.height < vh * 0.9) { return; }
    if (!(parseInt(cs.zIndex, 10) >= 100)) { return; }
    if ((el.innerText || '').trim().length > 40) { return; }
    if (el.querySelector('a,button,input,select,textarea,form,[role="button"]')) { return; }
    el.remove();
    removed++;
  });
  return removed;
})()"##;

fn dismiss_loader_overlay(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": LOADER_JS,
            "returnByValue": true,
        }),
        Some(session),
    )?;
    let removed = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if removed > 0 {
        eprintln!("[webfossil] 読み込み中の覆いを {removed} 件外しました");
    }
    Ok(())
}
const VEIL_JS: &str = r##"(() => {
  let clamped = 0;
  const vw = window.innerWidth || 1;
  const vh = window.innerHeight || 1;
  document.querySelectorAll('body *').forEach((el) => {
    const cs = getComputedStyle(el);
    if (cs.position !== 'absolute' && cs.position !== 'fixed') { return; }
    const r = el.getBoundingClientRect();
    if (r.width < vw * 0.9 || r.height <= vh * 1.5) { return; }
    if (r.top + window.scrollY > vh * 0.5) { return; }
    const m = /rgba\(([^)]+)\)/.exec(cs.backgroundColor || '');
    if (!m) { return; }
    const a = parseFloat(m[1].split(',')[3]);
    if (!(a > 0.02 && a < 0.97)) { return; }
    if (el.querySelector('a,button,input,select,textarea,form,img,video,iframe,[role="button"]')) { return; }
    if ((el.innerText || '').trim().length > 40) { return; }
    el.setAttribute('data-gy-veil-clamped', '1');
    el.style.setProperty('height', vh + 'px', 'important');
    el.style.setProperty('bottom', 'auto', 'important');
    clamped++;
  });
  return clamped;
})()"##;

fn clamp_oversized_veils(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": VEIL_JS,
            "returnByValue": true,
        }),
        Some(session),
    )?;
    let clamped = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if clamped > 0 {
        eprintln!("[webfossil] 頁全体に広がった覆いを {clamped} 件、1画面分の高さへ戻しました");
    }
    Ok(())
}
fn freeze_tabs(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({
            "expression": TABS_JS,
            "returnByValue": true,
            "awaitPromise": true,
        }),
        Some(session),
    )?;
    let groups = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if groups > 0 {
        eprintln!("[webfossil] 切り替わるタブの中身を {groups} 組控えました");
    }
    Ok(())
}


/// 要素のスクロール位置は outerHTML に残らない。読み込み時に頁の JS が
/// 送った器（実測: Bootstrap ドキュメントの左サイドバー）は、保存物では
/// 先頭に戻ってしまう。引き取り直前に、送れる器の位置だけを
/// data-gy-scroll へ控え、配信側で戻す。
const SCROLL_JS: &str = r##"(() => {
  let n = 0;
  const MAX = 200;
  for (const el of document.querySelectorAll('body *')) {
    if (n >= MAX) { break; }
    const st = el.scrollTop | 0;
    const sl = el.scrollLeft | 0;
    if (!st && !sl) { continue; }
    if (el.scrollHeight <= el.clientHeight && el.scrollWidth <= el.clientWidth) { continue; }
    el.setAttribute('data-gy-scroll', st + ',' + sl);
    n++;
  }
  return n;
})()"##;

fn freeze_scroll_positions(conn: &mut Spawned, session: &str) -> Result<()> {
    // 操作段の前に控えた位置（snapshot_scroll_positions）があり、引き取り
    // 時点で 0 へ戻っている器は、操作前の位置へ戻してから控える。
    restore_scroll_positions(conn, session)?;
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": SCROLL_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] 要素のスクロール位置を {n} 件控えました");
    }
    Ok(())
}

/// 操作段に入る前に、送られている器の位置を頁側へ控えておく。操作（展開
/// ボタンのクリック等）の副作用で位置が先頭へ戻る頁があり、引き取り時点の
/// 値だけ見ると「読み込み時に頁の JS が送った位置」を落としてしまう
/// （実測: Bootstrap ドキュメントの左サイドバーが、読み込み直後は
/// 送られていたのに引き取り時点で 0 だった回がある）。控えは要素そのもの
/// への参照で持つので、操作で要素が差し替わった場合は復元の対象にしない。
const SCROLL_SNAPSHOT_JS: &str = r##"(() => {
  const map = new Map();
  for (const el of document.querySelectorAll('body *')) {
    const st = el.scrollTop | 0;
    const sl = el.scrollLeft | 0;
    if (!st && !sl) { continue; }
    if (el.scrollHeight <= el.clientHeight && el.scrollWidth <= el.clientWidth) { continue; }
    map.set(el, st + ',' + sl);
  }
  window.__gyScrollSnap = map;
  return map.size;
})()"##;

fn snapshot_scroll_positions(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": SCROLL_SNAPSHOT_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] 操作前の要素スクロール位置を {n} 件控えました");
    }
    Ok(())
}

/// 引き取り時点で 0 へ戻っている器だけ、操作前の控えから位置を戻す。
/// 操作で正当に動いた（0 でない）器には触らない。頁自身の JS が後から
/// 先頭へ戻した器との区別はつかないが、読み込み直後の位置こそ魚拓で
/// 再現すべき見た目だという判断で戻す。
const SCROLL_RESTORE_JS: &str = r##"(() => {
  const map = window.__gyScrollSnap;
  if (!map) { return 0; }
  let n = 0;
  for (const [el, pos] of map) {
    if (!el.isConnected) { continue; }
    if ((el.scrollTop | 0) !== 0 || (el.scrollLeft | 0) !== 0) { continue; }
    const parts = pos.split(',');
    const st = parseInt(parts[0], 10) || 0;
    const sl = parseInt(parts[1], 10) || 0;
    if (!st && !sl) { continue; }
    el.scrollTop = st;
    el.scrollLeft = sl;
    if ((el.scrollTop | 0) === st && (el.scrollLeft | 0) === sl) { n++; }
  }
  return n;
})()"##;

fn restore_scroll_positions(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": SCROLL_RESTORE_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] 操作で先頭へ戻っていた要素スクロール位置を {n} 件、操作前の位置へ戻しました");
    }
    Ok(())
}

fn freeze_top_layer(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": TOPLAYER_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] 開いている最前面の要素を {n} 件焼き付けました");
    }
    Ok(())
}

/// 開いている popover は :popover-open の間しか表示されず、モーダル dialog は
/// top layer に置かれる。どちらも属性だけ写した保存物では UA 規則
/// （[popover]:not(:popover-open) は display:none 等）で見えなくなる。
/// 引き取りの時点で開いているものだけ、今の計算済みの位置と表示を
/// インラインへ焼き付けて通常の要素に戻す。閉じているものは触らない。
const TOPLAYER_JS: &str = r##"(() => {
  let n = 0;
  const bake = (el, props) => {
    const cs = getComputedStyle(el);
    for (const p of props) {
      const v = cs.getPropertyValue(p);
      if (v) { try { el.style.setProperty(p, v, "important"); } catch (e) {} }
    }
  };
  // 右と下は焼かない。絶対配置の計算値は表示域基準の長さに化けるため、
  // 両側を焼くと保存物の表示域で箱が潰れる（実測: popover が 24x24 に圧縮）。
  // 左上と margin（中央寄せの auto 含む）だけで元の置き場所は再現できる。
  const PLACE = ["display", "position", "top", "left", "margin"];
  let pops = [];
  try { pops = Array.from(document.querySelectorAll(":popover-open")); } catch (e) {}
  for (const el of pops) {
    bake(el, PLACE);
    el.removeAttribute("popover");
    el.setAttribute("data-gy-popover", "open");
    n++;
  }
  let dlgs = [];
  try { dlgs = Array.from(document.querySelectorAll("dialog:modal")); } catch (e) {}
  for (const el of dlgs) {
    bake(el, PLACE.concat(["max-width", "max-height"]));
    el.setAttribute("data-gy-modal", "1");
    n++;
  }
  return n;
})()"##;

fn freeze_shadow_dom(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": SHADOW_DOM_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] shadow DOM の中身を {n} 件焼き付けました");
    }
    Ok(())
}

/// Web Components の open な shadow root の中身は outerHTML に含まれず、
/// そのまま引き取ると本文ごと消える（実測: 第4ラウンドのフィクスチャで
/// shadow 内テキストが全欠落）。引き取りの最後に、shadow の中身を
/// light DOM へ移して焼き付ける。slot は差し込まれたノードの複製で置き、
/// shadow 内 CSS は :host / ::slotted をホスト基準へ書き換え、素の
/// セレクタはホストの子孫へ届く範囲に絞る（頁全体への漏れ出し防止）。
/// closed な shadow root はブラウザから読めないので対象外。
/// 1ホスト分の上限と合計の上限を設け、巨大な頁では途中から従来動作に戻す。
const SHADOW_DOM_JS: &str = r##"(() => {
  const MAX_HOSTS = 2000;
  const MAX_ONE = 262144;
  const MAX_TOTAL = 3000000;
  let flattened = 0;
  let total = 0;
  const scopeCss = (css, tag) => {
    const scope = tag + ".gy-sh";
    let out = css
      .replace(/:host-context\(\s*([^)]+)\)/g, "$1 " + scope)
      .replace(/:host\(\s*([^)]+)\)/g, scope + "$1")
      .replace(/:host(?![\w(-])/g, scope)
      .replace(/::slotted\(\s*([^)]+)\)/g, scope + " > $1");
    // 素のセレクタをホストの子孫へ絞る。規則の対応が取れない作りは触らない。
    const process = (text) => {
      let res = "";
      let i = 0;
      while (i < text.length) {
        const brace = text.indexOf("{", i);
        if (brace === -1) { res += text.slice(i); break; }
        const prelude = text.slice(i, brace).trim();
        let depth = 1;
        let j = brace + 1;
        while (j < text.length && depth > 0) {
          if (text[j] === "{") { depth++; } else if (text[j] === "}") { depth--; }
          j++;
        }
        if (depth !== 0) { return text; }
        const body = text.slice(brace + 1, j - 1);
        if (/^@(media|supports|layer|container)\b/.test(prelude)) {
          res += prelude + "{" + process(body) + "}";
        } else if (prelude.startsWith("@") || prelude === "") {
          res += prelude + "{" + body + "}";
        } else {
          const sels = prelude.split(",").map((s) => {
            const t = s.trim();
            if (!t) { return t; }
            if (t.includes(scope)) { return t; }
            if (t === ":root" || t === "html" || t === "body") { return scope; }
            return scope + " " + t;
          });
          res += sels.join(",") + "{" + body + "}";
        }
        i = j;
      }
      return res;
    };
    try { return process(out); } catch (e) { return out; }
  };
  const flattenHost = (host) => {
    const root = host.shadowRoot;
    if (!root) { return false; }
    const html = root.innerHTML || "";
    if (html.length > MAX_ONE) { return false; }
    const tag = host.tagName.toLowerCase();
    for (const slot of Array.from(root.querySelectorAll("slot"))) {
      let assigned = [];
      try { assigned = slot.assignedNodes ? slot.assignedNodes({ flatten: true }) : []; } catch (e) {}
      const nodes = assigned.length ? assigned : Array.from(slot.childNodes);
      const frag = document.createDocumentFragment();
      for (const nd of nodes) { frag.appendChild(nd.cloneNode(true)); }
      slot.replaceWith(frag);
    }
    for (const st of Array.from(root.querySelectorAll("style"))) {
      if ((st.textContent || "").length <= 102400) {
        st.textContent = scopeCss(st.textContent || "", tag);
      }
    }
    host.classList.add("gy-sh");
    host.setAttribute("data-gy-shadow", tag);
    const frag = document.createDocumentFragment();
    while (root.firstChild) { frag.appendChild(root.firstChild); }
    host.replaceChildren();
    host.appendChild(frag);
    total += html.length;
    return true;
  };
  for (let pass = 0; pass < 6 && flattened < MAX_HOSTS && total <= MAX_TOTAL; pass++) {
    let found = false;
    for (const el of Array.from(document.querySelectorAll("*"))) {
      if (flattened >= MAX_HOSTS || total > MAX_TOTAL) { break; }
      if (el.shadowRoot && !el.hasAttribute("data-gy-shadow")) {
        try { if (flattenHost(el)) { flattened++; found = true; } } catch (e) {}
      }
    }
    if (!found) { break; }
  }
  return flattened;
})()"##;

/// role=tab の束を最大 3 組まで見て、押すと中身が入れ替わるものを
/// data-gy-tabstore の器へ退避し、置き場所に data-gy-tabhost を付ける。
/// 戻り値は控えた組数（差し替え先が決まらないものは数えない）。
const TABS_JS: &str = r##"(async () => {
  const LIMIT = 1200000;
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  // 頁によっては、同じタブ列が「見えない控え」として二重に置かれている
  // （実測: Google マップは rect 0x0 の重複タブ列を先に持つ）。見えない方を掴むと
  // 中身を書き戻す先も 0 高の器になり、魚拓では何も出ない。可視の列だけを候補にする。
  const vis = (t) => { const r = t.getBoundingClientRect(); return r.width > 2 && r.height > 2; };
  const all = Array.from(document.querySelectorAll('[role="tab"]'));
  if (all.length < 2) { return 0; }
  const lists = [];
  const seen = new Set();
  for (const t of all) {
    const key = t.closest('[role="tablist"]') || t.parentElement;
    if (!key || seen.has(key)) { continue; }
    seen.add(key);
    const list = Array.from(key.querySelectorAll('[role="tab"]'));
    if (list.length >= 2 && list.length <= 8 && list.filter(vis).length >= 2) { lists.push(list); }
    if (lists.length >= 3) { break; }
  }
  let groups = 0;
  for (const list of lists) {
    const usable = list.filter((t) => {
      if (!vis(t)) { return false; }
      if (t.hasAttribute('aria-disabled')) { return false; }
      if (t.tagName === 'A') {
        const href = t.getAttribute('href') || '';
        if (href.slice(0, 1) !== '#') { return false; }
      }
      return true;
    });
    if (usable.length < 2) { continue; }
    // 頁を開いた時点で選ばれているタブが列の先頭とは限らない（実測: OWID
    // grapher は DOM 順の先頭が Table で、初期選択は Chart）。先頭を初期状態と
    // 決め打ちすると、最後の「戻す」押下で別のタブが選ばれたまま保存され、
    // 魚拓の初期表示が頁の既定とずれる。初期選択を先に特定しておく。
    let initial = usable.findIndex((t) =>
      t.getAttribute('aria-selected') === 'true' ||
      t.getAttribute('data-selected') === 'true' ||
      t.getAttribute('aria-current') === 'true' ||
      (t.classList && t.classList.contains('active')));
    if (initial < 0) { initial = 0; }
    const probeIdx = initial === 0 ? 1 : 0;
    const chain = [];
    for (let up = usable[0].parentElement, i = 0; up && up !== document.documentElement && i < 12; up = up.parentElement, i++) {
      chain.push(up);
    }
    if (chain.length < 2) { continue; }
    const sig = () => chain.map((e) => e.innerHTML.length + ':' + e.childElementCount).join(',');
    const base = sig();
    const settle = async () => {
      let prev = '';
      for (let k = 0; k < 14; k++) {
        await sleep(120);
        const now = sig();
        if (k >= 2 && now === prev) { return; }
        prev = now;
      }
    };
    const press = async (i) => {
      const t = usable[i];
      if (!t || !document.contains(t)) { return false; }
      try { t.click(); } catch (e) { return false; }
      await settle();
      return true;
    };
    if (!(await press(probeIdx))) { continue; }
    const before = base.split(',');
    const after = sig().split(',');
    let deepest = -1;
    for (let i = 0; i < after.length && i < before.length; i++) {
      if (after[i] !== before[i]) { deepest = i; }
    }
    if (deepest < 0) { await press(initial); continue; }
    // 差し替え先は「押すと中身が入れ替わった要素」のうち、内容を持つ大きさの
    // 最小のもの。実測では左パネル (408x812) が選ばれ、地図の舞台全体
    // (1425x836) は選ばれない。タブ列を内包していてもよい（左パネルは内包する）。
    let host = null;
    let hostArea = 0;
    for (let i = 0; i < after.length && i < before.length; i++) {
      if (after[i] === before[i]) { continue; }
      const cand = chain[i];
      if (!cand || cand === document.body || cand === document.documentElement) { continue; }
      const cr = cand.getBoundingClientRect();
      if (cr.width < 120 || cr.height < 200) { continue; }
      if ((cand.innerText || '').length < 20) { continue; }
      const area = cr.width * cr.height;
      if (!host || area < hostArea) { host = cand; hostArea = area; }
    }
    if (!host) {
      // 変化した祖先に内容を持つ大きさのものが無い頁のための従来の逃げ道。
      host = chain[deepest];
      if (!host || host === document.body || host === document.documentElement || host.contains(usable[0])) {
        host = chain[deepest].parentElement;
        for (let u = 0; host && u < 4; u++) {
          const hr = host.getBoundingClientRect();
          if (hr.width >= 40 && hr.height >= 8) { break; }
          host = host.parentElement;
        }
      }
    }
    if (!host || host === document.body || host === document.documentElement) { await press(initial); continue; }
    if (!host.contains(usable[0])) { await press(initial); continue; }
    await press(initial);
    const states = [];
    const lens = [];
    let ok = true;
    for (let i = 0; i < usable.length; i++) {
      if (!(await press(i))) { ok = false; break; }
      if (!document.contains(host)) { ok = false; break; }
      const html = host.innerHTML;
      if (html.length > LIMIT) { ok = false; break; }
      states.push(html);
      lens.push((host.innerText || '').length);
    }
    await press(initial);
    if (!ok || states.length < 2) { continue; }
    if (new Set(states).size < 2) { continue; }
    if (Math.max.apply(null, lens) - Math.min.apply(null, lens) < 40) { continue; }
    if (states.reduce((a, b) => a + b.length, 0) > LIMIT) { continue; }
    const key = 'g' + groups;
    const store = document.createElement('div');
    store.setAttribute('data-gy-tabstore', key);
    store.style.cssText = 'display:none !important';
    for (let i = 0; i < states.length; i++) {
      const d = document.createElement('div');
      d.setAttribute('data-gy-tabstate', String(i));
      d.innerHTML = states[i];
      store.appendChild(d);
    }
    document.body.appendChild(store);
    host.setAttribute('data-gy-tabhost', key);
    host.setAttribute('data-gy-tabpane', key);
    // どのタブがどの状態かを、タブ自身にも書いておく（持ち上げで列と器が離れても辿れる）。
    for (let i = 0; i < usable.length; i++) {
      if (document.contains(usable[i])) { usable[i].setAttribute('data-gy-tab', key + ':' + i); }
    }
    groups += 1;
  }
  return groups;
})()"##;

/// 各 data 属性を一時的に外し、computed style が変わったものだけを `data-gy-keep`
/// に書き残す。値の大きい追跡用属性（data-gtm-* 等）は見た目に効かないので拾わない。
/// 走査の実判定は 10 秒で打ち切る（属性の多い頁でも取得を止めない）。
/// 打ち切り後に残った属性は、落とすと崩れる側に倒して保持する。
const STATE_ATTR_JS: &str = r##"(() => {
  // 署名は「属性を外したら見た目が変わるか」を広く拾うための computed style の
  // 抜粋。以前は display/visibility/opacity/height だけだったため、Primer の
  // PageLayout が data-position で決める order や、Button が data-variant で
  // 決める背景色のように、並び順・余白・色だけを変える属性を取りこぼし、
  // GitHub のリポジトリ頁でサイドバーが左へ寄る崩れになった（2026-12-23 実測）。
  const SIG_PROPS = ['display','visibility','opacity','height','width',
    'minHeight','maxHeight','minWidth','maxWidth',
    'order','position','top','right','bottom','left','zIndex',
    'flexDirection','flexGrow','flexShrink','flexBasis',
    'marginTop','marginRight','marginBottom','marginLeft',
    'paddingTop','paddingRight','paddingBottom','paddingLeft',
    'color','backgroundColor','fontSize','fontWeight','lineHeight',
    'textAlign','letterSpacing','textTransform','whiteSpace',
    'transform','overflowX','overflowY','float','clear','verticalAlign',
    'gridColumnStart','gridColumnEnd','gridRowStart','gridRowEnd',
    'gridTemplateColumns','gridTemplateRows','columnGap','rowGap',
    'flexWrap','backgroundImage',
    'justifyContent','alignItems','objectFit','aspectRatio',
    'borderTopLeftRadius','borderTopRightRadius',
    'borderBottomLeftRadius','borderBottomRightRadius',
    'cursor','pointerEvents','fill','stroke'];
  const SIG_OF = (s) => SIG_PROPS.map(p => s[p]).join('|');
  const SIG = (el) => SIG_OF(getComputedStyle(el));
  // 擬似要素は content 自体が属性で決まることがある（バッジ数字等）ため、
  // content を先頭に付けて署名に含める。
  const SIG_PSEUDO = (el, pseudo) => {
    const s = getComputedStyle(el, pseudo);
    return s.content + '|' + SIG_OF(s);
  };
  // 属性の効き方は要素自身だけではない: `[data-x] .child {…}` のように
  // 子孫に効く規則と、::before / ::after に効く規則も、外す前後で比べる。
  // 子孫は最大300件まで（巨大な器では先頭側だけになるが、自身のみより広い）。
  const SIG_SUBTREE = (el) => {
    let out = SIG(el);
    for (const pseudo of ['::before', '::after']) {
      try { out += '#' + SIG_PSEUDO(el, pseudo); } catch (e) {}
    }
    const kids = el.querySelectorAll('*');
    const cap = Math.min(kids.length, 300);
    for (let k = 0; k < cap; k++) { out += '#' + SIG(kids[k]); }
    return out;
  };
  const t0 = performance.now();
  let kept = 0;
  let exhausted = false;
  const nodes = document.querySelectorAll('*');
  for (let i = 0; i < nodes.length; i++) {
    const el = nodes[i];
    const names = [];
    for (let j = 0; j < el.attributes.length; j++) {
      const n = el.attributes[j].name;
      if (n.indexOf('data-') === 0 && n !== 'data-gy-keep') { names.push(n); }
    }
    if (names.length === 0) { continue; }
    // 出現アニメーションの最中は computed がアニメーション値で、属性を
    // 外しても変わらない（両方 0）と誤判定する。判定前に終端へ進めて、
    // 終了状態で比べる。cancel は fill が残って逆に変わらなくなるため使わない
    // （実測: Substack の回転見出しは enter 中に freeze を引くと data-active が落ちる）。
    // 無限アニメーションは finish() が例外になるので個別に握りつぶす。
    try { for (const a of el.getAnimations()) { try { a.finish(); } catch (e) {} } } catch (e) {}
    const keep = [];
    for (const name of names) {
      const val = el.getAttribute(name);
      if (exhausted || performance.now() - t0 > 10000) {
        exhausted = true;
        // 判定できなかった属性は保持側に倒す: 予算切れで一律に落とすと、
        // 巨大な頁の後半要素の状態属性が落ちて保存物が崩れるため。
        // 値が大きいもの（埋め込みデータ等）は見た目の状態ではないので除く。
        if (val !== null && val.length <= 256) { keep.push(name); }
        continue;
      }
      const before = SIG_SUBTREE(el);
      el.removeAttribute(name);
      const changed = SIG_SUBTREE(el) !== before;
      el.setAttribute(name, val);
      if (changed) { keep.push(name); }
    }
    if (keep.length > 0) {
      el.setAttribute('data-gy-keep', keep.join(' '));
      kept += keep.length;
    }
  }
  return kept;
})()"##;

/// 実行時に差し込まれた CSS を回収する（`<style>` へ書き戻し、構築済みの
/// スタイルシートは新しい `<style>` として head の末尾へ足す）。
const RUNTIME_CSS_JS: &str = r##"(() => {
  const dump = (rules) => {
    let out = '';
    for (let i = 0; i < rules.length; i++) { out += rules[i].cssText + '\n'; }
    return out;
  };
  let sheets = 0, filled = 0, bytes = 0, adopted = 0;
  const nodes = document.querySelectorAll('style');
  for (let i = 0; i < nodes.length; i++) {
    const el = nodes[i];
    const sheet = el.sheet;
    if (!sheet) { continue; }
    let rules;
    try { rules = sheet.cssRules; } catch (e) { continue; }
    if (!rules || rules.length === 0) { continue; }
    sheets++;
    let live = '';
    try { live = dump(rules); } catch (e) { continue; }
    if (!live) { continue; }
    const have = el.textContent || '';
    if (have.length >= live.length) { continue; }
    el.textContent = live;
    filled++;
    bytes += live.length - have.length;
  }
  const list = document.adoptedStyleSheets || [];
  if (list.length > 0) {
    let css = '';
    for (let i = 0; i < list.length; i++) { try { css += dump(list[i].cssRules); } catch (e) {} }
    if (css) {
      const st = document.createElement('style');
      st.textContent = css;
      document.head.appendChild(st);
      adopted++;
      bytes += css.length;
    }
  }
  return JSON.stringify({ sheets: sheets, filled: filled, adopted: adopted, bytes: bytes });
})()"##;

/// 読み込みが済んでから初めて差し込まれる告知（実測: Google マップの
/// 「ログインして Google マップを最大限に活用しましょう」は live でも数秒後に出る）は、
/// 操作段の覆い閉じの時点でまだ DOM に無い。引き取る直前に見る。
/// 閉じる語が書かれた操作子を押し、押せない作りは中身の薄い dialog だけ隠す。
fn dismiss_late(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": LATE_DISMISS_JS, "returnByValue": true, "awaitPromise": true }),
        Some(session),
    )?;
    let v = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if v.is_empty() {
        return Ok(());
    }
    let closed = serde_json::from_str::<Value>(v)
        .ok()
        .and_then(|j| j.get("closed").and_then(Value::as_u64))
        .unwrap_or(0);
    if closed > 0 {
        eprintln!("[webfossil] 遅れて出た告知を閉じました: {v}");
    }
    Ok(())
}

const LATE_DISMISS_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const WORDS = ["表示しない", "二度と表示しない", "あとで", "後で", "スキップ", "閉じる", "とじる", "わかった", "ok", "not now", "no thanks", "skip", "dismiss"];
  const KEEP_OUT = /ログイン|サインイン|ログオン|cookie|クッキー|通知|ニュースレター|アプリ|ダウンロード|位置情報/i;
  const wordOf = (el) => {
    const s = (el.textContent || "").replace(/\s+/g, " ").trim().toLowerCase();
    return s.length > 0 && s.length <= 24 && WORDS.indexOf(s) >= 0;
  };
  const small = (el) => {
    const q = el.getBoundingClientRect();
    return q.width >= 6 && q.height >= 6 && q.width <= 320 && q.height <= 120;
  };
  const dialogs = () => Array.from(document.querySelectorAll("[role=dialog], [aria-modal=true]")).filter((el) => {
    const q = el.getBoundingClientRect();
    return q.width >= 40 && q.height >= 40;
  });
  let closed = 0;
  for (let round = 0; round < 2; round++) {
    if (!dialogs().length) break;
    let hit = null;
    for (const el of Array.from(document.querySelectorAll("button, a, [role=button], span"))) {
      if (!wordOf(el) || !small(el)) continue;
      hit = el;
      break;
    }
    if (hit) {
      try { hit.click(); closed++; } catch (e) {}
      await sleep(400);
      if (!dialogs().length) break;
      continue;
    }
    for (const d of dialogs()) {
      const txt = (d.innerText || "").trim();
      if (txt.length > 200) continue;
      if (!KEEP_OUT.test(d.getAttribute("aria-label") || "") && !KEEP_OUT.test(txt)) continue;
      let top = d;
      for (let up = d.parentElement, i = 0; up && i < 8; i++, up = up.parentElement) {
        const q = up.getBoundingClientRect();
        const cs = getComputedStyle(up);
        if ((cs.position === "fixed" || cs.position === "absolute") && q.width >= window.innerWidth * 0.7 && q.height >= window.innerHeight * 0.5) {
          top = up;
        }
      }
      try { top.style.display = "none"; closed++; } catch (e) {}
    }
    await sleep(120);
  }
  return JSON.stringify({ closed: closed, left: dialogs().length });
})()"##;

/// canvas に描かれた絵（地図・グラフ・ゲーム）は DOM に残らず、sanitize は canvas を
/// 落とすので魚拓では真っ黒な箱になる（実測: Google マップ）。引き取る直前に、
/// 画面に見えている大きい canvas を画像へ焼き付けて同じ位置に重ねておく。
fn freeze_canvases(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": CANVAS_JS, "returnByValue": true }),
        Some(session),
    )?;
    let n = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if n > 0 {
        eprintln!("[webfossil] 画面に描かれた絵を {n} 枚写し取りました");
    }
    Ok(())
}

const CANVAS_JS: &str = r##"(() => {
  const LIMIT = 250000;
  const t0 = performance.now();
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  // canvas の一部だけを、長辺 1600px を上限に焼く（base64 が 256KB を超えると保存されない）。
  const bake = (cv, sx, sy, sw, sh) => {
    if (sw < 1 || sh < 1) return "";
    let k = Math.min(1600 / sw, 1600 / sh, 1);
    for (let i = 0; i < 3; i++) {
      const s = document.createElement("canvas");
      s.width = Math.max(1, Math.round(sw * k));
      s.height = Math.max(1, Math.round(sh * k));
      try { s.getContext("2d").drawImage(cv, sx, sy, sw, sh, 0, 0, s.width, s.height); } catch (e) { return ""; }
      const url = s.toDataURL("image/webp", 0.85);
      if (url.indexOf("data:image/") !== 0) return "";
      if (url.length <= LIMIT) return url;
      k *= 0.72;
    }
    return "";
  };
  let n = 0;
  for (const cv of Array.from(document.querySelectorAll("canvas"))) {
    if (performance.now() - t0 > 3000) break;
    const w = cv.offsetWidth;
    const h = cv.offsetHeight;
    if (w < 400 || h < 300) {
      // 小さい canvas は大きな絵の置き場所取りをせず、その場で img に
      // 置き換えて残す。この段を通らないと消毒で canvas ごと落ち、
      // 図表のような中身が丸ごと消える（実測: 300x150 の canvas が欠落）。
      // 極小（飾り・追跡用）は従来どおり素通りする。
      if (w >= 8 && h >= 8 && cv.parentNode && cv.width >= 1 && cv.height >= 1) {
        const url = bake(cv, 0, 0, cv.width, cv.height);
        if (url) {
          const im = document.createElement("img");
          im.setAttribute("data-gy-canvas", "1");
          im.setAttribute("alt", cv.getAttribute("aria-label") || "");
          im.setAttribute("loading", "eager");
          im.setAttribute("decoding", "sync");
          for (const at of ["class", "style", "title"]) {
            const v = cv.getAttribute(at);
            if (v) { im.setAttribute(at, v); }
          }
          im.setAttribute("width", String(cv.width));
          im.setAttribute("height", String(cv.height));
          im.src = url;
          try { cv.replaceWith(im); n++; } catch (e) {}
        }
      }
      continue;
    }
    if (!cv.parentNode) continue;
    const cr = cv.getBoundingClientRect();
    const sx = cv.width / Math.max(1, w);
    const sy = cv.height / Math.max(1, h);
    // canvas を包む transform 層は、canvas が落ちると中身を失って幅 0 に潰れる（実測:
    // Google マップの DIV.VnO4Ib が 0x0）。そこへ置くと絵は読まれも表示もされないので、
    // 実際に大きさを持つ祖先まで上げ、その箱を基準に位置を測り直す。
    let host = cv.parentNode;
    for (let up = cv.parentNode, i = 0; up && up !== document.body && i < 8; up = up.parentElement, i++) {
      if (up.offsetWidth >= w * 0.5 && up.offsetHeight >= h * 0.3) { host = up; break; }
    }
    const hr = host.getBoundingClientRect();
    // 画面の大半を占める絵（地図など）は、置き場所ごと 100% に伸ばして窓幅に追随させる。
    const big = hr.width >= vw * 0.55 && hr.height >= vh * 0.35;
    let target = host;
    if (big && host.parentElement) {
      const pr = host.parentElement.getBoundingClientRect();
      if (pr.width >= hr.width - 1 && pr.height >= hr.height - 1) target = host.parentElement;
    }
    let tr = target.getBoundingClientRect();
    // 見えている範囲（canvas と置き場所の交差）だけを焼く。
    let left = Math.max(cr.left, tr.left);
    let top = Math.max(cr.top, tr.top);
    const right = Math.min(cr.right, tr.right);
    const bottom = Math.min(cr.bottom, tr.bottom);
    let cw = right - left;
    let ch = bottom - top;
    const fill = big && cw >= tr.width * 0.6 && ch >= tr.height * 0.6;
    let url = "";
    if (fill) {
      url = bake(cv, (left - cr.left) * sx, (top - cr.top) * sy, cw * sx, ch * sy);
    } else {
      target = host;
      tr = hr;
      left = Math.max(cr.left, tr.left);
      top = Math.max(cr.top, tr.top);
      cw = Math.max(1, Math.min(cr.right, tr.right) - left);
      ch = Math.max(1, Math.min(cr.bottom, tr.bottom) - top);
      url = bake(cv, (left - cr.left) * sx, (top - cr.top) * sy, cw * sx, ch * sy);
    }
    if (!url) continue;
    const im = document.createElement("img");
    im.setAttribute("data-gy-canvas", "1");
    im.setAttribute("alt", "");
    // 幅 0 の箱に入ると遅延読み込みのままデコードされない（実測: naturalWidth 0）。
    im.setAttribute("loading", "eager");
    im.setAttribute("decoding", "sync");
    im.src = url;
    // 頁の .g-page img { max-width: 100% } は 0 幅の親で 0 に潰す。important で上書きする。
    im.style.setProperty("position", "absolute", "important");
    if (fill) {
      // 置き場所ごと伸ばすので、絵は箱いっぱいに敷く（窓幅が変わっても黒く抜けない）。
      target.style.setProperty("width", "100%", "important");
      target.style.setProperty("height", "100%", "important");
      // 高さ100%の祖先チェーンは、保存側のスコープ化や canvas の除去で切れると 0 に潰れる
      // （実測: 焼き付け img が 1400x0）。切り取った高さを床として刻む。
      target.style.setProperty("min-height", ch + "px", "important");
      // target までの中間の祖先にも、取得時の高さを床として刻む。中間箱が
      // 高さ100%チェーンの断絶で 0 に潰れると、その overflow が兄弟の UI
      // まで切り取り、焼き付けの白い絵だけが残る（実測: excalidraw の
      // 操作 UI が高さ 0 の中間箱にクリップされ頁が真っ白に見えた。第6ラウンド）。
      for (let anc = cv.parentElement; anc; anc = anc.parentElement) {
        const ar = anc.getBoundingClientRect();
        if (ar.height > 0) anc.style.setProperty("min-height", Math.round(ar.height) + "px", "important");
        if (anc === target) break;
      }
      im.style.setProperty("left", "0", "important");
      im.style.setProperty("top", "0", "important");
      im.style.setProperty("width", "100%", "important");
      im.style.setProperty("height", "100%", "important");
      im.style.setProperty("min-height", ch + "px", "important");
      im.style.setProperty("object-fit", "cover", "important");
    } else {
      // fill でない焼き付けでも、置き場所の箱は canvas が消えると高さ 0 に
      // 潰れる（実測: Chart.js の .chart-view。canvas がその箱の唯一の
      // 高さの源だった）。絶対配置の絵だけが残ると、潰れた箱の位置から
      // 後続の内容へ絵が被さる。fill と同じく、canvas の親から置き場所
      // までの祖先に取得時の高さを床として刻む（第18ラウンド）。
      for (let anc = cv.parentElement; anc; anc = anc.parentElement) {
        const ar = anc.getBoundingClientRect();
        if (ar.height > 0) anc.style.setProperty("min-height", Math.round(ar.height) + "px", "important");
        if (anc === target) break;
      }
      im.style.setProperty("left", (left - tr.left) + "px", "important");
      im.style.setProperty("top", (top - tr.top) + "px", "important");
      im.style.setProperty("width", cw + "px", "important");
      im.style.setProperty("height", ch + "px", "important");
      im.style.setProperty("min-width", cw + "px", "important");
      im.style.setProperty("object-fit", "fill", "important");
    }
    im.style.setProperty("max-width", "none", "important");
    im.style.setProperty("max-height", "none", "important");
    im.style.setProperty("border", "0", "important");
    im.style.setProperty("z-index", "0", "important");
    im.style.setProperty("pointer-events", "none", "important");
    if (getComputedStyle(target).position === "static") target.style.position = "relative";
    try { target.appendChild(im); n++; } catch (e) {}
  }
  return n;
})()"##;
/// サムネイルを iframe 内のプレイヤーが描くサイトでは、iframe を落とす魚拓に絵が残らない
/// （実測: ニコニコのヒーローが「コンテンツの取得に失敗しました」の黒箱だけになる）。
/// 要素が持っているサムネイル URL を、実画像として取得物に写し取ってから引き取る。
/// 大きな埋め込み枠の中身を、その場の見た目のまま写し取る。
/// 枠（iframe）は消毒で落とされるため、動画背景のような大きな枠は
/// 写真1枚に置き換えて残す。小さい枠（広告など）は触らない。
const IFRAME_PROBE_JS: &str = r##"(() => {
  const vw = window.innerWidth || 1, vh = window.innerHeight || 1;
  const out = [];
  const frames = document.querySelectorAll("iframe");
  for (let i = 0; i < frames.length; i++) {
    const r = frames[i].getBoundingClientRect();
    if (r.width < 480 || r.height < 270) { continue; }
    if (r.width * r.height < vw * vh * 0.08) { continue; }
    out.push(i);
  }
  return out.slice(0, 4);
})()"##;

const IFRAME_RECT_JS: &str = r##"(() => {
  const frames = document.querySelectorAll("iframe");
  const el = frames[window.__gyFrameIdx];
  if (!el) { return null; }
  el.scrollIntoView({block: "center", inline: "start"});
  const r = el.getBoundingClientRect();
  return {x: r.left + window.scrollX, y: r.top + window.scrollY, width: r.width, height: r.height, sx: window.scrollX, sy: window.scrollY, vw: window.innerWidth, vh: window.innerHeight};
})()"##;

const IFRAME_REPLACE_JS: &str = r##"(() => {
  const frames = document.querySelectorAll("iframe");
  const el = frames[window.__gyFrameIdx];
  const src = window.__gyFrameSrc;
  if (!el || !src) { return false; }
  const img = document.createElement("img");
  img.setAttribute("src", src);
  img.setAttribute("data-gy-frame", "1");
  img.setAttribute("alt", "");
  // YouTube 埋め込みなら動画 ID を控える（配信時に実動画へ戻せるよう）。
  const ytm = (el.getAttribute("src") || el.src || "").match(/(?:youtube\.com\/(?:embed|shorts|live)\/|youtu\.be\/)([A-Za-z0-9_-]{6,})/);
  if (ytm) { img.setAttribute("data-gy-ytid", ytm[1]); }
  const parent = el.parentElement;
  if (parent) {
    const ps = getComputedStyle(parent);
    if (ps.position === "static") { parent.style.setProperty("position", "relative", "important"); }
    // 親が画面比の高さ（100% 等）に依存していると、魚拓側の包含ブロックでは
    // 高さが潰れて overflow:hidden に静止画ごとクリップされるため外す。
    parent.style.setProperty("overflow", "visible", "important");
  }
  img.style.setProperty("position", "absolute", "important");
  // 取得時の枠の矩形（px固定）で置くと、閲覧時の窓幅とずれて縁が抜ける。
  // 枠が親からはみ出す背景型（動画背景など）なら、親いっぱいに cover で置く。
  const er = el.getBoundingClientRect();
  const pr = parent ? parent.getBoundingClientRect() : null;
  const bleed = !!pr && (er.left < pr.left - 1 || er.top < pr.top - 1 ||
    er.right > pr.right + 1 || er.bottom > pr.bottom + 1);
  if (bleed) {
    img.style.setProperty("left", "0", "important");
    img.style.setProperty("top", "0", "important");
    img.style.setProperty("width", "100%", "important");
    img.style.setProperty("height", Math.round(pr.height) + "px", "important");
    img.style.setProperty("object-fit", "cover", "important");
  } else {
    const clip = window.__gyFrameClip;
    const cw = clip ? Math.round(clip.w) : el.offsetWidth;
    const ch = clip ? Math.round(clip.h) : el.offsetHeight;
    img.style.setProperty("left", (el.offsetLeft + (clip ? Math.round(clip.dx) : 0)) + "px", "important");
    img.style.setProperty("top", (el.offsetTop + (clip ? Math.round(clip.dy) : 0)) + "px", "important");
    img.style.setProperty("width", cw + "px", "important");
    img.style.setProperty("height", ch + "px", "important");
    img.style.setProperty("object-fit", "fill", "important");
  }
  img.style.setProperty("border", "0", "important");
  img.style.setProperty("margin", "0", "important");
  img.style.setProperty("max-width", "none", "important");
  // 枠を外すと in-flow の高さを失って祖先が潰れる（広告帯など）。除去前の高さを控え、縮んだ分を戻す。
  const ancHeights = [];
  if (parent) {
    let anc = parent;
    while (anc && anc !== document.body) {
      ancHeights.push([anc, anc.getBoundingClientRect().height]);
      anc = anc.parentElement;
    }
  }
  parent.insertBefore(img, el);
  el.remove();
  for (const pair of ancHeights) {
    const a = pair[0];
    if (pair[1] > 0 && a.getBoundingClientRect().height < pair[1] - 1) {
      a.style.setProperty("height", Math.round(pair[1]) + "px", "important");
      a.style.setProperty("box-sizing", "border-box", "important");
    }
  }
  return true;
})()"##;

/// 枠の写し取りはページ表面を撮るため、その枠の上に重なる文字や操作子まで一緒に写る。
/// 撮る間だけ対象の枠とその祖先以外を消し、写し終えたら戻す。
const IFRAME_HIDE_JS: &str = r##"(() => {
  const frames = document.querySelectorAll("iframe");
  const el = frames[window.__gyFrameIdx];
  if (!el) { return false; }
  const keep = new Set();
  let n = el;
  while (n) { keep.add(n); n = n.parentElement; }
  window.__gyHidden = [];
  document.querySelectorAll("body *").forEach((e) => {
    if (keep.has(e)) { return; }
    if (e.style.getPropertyValue("visibility")) { return; }
    window.__gyHidden.push(e);
    e.style.setProperty("visibility", "hidden", "important");
  });
  void document.body.offsetWidth;
  return window.__gyHidden.length;
})()"##;

const IFRAME_SHOW_JS: &str = r##"(() => {
  const list = window.__gyHidden || [];
  for (const e of list) { e.style.removeProperty("visibility"); }
  window.__gyHidden = [];
  return list.length;
})()"##;

fn freeze_iframe_frames(conn: &mut Spawned, session: &str) -> Result<()> {
    let frames = conn.call(
        "Runtime.evaluate",
        json!({ "expression": IFRAME_PROBE_JS, "returnByValue": true }),
        Some(session),
    )?;
    let idxs = frames
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut done = 0usize;
    for idx in idxs.iter().rev() {
        let Some(i) = idx.as_u64() else { continue };
        let set = conn.call(
            "Runtime.evaluate",
            json!({ "expression": format!("window.__gyFrameIdx = {}", i), "returnByValue": true }),
            Some(session),
        );
        if set.is_err() { continue; }
        let rect = conn.call(
            "Runtime.evaluate",
            json!({ "expression": IFRAME_RECT_JS, "returnByValue": true }),
            Some(session),
        )?;
        let Some(v) = rect.get("result").and_then(|r| r.get("value")) else { continue };
        let (Some(x), Some(y), Some(w), Some(h)) = (
            v.get("x").and_then(|n| n.as_f64()),
            v.get("y").and_then(|n| n.as_f64()),
            v.get("width").and_then(|n| n.as_f64()),
            v.get("height").and_then(|n| n.as_f64()),
        ) else { continue };
        if w < 1.0 || h < 1.0 { continue; }
        // 窓の外に出る部分は白く焼かれるため、写し取りは窓との交わりだけにする。
        let sx = v.get("sx").and_then(|n| n.as_f64()).unwrap_or(x);
        let sy = v.get("sy").and_then(|n| n.as_f64()).unwrap_or(y);
        let vw = v.get("vw").and_then(|n| n.as_f64()).unwrap_or(w);
        let vh = v.get("vh").and_then(|n| n.as_f64()).unwrap_or(h);
        let cx = x.max(sx);
        let cy = y.max(sy);
        let cw = (x + w).min(sx + vw) - cx;
        let ch = (y + h).min(sy + vh) - cy;
        if cw < 1.0 || ch < 1.0 { continue; }
        let (dx, dy) = (cx - x, cy - y);
        // 枠の上に重なる文字や操作子は写し取らない（ページ表面を撮るため）。
        let _ = conn.call(
            "Runtime.evaluate",
            json!({ "expression": IFRAME_HIDE_JS, "returnByValue": true }),
            Some(session),
        );
        std::thread::sleep(Duration::from_millis(300));
        let shot = conn.call(
            "Page.captureScreenshot",
            json!({
                "format": "jpeg",
                "quality": 80,
                "clip": { "x": cx, "y": cy, "width": cw, "height": ch, "scale": 1 },
                "captureBeyondViewport": false,
            }),
            Some(session),
        );
        let _ = conn.call(
            "Runtime.evaluate",
            json!({ "expression": IFRAME_SHOW_JS, "returnByValue": true }),
            Some(session),
        );
        let Ok(shot) = shot else { continue };
        let Some(data) = shot.get("data").and_then(|d| d.as_str()) else { continue };
        let clip_expr = format!(
            "window.__gyFrameClip = {}",
            serde_json::json!({ "dx": dx, "dy": dy, "w": cw, "h": ch })
        );
        let _ = conn.call(
            "Runtime.evaluate",
            json!({ "expression": clip_expr, "returnByValue": true }),
            Some(session),
        );
        let url = format!("data:image/jpeg;base64,{}", data);
        let expr = format!("window.__gyFrameSrc = {}", serde_json::to_string(&url)?);
        let put = conn.call(
            "Runtime.evaluate",
            json!({ "expression": expr, "returnByValue": true }),
            Some(session),
        );
        if put.is_err() { continue; }
        let swapped = conn.call(
            "Runtime.evaluate",
            json!({ "expression": IFRAME_REPLACE_JS, "returnByValue": true }),
            Some(session),
        )?;
        let ok = swapped
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if ok { done += 1; }
    }
    if done > 0 {
        eprintln!("[webfossil] 埋め込み枠を {} 件写し取りました", done);
    }
    Ok(())
}

/// 読み込み完了したのに opacity: 0 のまま凍っている画像を可視化する。
///
/// タイル地図や遅延フェードインのライブラリは、画像の読み込み完了後に
/// JS（requestAnimationFrame 等）で opacity を 0→1 へ倒して表示する。
/// 取得用ブラウザではその一手が回らないまま直列化されることがあり、
/// 素材も位置も揃っているのに透明なタイルだけが残る（実測:
/// OpenStreetMap の Leaflet タイル。全タイルが leaflet-tile-loaded で
/// 読み込み済みなのに style の opacity: 0 のまま保存され、地図が
/// ほぼ空白になった。第10ラウンド）。読み込み済み（naturalWidth > 0）で
/// インラインの opacity が "0" の img に限り、遷移の終わった姿として
/// opacity を外す。読み込みに失敗した画像や、class 側で隠されている
/// 画像は対象にしない。
const FADED_IMG_JS: &str = r##"(() => {
  let settled = 0;
  for (const im of Array.from(document.images)) {
    try {
      if (!im.complete || im.naturalWidth === 0) { continue; }
      if (im.style && im.style.opacity === '0') {
        im.style.opacity = '';
        settled++;
      }
    } catch (e) {}
  }
  return settled;
})()"##;

fn freeze_faded_images(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": FADED_IMG_JS, "returnByValue": true }),
        Some(session),
    )?;
    let settled = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if settled > 0 {
        eprintln!("[webfossil] フェード途中で凍っていた画像を {settled} 枚可視化しました");
    }
    Ok(())
}

fn freeze_thumbnails(conn: &mut Spawned, session: &str) -> Result<()> {
    let out = conn.call(
        "Runtime.evaluate",
        json!({ "expression": THUMB_JS, "returnByValue": true, "awaitPromise": true }),
        Some(session),
    )?;
    let posters = out
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if posters > 0 {
        eprintln!("[webfossil] プレイヤーの代わりの静止画を {posters} 枚写し取りました");
    }
    Ok(())
}

/// 要素が持っているサムネイル URL を実画像として写し取る。
///
/// 見えている絵（80x45 以上）が既にある要素は触らない。url は http(s) だけを採る
/// （data: や相対 URL を入れると、魚拓の origin 基準で解決されて別物になる）。
const THUMB_JS: &str = r##"(async () => {
  const ATTRS = ["data-thumbnail-url", "data-thumbnail", "data-thumb", "data-poster", "data-preview-image"];
  const thumbOf = (el) => {
    for (const a of ATTRS) {
      const v = (el.getAttribute(a) || "").trim();
      if (/^https?:\/\//i.test(v)) { return v; }
    }
    const p = (el.getAttribute("poster") || "").trim();
    return /^https?:\/\//i.test(p) ? p : null;
  };
  const showsMedia = (el) => {
    for (const k of Array.from(el.querySelectorAll("img, video, canvas"))) {
      const r = k.getBoundingClientRect();
      if (r.width >= 80 && r.height >= 45) { return true; }
    }
    return false;
  };
  // サムネイルには拡大版（末尾に .L など）があることが多いが、付け足して 404 になる
  // サイトもある。読み込みを試して、通ったときだけ大きい方を採る。
  const betterSrc = (src) => new Promise((resolve) => {
    // 速さ優先では拡大版を試さない（実測 0.8 秒）。元の URL のまま写す。
    if (window.__gyFast) { resolve(src); return; }
    if (/\.[a-z0-9]{2,5}(\?|#|$)/i.test(src)) { resolve(src); return; }
    const big = src + ".L";
    let settled = false;
    const done = (ok) => { if (settled) { return; } settled = true; resolve(ok ? big : src); };
    const im = new Image();
    im.onload = () => done(true);
    im.onerror = () => done(false);
    im.src = big;
    setTimeout(() => done(false), 3000);
  });
  const seen = new Set();
  // 先に候補を集め、拡大版の当てを並べてから貼る。URL ごとに順に待つと枚数分
  // 積み上がる（実測 0.77 秒）。並べても採る URL は 1 枚ずつのときと同じ。
  const jobs = [];
  for (const el of Array.from(document.querySelectorAll("[data-thumbnail-url], [data-thumbnail], [data-thumb], [data-poster], [data-preview-image], video[poster]"))) {
    try {
      const raw = thumbOf(el);
      if (!raw || seen.has(raw)) { continue; }
      const rect = el.getBoundingClientRect();
      if (rect.width < 120 || rect.height < 90) { continue; }
      if (showsMedia(el)) { continue; }
      if (getComputedStyle(el).position === "static") { el.style.position = "relative"; }
      seen.add(raw);
      jobs.push({ el: el, raw: raw });
    } catch (e) {}
  }
  const sources = await Promise.all(jobs.map((job) => betterSrc(job.raw)));
  let posters = 0;
  for (let i = 0; i < jobs.length; i++) {
    try {
      const poster = document.createElement("img");
      poster.setAttribute("data-gy-poster", "1");
      poster.setAttribute("alt", "");
      poster.setAttribute("src", sources[i]);
      poster.setAttribute("style", "position:absolute;left:0;top:0;width:100%;height:100%;object-fit:cover;border:0;z-index:0;");
      jobs[i].el.appendChild(poster);
      posters++;
    } catch (e) {}
  }
  return posters;
})()"##;
/// プレイヤーの位置と、操作バーが隠れているかを取る。
const PLAYER_PROBE_JS: &str = r##"(() => {
  const p = document.querySelector(".html5-video-player");
  if (!p) return null;
  try { p.scrollIntoView({ block: "center" }); } catch (e) {}
  const r = p.getBoundingClientRect();
  return {
    x: Math.round(r.x + r.width / 2),
    y: Math.round(r.y + r.height / 2),
    hidden: p.classList.contains("ytp-autohide") || p.classList.contains("ytp-hide-controls"),
  };
})()"##;

/// 動かしても隠れたままなら、自動非表示の印を外してバーの見える状態に揃える。
const PLAYER_FORCE_JS: &str = r##"(() => {
  const p = document.querySelector(".html5-video-player");
  if (!p) return false;
  p.classList.remove("ytp-autohide");
  p.classList.remove("ytp-hide-controls");
  return !p.classList.contains("ytp-autohide") && !p.classList.contains("ytp-hide-controls");
})()"##;


/// 操作バーを取得のうちに出す。
///
/// サイトは trusted なポインタ移動でしか自動非表示を解かないので、
/// JS の合成イベントではなく CDP の入力としてマウスを動かす。
/// バーは数秒でまた隠れるため、呼び出し側は動かしたら直ちに DOM を引き取ること。
fn show_player_controls(conn: &mut Spawned, session: &str) -> Result<()> {
    let value = conn
        .call(
            "Runtime.evaluate",
            json!({ "expression": PLAYER_PROBE_JS, "returnByValue": true }),
            Some(session),
        )?
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null);
    let x = value.get("x").and_then(Value::as_f64).unwrap_or(-1.0);
    let y = value.get("y").and_then(Value::as_f64).unwrap_or(-1.0);
    if !(x >= 0.0) || !(y >= 0.0) {
        return Ok(());
    }
    if value.get("hidden").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let x = x.clamp(8.0, 1352.0);
    let y = y.clamp(8.0, 892.0);
    for step in 0..3 {
        let offset = f64::from(step) * 6.0;
        conn.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseMoved",
                "x": x + offset,
                "y": y + offset,
                "button": "none",
                "pointerType": "mouse",
            }),
            Some(session),
        )?;
        std::thread::sleep(Duration::from_millis(250));
    }
    let still_hidden = conn
        .call(
            "Runtime.evaluate",
            json!({ "expression": PLAYER_PROBE_JS, "returnByValue": true }),
            Some(session),
        )?
        .get("result")
        .and_then(|r| r.get("value"))
        .and_then(|v| v.get("hidden"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    eprintln!("[webfossil] 操作バー: 取得時に復帰={}", !still_hidden);
    if still_hidden {
        conn.call(
            "Runtime.evaluate",
            json!({ "expression": PLAYER_FORCE_JS, "returnByValue": true }),
            Some(session),
        )?;
    }
    Ok(())
}

fn with_doctype(dom: String) -> String {
    let head = dom.get(..16).unwrap_or(&dom).to_ascii_lowercase();
    if head.starts_with("<!doctype") {
        dom
    } else {
        format!("<!DOCTYPE html>{dom}")
    }
}

/// Chrome とパイプで喋るための最小の CDP クライアント。
struct Spawned {
    child: std::process::Child,
    tx: File,
    rx: Receiver<Value>,
    next_id: u64,
    /// 永続プロファイルを使っているか。使っている間は門番を握り続け、
    /// プロファイルのディレクトリも消さない。
    persistent: bool,
    _gate: Option<GateHold>,
}

impl Spawned {
    fn start(chrome: &std::path::Path, dir: &std::path::Path, persistent: bool) -> Result<Self> {
        // 永続プロファイルは同時に 1 本だけ。門番を取り、Chrome が生きている間
        // （＝この Spawned が生きている間）握り続ける。埋まっていれば起動しない。
        let gate = if persistent {
            match profile_gate().try_acquire() {
                Some(h) => Some(h),
                None => bail!("永続プロファイルは使用中です"),
            }
        } else {
            None
        };
        let (in_read, in_write) = pipe()?;
        let (out_read, out_write) = pipe()?;
        // 3 番と 4 番に重ならないよう、いったん 10 番以降へ複製してから dup2 する。
        let child_in = dup_high(in_read)?;
        let child_out = dup_high(out_write)?;
        let mut cmd = Command::new(chrome);
        // headed 指定のときは --headless=new を付けない（Xvfb 等の画面で開く）。
        if !chrome_headed() {
            cmd.arg("--headless=new");
        }
        // GPU は無効化せず、ソフトウェア描画の WebGL（SwiftShader）を有効にする。
        // --disable-gpu だと WebGL が丸ごと使えず、WebGL 地図・3D の頁が
        // 真っ白に保存される（第18ラウンド実測: MapLibre のデモが空白）。
        // 実測（Chrome 159）: 引数なしでも WebGL は落ちるが、
        // --use-angle=swiftshader で WebGL 1/2 とも使えるようになる。
        cmd.arg("--use-angle=swiftshader")
            .arg("--enable-unsafe-swiftshader")
            .arg("--no-sandbox")
            .arg("--disable-dev-shm-usage")
            .arg("--hide-scrollbars")
            .arg("--window-size=1360,900")
            .arg("--lang=ja-JP")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--mute-audio")
            .arg(format!("--user-agent={}", chrome_ua(chrome)))
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--autoplay-policy=no-user-gesture-required")
            .arg(format!("--user-data-dir={}", dir.display()))
            .arg("--remote-debugging-pipe")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(child_in, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::dup2(child_out, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().context("Chrome を起動できませんでした")?;
        // 親側で使わない端を閉じる（閉じないと相手の終了を検知できない）。
        unsafe {
            libc::close(in_read);
            libc::close(child_in);
            libc::close(out_write);
            libc::close(child_out);
        }
        let tx = unsafe { File::from_raw_fd(in_write) };
        let read_file = unsafe { File::from_raw_fd(out_read) };
        let (sender, rx) = channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(read_file);
            let mut frame: Vec<u8> = Vec::with_capacity(64 * 1024);
            loop {
                frame.clear();
                match reader.read_until(0, &mut frame) {
                    Ok(0) => break,
                    Ok(_) => {
                        if frame.last() == Some(&0) {
                            frame.pop();
                        }
                        if frame.is_empty() {
                            continue;
                        }
                        match serde_json::from_slice::<Value>(&frame) {
                            Ok(value) => {
                                if sender.send(value).is_err() {
                                    break;
                                }
                            }
                            Err(_) => continue,
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            child,
            tx,
            rx,
            next_id: 1,
            persistent,
            _gate: gate,
        })
    }

    fn call(&mut self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session_id) = session {
            message["sessionId"] = json!(session_id);
        }
        let mut bytes = serde_json::to_vec(&message).context("CDP の要求を作れませんでした")?;
        bytes.push(0);
        self.tx
            .write_all(&bytes)
            .context("CDP へ書き込めませんでした")?;
        self.tx.flush().ok();
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("CDP の応答が返りませんでした（{method}）");
            }
            match self.rx.recv_timeout(left) {
                Ok(value) => {
                    if value.get("id").and_then(|v| v.as_u64()) == Some(id) {
                        if let Some(error) = value.get("error") {
                            bail!("CDP がエラーを返しました（{method}）: {error}");
                        }
                        return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
                Err(RecvTimeoutError::Timeout) => bail!("CDP の応答が返りませんでした（{method}）"),
                Err(RecvTimeoutError::Disconnected) => bail!("CDP の接続が切れました（{method}）"),
            }
        }
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pipe() -> Result<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    if rc != 0 {
        bail!("パイプを作れませんでした: {}", std::io::Error::last_os_error());
    }
    Ok((fds[0], fds[1]))
}

fn dup_high(fd: RawFd) -> Result<RawFd> {
    let duped = unsafe { libc::fcntl(fd, libc::F_DUPFD, 10) };
    if duped < 0 {
        bail!(
            "ファイル記述子を複製できませんでした: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(duped)
}

/// 取得時にページの中で走らせる操作。返り値は集計だけの小さな JSON。
const INTERACT_JS: &str = r##"(async () => {
  const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
  // どの段が高いのかは勘で決めない。段の変わり目に時刻を控えて、あとでログに出す。
  const markT0 = performance.now();
  const markT = [];
  const mk = (label) => { markT.push([label, Math.round(performance.now() - markT0)]); };
  // 速さ優先（API の mode=quick）では、押した後の待ちを詰める。
  const FAST = !!window.__gyFast;
  // 自作コンポーネントは host の click() を拾わないことが多い。内側の実ボタンを押す。
  const clickable = (el) => {
    try {
      const inner = el.querySelector("#button, button, yt-button-shape button");
      if (inner) return inner;
      if (el.shadowRoot) {
        const deep = el.shadowRoot.querySelector("button, yt-button-shape button");
        if (deep) return deep;
      }
    } catch (e) {}
    return el;
  };
  const count = () => {
    const imgs = Array.from(document.querySelectorAll("#comments img"));
    let withSrc = 0;
    for (const im of imgs) {
      if (im.getAttribute("src") || im.getAttribute("srcset") || im.currentSrc) withSrc++;
    }
    const threads = document.querySelectorAll("#comments ytd-comment-thread-renderer, #comments article, #comments [data-comment-id]").length;
    return { imgs: imgs.length, withSrc: withSrc, threads: threads };
  };
  const before = count();
  // 全画面を半透明で覆う告知モーダル（初訪問者向けのお知らせ等）は、人がまず閉じるもの。
  // 閉じずに引き取ると、魚拓では覆いが残って本文が暗く沈み、押しても覆いに吸われる。
  // 隠すのではなく、取得のうちに人がやる操作（閉じる）をしてから保存する。
  const alphaOf = (col) => {
    const m = /rgba?\(([^)]+)\)/.exec(col || "");
    if (!m) return 1;
    const parts = m[1].split(",");
    return parts.length >= 4 ? parseFloat(parts[3]) : 1;
  };
  const coverOf = (el) => {
    try {
      const cs = getComputedStyle(el);
      if (cs.display === "none" || cs.visibility === "hidden") return null;
      if (parseFloat(cs.opacity || "1") < 0.05) return null;
      if (cs.position !== "fixed" && cs.position !== "absolute") return null;
      // z-index は 100 未満でも覆いになる。X のログイン誘導は z-50 の全画面で、
      // ここを 100 で切ると「覆いではない」と誤認して、ぼかし（backdrop-filter）と
      // クリックを吸う層がそのまま保存される。面積と半透明の条件が残るので、
      // 固定ヘッダーのような細い帯は引き続き弾かれる。
      const z = parseInt(cs.zIndex, 10);
      if (!(z >= 10)) return null;
      const r = el.getBoundingClientRect();
      const vw = window.innerWidth || 800;
      const vh = window.innerHeight || 600;
      if (r.width < vw * 0.7 || r.height < vh * 0.5) return null;
      // 半透明＝後ろを暗くする覆い。不透明な面は本文や固定パネルのことが多いので触らない。
      const a = alphaOf(cs.backgroundColor);
      if (!(a > 0.1 && a < 0.95)) return null;
      return r;
    } catch (e) { return null; }
  };
  const coverHits = () => {
    const hits = [];
    for (const el of Array.from(document.querySelectorAll("body *"))) {
      const cls = (el.className || "").toString();
      // 全要素の computedStyle を引くと重い。覆いになり得る形の要素だけ調べる。
      if (!el.hasAttribute("style") && !/modal|overlay|popup|backdrop|lightbox|mask|dialog/i.test(cls) && el.getAttribute("role") !== "dialog") continue;
      const r = coverOf(el);
      if (r) hits.push({ el: el, r: r });
    }
    hits.sort((a, b) => (b.r.width * b.r.height) - (a.r.width * a.r.height));
    return hits;
  };
  const closeControl = (hit) => {
    let best = null;
    let bestScore = 1e9;
    const box = hit.el.querySelectorAll("button, a, span, i, div, svg");
    for (const c of Array.from(box)) {
      const q = c.getBoundingClientRect();
      const label = ((c.className || "") + " " + (c.id || "") + " " + (c.getAttribute("aria-label") || "") + " " + (c.getAttribute("title") || "") + " " + (c.textContent || "")).toLowerCase();
      if (/login|signin|sign in|ログイン|会員登録|新規登録/.test(label)) continue;
      const named = /close|dismiss|閉じ|とじ|×|✕|✖|表示しない|二度と表示しない|あとで|後で|not now|no thanks|skip/.test(label);
      // 名指しの閉じる操作子は横長の文字だけの箱のことがある（実測: Google マップの
      // 「表示しない」）。位置だけで拾う候補は、閉じるボタンらしい小さいままにする。
      const maxW = named ? 320 : 80;
      const maxH = named ? 120 : 80;
      if (q.width < 6 || q.height < 6 || q.width > maxW || q.height > maxH) continue;
      // 右上寄りの小さい操作子は、閉じるボタンの位置に置かれることが多い。
      const corner = q.left > hit.r.left + hit.r.width * 0.6 && q.top < hit.r.top + hit.r.height * 0.4;
      if (!named && !corner) continue;
      const score = (named ? 0 : 1000) + Math.abs(q.top - hit.r.top) + Math.abs(hit.r.right - q.right);
      if (score < bestScore) { bestScore = score; best = c; }
    }
    return best;
  };
  const dismissCovers = async () => {
    let closed = 0;
    for (let round = 0; round < 3; round++) {
      const hits = coverHits();
      if (!hits.length) break;
      for (const hit of hits.slice(0, 2)) {
        const control = closeControl(hit);
        try {
          if (control) {
            control.setAttribute("data-gy-closing", "");
            clickable(control).click();
          } else if (getComputedStyle(hit.el).cursor === "pointer") {
            // 背景そのものが閉じるボタンの作り。押して閉じる。
            hit.el.setAttribute("data-gy-closing", "");
            hit.el.click();
          }
        } catch (e) {}
      }
      // 閉じる操作子を押した後、DOM から消えるまでの実測は 100ms 未満。従来の 250ms は
      // 払い過ぎで、X のように「操作の後で遅れて出る」告知ではこの待ちが毎回効いていた。
      await sleep(80);
      if (!coverHits().length) { closed++; break; }
      // 閉じる操作子が見当たらない作りは、Escape でも閉じることがある。
      try { document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", keyCode: 27, which: 27, bubbles: true })); } catch (e) {}
      await sleep(80);
      if (!coverHits().length) { closed++; break; }
    }
    for (const el of Array.from(document.querySelectorAll("[data-gy-closing]"))) el.removeAttribute("data-gy-closing");
    return closed;
  };
  const dismissed = await dismissCovers();
  mk("dismiss");
  let expanded = 0;
  const more = Array.from(document.querySelectorAll("#description-inline-expander #expand, tp-yt-paper-button#expand, #expand")).slice(0, 3);
  for (const btn of more) {
    try {
      clickable(btn).click(); expanded++; await sleep(300);
    } catch (e) {}
  }
  const comments = document.querySelector("#comments");
  if (comments) {
    try { comments.scrollIntoView({ block: "start" }); } catch (e) {}
    await sleep(1200);
  }
  const view = window.innerHeight || 800;
  // 全頁スクロールは引き取り段（REVEAL_LAZY_JS）が同じことをする。ここでも払うと
  // 遅延画像の呼び起こしを二度することになる（実測 5 秒の二重払い）。
  mk("comments");
  const afterScroll = count();
  // 「もっと見る」を押すと JS が後から本文を差し込む作り（知恵袋の追加回答など）は、
  // 保存した DOM に中身が残らない。配信時はサイトの JS が止まっているので開けない。
  // 取得のうちに、本文を増やしそうなボタンだけを、サイトの作りに依らず押しておく。
  const EXPAND_WORDS = ["もっと見る", "もっと読む", "続きを読む", "すべて表示", "全て表示", "もっと表示", "その他の回答", "回答をもっと見る", "返信をすべて", "コメントをすべて"];
  const DENY_WORDS = ["ログイン", "ログオン", "サインイン", "ログアウト", "会員登録", "新規登録", "無料登録", "認証", "パスワード", "アカウント", "メールアドレス", "登録する"];
  const ownText = (el) => (el.innerText || el.textContent || "").replace(/\s+/g, "").trim();
  const lookExpand = () => {
    const hits = [];
    for (const el of Array.from(document.querySelectorAll("button, [role=button], summary"))) {
      if (el.hasAttribute("data-gy-expanded")) continue;
      // リンクは押すと頁そのものが変わる（一覧の次頁など）ので触らない。
      if (el.closest("a[href]")) continue;
      const t = ownText(el);
      if (!t || t.length > 24) continue;
      if (!EXPAND_WORDS.some((w) => t.indexOf(w) >= 0)) continue;
      // ログインや会員登録の導線は押しても本文が増えず、別頁へ飛ぶだけなので触らない。
      if (DENY_WORDS.some((w) => t.indexOf(w) >= 0)) continue;
      // 押すと遷移しうる入れ物（フォーム・ナビ・ヘッダ・フッタ・リンク）の中も触らない。
      if (el.closest("form, nav, header, footer, [role=navigation]")) continue;
      if (el.hasAttribute("href") || el.hasAttribute("formaction")) continue;
      if (el.tagName === "BUTTON" && (el.getAttribute("type") || "").toLowerCase() === "submit") continue;
      const onclick = (el.getAttribute("onclick") || "").toLowerCase();
      if (onclick.indexOf("location") >= 0 || onclick.indexOf("href") >= 0 || onclick.indexOf(".open(") >= 0) continue;
      const r = el.getBoundingClientRect();
      if (r.width < 8 || r.height < 8) continue;
      hits.push(el);
    }
    return hits;
  };
  let expandClicks = 0;
  let expandNav = 0;
  let navAway = false;
  for (let round = 0; round < 3 && !navAway; round++) {
    const hits = lookExpand();
    if (!hits.length) break;
    for (const el of hits.slice(0, 4)) {
      const hrefBefore = location.href;
      try {
        el.setAttribute("data-gy-expanded", "");
        el.scrollIntoView({ block: "center" });
        clickable(el).click();
        expandClicks++;
        await sleep(700);
      } catch (e) {}
      // 見落としで別の頁へ移っていたら、元の頁へ戻してから打ち切る
      // （別頁を魚拓として保存しない）。
      if (location.href !== hrefBefore) {
        expandNav++;
        try { history.back(); } catch (e) {}
        await sleep(900);
        if (location.href !== hrefBefore) navAway = true;
        break;
      }
    }
    await sleep(900);
    window.scrollBy(0, Math.round(view * 0.6));
    await sleep(300);
  }
  let clicked = 0;
  for (let round = 0; round < 3; round++) {
    const fold = Array.from(document.querySelectorAll("#more-replies")).filter((el) => !el.hasAttribute("data-gy-fold"));
    if (!fold.length) break;
    for (const btn of fold.slice(0, 8)) {
      try {
        btn.setAttribute("data-gy-fold", "");
        btn.scrollIntoView({ block: "center" });
        clickable(btn).click();
        clicked++;
        await sleep(450);
      } catch (e) {}
    }
    await sleep(900);
    window.scrollBy(0, Math.round(view * 0.6));
    await sleep(300);
  }
  // 開いたのに中身が来ていない返信枠は、畳んで開き直すと取り直しが走る。
  let retried = 0;
  const emptyBox = (box) => box.querySelectorAll("ytd-comment-view-model, ytd-comment-renderer").length === 0;
  const boxes = Array.from(document.querySelectorAll("ytd-comment-replies-renderer")).filter(emptyBox).slice(0, 8);
  for (const box of boxes) {
    try {
      const less = box.querySelector("#less-replies");
      const again = box.querySelector("#more-replies");
      if (less) { clickable(less).click(); retried++; await sleep(250); }
      if (again) { clickable(again).click(); retried++; await sleep(700); }
    } catch (e) {}
  }
  // 押すと body の直下へ中身を湧かせるメニュー（カテゴリの矢印など）は、開いた中身が
  // HTML に残らないので、魚拓では押しても何も出ない。取得のうちに一度開いて中身を
  // ボタンの属性へ控え、閉じて元の見た目に戻す（要素の中身は書き換えない）。
  // 見た目の大きさでは弾かない。note.com のカテゴリの矢印は、画面の幅が
  // 足りているときでも 0x0（offsetParent も null）のまま DOM に居り、
  // click() は通る。矩形で篩うと、押せるボタンだけを取りこぼす。
  // 押した後に湧いた要素だけを見る。全要素の差分（1 万要素を 2 回走査）は
  // 1 件あたり数百ミリ秒かかり、候補 8 件で 9 秒を失っていた（実測: X）。
  let pops = 0;
  let popMisses = 0;
  const popButtons = Array.from(document.querySelectorAll("[aria-expanded='false'], [aria-expanded=false]"))
    .filter((el) => !el.closest("a[href]"))
    .filter((el) => !el.disabled)
    .slice(0, 12);
  for (const el of popButtons) {
    if (FAST) { break; }
    if (pops >= 8 || popMisses >= 2) { break; }
    if (el.hasAttribute("data-gy-pop")) { continue; }
    const popHref = location.href;
    const added = [];
    let watcher = null;
    try {
      watcher = new MutationObserver((records) => {
        for (const record of records) {
          for (const node of record.addedNodes) {
            if (node.nodeType === 1) { added.push(node); }
          }
        }
      });
      watcher.observe(document.body, { childList: true, subtree: true });
    } catch (e) { watcher = null; }
    try {
      clickable(el).click();
    } catch (e) {
      if (watcher) { watcher.disconnect(); }
      continue;
    }
    // パネルは押してから数百ミリ秒で出る。出た瞬間に切り上げる（固定 500ms を払わない）。
    // 反応しないボタンにも 500ms を払うと、候補 12 件で 6 秒を失う（実測: X）。
    // 開くボタンは中身を DOM へ足すか aria-expanded を true へ変えるので、どちらも
    // 起きないまま 140ms 過ぎたら死んだボタンと見て次へ進む。反応したボタンは従来どおり
    // 最大 350ms まで待つ（note.com の実メニューは実測 62〜87ms で出る）。
    const wasExpanded = el.getAttribute("aria-expanded");
    // 反応しないボタンが 2 件続いた頁は、以降の見切りを短くする（140ms）。実メニューは
    // 実測 62〜87ms で出るので、ここを縮めても取りこぼさない。従来は pops が 1 件でも
    // 立った頁は最後まで満額（350ms × 残り候補）を払っていて、X の操作段で 1 秒を失っていた。
    const budget = popMisses >= 1 ? 1 : 3;
    for (let tick = 0; tick < budget && added.length === 0; tick++) {
      // 実メニューの実測は 62〜87ms で出る。50ms 刻みなら 2 回目（100ms）で捕まえられる
      // ので、反応しないボタン 1 件あたりの待ちを 140ms から 100ms へ詰められる。
      await sleep(50);
      if (tick >= 1 && el.getAttribute("aria-expanded") === wasExpanded) { break; }
    }
    if (watcher) { watcher.disconnect(); }
    if (location.href !== popHref) {
      try { history.back(); } catch (e) {}
      await sleep(700);
      continue;
    }
    // 面板の候補は「href を 2 本以上ぶら下げた要素」だけ。以前は涌いた部分木の
    // 全要素について querySelectorAll を回していたので、大きいメニューでは
    // 要素数 × 子孫数 の二乗になり、候補 1 件で数百ミリ秒かかっていた（実測: X）。
    // リンクを 1 回集めて親を辿れば、同じ集合がリンク数 × 深さで求まる。
    let panel = null;
    let panelArea = 0;
    {
      const counts = new Map();
      const seenLinks = new Set();
      for (const node of added) {
        const links = Array.from(node.querySelectorAll("a[href]"));
        if (node.matches && node.matches("a[href]")) { links.push(node); }
        for (const link of links) {
          if (seenLinks.has(link)) { continue; }
          seenLinks.add(link);
          let up = link;
          for (let depth = 0; up && depth < 40 && up !== document.body; depth++) {
            if (up.nodeType === 1) { counts.set(up, (counts.get(up) || 0) + 1); }
            up = up.parentElement;
          }
        }
      }
      for (const [cand, hits] of counts) {
        if (hits < 2) { continue; }
        const r = cand.getBoundingClientRect();
        const area = Math.max(0, r.width) * Math.max(0, r.height);
        if (area <= panelArea) { continue; }
        panelArea = area;
        panel = cand;
      }
    }
    // 画面に出ていないパネルは控えない。X の「認証済みアカウント」は live でも
    // 0x0 の器で、保存すると配信時に左下へ貼り付いて頁を汚していた（実測）。
    // 器そのものが 0x0 でも中身が見えている型（fixed の器に abs の子）があるので、
    // 子孫に 40x40 以上の絵があれば生かす。note.com の全画面パネルは可視なので通る。
    if (panel) {
      const pr = panel.getBoundingClientRect();
      if (pr.width < 40 || pr.height < 40) {
        const kid = Array.from(panel.querySelectorAll("*")).slice(0, 400).some((d) => {
          const r = d.getBoundingClientRect();
          return r.width >= 40 && r.height >= 40;
        });
        if (!kid) { panel = null; panelArea = 0; }
      }
    }
    if (panel) {
      // パネル単体では位置決めの親や背景の受け皿が欠けるので、画面を覆う層まで遡る。
      let shell = panel;
      for (let up = 0; up < 4; up++) {
        const parent = shell.parentElement;
        if (!parent || parent === document.body) { break; }
        const pr = parent.getBoundingClientRect();
        if (pr.width < 100 || pr.height < 100) { break; }
        shell = parent;
      }
      try {
        const html = shell.outerHTML.replace(/(href|src)="\//g, "$1=\"" + location.origin + "/");
        if (html.length >= 80 && html.length <= 200000) {
          el.setAttribute("data-gy-pop", html);
          pops++;
        }
      } catch (e) {}
    }
    if (!panel) { popMisses++; } else { popMisses = 0; }
    try {
      clickable(el).click();
      await sleep(40);
    } catch (e) {}
  }
  mk("pops");
  // 遅延読み込みが止まるまで待つ。本文長と要素数が動かなくなったら打ち切る。
  const signature = () => ((document.body ? document.body.textContent.length : 0) + document.querySelectorAll("*").length * 16);
  let last = -1;
  let stable = 0;
  let waited = 0;
  // 待ちは「静けさ 2 回」が条件なので粒度がそのまま下限になる。100ms に詰めると
  // 最小 0.2 秒で抜けられる（旧 150ms）。上限も 8 秒は要らない。X の実測は
  // 0.45〜1.68 秒で、4 秒を超えて伸びた回は無かった。
  while (waited < (FAST ? 1200 : 4000) && stable < 2) {
    await sleep(80);
    waited += 80;
    const now = signature();
    if (now === last) { stable++; } else { stable = 0; last = now; }
  }
  mk("settle");
  for (const el of Array.from(document.querySelectorAll("[data-gy-fold]"))) el.removeAttribute("data-gy-fold");
  // 押した印は取得物に残さない（保存する HTML を汚さない）。
  for (const el of Array.from(document.querySelectorAll("[data-gy-expanded]"))) el.removeAttribute("data-gy-expanded");
  const afterClick = count();
  window.scrollTo(0, 0);
  await sleep(120);
  mk("scrollback");
  // 先頭へ戻すと、スクロールに反応する固定ヘッダーが「閉じている途中の半透明」で
  // 固まったまま保存される（実測 opacity 0.53・display:block）。動きが止まるまで待つ。
  const chromeState = () => Array.from(document.querySelectorAll("header, nav, [id*=nav], [class*=nav], [class*=header], [class*=fixed], [class*=sticky]"))
    .filter((el) => { const cs = getComputedStyle(el); return cs.position === "fixed" || cs.position === "sticky"; })
    .map((el) => { const cs = getComputedStyle(el); return [cs.display, cs.opacity, cs.transform, cs.top, el.className].join("|"); });
  let chromeLast = "";
  let chromeStill = 0;
  let chromeWaited = 0;
  // 静止を待つのは速さ優先モードだけ。通常モードは直後の引き取り段
  // (take_dom → reveal_lazy_content) が同じ chromeState 待ちを持つ。
  while (FAST && chromeWaited < 400 && chromeStill < 2) {
    const now = chromeState().join(";");
    if (now === chromeLast) { chromeStill++; } else { chromeStill = 0; chromeLast = now; }
    await sleep(120);
    chromeWaited += 120;
  }
  mk("chrome");
  // 再生が終わった直後のプレイヤーは「N 秒後に次の動画」の案内を出したまま固まる。
  // 取得のうちに代表フレームへ戻して、サイト自身の JS に片付けさせる。
  let settled = 0;
  for (const v of Array.from(document.querySelectorAll("video")).slice(0, 2)) {
    try {
      const dur = v.duration;
      if (!isFinite(dur) || !(dur > 0)) { continue; }
      // 途中で止まっている動画は触らない。終わり際のときだけ戻す。
      if (!v.ended && v.currentTime < dur - 0.5) { continue; }
      v.pause();
      v.currentTime = Math.min(1, dur * 0.1);
      await sleep(700);
      v.pause();
      await sleep(250);
      v.pause();
      settled++;
    } catch (e) {}
  }
  // 遅れて出てくる告知（クッキー同意など）も、ここでもう一度閉じる。
  mk("video");
  const dismissedLate = await dismissCovers();
  mk("late");
  return JSON.stringify({ marks: markT, before: before, afterScroll: afterScroll, afterClick: afterClick, clicked: clicked, expanded: expanded, expand: expandClicks, expandNav: expandNav, pops: pops, retried: retried, waited: waited, settled: settled, dismissed: dismissed + dismissedLate, chrome: chromeWaited });
})()"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_error_detects_spa_error_states() {
        // Misskey 実測: ノート取得に失敗した頁のプレースホルダ。
        assert!(has_app_error(
            "<div class=\"x7arA\"><div>問題が発生しました</div><button>再試行</button></div>"
        ));
        assert!(has_app_error("<p>エラーが発生しました</p>"));
        assert!(has_app_error("<h1>Something went wrong</h1>"));
        // 通常の頁では印を付けない。
        assert!(!has_app_error("<article><h1>今日の天気</h1><p>晴れです</p></article>"));
        assert!(!has_app_error("<p>エラーコード 500 の直し方を解説します</p>"));
    }

    /// 素の HTML の取得と Chrome の起動を重ねる「早期 navigate」は、前回
    /// 描いたホストでだけ行う。描かない頁で先に読み始めると二度読みになる。
    #[test]
    fn content_collapse_detects_emptied_spa() {
        // メルカリ実測の指紋: 操作前 2209 要素 / 1824 字 → 操作後 875 / 895 字。
        assert!(content_collapsed("2209|1824|7823|40|120", "875|895|2112|3|130"));
        // 通常の増減（遅延読み込みで増える・広告の入れ替えで揺れる）は崩壊ではない。
        assert!(!content_collapsed("2209|1824|7823|40|120", "2300|1900|7900|44|125"));
        assert!(!content_collapsed("2209|1824|7823|40|120", "1500|1500|6000|30|121"));
        // 元が薄い頁は対象外。
        assert!(!content_collapsed("300|200|900|2|10", "100|50|300|0|10"));
        // 指紋が壊れていたら崩壊とは言わない。
        assert!(!content_collapsed("", "875|895|2112|3|130"));
    }

    #[test]
    fn early_navigation_is_remembered_per_host() {
        note_render_host("https://early-nav.example/first");
        assert!(
            host_needs_render("https://early-nav.example/second"),
            "同じホストなら覚えている"
        );
        assert!(
            !host_needs_render("https://late-nav.example/"),
            "描いたことの無いホストは覚えない"
        );
        let src = include_str!("cdp.rs");
        assert!(src.contains("pub fn prefetch(url: &str) -> Option<Prefetch>"));
        assert!(src.contains("fn open_early(warm: Warm, url: &str) -> Result<Primed>"));
        assert!(
            src.contains("if let Some(session) = early {"),
            "読み始めた頁をそのまま渡す"
        );
        assert!(src.contains("Some((w, None))"), "描かない頁では頁を開かない");
    }

    #[test]
    fn interact_waits_for_lazy_content_to_settle() {
        // 展開直後は返信の取得が飛行中で、待たずに引き取ると本文が欠ける。
        assert!(INTERACT_JS.contains("while (waited < (FAST ? 1200 : 4000) && stable < 2)"));
        assert!(INTERACT_JS.contains("retried"));
        // 勘で削らないために、段の変わり目の時刻を毎回ログへ出す。
        assert!(INTERACT_JS.contains("marks: markT"), "段の時刻を返す");
        assert!(INTERACT_JS.contains("mk(\"pops\")"), "押す段の終わりを控える");
    }

    #[test]
    fn interact_opens_more_reads_that_only_scripts_can_expand() {
        // 「その他の回答をもっと見る」のようなボタンは、押したときに JS が本文を
        // 取りに行く。保存した DOM には中身が無く、配信時もサイトの JS は止まる。
        // 取得のうちに押しておかないと、魚拓では永久に開かない。
        assert!(INTERACT_JS.contains("data-gy-expanded"), "押した印を付ける");
        assert!(INTERACT_JS.contains("その他の回答"), "展開ボタンの語彙");
        assert!(INTERACT_JS.contains("el.closest(\"a[href]\")"), "リンクは押さない");
        assert!(INTERACT_JS.contains("expand: expandClicks"), "押した回数を記録する");
        assert!(INTERACT_JS.contains("DENY_WORDS"), "ログイン導線は押さない");
        assert!(INTERACT_JS.contains("history.back()"), "別頁へ移ったら戻す");
        assert!(INTERACT_JS.contains("expandNav: expandNav"), "戻した回数を記録する");
        // 印を付けたまま保存すると、魚拓の HTML に work 用の属性が残る。
        assert!(
            INTERACT_JS.contains("querySelectorAll(\"[data-gy-expanded]\")"),
            "押した印を消してから引き取る"
        );
    }

    /// note.com のカテゴリの矢印のように、押した瞬間に body の直下へ中身を
    /// 湧かせるボタンは、素の HTML を見ても中身が無い。取得のうちに開いて
    /// 控えないと、魚拓では押しても何も起きない。
    #[test]
    fn interact_keeps_the_contents_of_menus_that_only_open_when_pressed() {
        assert!(INTERACT_JS.contains("data-gy-pop"), "控えた中身を入れる属性");
        assert!(
            INTERACT_JS.contains("[aria-expanded='false'], [aria-expanded=false]"),
            "閉じている印の付いたボタンを押す"
        );
        assert!(INTERACT_JS.contains("pops: pops"), "控えた数を記録する");
        // note.com のカテゴリの矢印は 0x0 のまま DOM に居り、click() は通る。
        // 見た目の大きさで篩うと、押せるボタンだけを取りこぼす。
        assert!(
            !INTERACT_JS.contains("r.width >= 8 && r.height >= 8"),
            "候補を矩形の大きさで捨てない"
        );
        // 押した後に湧いた要素だけを見る。全要素の差分は重い（実測: X で 1 件
        // あたり数百ミリ秒、候補 8 件で 9 秒）。
        assert!(
            INTERACT_JS.contains("watcher.observe(document.body, { childList: true, subtree: true })"),
            "押した後に湧いた要素だけを見る"
        );
        assert!(
            INTERACT_JS.contains("if (tick >= 1 && el.getAttribute(\"aria-expanded\") === wasExpanded) { break; }"),
            "固定で待たず、出た瞬間に切り上げる"
        );
        assert!(
            INTERACT_JS.contains("if (pops >= 8 || popMisses >= 2) { break; }"),
            "空振りが続いたら打ち切る"
        );
        // 控えた中身の中の相対 URL は、魚拓の origin 基準で解決されてしまう。
        assert!(
            INTERACT_JS.contains("replace(/(href|src)=\"\\//g"),
            "相対 URL を絶対 URL に直す"
        );
        // 開きっぱなしで引き取ると、魚拓がパネルの開いたままの姿で固定される。
        assert!(
            INTERACT_JS.contains("el.setAttribute(\"data-gy-pop\", html)"),
            "控えたら閉じる前提の印を付ける"
        );
    }

    #[test]
    fn collapsed_menu_hint_counts_real_buttons_only() {
        let page = |body: &str| format!("<html><body><nav>{}</nav></body></html>", body);
        assert!(!has_collapsed_menu("<html><body>ただの本文</body></html>"));
        // 1個だけでは、たまたま閉じているボタンのこともある（取得の手間を増やさない）。
        assert!(!has_collapsed_menu(&page(
            "<button aria-expanded=\"false\">くらし</button>"
        )));
        assert!(has_collapsed_menu(&page(
            "<button aria-expanded=\"false\">くらし</button>\
             <button aria-expanded='false'>社会</button>"
        )));
        // nav の外（記事中の折り畳み）だけなら、メニューではない。
        assert!(!has_collapsed_menu(
            "<html><body><article>\
             <button aria-expanded=\"false\">続き</button>\
             <button aria-expanded=\"false\">閉じる</button>\
             </article></body></html>"
        ));
        assert!(interaction_reasons(&page(
            "<button aria-expanded=\"false\">くらし</button>\
             <button aria-expanded=\"false\">社会</button>"
        ))
        .contains("カテゴリ"));
    }

    #[test]
    fn interstitial_is_detected_only_in_actionable_places() {
        // Amazon のインタースティシャル（フォームの中のボタン）。
        assert!(looks_interstitial(
            "<html><body><form method=\"get\" action=\"/\"><button type=\"submit\">ショッピングを続ける</button></form></body></html>"
        ));
        // input の value に入る型。
        assert!(looks_interstitial(
            "<html><body><input type=\"submit\" value=\"ショッピングを続ける\"></body></html>"
        ));
        // Cloudflare の確認画面。
        assert!(looks_interstitial(
            "<html><head><title>Just a moment...</title></head><body>確認</body></html>"
        ));
        // 本文の地の文に出るだけなら関門ではない。
        assert!(!looks_interstitial(
            "<html><body><p>Amazon では「ショッピングを続ける」を押すと進める。</p></body></html>"
        ));
        // 通常頁は関門ではない。
        assert!(!looks_interstitial(
            "<html><body><p>ただの本文です。</p></body></html>"
        ));
        // 大きい本編の頁は、ナビのボタンに同じ文言があっても関門ではない
        // （実測: Amazon の商品頁のフライアウトに同文言のリンクがある）。
        let big = format!(
            "<html><body><nav><button>ショッピングを続ける</button></nav>{}</body></html>",
            "あ".repeat(60_000)
        );
        assert!(!looks_interstitial(&big));
        // Amazon のチェックボックス型チェックポイントは、頁全体が大きくても
        // 関門とみる（サイズ上限で素通りして確認画面が魚拓になった実測）。
        let checkpoint = format!(
            "<html><body><div id=\"tmms-challenge\"><form id=\"checkpointForm\" method=\"POST\">\
             <input type=\"checkbox\" id=\"continueCheck\"><span>私は人間です</span></form></div>{}</body></html>",
            "あ".repeat(60_000)
        );
        assert!(looks_interstitial(&checkpoint));
        // 関門は操作つき取得の対象にもなる。
        assert!(needs_interaction(
            "<html><body><form><button>ショッピングを続ける</button></form></body></html>"
        ));
        assert!(interaction_reasons(
            "<html><body><form><button>ショッピングを続ける</button></form></body></html>"
        )
        .contains("関門"));
    }

    #[test]
    fn interact_waits_for_scroll_linked_chrome_to_settle() {
        // 先頭へ戻した直後は、スクロールで出入りする固定ヘッダーが
        // 「閉じている途中の半透明」で保存され得る（実測 opacity 0.53）。
        assert!(INTERACT_JS.contains("chromeState"), "固定要素の見張り");
        assert!(
            INTERACT_JS.contains("while (FAST && chromeWaited < 400 && chromeStill < 2)"),
            "待つのは速さ優先モードだけ（通常は引き取り段が同じ待ちを持つ）"
        );
        assert!(INTERACT_JS.contains("chromeStill < 2"), "止まったら抜ける");
        assert!(INTERACT_JS.contains("chrome: chromeWaited"), "待った時間を記録する");
    }

    #[test]
    fn controls_only_capture_skips_the_clicking_stage() {
        // 装飾の動画しか操作対象が無い頁（github の HeroSequence）で、展開ボタン
        // 探しとスクロールに 49 秒空振りした。バーを出すだけの軽い経路を持つ。
        let src = include_str!("cdp.rs");
        assert!(src.contains("capture_controls_only"), "軽量経路の入口がある");
        assert!(src.contains("if !full {"), "full で分岐する");
        assert!(
            src.contains("take_dom(conn, session, \"軽量キャプチャ\", fast)"),
            "軽い経路はバーを出したら引き取る"
        );
        let svc = include_str!("service.rs");
        assert!(
            svc.contains("reason == \"動画\""),
            "理由が動画だけのときに軽量経路へ回す"
        );
        assert!(svc.contains("cdp::capture_controls_only"), "呼び出しがある");
    }

    #[test]
    fn round2_state_attr_signature_covers_container_layout_props() {
        // 第2ラウンド再現テスト（2026-12-24）: data 属性で「器そのもの」の
        // 段組み・間隔・背景画像を切り替える頁（EC の一覧/グリッド切替、
        // ニュースの表示切替等）では、属性を外すと gridTemplateColumns や
        // columnGap、backgroundImage が変わる。署名に無いと「見た目が変わらない」
        // と誤判定して属性を落とし、保存物で段組みが崩れる（第1ラウンドの
        // GitHub order 取りこぼしと同型）。
        for prop in [
            "'gridTemplateColumns'",
            "'gridTemplateRows'",
            "'columnGap'",
            "'rowGap'",
            "'flexWrap'",
            "'backgroundImage'",
        ] {
            assert!(
                STATE_ATTR_JS.contains(prop),
                "見た目判定の署名に {prop} を含める"
            );
        }
    }

    #[test]
    fn round3_state_attr_signature_covers_descendants_and_pseudo_elements() {
        // 第3ラウンド再現テスト（2026-12-24）: `[data-collapsed] .label {…}` の
        // ように子孫に効く規則や、`::after { content: attr(data-count) }` の
        // ように擬似要素に効く規則は、属性を持つ要素自身の computed style
        // だけを比べる現行の署名では検出できない。署名は子孫要素と
        // ::before / ::after の computed style まで含めること。
        assert!(
            STATE_ATTR_JS.contains("el.querySelectorAll('*')"),
            "署名に子孫要素の computed style を含める"
        );
        assert!(
            STATE_ATTR_JS.contains("'::before'") && STATE_ATTR_JS.contains("'::after'"),
            "署名に擬似要素の computed style を含める"
        );
        assert!(
            STATE_ATTR_JS.contains("SIG_SUBTREE"),
            "要素自身＋子孫＋擬似要素の合算署名で比較する"
        );
    }

    #[test]
    fn round3_state_attr_timeout_keeps_untested_attributes() {
        // 第3ラウンド再現テスト（2026-12-24）: 判定が10秒の予算を超えたとき、
        // 現行コードは残りの属性を無条件に落とすため、巨大な DOM の頁では
        // 後半の要素の状態属性が落ちて崩れる。予算切れ以降は「判定できなかった
        // 属性は保持側に倒す」こと（値が大きい埋め込みデータ等は除く）。
        assert!(
            STATE_ATTR_JS.contains("exhausted"),
            "予算切れをまたいで保持する状態を持つ"
        );
        assert!(
            STATE_ATTR_JS.contains("判定できなかった属性は保持側に倒す"),
            "予算切れ時は未判定の属性を保持する分岐がある"
        );
    }

    #[test]
    fn round4_shadow_dom_is_flattened_before_capture() {
        // 第4ラウンド再現テスト（2026-12-24）: Web Components の open な
        // shadow root の中身は outerHTML に含まれないため、現行の引き取りでは
        // 本文ごと消える（実測: フィクスチャの shadow 内テキスト3件が全て欠落）。
        // 引き取りの最後に shadow の中身を light DOM へ焼き付けること。
        let src = include_str!("cdp.rs");
        assert!(
            src.contains("freeze_shadow_dom(conn, session)?;"),
            "引き取りで shadow DOM を焼き付ける"
        );
        assert!(
            SHADOW_DOM_JS.contains("shadowRoot"),
            "open な shadow root を対象にする"
        );
        assert!(
            SHADOW_DOM_JS.contains("assignedNodes"),
            "slot へ差し込まれた light DOM は複製で置く"
        );
        assert!(
            SHADOW_DOM_JS.contains(":host"),
            "shadow 内 CSS の :host を書き換える"
        );
        assert!(
            SHADOW_DOM_JS.contains("gy-sh"),
            "書き換えた規則の届く範囲をホストへ絞る目印を付ける"
        );
        assert!(
            SHADOW_DOM_JS.contains("data-gy-shadow"),
            "焼き付けたホストに目印を残す"
        );
        // 焼き付けはタブ凍結の後（最後の段）で、HTML 直列化より前にあること。
        let tabs_call = src.find("freeze_tabs(conn, session)?;").unwrap();
        let shadow_call = src.find("freeze_shadow_dom(conn, session)?;").unwrap();
        assert!(tabs_call < shadow_call, "shadow の焼き付けはタブ凍結の後");
    }

    #[test]
    fn round4_small_canvas_is_replaced_in_place() {
        // 第4ラウンド再現テスト（2026-12-24）: 現行の焼き付けは
        // 400x300 未満の canvas を素通りし、消毒で canvas タグごと落ちるため
        // 小さな図表が丸ごと消える（実測: 300x150 の canvas が欠落）。
        // 小さい canvas はその場で img に置き換えて残すこと。
        assert!(
            CANVAS_JS.contains("replaceWith"),
            "小さい canvas はその場で img に置き換える"
        );
        assert!(
            CANVAS_JS.contains("w >= 8 && h >= 8"),
            "極小の飾り canvas は対象外のままにする"
        );
    }

    #[test]
    fn round6_canvas_fill_stamps_ancestor_chain() {
        // 第6ラウンド再現テスト（2026-12-25）: 大きい canvas の fill 焼き付けは
        // target にだけ min-height を刻んでいたため、中間の祖先（高さ100%
        // チェーン）が保存側で 0 に潰れ、その overflow が兄弟の UI を切り取った
        // （実測: excalidraw が真っ白）。canvas から target までの全祖先に
        // 取得時の高さを床として刻むこと。
        assert!(
            CANVAS_JS.contains("for (let anc = cv.parentElement; anc; anc = anc.parentElement)"),
            "canvas から target までの祖先をたどる"
        );
        assert!(
            CANVAS_JS.contains("if (anc === target) break;"),
            "target で止める（それより上には刻まない）"
        );
    }

    #[test]
    fn round18_canvas_nonfill_stamps_ancestor_chain() {
        // 第18ラウンド再現テスト（2026-12-27）: 大きい canvas の非 fill 焼き付け
        // （Chart.js 型）は祖先に床を刻んでいなかったため、canvas が落ちると
        // 置き場所（.chart-view）が高さ 0 に潰れ、絶対配置の焼き付け画像が
        // 後続の内容へ被さった。fill と同じ祖先ループが else 側にもあること。
        let loops = CANVAS_JS
            .matches("for (let anc = cv.parentElement; anc; anc = anc.parentElement)")
            .count();
        assert!(loops >= 2, "fill と非 fill の両方に祖先への床刻みがある: {loops}");
    }

    #[test]
    fn round18_chrome_keeps_webgl_via_swiftshader() {
        // 第18ラウンド再現テスト（2026-12-27）: --disable-gpu では取得 Chrome の
        // WebGL が丸ごと使えず、WebGL 地図・3D の頁が真っ白に保存された。
        // GPU は切らず、ソフトウェア描画の SwiftShader で WebGL を生かすこと。
        let src = include_str!("cdp.rs");
        assert!(!src.contains("\"--disable-gpu\""), "GPU を無効化しない");
        assert!(src.contains("\"--use-angle=swiftshader\""), "ANGLE は SwiftShader");
        assert!(
            src.contains("\"--enable-unsafe-swiftshader\""),
            "ソフトウェア WebGL を許可する"
        );
    }

    #[test]
    fn round18_reveal_waits_for_infinite_scroll_growth() {
        // 第18ラウンド再現テスト（2026-12-27）: 遅延呼び起こしの降下は、底に
        // 着いた時点で無限スクロールの追加取得がまだ飛んでおらず、頁が伸びる
        // 前に降り終えて追加項目を取り切れなかった。底で高さの安定を待ち、
        // 伸びたら降り直す仕掛けがあること。
        assert!(
            REVEAL_LAZY_JS.contains("for (let grow = 0; grow <= 4; grow++)"),
            "底で伸びたら降り直す"
        );
        assert!(
            REVEAL_LAZY_JS.contains("stableTicks"),
            "底で高さが安定するまで待つ"
        );
    }

    #[test]
    fn round6_stale_lock_pid_parsing() {
        // 第6ラウンド再現テスト（2026-12-25）: 再起動で残留した Chrome が
        // プロファイルの SingletonLock を握ると描画が全面失敗する。起動時に
        // 残留を片付けるため、ロック先（"ホスト名-PID"）から PID を確実に
        // 取り出すこと。数値で終わらないものは対象外にする。
        assert_eq!(stale_lock_pid("cachyos-mainpc-1017988"), Some(1017988));
        assert_eq!(stale_lock_pid("host-42"), Some(42));
        assert_eq!(stale_lock_pid("garbage"), None);
        assert_eq!(stale_lock_pid("host-"), None);
        assert_eq!(stale_lock_pid(""), None);
        let svc = include_str!("service.rs");
        assert!(
            svc.contains("cdp::cleanup_stale_profile_chrome()"),
            "起動時に残留 Chrome の片付けを呼ぶ"
        );
    }

    #[test]
    fn round4_reveal_lazy_follows_growing_pages() {
        // 第4ラウンド再現テスト（2026-12-24）: 無限スクロール型の頁は
        // 降りる途中で scrollHeight が伸びる。現行は開始時の高さで打ち切る
        // ため、途中で追加された項目を取り切れない（実測: 12件中6件で停止）。
        // 降りながら現在の高さを測り直すこと。
        assert!(
            REVEAL_LAZY_JS.contains("let total"),
            "頁の高さは変数で持つ"
        );
        assert!(
            REVEAL_LAZY_JS.matches("Math.min(body.scrollHeight").count() >= 2,
            "降りる途中で頁の高さを測り直す"
        );
    }

    #[test]
    fn round11_reveal_lazy_repeats_until_unassigned_stops_decreasing() {
        // 第11ラウンド再現テスト（2026-12-26）: Unsplash 型の頁では、画面に
        // 入ってから React がデータを取りに行き、数百 ms 後に src を割り当てる。
        // 1 巡 220ms 待ちでは深部のタイルが割り当て前のまま凍った（実測:
        // 372 枚中 271 枚が src 無し）。未割当の絵を数え、減っている間は
        // 降り直すこと。割り当て待ちの追加の待ち場も持つこと。
        assert!(
            REVEAL_LAZY_JS.contains("countUnassigned"),
            "未割当の絵を数える"
        );
        assert!(
            REVEAL_LAZY_JS.contains("nearUnassigned"),
            "近くの未割当を待つ"
        );
        assert!(
            REVEAL_LAZY_JS.contains("nowUnassigned >= prevUnassigned"),
            "減らなくなったら降り直しを止める"
        );
        assert!(
            REVEAL_LAZY_JS.contains("90000"),
            "全体の上限は 90 秒（第19ラウンドで 30 秒から拡大）"
        );
    }

    #[test]
    fn round19_reveal_lazy_continues_while_assignment_progresses() {
        // 第19ラウンド再現テスト（2026-12-29）: Unsplash の頁で 287 枚中
        // 207 枚が src 未割当のまま凍った。降りる途中で新しいタイルが
        // 描画されると未割当は減らないため、従来の「未割当が減る間だけ
        // 降り直す」条件では割り当てが進んでいても止まってしまう。
        // 割り当て済みの数を数え、増えている間も降り直すこと。
        assert!(
            REVEAL_LAZY_JS.contains("countAssigned"),
            "割り当て済みの絵を数える"
        );
        assert!(
            REVEAL_LAZY_JS.contains("nowAssigned <= prevAssigned"),
            "割り当ても進まなくなったら降り直しを止める"
        );
    }

    #[test]
    fn round4_open_popovers_and_modal_dialogs_are_baked() {
        // 第4ラウンド再現テスト（2026-12-24）: 開いた popover は
        // :popover-open の間だけ表示されるため、属性だけ写した保存物では
        // UA 規則で display:none になり中身が見えない（実測: 0x0 で不可視）。
        // モーダル dialog も top layer の位置を失う。引き取り時に、
        // 開いている最前面要素の見た目をその場の値で焼き付けること。
        let src = include_str!("cdp.rs");
        assert!(
            src.contains("freeze_top_layer(conn, session)?;"),
            "引き取りで最前面要素を焼き付ける"
        );
        assert!(
            TOPLAYER_JS.contains(":popover-open"),
            "開いている popover を対象にする"
        );
        assert!(
            TOPLAYER_JS.contains("removeAttribute(\"popover\")"),
            "popover 属性を外して UA の非表示規則から逃がす"
        );
        assert!(
            TOPLAYER_JS.contains("dialog:modal"),
            "モーダル dialog も対象にする"
        );
    }

        #[test]
    fn scroll_positions_are_snapshotted_before_interaction() {
        // 操作の副作用で器のスクロール位置が先頭へ戻る頁がある。操作前に
        // 控えておき、引き取り時点で 0 へ戻っていたら操作前の位置へ戻す。
        assert!(SCROLL_SNAPSHOT_JS.contains("__gyScrollSnap"), "控えの置き場所");
        assert!(
            SCROLL_SNAPSHOT_JS.contains("map.set(el, st + ',' + sl)"),
            "要素そのものへ紐付けて控える"
        );
        assert!(
            SCROLL_RESTORE_JS.contains("el.isConnected"),
            "差し替わった要素は戻さない"
        );
        assert!(
            SCROLL_RESTORE_JS.contains("(el.scrollTop | 0) !== 0"),
            "0 へ戻った器だけを対象にする"
        );
        let src = include_str!("cdp.rs");
        assert!(
            src.contains("snapshot_scroll_positions(conn, session)?"),
            "操作段の入口で控える呼び出しがある"
        );
        assert!(
            src.contains("restore_scroll_positions(conn, session)?"),
            "引き取り側で戻す呼び出しがある"
        );
    }

#[test]
    fn runtime_css_and_player_thumbnails_are_taken_before_the_dom() {
        // 操作段が走らない頁（nicovideo は「描画 23470ms / 操作なし」）でも、
        // プレイヤーの代わりの静止画と CSS-in-JS の規則は引き取り前に写し取る。
        let src = include_str!("cdp.rs");
        let calls = [
            "reveal_lazy_content(conn, session)?;",
            "dismiss_late(conn, session)?;",
            "dismiss_loader_overlay(conn, session)?;",
            "clamp_oversized_veils(conn, session)?;",
            "freeze_canvases(conn, session)?;",
            "freeze_iframe_frames(conn, session)?;",
            "freeze_thumbnails(conn, session)?;",
            "freeze_runtime_css(conn, session)?;",
            "freeze_state_attributes(conn, session)?;",
            "freeze_tabs(conn, session)?;",
        ];
        for call in calls {
            assert!(src.contains(call), "引き取りの直前に {call} を済ませる");
        }
        // 間に計測用の行が挟まっても壊れないよう、連続一致ではなく位置の順で見る。
        let order: Vec<usize> = calls.iter().map(|c| src.find(c).unwrap()).collect();
        assert!(
            order.windows(2).all(|w| w[0] < w[1]),
            "呼ぶ順は 遅延→告知→絵→枠→静止画→CSS→属性→タブ"
        );
        assert!(
            IFRAME_REPLACE_JS.contains("data-gy-frame"),
            "大きな埋め込み枠は写し取った静止画に置き換える"
        );
        assert!(
            IFRAME_REPLACE_JS.contains("data-gy-ytid"),
            "YouTube の埋め込みは動画 ID を控え、配信時に実動画へ戻せるようにする"
        );
        assert!(src.contains("Page.captureScreenshot"), "枠の見た目をそのまま写し取る");
        assert!(src.contains("埋め込み枠を"), "写し取りの件数をログに出す");
        assert!(
            IFRAME_REPLACE_JS.contains("overflow"),
            "親の高さ潰れで写し取りがクリップされないよう overflow を外す"
        );
        assert!(
            IFRAME_REPLACE_JS.contains("bleed") && IFRAME_REPLACE_JS.contains("\"cover\""),
            "親からはみ出す背景型の枠は cover で親いっぱいに置く"
        );
        assert!(
            src.contains("\"captureBeyondViewport\": false"),
            "窓の外は白く焼かれるため交わりだけを写し取る"
        );
        assert!(
            IFRAME_REPLACE_JS.contains("__gyFrameClip"),
            "写し取った交わりの大きさで静止画を置く"
        );
        assert!(
            IFRAME_REPLACE_JS.contains("ancHeights"),
            "枠を外して潰れた祖先の高さを戻し、上のクリップに写し取りを切らせない"
        );
        assert!(
            STATE_ATTR_JS.contains("data-gy-keep"),
            "見た目を決めている属性に印を付ける"
        );
        assert!(
            STATE_ATTR_JS.contains("performance.now()"),
            "属性が多い頁で止まるようにする"
        );
        assert!(
            STATE_ATTR_JS.contains("'order'") && STATE_ATTR_JS.contains("'backgroundColor'"),
            "並び順と色だけを変える data 属性も見た目として拾う（GitHub のサイドバー反転対策）"
        );
        assert!(
            src.contains("見た目を決めている data 属性"),
            "何個控えたかをログに出す"
        );
        assert!(TABS_JS.contains("data-gy-tabstore"), "控えたタブの中身を置く器を作る");
        assert!(TABS_JS.contains("data-gy-tabhost"), "差し替え先に目印を付ける");
        assert!(
            TABS_JS.contains("data-gy-tabpane"),
            "中身が入れ替わった要素そのものにも目印を付ける"
        );
        assert!(
            TABS_JS.contains("data-gy-tab', key + ':' + i"),
            "各タブにどの状態かを書いておく"
        );
        assert!(TABS_JS.contains("data-gy-tabstate"), "状態ごとに中身を分けて控える");
        assert!(
            TABS_JS.contains("aria-selected") && TABS_JS.contains("let initial"),
            "初期選択のタブを特定してから控える"
        );
        assert!(
            TABS_JS.contains("await press(initial)"),
            "最後は初期選択のタブへ戻してから保存する"
        );
        assert!(SCROLL_JS.contains("data-gy-scroll"), "スクロール位置を控える目印");
        assert!(
            SCROLL_JS.contains("el.scrollHeight <= el.clientHeight"),
            "送れる器だけを対象にする"
        );
        assert!(src.contains("要素のスクロール位置を"), "何件控えたかをログに出す");
        assert!(
            TABS_JS.contains("cr.width < 120 || cr.height < 200"),
            "差し替え先は内容を持つ大きさの要素に限る"
        );
        assert!(
            TABS_JS.contains("(cand.innerText || '').length < 20"),
            "空の器は差し替え先にしない"
        );
        assert!(
            TABS_JS.contains("if (!host || area < hostArea)"),
            "入れ子のうち最小の器を採る（地図の舞台全体を選ばない）"
        );
        assert!(
            TABS_JS.contains("new Set(states).size < 2"),
            "押しても中身が変わらないタブは控えない"
        );
        assert!(src.contains("切り替わるタブの中身を"), "何組控えたかをログに出す");
        assert!(LOADER_JS.contains("el.remove()"), "読み込み中の覆いを保存物から外す");
        assert!(LOADER_JS.contains("innerWidth"), "画面いっぱいの覆いだけを対象にする");
        assert!(src.contains("読み込み中の覆いを"), "外した件数をログに出す");
        assert!(VEIL_JS.contains("data-gy-veil-clamped"), "戻した覆いに印を付ける");
        assert!(VEIL_JS.contains("0.97"), "ほぼ不透明な板は覆いとして扱わない");
        assert!(VEIL_JS.contains("vh * 1.5"), "頁全体に広がった覆いだけを対象にする");
        assert!(src.contains("頁全体に広がった覆いを"), "戻した件数をログに出す");
        assert!(THUMB_JS.contains("data-thumbnail-url"), "サムネイル URL の属性を見る");
        assert!(THUMB_JS.contains("data-gy-poster"), "写した絵だと分かる印を付ける");
        assert!(THUMB_JS.contains("object-fit:cover"), "枠いっぱいに描く");
        assert!(THUMB_JS.contains("return posters"), "何枚写したかを返す");
        assert!(THUMB_JS.contains("const big = src + \".L\";"), "大きい版の URL を試す");
        assert!(THUMB_JS.contains("await Promise.all(jobs.map((job) => betterSrc(job.raw)))"), "拡大版の当ては並べて待つ");
        assert!(RUNTIME_CSS_JS.contains("cssRules"), "差し込まれた規則を回収する");
        // canvas に描かれた地図は DOM に残らず sanitize も canvas を落とすので、
        // 引き取りの直前に画像へ焼き付けて同じ位置に重ねておく。
        assert!(CANVAS_JS.contains("toDataURL"), "画面の絵を画像にする");
        assert!(CANVAS_JS.contains("image/webp"), "軽い形式で焼く");
        assert!(CANVAS_JS.contains("data-gy-canvas"), "写した絵だと分かる印を付ける");
        assert!(
            CANVAS_JS.contains("const big = hr.width >= vw * 0.55 && hr.height >= vh * 0.35;"),
            "画面の大半を占める絵は窓幅に追随させる"
        );
        assert!(
            CANVAS_JS.contains("const fill = big && cw >= tr.width * 0.6 && ch >= tr.height * 0.6;"),
            "置き場所の6割以上を占める絵だけ箱いっぱいに敷く"
        );
        assert!(
            CANVAS_JS.contains("im.style.setProperty(\"object-fit\", \"cover\", \"important\")"),
            "伸ばした箱では絵を切り取って敷く（黒帯を残さない）"
        );
        assert!(
            CANVAS_JS.contains("im.style.setProperty(\"object-fit\", \"fill\", \"important\")"),
            "通常の焼き付けは切り取らずに収める"
        );
        assert!(
            CANVAS_JS.contains("up.offsetWidth >= w * 0.5"),
            "幅 0 に潰れる層を避け、大きさのある祖先へ置く"
        );
        assert!(
            CANVAS_JS.contains("im.style.setProperty(\"max-width\", \"none\", \"important\")"),
            "頁の max-width: 100% に潰されない"
        );
        assert!(
            CANVAS_JS.contains("im.setAttribute(\"loading\", \"eager\")"),
            "幅を直しても遅延読み込みのままにしない"
        );
        assert!(src.contains("画面に描かれた絵を"), "何枚写したかをログに出す");
        assert!(
            CANVAS_JS.contains("im.style.setProperty(\"min-height\", ch + \"px\", \"important\")"),
            "高さ100%のチェーンが切れても焼き付けが潰れないよう床を刻む"
        );
        // 読み込みが済んでから出る告知は、操作段の覆い閉じでは間に合わない。
        assert!(LATE_DISMISS_JS.contains("表示しない"), "文字だけの閉じる操作子も押す");
        assert!(LATE_DISMISS_JS.contains("role=dialog"), "dialog の作りも見る");
        // 遅れて読まれる画像は、画面に入れた時に初めて取りに行く。
        // 描画経路（dump_dom）でも踏むように引き取りの直前で一度通り抜ける。
        assert!(REVEAL_LAZY_JS.contains("window.scrollTo"), "頁の下まで通り抜ける");
        assert!(REVEAL_LAZY_JS.contains("if (pass > 0)"), "1画面でも固定行の静止は見る");
        assert!(REVEAL_LAZY_JS.contains("scrollTo(0, 0)"), "終わったら上へ戻す");
        assert!(REVEAL_LAZY_JS.contains("chromeState"), "戻した後の固定行が止まるまで待つ");
        assert!(REVEAL_LAZY_JS.contains("im.complete"), "絵が読み終わったら待ち切らない");
        assert!(
            src.contains("遅れて読まれる画像を呼び起こしました"),
            "どこまで降りたかをログに出す"
        );
        // 同じ処理を操作段にも置くと二重になる。操作段からは消しておく。
        assert!(!INTERACT_JS.contains("data-gy-poster"), "操作段の死んだ複製は残さない");
    }

    #[test]
    fn a_page_that_needs_pressing_is_pressed_while_it_is_still_open() {
        // 実測: X（x.com/nico_nico_info）は描画段が 26.0 秒、操作段が 37.4 秒で、
        // Chrome の起動と頁の読み直しを二度払っていた。押すべきものが素の HTML に
        // 見えているなら、同じ Chrome の中で押し込んでから引き取る。
        let src = include_str!("cdp.rs");
        assert!(src.contains("pub async fn dump_dom_interactive"), "操作込みの入口がある");
        assert!(src.contains("if interact {"), "操作するかどうかで分岐する");
        assert!(
            src.contains("interact_and_settle(&mut conn, &session, fast)?;"),
            "描画段からも同じ操作列を呼ぶ"
        );
        // 同じ DOM を取る経路が三つ（軽量・操作込み・描画段の操作込み）あり、
        // 操作バーを出す段が片方だけ抜けると静かに食い違う。件数で固定する。
        // 探す語は分割して組み立てる（この assert 自身を数えないため）。
        // 呼び出しの形は conn をそのまま渡す段と &mut を渡す段があるので両方数える。
        let controls_owned = ["show_player_controls(conn", ", session)?;"].concat();
        let controls_ref = ["show_player_controls(&mut conn", ", &session)?;"].concat();
        assert_eq!(
            src.matches(&controls_owned).count() + src.matches(&controls_ref).count(),
            3,
            "描画段の操作経路でも操作バーを出す"
        );
        // 操作列を二度書くと、片方だけ直して食い違う（実際に feature の抜けを作った）。
        // 探す語を分割して組み立てる。そのまま書くと、この assert 自身が
        // ファイル内に語を残して常に 2 件になる（実際に踏んだ）。
        let once = ["let interacted = conn.ca", "ll("].concat();
        assert_eq!(src.matches(&once).count(), 1, "操作列の本体は一箇所だけ");
        let svc = include_str!("service.rs");
        assert!(svc.contains("let press_now = needs_press"), "先に押すか決める");
        assert!(svc.contains("press_reason != \"動画\""), "バーを出すだけの頁は押さない");
        assert!(svc.contains("interacted_in_render = false;"), "取り消したら押し込みも捨てる");
        assert!(
            svc.contains("let skip_capture = quick ||"),
            "二度目の Chrome を省く（速さ優先でも省く）"
        );
        assert!(
            svc.contains("interacted_in_render && !controls_only"),
            "押し込み済みなら省く"
        );
        assert!(svc.contains("!skip_capture"), "省く条件を実際に使う");
        assert!(
            svc.contains("描画段で押し込み済み"),
            "二度目を省いたことがログで分かる"
        );
    }

    #[test]
    fn capture_waits_for_slow_pages_to_finish_drawing() {
        // 固定 12 秒では間に合わない回線がある（note.com の実測で 30 秒）。
        // 中身の量が止まるまで待ち、止まったら抜けること。
        // 遅い回線の実測（note.com は 13 秒で描画開始）に合わせた下限。
        assert!(DEFAULT_SETTLE_MS >= 20000, "12 秒では本文が間に合わない");
        assert!(MIN_WAIT_MS >= 4000, "薄い頁は描画が始まる猶予を見る");
        assert!(MIN_NETWORK_START_MS >= 8000, "通信が始まるまでは粘る");
        // 通信前の見張りは床とは独立した保険なので、床より長くてよい。
        assert!(MIN_NETWORK_START_MS > MIN_WAIT_MS, "資源 0 本の間は床で切らない");
        assert!(MAX_QUIET_WAIT_MS >= MIN_WAIT_MS, "下限が上限を超えない");
        assert!(RICH_FLOOR_MS < MIN_WAIT_MS, "厚い頁は薄い頁より早く抜ける");
        let src = include_str!("cdp.rs");
        assert!(src.contains("let (waited, state) = wait_for_content("), "中身の量で待つ");
        assert!(src.contains("&session, cap, floor)?"), "描画段の下限は floor に受け渡す");
        // 探す語は分割して組み立てる。そのまま書くと、この assert 自身が
        // ファイル内に語を残して常に真になる。
        let quiet = ["still >= quiet_", "needed"].concat();
        assert!(src.contains(&quiet), "静かになったら抜ける");
        let near = ["nearly_same(now, ", "last_core)"].concat();
        assert!(src.contains(&near), "厳密一致ではなく許容差で静けさを見る");
        let rich = ["els >= RICH_", "ELEMENTS && txt >= RICH_CHARS"].concat();
        assert!(src.contains(&rich), "厚い頁かを毎回見る");
        assert!(src.contains("res == 0 && waited < MIN_NETWORK_START_MS"), "通信前は粘る");
        // 探す語を分割して組み立てる。そのまま書くと、この assert 自身が
        // ファイル内に語を残してしまい常に失敗する（実際に踏んだ）。
        let gone = ["fn wait_for_", "dom_settle"].concat();
        assert!(!src.contains(&gone), "固定待機の旧経路は残さない");
    }

    #[test]
    fn a_page_that_was_already_settled_does_not_pay_the_floor_twice() {
        // 実測: X（x.com/nico_nico_info）は描画段で 20 秒待って落ち着いたのに、
        // 操作段が同じ 20 秒をもう一度払い、取得全体が 69 秒かかっていた。
        assert!(SETTLED_FLOOR_MS < MIN_WAIT_MS, "描き直しの下限は本番の下限より短い");
        assert!(SETTLED_FLOOR_MS >= 5000, "新しい Chrome の読み直しぶんは見る");
        assert!(INTERACT_FLOOR_MS < INTERACT_SETTLE_MS, "上限より短い下限にする");
        assert!(INTERACT_FLOOR_MS >= 2000, "押した直後の反応は見る");
        let src = include_str!("cdp.rs");
        assert!(
            src.contains("} else if settled {"),
            "描画段が待ったぶんを引き継ぐ（速さ優先はその前段で切る）"
        );
        assert!(
            src.contains("(INTERACT_SETTLE_MS, INTERACT_FLOOR_MS)"),
            "操作後の待ちも、静かなら早く抜ける"
        );
        assert!(src.contains("pub async fn capture_settled("), "落ち着き済みの入口を持つ");
        let service = include_str!("service.rs");
        assert!(service.contains("cdp::capture_settled("), "描画段を通る取得はそちらを使う");
    }

    #[test]
    fn quick_mode_drops_the_expensive_stages_deliberately() {
        // 実測: X の取得は 16.7 秒。内訳は 遷移 1.3 + 待ち 2.2 + 操作 7.4 + 引き取り 3.0。
        // 速さ優先（mode=quick）では、遅延読み込みの通り抜け・メニューの押し込み・
        // 拡大サムネイルの試行を落とし、待ちの床も 0.5 秒まで下げる。
        assert!(FAST_FLOOR_MS < MIN_WAIT_MS, "描画段の床は通常より短い");
        assert!(FAST_CAP_MS < MAX_QUIET_WAIT_MS, "待ちの上限も短い");
        assert!(FAST_INTERACT_FLOOR_MS < INTERACT_FLOOR_MS, "操作後も早く抜ける");
        assert!(FAST_INTERACT_SETTLE_MS <= INTERACT_SETTLE_MS, "操作後の上限も詰める");
        let src = include_str!("cdp.rs");
        assert!(src.contains("pub async fn with_fast("), "取得の入口で切り替える");
        assert!(src.contains("if !fast {"), "遅延読み込みの通り抜けを落とす");
        assert!(INTERACT_JS.contains("const FAST = !!window.__gyFast;"), "頁側にも伝える");
        assert!(INTERACT_JS.contains("if (FAST) { break; }"), "メニューの押し込みを飛ばす");
        assert!(THUMB_JS.contains("if (window.__gyFast)"), "拡大版の試行を飛ばす");
        let service = include_str!("service.rs");
        assert!(service.contains("with_fast("), "API の mode から速さ優先へ入れる");
    }

    #[test]
    fn dump_does_not_stop_at_the_header_and_footer_of_a_spa() {
        // note.com は外側（ヘッダ・フッタ）だけで本文の文字数が下限を超える。
        // 文字数だけを見ると、本文が届く前に殻を引き取ってしまう（実測: 457 字）。
        assert!(CONTENT_SIG_JS.contains("document.images.length"), "画像の数を見る");
        assert!(CONTENT_SIG_JS.contains("getEntriesByType"), "資源の数を見る");
        let src = include_str!("cdp.rs");
        let quiet = ["still >= quiet_", "needed"].concat();
        assert!(src.contains(&quiet), "静けさを数秒ぶん確かめてから抜ける");
        assert!(QUIET_SAMPLES >= 6, "2 秒では外側だけの谷で切れる（実測）");
        assert!(QUIET_SAMPLES_RICH < QUIET_SAMPLES, "厚い頁は短く切り上げる");
        assert!(MIN_CONTENT_ELEMENTS >= 100, "要素数の下限は中身が入る大きさ");
        // 頁を移っている最中の空観測で抜けると、まだ何も無い DOM を掴む（実測 2 秒）。
        assert!(MAX_BLANK_SAMPLES >= 10, "空が続いても数秒は粘る");
        assert!(src.contains("blank += 1"), "空の観測を数えて粘る");
        assert!(src.contains("blank >= MAX_BLANK_SAMPLES"), "無限には粘らない");
        // 元から小さい頁を本文の下限待ちで粘ると上限まで空回しする（実測 33 秒）。
        assert!(MIN_TINY_ELEMENTS < MIN_CONTENT_ELEMENTS, "小頁の判定は本文の下限より緩い");
        assert!(src.contains("(has_body || tiny_page)"), "小さい頁は静かになったら抜ける");
    }

    #[test]
    fn needs_interaction_when_video_or_unfilled_comments_exist() {
        assert!(!needs_interaction("<html><body><div id=\"more-replies\"></div></body></html>"));
        assert!(needs_interaction("<html><body><div id=\"comments\"><div id=\"more-replies\"></div></div></body></html>"));
        // 動画の頁は、終わり際のプレイヤーを直すために操作つきの取得へ回す。
        assert!(needs_interaction("<html><body><video src=\"/r/a\"></video></body></html>"));
    }

    #[test]
    fn needs_interaction_for_lazy_images_without_comments() {
        // 検索結果の favicon のように後から src が入る画像は、コメント欄が無くても
        // 画面外スクロールで実体化させないと空のまま保存される。
        assert!(needs_interaction(
            "<html><body><img class=\"XNo5Ab\" style=\"height:26px\"></body></html>"
        ));
        // src が揃っている頁は、これまで通り操作つきにしない。
        assert!(!needs_interaction("<html><body><img src=\"/r/abc\"></body></html>"));
    }

    #[test]
    fn needs_interaction_for_expand_buttons_outside_comments() {
        // 知恵袋の追加回答は、コメント欄も動画も無いが「その他の回答をもっと見る」を
        // 押すと JS が本文を差し込む。ここを拾わないと、増える前の本文だけが残る。
        let chiebukuro = "<html><body><section><button class=\"ClapLv1Button\"><div>その他の回答をもっと見る</div></button></section></body></html>";
        assert!(needs_interaction(chiebukuro), "展開ボタンを見落とした");
        // 地の文に同じ語が出ていても、押せないものを操作しても何も増えない。
        assert!(!needs_interaction("<html><body><p>その他の回答をもっと見る</p></body></html>"));
        // script の JSON に語が入っているだけの頁も、対象にしない。
        assert!(!needs_interaction(
            "<html><body><script>var t = {label: 'もっと見る'};</script></body></html>"
        ));
    }

    #[test]
    fn expand_buttons_that_need_login_or_navigation_are_left_alone() {
        // ログインを促す「続きを読む」は、押しても本文が増えずログイン画面へ飛ぶだけ。
        assert!(!needs_interaction(
            "<html><body><button>ログインして続きを読む</button></body></html>"
        ));
        assert!(!needs_interaction(
            "<html><body><button>会員登録してもっと見る</button></body></html>"
        ));
        // 展開の語だけのボタンは、これまで通り対象に残す。
        assert!(needs_interaction("<html><body><button>続きを読む</button></body></html>"));
    }

    #[test]
    fn needs_interaction_for_pending_placeholders() {
        // アットウィキの更新履歴は、HTML には「取得中です。」だけが入っていて
        // 一覧は読み込み後に AJAX で差し込まれる。素の HTML のまま引き取ると、
        // 魚拓では永久に「取得中です。」で止まる。
        let atwiki = "<html><body><div class=\"atwiki_plugin_recent\" style=\"height:5000px;\">取得中です。</div></body></html>";
        assert!(has_pending_hint(atwiki), "置き場所を見落とした");
        assert!(needs_interaction(atwiki), "追いキャプチャに回していない");
        // 実体が入っている頁は、これまで通り操作つきにしない。
        assert!(!has_pending_hint(
            "<html><body><ul><li><a href=\"/r/a\">更新した頁</a></li></ul></body></html>"
        ));
        // 打ち切り時間を持たせ、消えなくても取得を止めない。
        assert!(PENDING_WAIT_MS >= 2000 && PENDING_WAIT_MS <= 15000);
        assert!(PENDING_PROBE_JS.contains("取得中"));
        assert!(PENDING_PROBE_JS.contains("innerText"));
    }

    #[test]
    fn expand_words_stay_in_sync_with_the_injected_script() {
        // 語彙が二重管理になると、片方だけ増やしたときに取得と保存で食い違う。
        for w in EXPAND_WORDS {
            assert!(INTERACT_JS.contains(w), "INTERACT_JS に無い語: {w}");
        }
        let line = INTERACT_JS
            .split("const EXPAND_WORDS = [")
            .nth(1)
            .and_then(|s| s.split(";").next())
            .expect("INTERACT_JS に EXPAND_WORDS が無い");
        let scripted: Vec<&str> = line
            .split('"')
            .enumerate()
            .filter(|(i, _)| i % 2 == 1)
            .map(|(_, s)| s)
            .collect();
        assert_eq!(scripted, EXPAND_WORDS.to_vec(), "語彙の並びが食い違う");
    }

    #[test]
    fn capture_shows_hidden_player_controls_with_trusted_input() {
        // 合成イベントでは ytp-autohide が解けない。取得側は CDP の入力で出す。
        assert!(PLAYER_PROBE_JS.contains("ytp-autohide"));
        assert!(PLAYER_PROBE_JS.contains("scrollIntoView"));
        assert!(PLAYER_FORCE_JS.contains("classList.remove"));
    }

    #[test]
    fn interact_settles_finished_player_before_dump() {
        // 終了状態のプレイヤーは、代表フレームへ戻すとサイト自身が案内を片付ける。
        assert!(INTERACT_JS.contains("v.ended"));
        assert!(INTERACT_JS.contains("v.currentTime = Math.min(1, dur * 0.1)"));
        assert!(INTERACT_JS.contains("settled"));
    }

    #[test]
    fn needs_interaction_for_announcement_covers() {
        // アットウィキの「新機能が実装されました。」は、inline style の全画面 fixed で
        // 本文を半透明に覆う。閉じずに引き取ると、魚拓は毎回グレーアウトしたままになる。
        let atwiki = "<html><body><div style=\"position: fixed; inset: 0px; background: rgba(0, 0, 0, 0.5); z-index: 9998; cursor: pointer;\">新機能が実装されました。<span></span></div><main>本文</main></body></html>";
        assert!(has_cover_layer(atwiki), "覆いを見落とした");
        assert!(needs_interaction(atwiki), "追いキャプチャに回していない");
        // 不透明な固定の見出しは、後ろを暗くする覆いではない。閉じる相手にしない。
        assert!(!has_cover_layer(
            "<html><body><header style=\"position: fixed; background: rgb(255, 255, 255); z-index: 9999;\">見出し</header></body></html>"
        ));
        // 半透明でも重なり順が低いものは、本文に重ならない飾り。
        assert!(!has_cover_layer(
            "<html><body><div style=\"position: fixed; background: rgba(0, 0, 0, 0.4); z-index: 3;\"></div></body></html>"
        ));
    }

    #[test]
    fn expand_hint_never_splits_a_multibyte_character() {
        // 窓はバイト数で切るので、日本語だけの頁では必ず文字の途中に落ちる。
        // ここで落ちると取得要求そのものが空応答になり、魚拓を作れなくなる。
        let mut buttons = String::from("<div role=\"button\">");
        for _ in 0..400 {
            buttons.push('あ');
        }
        buttons.push_str("</div>");
        assert!(!has_expand_hint(&buttons), "role=\"button\" の窓で落ちた");

        // 閉じタグの無い <button> は 4000 バイト窓になる。こちらも同じ。
        let mut unclosed = String::from("<button>");
        for _ in 0..2000 {
            unclosed.push('ク');
        }
        assert!(!has_expand_hint(&unclosed), "閉じタグ無しの窓で落ちた");

        // 窓が文字を跨いでも、語が入っていれば今まで通り拾う。
        assert!(has_expand_hint("<button>もっと見る</button>"));
        assert!(has_expand_hint("<div role=\"button\">その他の回答を表示</div>"));
        assert!(!has_expand_hint("<button>ログイン</button>"));
    }

    #[test]
    fn interact_dismisses_announcement_covers_before_dump() {
        // 閉じる操作子か、背景そのもののクリックで閉じる。閉じた印は保存物に残さない。
        assert!(INTERACT_JS.contains("data-gy-closing"));
        assert!(INTERACT_JS.contains("querySelectorAll(\"[data-gy-closing]\")"));
        assert!(INTERACT_JS.contains("dismissed: dismissed + dismissedLate"));
        assert!(INTERACT_JS.contains("Escape"));
        // ログインへ飛ばす導線は、閉じるボタンとして押さない。
        assert!(INTERACT_JS.contains("会員登録"));
        // 覆いの z-index は 100 未満でも捕まえる（X のログイン誘導は z-50 の全画面で、
        // 100 で切ると見逃して、ぼかしとクリックを吸う層が保存物に残る）。
        let z_floor = ["if (!(z >= ", "10)) return null;"].concat();
        assert!(INTERACT_JS.contains(&z_floor), "覆いの判定を狭めすぎない");
        let wide = ["if (!(z >= ", "100)) return null;"].concat();
        assert!(!INTERACT_JS.contains(&wide), "100 で切ると z-50 の覆いを見逃す");
    }

    #[test]
    fn base64_decode_roundtrips_known_vectors() {
        assert_eq!(b64_decode("").unwrap(), Vec::<u8>::new());
        assert_eq!(b64_decode("Zg==").unwrap(), b"f".to_vec());
        assert_eq!(b64_decode("Zm8=").unwrap(), b"fo".to_vec());
        assert_eq!(b64_decode("Zm9v").unwrap(), b"foo".to_vec());
        assert_eq!(b64_decode("Zm9vYg==").unwrap(), b"foob".to_vec());
        assert!(b64_decode("Zm9!").is_err());
    }

    #[test]
    fn rejected_assets_are_refetched_in_the_browser() {
        let src = include_str!("cdp.rs");
        assert!(src.contains("pub async fn fetch_bytes("), "ブラウザ再取得の入口がある");
        assert!(src.contains("ERR:"), "弾かれた理由を文字列で返す");
        assert!(src.contains("location.href"), "対象URL自身を開いて同オリジンで取る");
    }
}
