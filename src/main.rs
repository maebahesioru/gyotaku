use anyhow::{Context, Result};
use webfossil::{routes, service};
use std::net::SocketAddr;
use std::path::PathBuf;

struct Args {
    port: u16,
    data: PathBuf,
    base: String,
    proxy: Option<String>,
    allow_private: bool,
    tz: i32,
    render: String,
    media: String,
    verify: bool,
    ledger_backfill: bool,
    export: Option<PathBuf>,
    import: Option<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut port: u16 = 8099;
    let mut data = PathBuf::from("data");
    let mut base = String::new();
    let mut proxy = None;
    let mut allow_private = false;
    let mut tz: i32 = 9 * 3600;
    let mut render = String::from("auto");
    let mut media = String::from("auto");
    let mut verify = false;
    let mut ledger_backfill = false;
    let mut export: Option<PathBuf> = None;
    let mut import: Option<PathBuf> = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                let v = it.next().context("--port には番号が必要です")?;
                port = v.parse().context("--port は数値で指定してください")?;
            }
            "--data" | "-d" => {
                data = PathBuf::from(it.next().context("--data にはパスが必要です")?);
            }
            "--base" | "-b" => {
                base = it.next().context("--base にはURLが必要です")?;
            }
            "--proxy" => {
                proxy = Some(it.next().context("--proxy にはURLが必要です")?);
            }
            "--allow-private" => {
                allow_private = true;
            }
            "--tz" => {
                let v = it.next().context("--tz には JST / UTC / +09:00 のような値が必要です")?;
                tz = webfossil::util::parse_tz(&v)
                    .with_context(|| format!("--tz を解釈できません: {v}"))?;
            }
            "--render" => {
                render = it.next().context("--render には auto / off / always が必要です")?;
            }
            "--media" => {
                media = it.next().context("--media には auto / off / always が必要です")?;
            }
            "--verify" => {
                verify = true;
            }
            "--ledger-backfill" => {
                ledger_backfill = true;
            }
            "--export" => {
                export = Some(PathBuf::from(it.next().context("--export には書き出し先のディレクトリが必要です")?));
            }
            "--import" => {
                import = Some(PathBuf::from(it.next().context("--import には持ち出し束のディレクトリが必要です")?));
            }
            "--help" | "-h" => {
                println!("webfossil — ページをそのまま保存する魚拓サービス");
                println!();
                println!("  --port, -p <番号>      待ち受けポート (既定 8099)");
                println!("  --data, -d <パス>      保存先ディレクトリ (既定 data)");
                println!("  --base, -b <URL>       公開URL (既定 http://127.0.0.1:<port>)");
                println!("  --proxy <URL>          外向きHTTPプロキシ (例 socks5h://127.0.0.1:9050)");
                println!("  --allow-private        私設アドレスへの取得を許可 (既定は拒否)");
                println!("  --tz <指定>            画面に出す時刻のタイムゾーン (既定 JST、UTC や +09:00 も可)");
                println!("                         保存データと API は常に UTC のままです");
                println!("  --render <指定>        JS 描画の扱い (auto は SPA と判定した時だけ描画 / off / always)");
                println!("                         描画はヘッドレス Chrome を使うので、無い環境では off と同じ");
                println!("  --media <指定>         動画の実体の取り出し (auto は再生要素があり素材が取れない時だけ / off / always)");
                println!("                         yt-dlp と ffmpeg を使うので、無い環境では off と同じ");
                println!("  --verify               保存物・台帳・素材を突き合わせて検査し、異常があれば終了コード 1");
                println!("  --ledger-backfill      台帳の無い魚拓へ現在の保存物の行を付け、消えた魚拓に削除の印を付ける");
                println!("  --export <ディレクトリ> 全魚拓を持ち出し束 (ZIP 群 + index.html + ソース) に書き出す");
                println!("                         展開して index.html を開けばサーバ無しで読めます");
                println!("  --import <ディレクトリ> 持ち出し束から保存物・DB・台帳を組み直す (既にある id は飛ばす)");
                std::process::exit(0);
            }
            other => {
                anyhow::bail!("不明な引数: {other} (--help を参照)");
            }
        }
    }
    let base = if base.is_empty() {
        format!("http://127.0.0.1:{port}")
    } else {
        base.trim_end_matches('/').to_string()
    };
    Ok(Args {
        port,
        data,
        base,
        proxy,
        allow_private,
        tz,
        render,
        media,
        verify,
        ledger_backfill,
        export,
        import,
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = parse_args()?;
    if args.verify {
        let db = webfossil::db::Db::new(args.data.join("webfossil.sqlite3"));
        db.init().await.context("検算に必要な DB を開けませんでした")?;
        let report = service::verify_data(&args.data, &db, true)
            .await
            .context("保存物と台帳の突き合わせに失敗しました")?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        std::process::exit(if report.healthy() { 0 } else { 1 });
    }
    if args.ledger_backfill {
        let db = webfossil::db::Db::new(args.data.join("webfossil.sqlite3"));
        db.init().await.context("台帳補充に必要な DB を開けませんでした")?;
        let metas = db.all_meta().await?;
        let sealed = webfossil::ledger::seal_missing(&args.data, &metas)
            .context("台帳への行の補充に失敗しました")?;
        // DB に無い台帳行は消えた魚拓の残骸。削除の印を付けて、欠落として数えないようにする。
        let live: std::collections::HashSet<&str> = metas.iter().map(|m| m.id.as_str()).collect();
        let mut tombstoned = 0;
        for e in webfossil::ledger::read_entries(&args.data)? {
            if !live.contains(e.id.as_str())
                && webfossil::ledger::tombstone(&args.data, &e.id)?.is_some()
            {
                tombstoned += 1;
            }
        }
        println!("台帳へ {sealed} 件の行を補充し、消えた魚拓 {tombstoned} 件に削除の印を付けました");
        std::process::exit(0);
    }
    if let Some(dir) = args.export.as_deref() {
        let db = webfossil::db::Db::new(args.data.join("webfossil.sqlite3"));
        db.init().await.context("持ち出しに必要な DB を開けませんでした")?;
        let report = webfossil::bundle::export(&args.data, &db, &args.base, dir)
            .await
            .context("持ち出し束の作成に失敗しました")?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        std::process::exit(if report.skipped.is_empty() { 0 } else { 1 });
    }
    if let Some(dir) = args.import.as_deref() {
        // まっさらな機械へ戻すのが本来の用途なので、保存先が無ければ自分で作る。
        tokio::fs::create_dir_all(&args.data)
            .await
            .context("復元先のフォルダを作れませんでした")?;
        let db = webfossil::db::Db::new(args.data.join("webfossil.sqlite3"));
        db.init().await.context("復元に必要な DB を開けませんでした")?;
        let report = webfossil::bundle::import(&args.data, &db, dir)
            .await
            .context("持ち出し束からの復元に失敗しました")?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        std::process::exit(0);
    }
    webfossil::util::set_tz_offset(args.tz);
    webfossil::render::set_mode(&args.render);
    webfossil::media::set_mode(&args.media);
    let state = service::AppState::new(args.data.clone(), args.base.clone(), args.proxy, args.allow_private)
        .await
        .context("起動準備に失敗しました")?;
    let app = routes::router(state);
    let addr: SocketAddr = ([127, 0, 0, 1], args.port).into();
    let listener = tokio::net::TcpListener::bind(addr).await.context("ポートを開けませんでした")?;
    eprintln!("webfossil: http://{}/", args.base.trim_start_matches("http://").trim_end_matches('/'));
    eprintln!("webfossil: 保存先 {}", args.data.display());
    eprintln!("webfossil: 画面の時刻 {}", webfossil::util::tz_label());
    eprintln!("webfossil: JS 描画 {}", webfossil::render::mode_label());
    eprintln!("webfossil: 動画の取り出し {}", webfossil::media::mode_label());
    axum::serve(listener, app).await.context("サーバが異常終了しました")?;
    Ok(())
}
