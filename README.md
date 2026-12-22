# WebFossil（ウェブフォッシル）

Rust 製の高速・非開示志向・AI エージェントフレンドリーな Web 魚拓（アーカイブ）サーバ。
旧称 gyotaku。バイナリ名・サービス名・DB 名・環境変数は webfossil / WEBFOSSIL に統一したが、
保存済みの頁と既存の書き出し物との互換のため内部マーカーは据え置き
（`data-gyotaku-media`・`data-gy-pop`・`data-gy-keep`・`data-gy-poster`・`gy_page_scope`・
`gyotaku-package/1`・`gyotaku-bundle/1`）。
URL を 1 本投げると、HTML を取得・無害化して素材（CSS/画像/フォント）ごと取り込み、
自己完結した複製を 22 桁の推測不能 ID で保存する。

    cargo build --release -j4
    ./target/release/webfossil --port 8099 --data ./data

    curl -s -X POST http://127.0.0.1:8099/api/v1/archives \
      -H 'content-type: application/json' \
      -d '{"url":"https://example.com"}'

    http://127.0.0.1:8099/a/<id>            # HTML
    http://127.0.0.1:8099/a/<id>/markdown   # Markdown
    http://127.0.0.1:8099/a/<id>/text       # プレーンテキスト

### 起動オプション

| 指定 | 既定 | 意味 |
| --- | --- | --- |
| `--port, -p <番号>` | `8099` | 待ち受けポート |
| `--data, -d <パス>` | `data` | 保存先（DB・`blobs/`・`pages/`） |
| `--base, -b <URL>` | `http://127.0.0.1:<port>` | 公開 URL。`/r/` などの絶対 URL 生成に使う |
| `--proxy <URL>` | なし | 外向きプロキシ（`socks5h://127.0.0.1:9050` 等） |
| `--allow-private` | 拒否 | 私設アドレス（loopback 含む）への取得を許可 |
| `--tz <指定>` | `JST` | 画面に出す時刻のタイムゾーン（`UTC`・`+09:00`・`-5` も可） |
| `--render <指定>` | `auto` | JS 描画の扱い。`auto`（SPA と判定した時だけ描画）/ `off` / `always` |
| `--media <指定>` | `auto` | 動画の実体の取り出し（`yt-dlp`）。`auto`（`<video>` があり素材が取れない時だけ）/ `off` / `always` |

### 作成のスパム対策

作成系の全経路（フォーム `POST /archive`、API `POST /api/v1/archives`、拡張受け口
`POST /api/v1/capture`、MCP の `archive_url`、A2A）に、送信元ごとのレート制限・
同一URLのクールダウン・同時実行上限を共通で課す（`service::create_archive` /
`create_from_upload` に集約）。送信元は Cloudflare 前提で `CF-Connecting-IP` を
優先し、無ければ `X-Forwarded-For` の先頭を使う。

| 環境変数 | 既定 | 意味 |
| --- | --- | --- |
| `WEBFOSSIL_CREATE_RATE_HOURLY` | `5` | 同一送信元の作成上限（件/時）。`0` は無制限 |
| `WEBFOSSIL_CREATE_RATE_DAILY` | `20` | 同一送信元の作成上限（件/日）。`0` は無制限 |
| `WEBFOSSIL_CREATE_CONCURRENCY` | `2` | 作成処理全体の同時実行上限 |

- 上限超過は HTTP `429`（`Retry-After` 付き、JSON の `error` は `rate_limited`）。
  MCP / A2A ではツールエラーとして返る。
- 同一URLは30分以内なら作り直さず既存の魚拓を返す（この場合、削除トークンは
  発行しない）。クールダウン判定もレート枠を1件消費する。
- レートの記録はメモリ上のみ（再起動でリセット）。

### 時刻の扱い

- 画面（一覧・履歴チップ・魚拓の上部バー）は `--tz` のタイムゾーンで表示し、ラベルを添える
  （例: `2026-11-06 10:00 JST`）。
- `<time datetime="...">` と API・エージェント面の `created_at` は **常に UTC**（`...Z`）。
  保存データ（SQLite の `created_at`）は UNIX 秒なので、ずらすのは表示側だけ。
- 起動後に `--tz` を変えても、魚拓の外枠は配信時に組み直される（本文は不変）。

### JS 描画（`--render`）

SPA や SNS の個別投稿は、素の HTML が「JS が後から埋める空の殻」になっている。
そこで `--render auto`（既定）では、取得した HTML を見て殻と判定した時だけ
ヘッドレス Chrome で描画し、**描画後の DOM** を保存する。

- 判定（`render::looks_script_driven`）: `id="root"`/`id="__next"`/`__NEXT_DATA__`/
  `react-root` などの目印、または可視テキストが極端に少ない頁。
- 起こし方: `google-chrome-stable --headless=new --remote-debugging-pipe` で起こし、
  `Page.navigate` のあと `Runtime.evaluate` で `document.documentElement.outerHTML` を採る
  （Chrome/Chromium を自動探索。`WEBFOSSIL_CHROME` で明示も可）。**UA を通常の Chrome に
  偽装する**（既定の `HeadlessChrome` UA だと X などは 403 を返し 0 バイトになる）。
  以前は `--dump-dom` を使っていたが、`systemd` のユニット文脈では Chrome が
  `net::ERR_NETWORK_CHANGED` で頁を読めず、**終了コード 0 のまま stdout が空**になる
  （同ユニット内の `curl` は 200、shell からは同じフラグで成功する）。描画の段も
  操作の段と同じ CDP の口に揃えた。
- 待ち方: 実時間で待つ。`cdp::wait_for_content` が 500ms ごとに**核 3 要素**
  （要素数・本文の文字数・頁の高さ）を読み、`cdp::QUIET_SAMPLES`（8 回＝4 秒）続けて
  同じ値なら「描き終わった」と見る。抜けるのは「静か」かつ「本文らしき量」が揃ったとき。
  本文らしき量 = 200 字以上、かつ画像 1 枚以上か要素 200 個以上
  （`MIN_CONTENT_CHARS` / `MIN_CONTENT_IMAGES` / `MIN_CONTENT_ELEMENTS`）。
  上限は `MAX_QUIET_WAIT_MS`（30 秒）、下限は `MIN_WAIT_MS`（20 秒）。静かでも
  下限までは抜けない（小さい頁は免除）。note.com は最初の一画面を描いた直後に 4 秒以上
  止まるので、静けさだけで抜くと本文の大半を落とす（実測: 14.2 秒で抜けて本文 2,510 字・
  高さ 1,421px。同じ頁は 6 秒時点で要素 6,616・本文 7,802 字・高さ 7,963px まで伸びる）。
  - 静けさの指紋に資源数・画像数を混ぜると、広告やティッカーが増え続ける頁で永久に静かに
    ならず上限まで空回りする（Yahoo! で実測 22 秒ちょうど）。核 3 要素に絞った。
  - 通信が始まっていない頁は `MIN_NETWORK_START_MS`（12 秒）まで「まだ来ていない」と見る。
    note.com は 0〜12 秒まったく動かず 13 秒で描き始める（実測）。
  - 元から小さい頁（要素が `MIN_TINY_ELEMENTS`＝50 個未満）は本文の下限を永久に満たさない
    ので、静かになった時点で「これで全部」と見る。空が返り続ける場合は
    `MAX_BLANK_SAMPLES`（20 回＝10 秒）で打ち切る。
    - 頁を移っている最中は評価の宛先が一瞬消えて空が返る。ここで抜けると何も無い DOM を
      掴むので、空が続いても 10 秒までは粘る。
  - 2 秒の静止で抜けていた時は、外側（ヘッダ・フッタ）を描き終えた直後の谷で切れ、
    本文が届く前に殻を保存していた（note.com で実測: 殻 281 字 → 本文 8,021 字・要素 6,669）。
- **2 段構え**: 1 回目の DOM がまだ殻（`render::looks_unrendered()` — 可視テキストが
  極端に少ない、または `id="root"` などの器が空のまま）なら、起動後 30 秒まで黙って待つ
  深い予算で**もう一度だけ**描き直す（`render::DEEP_BUDGET_MS`）。`id="comments"` があるのにコメントが 1 件も無い頁（`render::comments_empty()`）も同じ段に落とす。一律 60 秒にすると描画の早い頁まで待たされる（実測: ikioi-ranking.com で
  +7.1 秒）。YouTube の視聴頁は 12 秒では `ytd-watch-flexy` が 0/1 回しか出ず、60 秒で
  3/3 回・実時間 7.6〜16.4 秒だったので、この段が要る。
- Chrome が無い・描画に失敗した場合は、素の HTML にそのまま切り替える（保存は続行）。
- 描画後 DOM の `<video src>` は `blob:` になることが多いので、**描画前の HTML を
  手掛かり**にして `*.mp4`/`*.webm` の実 URL を回収し、解像度が最大のものを採用する。

実測（X の投稿、`--render auto`）: 素の HTML 63 KB → 描画後 DOM 122 KB、保存頁 91 KB、
素材 37 点、所要 0.9〜1.7 秒。描画前は欠けていた左ナビ・右サイドバー・
いいね/リポスト等のアイコン列・動画の再生バーが、描画後はすべて出る。

### 描画のあとに操作する（遅れて来る部分）

描画しただけでは出ない部分がある。コメント欄は「返信を表示」を押さないと本文が来ず、
概要欄は「もっと見る」を押さないと数行で切れたままになる。そこで描画後の DOM に
`cdp::needs_interaction` が真のとき（`#comments` の `#more-replies`、`<video>`、src の無い `img`、
押すと本文が増えそうなボタンの痕跡のいずれか）、
**同じ URL を CDP で起こし直して**操作してから DOM を採り直す。

- 起こし方: `google-chrome-stable --headless=new --remote-debugging-pipe`（外から操作できる形）。
  UA は描画と同じく通常の Chrome に偽装する。
- 操作: 概要欄の「もっと見る」→ コメント欄までスクロール → 返信の展開ボタンを数ラウンド。
  1 回の操作のあとは `DEFAULT_SETTLE_MS`（22 秒。遅い回線の実測に合わせた下限）だけ待って、
  増えた分を取りこぼさない。
- 採用: 操作後と操作前の DOM を `service::prefer` で比べ、埋まった `img` の数 → 本文の長さの順で
  良い方を採る（操作で壊れる頁があっても退行しない）。
- 再生バー: 停止したプレイヤーは操作バーが `ytp-autohide`（見えない）のまま保存され、
  閲覧側は script を止めてあるので二度と出てこない。`cdp::show_player_controls` が
  `Input.dispatchMouseEvent`（trusted）の `mouseMoved` を 3 回送って復帰させ、
  **出た状態の DOM** を採る。実測: 取得時 `隠れ=true` → 移動後 `false`、
  保存頁の `ytp-autohide` は 0 件、1440×900 で `.ytp-chrome-bottom` の `opacity` は 1。

実測（YouTube の視聴頁）: スレッド 14 → 23 件、返信の本文 4 → 11 件、
コメントの画像は 59 枚中 30 → 51 枚に増えた。押しても増えない場合（元が 0 件・既に展開済み）は
操作前の DOM がそのまま採られる。

#### 操作バーを出すだけで済む頁は、押しに行かない

`cdp::needs_interaction` の理由が**「動画」だけ**の頁（装飾用の `<video>` があるだけで、
展開ボタンも空 img も「取得中」も無い）は、`cdp::capture_controls_only` で
プレイヤーの操作バーを復帰させて引き取るだけにし、`INTERACT_JS` のスクロール・クリック群を
回さない。押しても何も増えないのに 1 分近く空回りしていたため（GitHub のトップ頁で実測:
操作の段 49〜66 秒 → 27 秒、総所要 151 秒 → 70.7 秒。保存頁は 468 KB・img 22/22）。
YouTube の視聴頁は理由が「動画+空img+展開+取得中+畳まれた返信」なので従来どおり全部回す
（再取得後も `ytp-autohide` 0 件・`.ytp-chrome-bottom` の `opacity` は 1）。

#### 押すべきものが素の HTML に見えているなら、描画のついでに押す

`cdp::needs_interaction` は描画後の DOM を見て操作の要否を決めるため、従来は
「描画で 1 回 Chrome を起動 → 操作のためにもう 1 回起動して同じ URL を読み直す」形になり、
起動・遷移・描画待ちを二度払っていた（X の実測で 描画 28.5 秒 + 操作 53.2 秒 = 69 秒）。

そこで `service` は、**素の HTML**（描画前の応答）に操作の痕跡が見えているときは
`render::render_dom_interactive`（`cdp::dump_dom_interactive`）で描画段のうちに
`interact_and_settle` を回し、そのまま DOM を引き取る。押すかどうかは「動画だけ」の頁を
除いた `needs_press` で決め、押し込んだら追いかけの `capture` 段は `skip_capture` で飛ばす
（ログは `操作なし（描画段で押し込み済み）`）。停止したプレイヤーの操作バーは
`show_player_controls` で別経路と同じく起こしてから引き取る（段の抜けは回帰テストが件数で固定）。

実測（x.com/nico_nico_info）: 69.0 秒 → 66.4 秒（待ちの下限を引数化しただけ）→
**48.6 秒**（二重起動をやめた）。描画の内訳は 起動 2 / 遷移 1903 / 待ち 20506 /
操作 20242 / 引き取り 2906 ms。保存内容は同等（本文 2,763 → 2,764 バイト、
HTML 256,404 → 256,407 バイト）。

#### 遅延読み込みの取り切りは、絵が届いたら次へ進む

引き取り前の頁貫通（`cdp::reveal_lazy_content` = `REVEAL_LAZY_JS`）は、1 画面の 0.85 ずつ
降りながら遅れて読まれる画像を呼び起こす。旧実装は 1 段ごとに `sleep(220)` で固定に待っていたが、
実際に待つべきは「その段の画像が届いたか」なので、55 ms 刻みで `im.complete` を見る
ポーリング（最大 4 回 = 220 ms）に置き換えた。届いていれば 55 ms で次へ進み、間に合わなければ
従来どおり 220 ms 待つ＝**画は落とさずに、待ち時間だけが縮む**。

待つ対象も「いま画面の 2 画面ぶん先まで」に限った（`const limit = window.scrollY + view * 2;` で
`return r.top + window.scrollY < limit;` の絵だけ数える）。頁の果てまで到着を数えると、まだ
見えない下方の絵に毎段の待ちを払い続けるため。

実測（x.com/nico_nico_info、通常モード）: 遅延の段が 2,025 ms → **1,135〜1,483 ms**、
総時間は 16.7 秒 → **13.9〜15.5 秒**（3 連測の中央値 14.2 秒。X 側の応答で操作の段が
6.1〜8.1 秒と揺れるため幅で見る）。同じ回の段内訳は 遷移 0.8〜1.4 / 待ち 2.3〜2.9 /
操作 6.4〜8.1 / 引き取り 1.6〜2.0 秒で、保存（素材 52 点）が約 2.1〜2.4 秒。
#### 厚い頁は、静けさを細かい刻みで数える

適応待ち（`cdp::wait_for_content`）は「核 3 要素（要素数・本文・高さ）が変わらなくなったら抜ける」
判定なので、刻み幅と静けさの回数がそのまま待ち時間になる。要素 800 個・本文 800 字を超える
**厚い頁**（`RICH_ELEMENTS` / `RICH_CHARS`）だけは、刻みを 500 ms → **250 ms**、静けさの必要回数を
8 → **2**、下限を `RICH_FLOOR_MS` = **500 ms** に切り替える（薄い頁は従来どおり。薄い頁は
「まだ描いている途中」と「描き終わった」の区別がつかないので、下限を短くすると殻を掴む）。

遅延読み込みの取り切りも、1 段ごとのポーリングを 55 ms → **45 ms** に詰めた。

実測（x.com/nico_nico_info、通常モード・3 連測）: 13.9〜15.5 秒 → **11.10 / 9.81 / 8.51 秒**
（中央値 9.81 秒）。段内訳は 起動 1 / 遷移 716 / 待ち 1,555 / 操作 3,929 / 引き取り 1,271 ms で、
残るのは 遷移 0.7〜1.3 秒と保存（素材 49〜52 点）の約 1.9 秒という固定費。

**下限だけを下げても速くならない。** `RICH_FLOOR_MS` を 400 ms にした実験では、退出条件が
「静けさ 3 回」のままなので待ちが縮まず、12.70 / 11.07 秒へ悪化した（刻みと回数の両方を
触る必要がある）。X 側の応答で操作の段が 3.2〜5.8 秒と揺れるため、1 回の計測で判断しない。
#### 押しても何も起きないボタンには、満額を払わない

開閉メニューの押し込み（`INTERACT_JS` の `pops` 段）は、`[aria-expanded="false"]` を片端から押して、
開いたパネルの中身を `data-gy-pop` に控える。旧実装は押した後に必ず 500 ms 待ち、開いたパネルの
走査も部分木ごとに `querySelectorAll("a[href]")` を呼んでいた（要素数の二乗）。

- 反応の見切り: 押す前に `aria-expanded` の値を控え、`if (tick >= 1 && el.getAttribute("aria-expanded") === wasExpanded) { break; }`。
  開かないボタンは 70 ms 刻みで 2 回見て離す（実測 62〜87 ms で開くメニューは取りこぼさない）。
- 走査の線形化: 追加ノードの `a[href]` を 1 回だけ集め、その親を 40 階層まで辿って `const counts = new Map();` で数える。
  リンク 2 本以上を含む最大面積の箱をパネルとみなす。
- 死んだボタンばかりの頁は `const budget = (pops === 0 && popMisses >= 2) ? 1 : 5;` で 1 回見たら諦める。
  閉じる待ちも 250 ms → **40 ms**。

#### 固定ヘッダーの静止待ちは、引き取り段に一本化する

`INTERACT_JS` は押し込みの後にも固定行（`chromeState`）の静止を待っていたが、通常モードでは直後の
引き取り段（`take_dom` → `reveal_lazy_content`）が同じ待ちを持つ＝二重払いだった。
`while (FAST && chromeWaited < 400 && chromeStill < 2)` と速さ優先モードだけにし、通常モードは
引き取り段へ任せる。1 画面に収まる頁でも静止を見るよう、`REVEAL_LAZY_JS` の「段が 0 なら即返す」
分岐は外した（`if (pass > 0)`）。

実測（x.com/nico_nico_info、通常モード・3 連測）: 中央値 9.81 秒 → **8.14 / 8.58 / 8.95 秒**
（中央値 8.58 秒）。保存物は 181,336 バイト・素材 56 点・`title` も従来と同一で、品質は変わっていない。

そのうえで、厚い頁の静けさを 3 → 2 回・下限を 700 → 500 ms に詰め、押し込みの閉じる待ちを
80 → 40 ms にし、遅延画像の待ちを画面内に限った。3 連測は **7.13 / 7.07 / 7.37 秒**（中央値 7.13 秒、
−17%）。段内訳は 遷移 0.5 / 待ち 1.2〜1.8 / 操作 2.9〜3.4 / 引き取り 0.9 秒で、押した後の待ちが
実測 750 → **500 ms** に縮んでいる。保存物は 181,340 バイト・素材 56 点で従来と同一。

#### 操作の後の静けさ待ちは、JS 側の 1 回に任せる

`INTERACT_JS` は最後に本文の静けさ（`signature()` の連続一致）を見てから返るのに、Rust 側の
`wait_for_content` がさらに同じ判定を 500 ms 払っていた。`wait_for_content` に第 5 引数
`after_interact` を足し、厚い頁では操作後の呼び出しだけ即座に抜ける（画像は引き取り段の
`reveal_lazy_content` が起こし、素材は DOM 属性から取り直すのでブラウザの完了待ちは要らない）。
あわせて、全画面の告知を閉じた後の待ちを 250 → 120 ms・Escape 後を 200 → 120 ms、
`[aria-expanded=false]` の押し込みの刻みを 70 → 50 ms に詰めた（実メニューは実測 62〜87 ms で出るので
2 回目 100 ms で捕まえられる。反応しないボタン 1 件の待ちは 140 → 100 ms）。

実測（x.com/nico_nico_info、通常モード・3 連測）: 中央値 7.13 秒 → **6.098 / 5.505 / 5.236 秒**
（中央値 5.51 秒）。`操作後の待ち` は 500 → **0 ms**、`押す` は 2.3〜3.9 → 2.0〜2.6 秒。
保存物は 181,338 バイト・素材 56 点で従来と同一、配信した魚拓に全画面の覆いは 0 件（`covers: 0`）。
回帰は note.com（`data-gy-pop` 7 件）・nicovideo（おすすめ 5 枚 254×253・ポスター 360×270）。
#### 待ちの刻みは詰められる。回数と下限は、詰めると品質が落ちる

待ちの総時間は「1 回の刻み × 静けさが何回続けば抜けるか」の積で決まる。退出条件（連続一致の回数）と
下限（`RICH_FLOOR_MS` など）は取りこぼしに直結するので触らず、**刻みだけ**を 1 割〜3 割詰めた。

- `REVEAL_LAZY_JS`: 段内の待ち 45 → 35 ms、`scrollTo(0,0)` 後 150 → 80 ms、固定行の静止待ち 120 → 100 ms。
- `dismissCovers`: 覆いを閉じた後の待ちと Escape 後の待ちを 120 → 80 ms（2 箇所）。
- 開閉メニューの押し込み（`pops`）: 打ち切りを `popMisses >= 3` → `>= 2`、反応しない 1 件に払う回数 5 → 3。
- 操作後の静けさ（`settle`）: 刻み 100 → 80 ms。

刻みを縮めるのと引き換えに**走査の幅**は縮めない。`REVEAL_LAZY_JS` の送り幅を `view * 1.0` から 1.6 倍にすると、
1440×900 の視口に対して 540 px の未表示帯が残り、そこにある遅延画像が発火しない（絵が欠ける）。

| 段 | 変更前 | 変更後 |
| --- | --- | --- |
| `pops` | 853 ms | **216〜226 ms** |
| `late`（遅延画像の起こし） | 518 ms | **1〜3 ms** |
| `settle` | 387 ms | **240〜242 ms** |
| `待ち`（描画段） | 993〜2,396 ms | **823〜863 ms** |
| 取得合計（ウォーム・6 本の中央値） | 6.09 秒 | **4.17 秒**（最良 3.66 秒） |

保存物は 191,703 バイト・素材 21 点、`status` のリンクは旧 6 件 → 新 9 件とむしろ増えており、品質は落ちていない。
回帰は note.com（`data-gy-pop` 11 件）・nicovideo（おすすめ 5 枚 254×253・ポスター 360×270）・
x.com の固定下部バー `[330,766,598,134]` がすべて従来一致。

#### Chrome と頁は、次の取得まで温存する

起動の段は「Chrome を起こす」だけでなく、CDP の往復（browser context の作成・target の作成・
attach・`Page.enable`・`navigate`）も払っている。プロセスだけを温めても往復は毎回なので、
`begin` の内訳を測ったら 入れ物 7 ms / 頁 122 ms / 接続 20 ms / 待ち受け 88 ms / 遷移 285 ms
（計 522 ms）のうち約 240 ms が往復だった。そこで頁（browser context）ごと次回へ持ち回る。

`cdp::Engine` と `Warm` が `Page { context, session, origin }` を持ち、`begin` の先頭で
前回の頁があれば `reuse` する。隔離は捨てずに消して保つ: `Storage.clearDataForOrigin`
（`storageTypes: "all"`）と `Network.clearBrowserCookies` を各 1 往復（数 ms）払ってから
`navigate` する。使い回しに失敗したら `Target.disposeBrowserContext` して新規作成へ落ちる。
`Page` のイベントは購読していない（使うのは `Page.navigate` だけ）ので `Page.enable` は落とした。
温存は `WARM_IDLE_TTL` 90 秒・`WARM_MAX_USES` 40 回で畳み、常駐の番人が 15 秒ごとに期限切れを片付ける。

| 段 | 頁使い回しあり | 従来（毎回作り直し） |
| --- | --- | --- |
| `起動` | **252〜259 ms** | 443〜522 ms |
| 内訳（ログ） | `前の頁を使い回しました（消去 0ms / 遷移 252ms / 合計 252ms）` | `入れ物 7ms / 頁 122ms / 接続 20ms / 待ち受け 88ms / 遷移 285ms` |

実測（x.com/nico_nico_info、通常モード・7 本）: 5.55 / 6.20 / 7.18 / 7.27 / 7.87 / 9.31 / 11.92 秒
（中央値 **7.27 秒**）。頁使い回しは `起動` の段だけを変え、`待ち`/`操作`/`引き取り` には触らない。
残る揺れは X 側（遷移 0〜2.1 秒・`pops` 345〜2098 ms・`settle` 330〜1826 ms）で、
固定費として残っているのは `HTML取得` 372〜488 ms と素材 796〜2545 ms。

回帰は note.com（`data-gy-pop` 7 件）・nicovideo（おすすめ 5 枚 254×253・ポスター 360×270）・
x.com（下部バーの配信時 pin が `[337,766,598,134]`）で、いずれも従来と一致した。

#### 描く页は、素の HTML を待たずに読み始める

頁を使い回しても `起動` は 252〜259 ms 残る。中身は前の頁を消して（`Storage.clearDataForOrigin`）から
`Page.navigate` して描画が始まるまでの往復で、これは要求が来る前には払えない……はずだが、
**描く必要があると分かっているホスト**なら先に払える。素の HTML の取得（実測 372〜488 ms）と
並行に、Chrome の用意と `navigate` まで進めておく。

判定はホスト単位の学習で持つ。`service::render_document` が「描く」と決めた直後に
`cdp::note_render_host(url)` を呼び、`static RENDER_HOSTS`（`Mutex<HashSet<String>>`）へ
ホストを記録する（初回だけログ `このホストは描画が要ると覚えました`）。次の取得では
`cdp::prefetch` が温存中の Chrome を掴み、`open_early` で頁の作成と `navigate` まで済ませて
`Primed`（`Warm` ＋ 前の URL）として持ち回る。素の HTML が返る前に用意ができていれば
`Prefetch::claim` がその頁をそのまま渡し、`Engine::begin` の往復を丸ごと省く
（ログ `素の HTML を待たずに頁を読み始めました` / `先に読み始めていた頁をそのまま引き取りました`）。
間に合わなければ従来どおり `open_engine` へ落ちるだけで、間違っても二重に読みには行かない。

全ホストで先読みしないのは、描画しない頁だと素の HTML を取った後に同じ URL をもう一度
読みに行くことになるため。**前回描いたホストだけ**に限る。

| 段 | 早期 navigate あり | 頁使い回しのみ |
| --- | --- | --- |
| `起動` | **0 ms** | 252〜259 ms |
| 描画段（引き取りまで） | 4,906〜5,265 ms | 5,194〜7,096 ms |

実測（x.com/nico_nico_info、通常モード・温まってからの 5 本）: 5.608 / 5.927 / 6.091 / 6.573 / 6.762 秒
（中央値 **6.09 秒**、頁使い回しのみの中央値 7.27 秒から約 16% 短縮）。1 本目だけはホストを
まだ学習していないのでコールド（10.27 秒）。回帰は note.com（`data-gy-pop` 11 件）・
nicovideo（おすすめ 5 枚 254×253・ポスター 360×270）・x.com（下部バー `[330,766,598,134]`）で一致。

#### 5 秒で返したいときは、速さ優先モード（`mode=quick`）

保存の形は `snapshot` と同じで、描き方だけを詰める（サイト名では分岐しない）。
`service::create_archive` が `cdp::with_fast(quick, …)` で要求スコープのフラグを立て、
`spawn_blocking` へは引数で渡す（`task_local` は別スレッドへ引き継がれない）。頁側の JS へは
`window.__gyFast = true` を evaluate して伝え、`INTERACT_JS` は `const FAST = !!window.__gyFast;`
で分岐する（同じ判断を二重に持たない）。

| 段 | 通常 | quick |
| --- | --- | --- |
| 引き取り前の頁貫通（`reveal_lazy_content`） | 実測 2,025 ms | 0（画面外の遅延画像は入らない） |
| 開閉メニューの押し込み（pops） | 実測 2,633 ms | 0（メニューの中身は入らない） |
| 操作の段（`interact_and_settle`） | 実測 3,797 ms | 0（「もっと見る」等を押さない） |
| サムネイルの `.L` 拡大試行 | 実測 771 ms | 0（小さい版のまま） |
| 描画段の床（`MIN_WAIT_MS` / `FAST_FLOOR_MS`） | 6,000 ms | 400 ms |
| 描画段の上限（`MAX_QUIET_WAIT_MS` / `FAST_CAP_MS`） | 30,000 ms | 1,200 ms |
| 押した後の静けさ待ち（`INTERACT_JS`） | 8,000 ms | 1,200 ms |
| 固定ヘッダーの静止待ち（`INTERACT_JS`） | 2,500 ms | 400 ms |
| 押した直後の床（`INTERACT_FLOOR_MS` / `FAST_INTERACT_FLOOR_MS`） | 3,000 ms | 400 ms |

あわせて、殻と判定したときの追い描画（`render::DEEP_BUDGET_MS`）も切る。1.2 秒で切ると
殻と誤判定して 20 秒級の描き直しが走るため。保存の形は `snapshot` と同じで、`mode` に
`quick` を渡すだけ。

実測（x.com/nico_nico_info）: 47.5 秒 → 28.6 秒（操作段の二重スクロールと全走査を削った）
→ 16.7 秒（`pops` を MutationObserver 化）→ **10.87 秒**（quick 第 1 版）→ 6.22 秒（素材の並列度）
→ **5.2 秒**（並列度 24）。4 回の実測で 4.66〜5.83 秒。
（品質を捨てない通常モードも別系統で 16.7 → 13.9〜15.5 → 9.81 → 8.58 → **中央値 7.13 秒**まで縮んでいる。）

**5.0 秒ちょうどにはならない。** 遷移（x.com の TTFB）が約 1.7 秒、保存（素材 50 点の取得と
書き込み）が約 2.4 秒で、これは quick でも払う固定費。待ちと操作を 0 にしても 4.1 秒が下限。

#### 素材を取りに行く並列度は、環境変数で上げる

`service::RESOURCE_CONCURRENCY`（既定 8）は `WEBFOSSIL_RESOURCE_CONCURRENCY` で上書きでき、
`1..=32` に丸められる（`src/fetch.rs` の `MAX_RESOURCE = 8 MiB` / `MAX_RESOURCES = 512` は不変）。
実測（quick、x.com）: 8 で 6.22 秒、**24 で 5.2 秒**（4.66〜5.83 秒）、32 で 5.91 秒＝上流の
同時接続で頭打ちになるので 24 を常用にした。常設は
`~/.config/systemd/user/webfossil8099.service` の
`Environment=WEBFOSSIL_RESOURCE_CONCURRENCY=24`。通常モードの回帰は note.com 32.1 秒・
nicovideo 11.5 秒（素材 280 / 152 点）で、内容は並列度 8 のときと同一。

#### 素材は描画の裏で先に取り、本体の波で使い回す

通常モード（snapshot）は素の HTML に素材の URL が既に載っていることが多い。そこで描画（Chrome）を
走らせている間に `service::prefetch_resources` を `tokio::spawn` で回し、
`PREFETCH_RESOURCES = 128` 本・`PREFETCH_BYTES = 24 MiB` まで先に取っておく。描画後に確定する
素材一覧は `fetch_all_cached` が URL で突き合わせ、先取り分は再取得せずそのまま使い、足りない分だけを
並列取得する（`src/service.rs`）。あわせて `src/fetch.rs` の `fn once` が Content-Length を先に
見て、上限（8 MiB）を超える素材は本文を読まずに打ち切る（8 MiB 超の動画を丸ごと転送して捨てていた）。

実測（x.com `https://x.com/nico_nico_info`、通常モード、3 連測）:

| 指標 | 先取り前 | 先取り後 |
| --- | --- | --- |
| 素材段 | 901〜2124ms | **143〜213ms**（先取り 22 本＋本体の波 59〜103ms） |
| 全体 | 6.594 / 5.624 / 4.391 秒 | 6.887 / **4.230** / 3.534 秒（1 本目は Chrome のコールド） |
| resources / size | 52〜53 / 176,837B | 52 / 176,837B（同一） |

保存頁の `/r/` の種数・画像の欠けは前後で変化なし（旧魚拓と突き合わせて確認）。

#### プレイヤーが描くサムネイルは、取得のうちに静止画として写し取る

埋め込みプレイヤーが `iframe` で描くサムネイルは、`iframe` を落とす保存方針では絵が残らない
（ニコニコ動画のトップ頁で、ヒーロー左が黒箱になっていた）。`cdp::take_dom` は DOM を引き取る
直前に `freeze_thumbnails` を呼び、`data-thumbnail-url` / `data-thumbnail` / `data-thumb` /
`data-poster` / `data-preview-image` / `video[poster]` の URL から
`<img style="position:absolute;…;object-fit:cover">` を作って親要素に重ねる。
実測: 保存頁の `/r/` 参照は 18 → 19 種、1440×900 で 632×356 の矩形に表示され、
プレイヤー側の「コンテンツの取得に失敗しました」の箱は上に重なる。
見えている絵（80×45 以上）が既にある要素は触らない。

#### サムネイルの拡大版は、読み込みを試してから採る

`data-thumbnail-url` は 130×100 の小さい版を指すことが多く、そのまま 632×356 に引き伸ばすと
ぼやける。拡大版の URL はサイトごとに慣習が違う（ニコニコ動画は末尾に `.L` を足すと
360×270 になる）ので、サイト名で分岐せず、`betterSrc` が `new Image()` で拡大候補を試し、
`onload` したときだけ大きい方を、`onerror` と 3 秒のタイムアウトでは元の URL を採る。
実測: 取得頁のポスターは `naturalWidth` 130 → 360（線形 2.77 倍）。

#### 押してよいボタンと、押さないボタン

「もっと見る」系を片端から押すと、ログイン画面や別の頁へ飛ぶ操作子まで踏む。クリックは
`cdp::INTERACT_JS` の `lookExpand` で次の順に絞る。

- 語: `cdp::EXPAND_WORDS`（もっと見る／続きを読む／その他の回答 など 10 語）を含み、24 文字以内。
- 除外語: `cdp::EXPAND_DENY_WORDS`（ログイン／会員登録／新規登録／認証／パスワード など 12 語）。
  この語を含む操作子しか無い頁は `needs_interaction` も false になり、操作のための Chrome を起こさない。
- 押さない入れ物: `a[href]` の内側、`form`・`nav`・`header`・`footer`・`[role=navigation]` の内側、
  `href`/`formaction` 持ち、`type=submit`、`onclick` に `location`・`href`・`.open(` を含むもの。
- クリック後: `location.href` が変わっていたら `history.back()` で戻し、その回で打ち切る
  （取得ログの `expandNav` が戻した回数）。

実測（`INTERACT_JS` をそのまま手元の頁で走らせた）: 「続きを読む」「返信をすべて」の 2 個だけ押され
（`expand:2`）、「ログインして続きを読む」は 0 回、`location.href` を書き換える「その他の回答」と
`a[href]`・`form` の中のボタンは押されず、URL も変わらなかった（`expandNav:0`）。
知恵袋の再取得も `expand:2` / `expandNav:0` で従来どおり。

#### 「取得中です。」の置き場所は、埋まるまで待ってから引き取る

アットウィキの「更新履歴」のように、HTML には入れ物だけを置いて一覧を JS が後から
AJAX で差し込むサイトがある。素の HTML をそのまま採ると、魚拓には
`<div class="atwiki_plugin_recent" style="height:5000px;">取得中です。</div>` だけが残り、
閲覧側は script を止めてあるので永久に空のまま（しかも 5000px の空白）になる。

- 起こす条件: `cdp::has_pending_hint`（`cdp::PENDING_WORDS` = 取得中／読み込み中／読込中／ロード中）が
  DOM に含まれていたら `needs_interaction` は真。
- 引き取り前の待ち: `cdp::PENDING_WAIT_MS`（8000ms）まで 400ms ごとに `cdp::PENDING_PROBE_JS`
  （`body.innerText` の該当語を数える）を撃ち、0 件になったら抜ける。
- 採否: `service::prefer` は、置き場所が残っている側を落とす。操作後の DOM は画像が 1 枚
  減っただけで負ける（従来は埋まった `img` 数が最優先）ため、これが無いと「取得中です。」側が勝ち得る。

実測（`https://w.atwiki.jp/cookie_kaisetu/`）: 取得 25.4 秒、保存 HTML は 70,888 → 98,235B、
「取得中」0 件、更新履歴の項目 100 件、`.atwiki_plugin_recent` の `style` 属性は消え高さ 3,404px
（従来は 5,000px の空白）、1440×900 で右側に日付（2026-11-16 ほか）と頁名のリンクが並ぶ。
**保存済みの魚拓は placeholder のままなので、直すには取り直しが要る。**

#### 半透明の全画面告知は、取得のうちに閉じる

アットウィキの「新機能が実装されました。」のように、初訪問者向けの告知が
`<div style="position: fixed; inset: 0px; background: rgba(0, 0, 0, 0.5); z-index: 9998;">`
で画面全体を覆うサイトがある。素直に採ると魚拓は毎回グレーアウトして読めない
（旧魚拓 `DgVIsCFJxWdal0d9VezwhA` と `oynYMtku0A48XZMzbB26yQ` はこの状態で保存されていた）。

- 起こす条件: `cdp::has_cover_layer` が inline style の中に `position: fixed` と半透明の黒
  (`rgba(0, 0, 0, 0.4)` など) の共起を見つけ、その `z-index` が 1000 以上なら `needs_interaction` は真
  （＝操作つきキャプチャへ回す）。不透明な `rgb(255, 255, 255)` の帯は対象外。
- 閉じ方: `INTERACT_JS` の `dismissCovers()`。`position: fixed|absolute`・`z-index: 10` 以上・
  幅が画面の 70% 以上・高さが 50% 以上・背景 alpha が 0.1〜0.95 の要素を覆いとし、
  内側の閉じる操作子（class/aria-label が `close`・`dismiss`・`閉じ`・`×` 系、または右上 60px に入る小片。
  `ログイン`・`会員登録` は対象外）をクリック → 無ければ `cursor: pointer` の覆い自体をクリック →
  それでも残れば Escape。400ms 待って消えたか見直し、最大 3 ラウンド。押した印 `data-gy-closing` は
  引き取る前に全部外す。本文を畳む処理（後述）とは別系統。
- 遅れて出る同意ダイアログ用に、取得の最後でもう一度呼ぶ（ログの `dismissed` はその合計）。

押した結果として出る覆いもある。X（`https://x.com/nico_nico_info`）は操作段が `[aria-expanded=false]`
のリポストボタンを押すと、`z-index: 50` の全画面層（`background: rgba(0, 0, 0, 0.2)`＋
`backdrop-filter: blur(4px)`）とログイン誘導のダイアログを出す。以前は閾値が `z-index: 100` 以上だったため
この層を覆いと見なさず、取得後の魚拓は**画面全体がぼやけ、クリックも吸われる**状態で保存されていた。
面積（幅 70%・高さ 50%）と背景 alpha の条件が残るので、`z-index` の下限を 10 まで下げても固定ヘッダーの
細い帯は引き続き対象外になる。

実測（X）: 修正後はログの `dismissed` が 0→1、保存 HTML の `bg-overlay-normal` が 1→0 件、
1440×900 の実測で `[role=dialog]` 0 件・全画面の `backdrop-filter` 0 件、`elementFromPoint` は記事内の要素を返す
（＝クリックが通る）。残る `backdrop-filter` は X 自身の小さな sticky 帯と丸ボタンだけで、live と同じ。
取得時間は 47.5→49.8 秒（誤差の範囲）。**ぼやけた魚拓は取り直しが要る。**

実測（`https://w.atwiki.jp/cookie_kaisetu/`）: 再取得した `ivXYKgz-DPWWk4R65rx3cQ` は
`新機能が実装されました`・`z-index: 9998`・`rgba(0, 0, 0, 0.5)` がいずれも 0 件、1440×900 で
半透明の覆い 0 件、更新履歴 52 件がそのまま読める。**グレーアウトした魚拓は取り直しが要る。**

#### 遅れて出る告知は、引き取る直前にもう一度閉じる

Google マップの「ログインして Google マップを最大限に活用しましょう」のように、
描画が進んでから `[role=dialog]` が現れるサイトがある。操作段の `dismissCovers()` は
描画の途中で走るので、これを取りこぼす。

- 走らせ方: 覆いの有無によらず、引き取りの2段目で必ず `cdp::dismiss_late`
  （`cdp::LATE_DISMISS_JS`）を撃つ（実測 0〜100ms）。
- 閉じ方: 文言が `表示しない`・`二度と表示しない`・`あとで`・`後で`・`スキップ`・`閉じる`・
  `わかった`・`ok`・`not now`・`no thanks` に**完全一致**する可視の小片（6×6〜320×120 px）を押す。
  押せなければ、`ログイン`・`cookie`・`通知`・`アプリ` などを含まず本文 200 字以内の
  `[role=dialog]`／`[aria-modal=true]` のうち、祖先 8 段以内で画面の 70%×50% 以上を占める
  最上位の箱を `display: none` にする。最大 2 ラウンド。
- 操作段の覆い閉じ（前述）とは別系統なので、操作段が走らない描画経路（`dump_dom`）でも効く。

実測（Google マップ・当別駅）: ログ `遅れて出た告知を閉じました: {"closed":1,"left":1}`、
保存 HTML の `[role=dialog]` 3 個のうち表示されているものは 0（残る 1 つは 284×55 の
「公共交通機関」パネルで、ダイアログではない）。1440×900 でログイン勧誘の灰帯は出ない。

#### 読み込み中の覆いは、取得でも配信でも外す

読み込み中に全面を覆う不透明な覆い（fixed・画面の9割以上・z-index高）は、元サイトのJSが読み込み後に取り除く前提だが、魚拓ではJSが止められており残り続ける。既存の覆い閉じは半透明の告知しか拾わないため、不透明な覆いは青い画面として残った。

- 取得側: `cdp::LOADER_JS`＋`dismiss_loader_overlay`が、引き取りの直前（遅れて出る告知を閉じた後）に、fixed・画面9割以上・z-index≥100・文字40字以下・操作子なし、の条件で要素そのものを外す。
- 配信側: `viewer.rs`の`dismissLoaders()`が同じ条件で`display:none`にする。描画せず保存された頁と旧魚拓にも効く。

実測（entry.uuum.jp）: 修正前の魚拓は全面が青（`.loading`が残存）。修正後は旧魚拓・取り直した魚拓（`Bqow197Z0LEHjQsI6cRVCg`）どちらも本文が見える。この頁は描画なしで保存されるため効くのは配信側。

#### 自前シェルの body 規則は外枠ページにだけ当てる

魚拓と外枠ページ（トップ・一覧・魚拓表示の枠）は同じ `/style.css` を読むため、土台の `body{...}` 規則が魚拓ページの `body.g-body` にも当たっていた。元サイトが body 背景を透過にしていると、透け先が自前シェルの暗色（`--bg:#12110f`、rgb(18,17,15)）になる。

- 修正: 土台規則を `body.g-app` に絞り、`layout()` の body に `class='g-app'` を付ける（`src/templates.rs`）。魚拓側の `body.g-body` には当たらない。

実測（entry.uuum.jp）: 淡青の透過セクション（`rgba(1,150,217,0.05)`）の黒文字が暗背景で読めなかった。ブラウザ内探針 `/tmp/gyw/probe_bgsrc.js` で犯人の規則（セレクタ `body` / 画像 `/style.css`）を特定し、修正後は魚拓の body 背景が `rgb(18,17,15)` → `rgba(0,0,0,0)`（透過）に戻り、ライブと同じ見た目になった（スクロール1800で目視確認）。

#### 大きな埋め込み枠は、写し取った静止画で残す

大きな埋め込み枠（動画背景など）は消毒で落ちるため、保存物には器だけが残り、ヒーロー背景などが灰色に抜けていた。配信側では元に戻せないので、取得側でその見た目を写し取る。

- 取得側（`src/cdp.rs` の `freeze_iframe_frames`、引き取りの「絵」の直後）: 画面の8%以上の面積を持つ大きな枠（最大4件）を1画面分スクロールして `Page.captureScreenshot`（jpeg）で写し取り、枠を同じ位置・大きさの静止画（`data:` URL）に置き換える。失敗した枠は飛ばし、全体は失敗させない。小さい枠（広告など）は触らない。
- 実測（entry.uuum.jp）: 取り直した魚拓 `8FsujZ3uQup1eBUe1GIt9g` で「埋め込み枠を 1 件写し取りました」（引き取りの内訳「枠 436ms」）、上部スクショでヒーロー背景が灰色ではなく動画の1フレーム（暗い画面）に戻った。動画そのものは動かない静止画になる。
- 既存の魚拓には効かないため、直すには取り直しが要る。
- 写し取った静止画（jpeg の data URL）は配信側の焼き付け地図ブリッジ（`src/viewer.rs` の `__gyMap`）の候補になりやすく「静止画の地図です」と誤認されていた。目印 `data-gy-frame` を消毒で残し（`src/sanitize.rs` の KEPT_DATA_ATTRIBUTES）、配信側は目印付きと jpeg の写し取りを地図候補から外す（焼き付けた地図は webp で出す）。目印が剥がれた旧保存物も jpeg 除外で取り直しなしに直る。実測: 既存魚拓 `8FsujZ3uQup1eBUe1GIt9g` で地図ホスト 0 件・ヒントなし、Google マップ魚拓では地図ホスト 1 件のまま（回帰なし）。

#### 上辺・右辺に張り付く固定要素も、画面へ貼り直す

- 頁ラッパー `.g-page` の `transform:translateZ(0)` は包含ブロックを作る（自前CSS。サイトの固定ヘッダーが魚拓の外枠に重なるのを防ぐ意図）。内側の `position:fixed` は画面でなく頁を基準に解釈され、文書と一緒に流れる。
- 従来の配信側補正は inline の bottom px を持つ下部バーだけが対象で、CSS の `top:0` / `right:0` の常駐ボタン（entry.uuum.jp の右上 ENTRY チップ等）はスクロールすると画面外へ消えていた。
- 修正（`src/viewer.rs` の `__gyFixed`）: 包含ブロックが頁ラッパー自身のとき、computed の top/bottom の小さい方を錨として読み込み時の画面上の位置へ貼り直し続ける。横方向も right 錨を同様に扱う。Chrome は fixed の inset を使用値で返す（top:0 だけでも bottom が大きな px になる）ため、`auto` の有無ではなく大小で錨を決める。
- 実測: entry.uuum.jp の魚拓で ENTRY の矩形が scroll 3600 のとき [1312,-3516,120,100]（画面外）→ [1312,84,120,100]（読み込み時と同じ位置に常駐）。x.com の下部バーは [345,766,598,134] が scroll 0 / 600 / 末尾で不変（回帰なし）。
- 既知の制限: ZIP 持ち出し束にはビューアブリッジが入らないため、この補正も ZIP 側では効かない。

#### FAQ のような開閉部も、配信時に開閉できるようにする

- 開閉部（アコーディオン）は、元頁の JS が止まると死ぬ。保存物の中には質問部と回答部（`display:none`）が揃っているのに、押しても何も起きないものだった。
- 配信側ブリッジ（`src/viewer.rs` の `__gyAcd`）: クリックを捕まえ、対象から3階層上まで「カーソル pointer の見出し（または button / summary / role=button / aria-expanded）＋直後の兄弟が隠れていて本文がある要素」を探す。開閉は元の slideToggle 相当の高さアニメーション（250ms）で、閉じている最中だけ `data-gy-acd` 印で見分ける（見えたままの他要素を回答部と誤認しない）。リンクやフォームの上では何もしない。回答部の内容は保存物の中にあるため、取得側の変更は要らない。
- 実測（entry.uuum.jp の魚拓）: FAQ の質問を押すと回答部がライブと同じ 135px で開き、もう一度押すと閉じる。スクロール出現アニメーションは、取得時に最終状態で凍結される（画面内の透明滞留 0 件をライブと比較して確認）。
- 既知の制限: ZIP 持ち出し束にはビューアブリッジが入らないため、この開閉補正も ZIP 側では効かない。
#### 全画面ヒーローの下に次節を逃がす（座らせる）

ヒーロー背景の器（動画背景コンテナ等）が保存時に落ちると、フロー確保が消えて直後の節が absolute ヒーローの上に重なる。また JS スライダー（bxSlider 等）は描画しないと高さ 0 に潰れる。

- 取得側: `render::has_js_slider`（bxslider / swiper / slick- / owl-carousel / splide / flickity / glide）が素 HTML にある頁を `auto` でも描画対象にする（`service.rs` の `want_render`）。
- 配信側: `viewer.rs` の `seatHeroes()` が「画面の85%幅以上・高さ60〜120%・上端張り付き・底が画面6割以深」の absolute/fixed に食い込む次の in-flow 節の前に、ヒーロー分の高さの空白（`data-gy-hero-seat`）を入れる。座らせた節には `data-gy-hero-seated` 印を付け二度触らず、自分の空白を次の節と誤認しない。`boot` は MutationObserver からも呼ばれるため、変異が再実行を呼ぶループを印＋実行回数上限（24回）で止める。

実測（entry.uuum.jp）: 描画で取り直した魚拓 `eItSP9SKpArvDhESWXXHdw` で spacer は1個（813px）、次節の上端は 892px（ヒーロー底 813px＋自前バー 79px）と一致し、タイトルと次節の重なりが消えた。ヒーロー背景の YouTube iframe は自己完結を壊すため復元せず、背景は黒いまま。

追記（2026-12-22）: 「ヒーロー」と誤認されうる対象に、同意管理の全面ラッパ（例: Osano の `.osano-cm-window`）がある。本体は透明で、実際に描かれるのは下部の帯だけ（被覆率の実測約15%）なのに、全面 absolute というだけで座らせると本文の前に画面一杯の空白が入る（実測: Flickr Explore の魚拓 `XiDjw5koRfx7ya7NyhsaJg` で本文の上端が 958px まで押し下げられ、初回表示が真っ白になった）。`seatHeroes()` に判定を追加し、本体に背景（色・画像）が無く、メディア要素でもなく、子孫のうち実際に描かれる要素（display:none / visibility:hidden / opacity:0 を除く）の被覆率が 35% 未満の候補はヒーローとして扱わない。修正後は同魚拓で本文の上端が 58px（自前バーの直下）に戻り、画像 100/100 loaded のまま。動画・画像を子孫に持つ本物のヒーローは被覆率がほぼ 100% になるため、従来の座らせはそのまま効く。

追記（2026-12-22、エージェント向けメタ）: 魚拓ページの外枠（`service.rs` の `render_prefix`）に機械可読メタを追加した。原本の meta description があれば `<meta name="description">` を付け、JSON-LD（schema.org WebPage: name / url / isBasedOn=元URL / dateCreated=保存日時UTC / inLanguage）を埋める。外枠は配信時に `refresh_page_chrome` で組み直されるため、既存の魚拓にも再取得なしで反映される。

#### 画面に描かれた絵は、引き取る前に画像として写し取る

Google マップの地図は `<canvas>` に描かれている。sanitize は `<canvas>` を落とす（後述の表）ので、
そのまま保存すると地図が真っ白になる。

- 写し方: `cdp::freeze_canvases`（`cdp::CANVAS_JS`）が、`offsetWidth > 400` かつ
  `offsetHeight > 300` の canvas を `toDataURL("image/webp", 0.85)` で焼き、
  `<img data-gy-canvas="1">` を canvas と同じ位置に置く。250,000 字を超えるときは
  長辺 1600px に縮小して焼き直す（`sanitize::MAX_INLINE` = 256KiB に収める）。3 秒で打ち切り。
- 幅 0 の罠: canvas を包む transform 層は、canvas が消えると中身を失って幅 0 に潰れる
  （実測: Google マップの `DIV.VnO4Ib` は 0×0）。そこへ置くと頁の
  `.g-page img { max-width: 100% }` で幅 0 になり、`loading="lazy"` のままデコードされず
  `naturalWidth` 0 の白紙になる。そこで**実測で大きさを持つ祖先**（幅が canvas の 50%・
  高さが 30% 以上）まで上げ、位置をその箱の `getBoundingClientRect` から測り直し、
  幅・高さ・`min-width`・`max-width: none` を `!important` で固定し、`loading="eager"` にする。
  はみ出しは live と同じく祖先の `overflow: hidden` が切る。
- 広い窓で右・下が黒く抜ける罠: 焼き付けた絵の置き場所が実名サイズの固定幅の箱だと、
  窓を広げたときに右と下が親の背景（黒）で抜ける（実測: 1920 幅で右 65px・下 23px）。
  そこで画面の半分超を占める大きな canvas は、置き場所を親の箱まで上げて `width/height: 100%`
  ＋ `object-fit: cover` で箱いっぱいに広げ、canvas との交差が箱の 6 割未満の小物は従来どおり
  ピクセル位置に置く。実測（当別駅 `rQ3JQ3I5RJc67cyaTcli_A`・1920×1080）:
  `rect [0,79,1905,1016]` が親の箱と一致し `object-fit: cover`、右端・下端まで地図が届く。
- 保存されるのは data URI なので、素材として外部に出ない（CSP は `img-src 'self' data:`）。
- 掃除屋の罠: `sanitize::handle_img` の inline `data:` 分岐は属性を掃除するため、焼き付けた
  img の inline style（位置・大きさ・`object-fit`）と `loading="eager"` が消えていた
  （実測: 祖先の 0 幅に引きずられて `rect` 0、`naturalWidth` 0 の白紙）。今は属性を掃除する前に
  `style` を退避し、掃除後に書き戻してから `loading="eager"` / `decoding="sync"` を強制する。
  回帰は `tests/unit.rs` の `a_canvas_baked_into_a_data_image_keeps_its_place_and_size`。

実測（Google マップ・当別駅 `jmwqPNCyweHnkwqse7Iy1Q`）: ログ `画面に描かれた絵を 1 枚写し取りました`、
保存 HTML に `data:image/webp` 1 枚（`loading="eager"` と inline style が残る）、ビューア実測は
`complete: true / naturalWidth: 1360 / rect [0,79,1425,836]` で地図枠 `DIV.D21QYe` 1425×836 を
覆い、1440×900 で道路・駅名・ピンが読める（このとき全体の高さは live と同じ 836px 級に戻っている）。
**canvas のまま保存された魚拓、および inline style を掃除されていた頃の魚拓は取り直しが要る。**


#### 焼き付けた絵は、配信時にだけ動かす

地図を画像として焼き付けると、そのままではドラッグも拡大縮小も効かない（保存物は静止画 1 枚）。
そこで配信時 `src/viewer.rs` の注入スクリプトに `window.__gyMap` を置き、取得物には手を触れずに
操作だけを橋渡しする。既に保存済みの魚拓にも効くので、取り直しは要らない。

- 対象: `img[src^="data:image/"]` のうち矩形が 400×300 以上。親を `data-gy-map="1"` の受け皿にして
  `cursor: grab` / `touch-action: none` を当て、`transform-origin: 0 0` と `transform` を
  `!important` で書く（焼き付け側の inline style が `!important` なので、こちらも `!important` でないと負ける）。
- 動かす: ホイールでカーソル中心に 1.15 倍（`preventDefault` するのは地図の上だけ）。
  等倍でドラッグを始めたときは 1.6 倍へ寄ってから掴む。`dblclick` で等倍に戻す。
  倍率の上限は 6、`s <= 1` のときは `translate(0,0)` に戻して地図を枠から出さない。
- 死んだ ± を拾う: 地図の隅に残っている拡大縮小の操作子は、押しても何も起きない。
  document の click を capture で見て、地図の矩形から ±80px 以内の `button` / `[role="button"]` / `a` のうち
  ラベルが `ズームイン|拡大|zoom in|+` なら 1.4 倍、`ズームアウト|縮小|zoom out|-` なら 1/1.4 倍して
  元のクリックは握り潰す。**サイト名では分岐しない**（ラベルと位置だけで決める）。
- 左のパネルなど地図の外の上ではホイールを横取りしない。判定は `elementFromPoint` のヒットテストで行い、
  `host.contains(el)` が成り立つときだけ動かす（先祖に `pointer-events: none` が付いた焼き付け img を
  そのまま `ev.target` で判定すると取りこぼすため）。
- 画面左下に「静止画の地図です。ホイールか ＋ − で拡大すると、ドラッグで動かせます」を 6 秒だけ出す。
  `pointer-events: none`。位置は `body` に載せてから `tip.offsetHeight` を実測して決める
  （`top = min(地図の下端, 画面の高さ) - 実高 - 12`。折り返して 2 行になると固定値では画面外へはみ出した）。
- 地図が遅れて挿入される頁にも追従するよう、`DOMContentLoaded` 即時・`load`・`MutationObserver` の 3 経路で起動する。

回帰は `src/viewer.rs` の `a_baked_map_can_be_moved_and_zoomed_after_the_capture`
（`__gyTabs` → `__gyMap` → `__gyViewer` の順序も含めて検査）。実測（当別駅 `jmwqPNCyweHnkwqse7Iy1Q`、1440×900）:
地図上のホイールで `matrix(1.15, 0, 0, 1.15, -165, -63.225)`、左パネル上のホイールでは `matrix(1, 0, 0, 1, 0, 0)` のまま
（`prevented: false`）、ヒントは `rect [12,840,372,888]` で画面内。

#### 純正の地図は、埋め込みを確かめてから頁の残り物より前面へ持ち上げる

焼き付けた静止画を配信時に動かせるようにしても、地図そのものではない（拡大しても粗く、航空写真にも切り替わらない）。
そこで配信時、保存物の中にある**地図へのリンク**から場所を読み取り、Google マップ純正の埋め込みへ差し替える。
取得物には手を触れず、配信時のスクリプトだけで行う。

- 場所の読み取り: `a[href*="google.com/maps"]` の `/maps/place/([^/?#]+)/` を `decodeURIComponent` して `q`、
  `!3d<lat>!4d<lng>` を `ll`、`@<lat>,<lng>,<n>z` を丸めて `z` に使う。名前が取れなければ `q=<lat>,<lng>`。
  組み立てる URL は `https://www.google.com/maps?q=…&ll=…&z=…&hl=ja&output=embed`。
  **サイト名では分岐しない**（保存物の中の URL の形だけで決める）。
- 枠: 焼き付け img の親を 8 段まで遡り、矩形が 320×200 以上の最初の祖先を枠にする
  （Google マップは焼き付け img の直接の親が 0×0 なので、親をそのまま使うと何も見えない）。
- 確かめてから出す: iframe を `opacity: 0` で作り、約 3 秒後に `contentWindow.length > 0` を確かめる。
  クロスオリジンでも `length` は読める（描けたとき 2、失敗 0）。0 なら iframe を撤去して静止画の pan/zoom に戻す
  （オフラインや `frame-src` を塞いだ環境でも地図が真っ白にならない）。
- **持ち上げ**: 元の頁には、地図の上に絶対配置の操作用 UI が残っている（見出し・折りたたみボタン・
  広告枠など）。iframe を枠の中に置いたままだと、その残骸が前面に居てドラッグもホイールも吸われる。
  描けたと確かめたら `function lift()` で枠ごと `document.body` の直下へ移し、
  `position: absolute` ＋ 文書座標（`rect.left + pageXOffset` / `rect.top + pageYOffset`）＋
  `z-index: 2147480000` を与える。窓の大きさが変わったら測り直す。
- **内容層も一緒に持ち上げる**: 地図の上に元から重なっている左パネル（住所・評価・タブなど）は、
  枠の中に完全に収まり面積が地図枠の 5% 以上・120×120 以上・文字 100 字以上ある層のうち、
  他の候補を内包しない最大の 1 枚だけを `function liftContent(rb)` で `body` 直下へ移し、
  `z-index: 2147480001`（地図より 1 上）を与える。地図の枠を内包する入れ物（`el.contains(box)`）と
  枠に内包される子（`box.contains(el)`）は対象外。相対位置は `data-gy-lift-off` に控え、
  窓の大きさが変わって `lift()` が再実行されたときも地図の枠に合わせ直す（従来は持ち上げ済みの印で
  skip され、内容層だけ取り残されて地図とずれた）。- CSP: `/a/{id}` の `frame-src` を `https://www.google.com` へ広げる（`src/routes.rs` の `ARCHIVE_CSP`）。
  スクリプトは従来どおり `script-src 'none'`、通信も `connect-src 'none'` のまま。
- 配信中の地図は本物なので、`data-gy-map="live"` の間は静止画用のホイール横取りを付けない。

回帰は `src/viewer.rs` の地図テスト（`function live(img, box)`・`contentWindow.length`・`function lift()`・
`z-index:2147480000`・`if (n > 0) { lift(); return; }`・`function liftContent(rb)`・`z-index:2147480001`・
`el.contains(box) || box.contains(el)`・`data-gy-lift-off` の 9 点）。
実測（Google マップ・当別駅 `Rg4ouP5JTTVIvnHEXUma6Q`、1440×900）: iframe は
`[0,79,1425,836]` に `q=当別駅&ll=43.2223284,141.5145506&z=14` で張られ、
内容層は `DIV.XltNde tTVLSc [0,79,496,836]` の 1 枚が `z-index: 2147480001` で載る。
ヒットテストは左パネル帯の 2 点が `LI`（当別駅・住所の行）、地図帯の 3 点が `IFRAME`
（持ち上げ前は `SPAN`『サイドパネルを折りたたむ』等が前面に居て 3 点が別要素）、
パネル内の可視文字に `当別駅`・`北海道石狩郡当別町錦町`・`概要`・`クチコミ`・`基本情報` がそろう。
窓内で枠を +60px / +40px 動かして resize を投げると、内容層も `[0,79]`→`[60,119]` と追従する。
ドラッグで画面の 37% が変わり、ホイールで 96% が変わる（持ち上げ前は 0%）。

#### 押すと入れ替わるタブは、取得のうちに全状態を控える

Google マップの「概要 / クチコミ / 基本情報」のように、`role="tab"` を押すと**同じ場所の中身だけ**が
差し替わる頁がある。魚拓の JS は止まっているので、そのままでは押しても何も起きない。

- 控え方: `cdp::freeze_tabs`（`cdp::TABS_JS`）が `[role="tablist"]` の束を最大 3 組見て、
  2 個目のタブを押したときに `innerHTML` の長さと子要素数が変わる**最も深い祖先**を差し替え先と決める。
  決まったら各タブを順に押して中身を全部控え、`data-gy-tabstore="g0"` の器（`display: none`）へ
  `data-gy-tabstate="0..n"` として退避し、差し替え先に `data-gy-tabhost="g0"` を付ける。
  中身が 1 組 1.2MB を超える・状態が 1 種類しかない・本文長の差が 40 字未満の組は捨てる（誤検出よけ）。
  `aria-disabled` と、`#` 以外へ飛ぶ `a[href]` は押さない。
- 再生: 配信時に `src/viewer.rs` の `window.__gyTabs` が click を capture で拾い、
  押されたタブの位置 `idx` を `[data-gy-tabstore] [data-gy-tabstate="idx"]` に写して
  `host.innerHTML` を差し替える（`src/sanitize.rs` の `KEPT_DATA_ATTRIBUTES` が 3 属性を残す）。
- 選ばれていない状態の中身も取得時に描かせてから控えるので、押した先が空にならない。

実測（Google マップ・当別駅 `jmwqPNCyweHnkwqse7Iy1Q`）: ログは `引き取りの内訳 操作込みキャプチャ:
… / タブ 1908ms / …` と `切り替わるタブの中身を 4 組控えました`。ビューア実測は
`tabs: 12 / names: [概要, クチコミ, 基本情報] ×4 組`、クチコミを実クリックすると差し替え先の
`innerText` が「当別駅 乗換地点 ID: G13 3.7」から「5 4 3 2 1 3.7 99 件のクチコミ」へ変わり、
1440×900 で評価分布・「クチコミを書く」・投稿一覧まで表示される。

#### スクロールで出入りする固定ヘッダーは、止まるまで待つ

アットウィキは下へスクロールすると `#atwiki-fixed-nav` をフェードインし、上端へ戻すとフェードアウトする。
取得は最後に `window.scrollTo(0, 0)` で先頭へ戻すが、その直後に引き取ると閉じかけの
`display: block; opacity: 0.53923;` が inline style ごと保存され、魚拓の上に半透明のヘッダー行が重なる。

- 待ち方: 先頭へ戻した直後に `chromeState()`（`header, nav, [id*=nav], [class*=nav], [class*=header]`,
  `[class*=fixed], [class*=sticky]` のうち `position` が `fixed|sticky` の要素の
  `display`・`opacity`・`transform`・`top`）を 200ms ごとに読み、2 回続けて同じなら止まったとみなす
  （上限 2500ms、ログの `chrome`）。
- 注意: この出没は信頼できる入力でしか起きない。programmatic な `el.scrollTo()` でも
  合成 `WheelEvent` でも再現せず、CDP の `Input.synthesizeScrollGesture` で再現した。

実測（同じ頁の再取得 `E7B0UYYwYJR2n53beRQk3w`）: `chrome:1000`（1.0 秒で静止）、保存 HTML の
`#atwiki-fixed-nav` は `style="display: none;"`、1440×900 で上部の二重ヘッダー行が消え
ライブと同じ並び（atwiki バー → サイト行 → 頁題）になる。

### 動画の取り出し（`--media`）

YouTube の視聴頁のように、DOM に `<video>` があっても `src` が `blob:` で、実体の URL が
HTML に載らない頁がある（`streamingData` 側も `serverAbrStreamingUrl` ＝ SABR 専用で、単純な GET では落とせない）。
そこで `--media auto`（既定）では、次の条件が揃った時だけ `yt-dlp` を 1 回起動し、
動画の実体を取り出して他の素材と同じように保存する。

- 条件: 素の HTML に `<video>`/`<audio>` があり、かつ取得済みの素材に `video/*`・`audio/*` が
  1 つも無い（`always` なら後半の条件を無視して必ず試す）。サイト名での分岐はしない。
- 呼び出し: `yt-dlp --no-warnings --no-playlist --no-progress --no-cache-dir --socket-timeout 8
  --retries 1 --max-filesize 24MiB --merge-output-format mp4 -f
  'bv*[height<=720][ext=mp4]+ba[ext=m4a]/b[ext=mp4]/b'`（`--proxy` 指定時はこれを渡す）。
  `--no-cache-dir` は取得した URL をディスクに残さないため（非開示の方針）。
- 取り出した mp4 は `blobs/` に置き `/r/{sha256}` で配信し、頁の `<video>` の `src` をそこへ差し替える
  （`media-src 'self'` の CSP のまま、外部 URL は残らない）。
- `yt-dlp`（`WEBFOSSIL_YTDLP` で明示可）や `ffmpeg` が無い環境では `--media off` と同じ扱い
  （保存は続行し、DOM に `<video>` があるだけの状態で残る）。

実測（YouTube、20.9 秒の動画）: 抽出 1.6 MB・保存頁 1.3 MB、`<video src="/r/…">` 1 個、
外部 `src="http…"` 0 個。`play()` で再生成立（`readyState=4`、`duration=20.9`）、
`/r/…` への Range 要求にも 206 で応答する。

差し込んだ `<video>` には印（`data-gyotaku-media`）を付け、外枠CSSで見えるように戻す
（サイトがプレイヤーごと `visibility:hidden` にしているため）だけでなく、位置も打ち消す。
サイトのプレイヤーは JS で `video` を絶対配置し、親の高さも JS で入れる（YouTube は
`video` に `top:-433px` をインラインで書き、`.html5-video-container` の高さは 0 のまま）。
script を止めている魚拓ではそのインライン値だけが残り、動画がプレイヤーの枠の外へ飛ぶ。
印の付いた `video` だけ `position:relative; top:0; width:100%; height:auto` に戻して枠に収める。
実測（1440x900）: `video` の矩形 `[16,146,1018,469]` がプレイヤー枠 `#player` と一致、
`elementFromPoint(500,300)` も `video` を返し（前面）、コメントは 14 件描画された。

### 動画の操作（ビューア）

魚拓の頁では元サイトのスクリプトを止めているので、プレイヤーの操作子（再生・シーク・音量）は
見えていても動かない。かといって保存物に手を入れると「魚拓は取得時の見た目を残す」という
前提が崩れる。そこで**保存物は変えず、配信するときだけ**操作の橋渡しをする。

- `viewer::inject` が `</body>` の直前に `<script nonce=… data-gy-viewer-script>` を 1 個だけ差し込む。
  頁 CSP は `script-src 'none'` を**その 1 個の nonce にだけ**開け、他のスクリプトは保存時と同じく止めたまま。
- 橋渡しは DOM の見た目から当てる。`<video>` の祖先 8 段以内で `button`/`[role=button]`/`[role=slider]` が
  2 個以上ある箱を操作子の並びとみなし、`aria-label`/`title` を正規表現で再生・ミュート・全画面・シーク・音量に振り分ける。
  サイト名での分岐はしない。
- 橋渡しが**画面上で押せる**かは `viewer.rs` の `reachable()` で判定する（矩形が 4px より大きく、
  矩形の中心の `elementFromPoint` が自分か自分の中を返す）。押せる配線が 1 つも無ければ、
  下記の剥がしを 1 回かけてからもう一度判定し、それでも駄目なら `data-gy-viewer="fallback"` にする。
  実測: YouTube の `.ytp-large-play-button` は `display:block` でも矩形 0×0（親が `opacity:0`）で、
  `elementFromPoint` は別の要素を返した。
- ブラウザ標準の操作子（`controls`）は**どの経路でも出さない**。控えめに付けるとサイト純正の
  操作バーと 2 本重なり、「操作バーが二重」になる（実際にそう指摘された）。CSS でも
  `video[data-gyotaku-media]::-webkit-media-controls{display:none!important}` を無条件に当てる。
  取得側（`sanitize::attach_media_seed`）も `controls` を書かない。配信側はさらに、判定の前に
  頁の全 `video` から `controls` 属性を外す（古い保存物にも効く）。
  代わりに fallback では `video` 自体のクリックで再生・停止できるようにしてある。
- 概要欄は、ボタンの祖先 6 段以内で `overflow != visible` かつ `scrollHeight > clientHeight` の箱を開く。

- 配線が押せない頁では、サイト側の死んだ操作子が `video` の上に残ってクリックを吸う。
  配信時に `video` の上を 30 点（格子 15 点＋下端の操作バー帯 15 点）走査し、当たった要素を
  `pointer-events:none` にして剥がす（印は `data-gy-unblock`、`video` 自身と祖先・子孫は除く）。
  実測: 剥がす前は `elementFromPoint` が `.ytp-play-button` を返しクリックが届かなかった点が、
  剥がした後は `video` を返すようになった（1 頁あたり 7〜10 要素）。
- サイト側の操作子はポインタが動くと `opacity:1` で復活し、また `video` を覆う。
  そこで `pointermove` のたびに（200ms 間引きで）剥がし直す。これが無いと、マウスを動かした
  瞬間に元の透明な操作子が前面へ戻り、再生ボタンのクリックを奪う。
- 標準の操作バーを出さないので、自前のクリック切り替えと二重になることはない。
  fallback でも `video` のクリックで再生・停止する。
- **バーや進捗線を自前で描かない。** 純正の操作バーの上に線を足すと、同じ帯に 2 本並んで
  「二重」に見える（実際にそう指摘された）。見た目は一切足さず、動かすのはサイト純正の要素だけ。
  進捗は、シーク要素の子孫で `style` に `scaleX(…)` を持つもののうち、値が再生位置の比率と
  一致するものを選び、その数値だけを書き換える（`viewer.rs` の `progressFill(box, p)`）。
  幅が最大の要素を選ぶと読み込み済みバー（`.ytp-load-progress`）を掴んでしまい、
  書き換えても見えている再生済みの帯は動かない。一致するものが無ければ何もしない。
  実測（1440x900）: `scaleX` 0.069 → 2.3 秒後に 0.107（期待 0.109）で追従。
- **音量スライダーは純正のパネルを開くだけ。** YouTube の音量パネル（`.ytp-volume-panel`）は
  元サイトの JS がホバーで幅 0 → 40px に開く作りなので、JS を止めた魚拓では幅 0 のまま
  クリップされて触れない。外枠 CSS に `[data-gy-vol]{width:40px!important}` を 1 行だけ足し、
  開くぶんを肩代わりする（自前のスライダーは描かない）。配線は `drag()` で `video.volume` を
  変え、純正のハンドル（`.ytp-volume-slider-handle`）の `left` も同じ比率へ動かす。
  実測（1440x900、trusted マウス）: 音量 1 → 0.3、ハンドル `left` 40px → 12px。
- 進捗バーのクリックでシークする（`drag()` で `currentTime` を設定）。実測: (500,557) を押して
  10.79 秒（期待 (500-28)/914×20.9 = 10.79）。一時停止したままシークすると `timeupdate` が来ず
  帯が古い位置に残るので、`seeked` でも `paint()` を呼ぶ。
- 経過時間の表示も魚拓側で進める。頁には `ytp-time-current` のほかにホバー予告の
  `ytp-fine-scrubbing-seek-time` と自動再生の `ytp-autonav-timestamp` が同じ書式で並ぶので、
  値が近いだけの要素を選ぶと停止中の予告（0:00）を掴んで本物（0:01）を書き換えそこなう。
  名前が `current`/`elapsed` 系の葉を最優先にし、同格の中だけ値の近さで決める（`viewer.rs` の
  `findTimeEl()`）。実測（1440×900、t=13.0）: `0:12 / 0:20` を表示、予告は 0:01 のまま。
- **再生ボタンの絵は自前で切り替える。** 純正の pause ボタンは DOM に無い（JS を止めた魚拓では
  生成されない）。そこで ▶ の `path` の `d` を `data-gy-d` に退避し、再生中だけ 2 本の縦棒へ
  差し替え、一時停止で戻す（`viewer.rs` の `swapPlayIcon`）。
- **赤い丸（スクラバー）は棒とは別の要素。** 再生済みバーは `scaleX` で伸びるが、丸は
  `.ytp-scrubber-container` の `translateX` で動く。片方だけ書き換えると丸が取り残されるので、
  比率 × 親幅の `translateX` も書く（`viewer.rs` の `progressDot`）。
  実測（1440×900、t=1.96）: `translateX(77.5px)`・再生済みバー 78px・`0:01 / 0:20`。
- 実測（YouTube の視聴頁、1440×900）: `data-gy-viewer="wired"`・`video.controls=false`・
  `.ytp-chrome-bottom` は 1 本だけ（矩形 `[28,557,914,59]`、`opacity:1`）。
- 魚拓の頁 HTML は `Cache-Control: no-store` で返す。頁の中身は配信のたびに変わる
  （履歴の帯・ビューアの script・外枠の版数）ので、ブラウザが古い HTML を使い回すと
  直したはずの不具合が残って見える。実際「まだ操作バーが二重」と言われた原因はこれで、
  サーバ側は 1 本しか出していなかった。素材（`/r/{sha256}`）は内容アドレスなので
  そのまま長期キャッシュしてよい。
  ▶（28,561）をクリックすると `paused=false`・`currentTime` 1.22 秒。
- 自動で次へ進む案内（「8 秒後に次の動画を再生」＝カウントダウン）は、配信時に隠さず
  **取得のうちに片付ける**。再生が終わった状態のプレイヤーは、案内を出したまま固まる。
  魚拓は JS を止めるので数字も止まり、`video` の上に残り続ける。そこで取得の最後に
  `video` を代表フレームへ戻す: `duration` が有限で再生が終わっている（`ended`、または
  `currentTime` が終端から 0.5 秒以内）ものだけを対象に、`pause()` →
  `currentTime = min(1, duration * 0.1)` → 700ms 待つ → `pause()` を 2 回。
  シークすると再生が再開するので、待ったあとの `pause()` は必須。
  実測（ライブの同頁）: 終了状態 `box 989×456`・`counter "8"` のプレイヤーが、1.5 秒後には
  `box 0×0`・`counter null` になり、案内の箱は不可視になる（隠す CSS は使っていない）。
  途中で止まっている頁（`!ended` かつ終端から 0.5 秒以上手前）は触らない —
  取得時点の絵をそのまま残す。
- 描画の段は DOM を採るだけで、取得後に JS を差し込めないため、`<video>` を含む頁は最初から
  操作つきの CDP 経路で描く（`cdp::needs_interaction`）。重いぶんは、取れ高で描画だけの DOM と
  比べて採否する既存の仕組み（`service::prefer`）が吸収する。

実測（YouTube の視聴頁、1440×900）: 再生ボタンで `paused=false`・`currentTime` が進み、
`video` の矩形 `[16,146,1018,469]`、概要欄は 545px まで展開。

### 配色は取得時のまま固定する

魚拓は「取得した時点の見た目」を残すものなので、閲覧者の OS がダークモードでも
配色は変わらない。元サイトが埋め込んでいる `@media (prefers-color-scheme: dark)` は
保存時に落とし、`light` だけを条件にした規則は条件を外して常時適用にする
（`sanitize::scope_css` 内の `strip_color_scheme`）。

これが無いと、X のように「地の色だけダークに切り替える」インライン CSS を持つ頁で、
ダーク設定の人の画面が黒背景＋黒文字になり読めなくなる（実測）。
それ以前に保存した魚拓も、配信時と起動時の掃除（`service::scrub_stored_color_scheme`、
`CHROME_VERSION` 3）で同じ扱いに揃える。

OS をダークモードにした状態で開いた X の魚拓（1440×900）。地の色・文字色とも
ライト時のまま変わらない。

![ダークモードでも配色は変わらない](docs/screen/dark-mode-fixed.png)

## 画面

| トップ | サイト別の履歴 |
| --- | --- |
| ![トップ](docs/screen/home.png) | ![サイト別の履歴](docs/screen/host-history.png) |

| URL 別の履歴 | 魚拓の複製 |
| --- | --- |
| ![URL 別の履歴](docs/screen/url-history.png) | ![魚拓](docs/screen/archive-seesaawiki.png) |

JS 描画（`--render auto`）を通した X の投稿。左ナビ・右サイドバー・アイコン列・動画の
再生バーまで、元ページと同じ配置で保存される（1440×900）。

![X の投稿の魚拓](docs/screen/x-post.png)

1 頁に数百枚のサムネイルを並べるランキングサイト。素材の本数上限を 512 点まで広げた
ことで、各行の右に出るサムネイル・左のアイコンレール・検索ボックスまで残る（1440×900）。

![ランキングサイトの魚拓](docs/screen/ikioi-ranking.png)

JS 描画の予算を 60 秒まで伸ばす頁（YouTube の視聴頁）。プレイヤー・関連動画の右カラム・
コメント欄まで、元ページと同じ 2 カラム配置で残る（1440×900 で実測: `#player` 1018×470、
`#secondary` x=1050 w=390、`#comments` y=901、横スクロールなし）。

![YouTube の視聴頁の魚拓](docs/screen/youtube.png)

同じ頁のコメント欄。描画のあとに「もっと見る」と返信の展開を操作しているので、本文・
アバター・返信の本文まで残る（1440×900。返信は「返信を非表示」に変わった状態で保存される）。

![YouTube の視聴頁のコメント（返信を開いた状態）](docs/screen/youtube-comments.png)

## 何を守るか（非開示）

| 対象 | 扱い |
| --- | --- |
| 依頼元 IP / UA / Referer | **保存しない**。アクセスログを書かない。テーブルにも列が無い |
| アーカイブ ID | 16 バイト乱数 → base64url 22 桁。連番・ハッシュ由来ではない |
| 削除トークン | 32 バイト乱数。返すのは作成時 1 回だけ、DB には SHA-256 のみ |
| 検索エンジン | 魚拓本文・素材・API は `X-Robots-Tag: noindex, nofollow, noarchive, noimageindex`。発見用のエージェント面（`/llms.txt`、`/openapi.json`、`/.well-known/*` など）だけは意図的に外す |
| 閲覧者の参照元 | `Referrer-Policy: no-referrer`、COOP/CORP、`Permissions-Policy` |
| 原本への通信 | アーカイブ頁の CSP は `script-src 'none'; connect-src 'none'; frame-src https://www.google.com`。`frame-src` だけは地図の純正埋め込み（前述の「純正の地図は…」）のために開けており、`<iframe>` は保存物からは落として配信時に自前スクリプトが作る |
| 混入した追跡要素 | `<iframe>`/`<object>`/`<embed>`/`<math>`/`<canvas>`（先に `cdp::freeze_canvases` が画像化する。前述）/`on*` 属性/コメントを除去、`integrity`/`nonce`/`ping`/`action`/`formaction`/`data-*` を削除（配色テーマの属性 6 種だけは残す。後述の「配色テーマの属性は残す」）`<svg>`・`<button>`・`<form>`/`<input>`/`<select>`/`<textarea>` は**残す**（アイコンが SVG のサイトが多く、落とすと幅 0 の空箱になる。ボタンは CSP `script-src 'none'` で動かず、フォームは `form-action 'none'` と `action` 属性の削除で送信できない） |
| スクリプト | **保存するが実行させない**。`<script>` は `type="application/x-gyotaku-inert"` に書き換えて `src` を `/r/` へ退避し、頁 CSP の `script-src 'none'` と二重に止める（抽出する Markdown/テキストからは除外） |

素材はすべて `/r/<sha256>` として自ホストから配る。頁の `src` に外部 URL は 1 本も残らない
（`href` は出典への参照リンクとして絶対 URL のまま残し、`rel="noopener noreferrer nofollow"` を付ける）。
CSS は `@import` と `url()` を深さ 2 まで辿って書き換え、`<img srcset>` / `<picture><source srcset>`
の解像度候補も全件を個別に資源化して記述子（`1x` / `640w`）を保持する。

動画・音声は「属性に URL が無い」ことが多い（SNS は MSE で後から差し込む）。そこで
`<video>`/`<audio>` に `src` が無い場合は、同一 HTML 内に残っている `*.mp4`/`*.webm` の URL を
回収し、解像度（`…/720x360/…` の数値）が最大のものを採用して `/r/` に取り込む。取れなかった
メディアは空枠を残さず、ポスター画像だけを残して要素を落とす。
スケルトン UI（`skeleton` / `shimmer` / `animate-pulse` / `placeholder` / `spinner` を含む class で
中身が空の箱）は、読み込み後に JS が埋める前提の飾りなので魚拓では除去する。中身のある箱
（テキスト・画像を含む）は残す。

画像の URL が `<img>` ではなく**親の `<a>` の `src`** に載っているサイトがある（実測:
ikioi-ranking.com は `<a class="preview" src="https://i.ytimg.com/…"><img class="site_icon">
<div class="image"><img></div></a>` の形で、サムネイルは `a` の `src` にしか無い）。`<a>`/`<area>`
の `src` も素材として回収し、`/r/{sha256}` へ差し替えたうえで**子孫の `src` を持たない `<img>`**
（`class="image"` の内側を優先）へ配る。`a` 自身の `src` は残さない（表示に使われないうえ、
外部 URL を保存物に持ち越すため）。これが無いと、`<img>` の `src` が空のまま外枠 CSS の
`img:not([src])` で非表示になり、サムネイル欄が空箱になる。

Cookie は発行せず、削除トークンをクエリ文字列で受けることもない（ログ・Referer への漏洩経路を作らない）。

### レイアウトの隔離

魚拓本文は `<div class="g-page">` の中だけに閉じる。元サイトの CSS をそのまま流すと
`html`/`body`/`:root` 向けの宣言がラッパー側に効いて、こちらのヘッダーが押し下げられたり
PC 幅でもスマホ幅に見えたりする（実例: `body{max-width:26em}`）。そこで保存時に
`scope_css()` で全セレクタを `.g-page` 配下へ書き換える:

- `html` / `body` / `:root` の先頭は `.g-page` に置換し、`body.theme p` → `.g-page.theme p` のように
  修飾クラス・擬似クラスは保持する。
- それ以外は `.g-page <元セレクタ>` を前置し、`@media`/`@supports`/`@layer` は再帰、
  `@font-face`/`@keyframes` は素通しする。
- 魚拓のラッパーは元の `body` のクラスを自分自身に引き継ぐ（`<div class="g-page srp">`）。
  そのため「クラスだけ」の先頭コンパウンドは、そのクラスをラッパーが持っている場合に限り
  自己形も併記する（`.srp{…}` → `.g-page.srp, .g-page .srp{…}`）。これが無いと
  `body` に付いていた `container-name` がラッパーで失われ、`@container` クエリが全部不発になる
  （実測: Google 検索の魚拓で `#rcnt` が 22 段から 14 段へ落ち、右のナレッジパネルが本文に重なった）。
- セレクタの走査はバックスラッシュ・エスケープを尊重する。Tailwind の任意プロパティ
  （`.\[font-feature-settings\:\'ss01\'\]`）の `\'` を文字列の開始と誤認すると、
  以降の CSS を 1 個の文字列として飲み込み、スコープが途中で止まる（実測で 63.9% が
  未スコープになり、X の左ナビと右サイドバーが消えた）。

インラインの `<style>` も外部 CSS と同じ扱いにする。中の `url()` を素材として取り込み、
`/r/{sha256}` へ差し替えてからスコープを切る。これをしないと、Web フォント（アイコンを
リガチャで描くサイトの `Material Icons` など）やロゴが外部 URL のまま残り、CSP の
`font-src 'self'` / `img-src 'self'` に阻まれて読めない（実測: one.google.com の魚拓で
アイコンが全部 `check` という文字に化け、Google One のロゴが消えた）。

ラッパー側の CSS は丸ごと `@layer g-chrome` に入れる。カスケードレイヤーは後発層が強いので、
Tailwind v4（`base`/`components`/`utilities`）のような層を使うサイトの CSS が必ず勝つ。
これが無いと、こちらの素の `a`/`button` が魚拓の中身にも当たり、X のロゴが金色の丸、
いいね等のアイコンが金色の楕円に染まる（実測）。ただし `.g-page` に**意図的に効かせる**規則
（壊れ画像を隠す・動画を前面に出す・最大幅）は層の外に置く（層内だとサイト側の後発層に負ける）。

ラッパー側はフル幅で、魚拓本文の実寸は元サイトの `#main` が動くだけ（実測で語中切断なし）。

`box-sizing` も中身はブラウザ既定（`content-box`）に戻す。ラッパー側は都合で `*` を
`border-box` にしているが、それが中身に効くと、幅と padding を足し算で設計している古い
サイトのレイアウトが崩れる（実測: ikioi-ranking.com の `#main{width:982px;padding:5px 35px}`
が 912px に痩せ、float していた右サイドバーが本文の下まで落ちた）。サイト自身が
`border-box` を宣言していれば、層なしのそちらの規則がそのまま勝つ。

魚拓の**中身**に効かせたくない規則は、`:not(.g-page *)` で魚拓の子孫を外す。層に入れても
足りない。サイトがそのプロパティを宣言していないと、層内のこちらの宣言が勝ってしまうため
（実測: Google 検索の魚拓で、こちらの `.g-content td{border:1px solid var(--line)}` が
ページ送りの `table` の `td` 12 個に当たり、数字の周りに黒い枠と縦罫線が出た。サイト側は
`border` を宣言していないので `@layer` は無力）。`img` の最大幅・`pre` の体裁・`table` の
折り畳みも同じ扱いにする。回帰テスト `content_rules_never_reach_inside_the_archive` が
`templates::CSS` の `.g-content <要素>` 規則にこの除外が無いと落ちる。

#### 魚拓の先頭要素の負のマージンは外へ漏らさない

魚拓の**中身**が `.g-content` の外の自前 UI を押し上げることがある。実測は example.com の
魚拓で、保存 CSS の `.g-page svg{display:block;margin:-2.75em auto 0;opacity:.55}` が先頭の
svg に付いており、その負のマージンが `.g-page` → `main.g-content` → `body` とブロックの
マージン相殺で抜けて、`main` ごと 44px 上へ引き上げられた。結果、帯（`.g-bar` 27px＋
`.g-note` 23px＋`.g-hist` 29px）のうち note の下 15px と hist の全体に本文が食い込み、
「ヘッダーと本文が重なっている」状態になった。

受け皿を BFC にして、はみ出した描画は受け皿の中で切る:

```
.g-content{max-width:none;margin:0;padding:0;overflow-wrap:break-word;display:flow-root;overflow:clip}
```

- `display:flow-root` だけだと相殺が1段下（`.g-page` の中）へ移るだけで、`main` は正位置に
  なっても `.g-page` が上へ逃げたまま本文が帯に重なる（実測: main=[0,79] / page=[0,35]）。
  `overflow:clip` を併せることで、逃げた `.g-page` の描画が `main` の上端で切れる。
- 実測（1440x900）: `main`=[0,79,1425,792]、note=[0,27,1425,23]、hist=[0,50,1425,29]、
  `elementFromPoint(700,30)` と `(700,45)` がともに `.g-note`、`document.scrollWidth`=1425。
- 動画（YouTube）・知恵袋の魚拓でも `main` の位置と本文の描画が変わらないことを確認済み。
- 回帰テスト `archive_content_cannot_push_the_outer_chrome` が `.g-content{` 規則に
  `display:flow-root` と `overflow:clip` が無いと落ちる。
- 出荷済みの魚拓はリロードだけで直る（保存物には手を入れていない）。

`html` / `body` が持っているインライン `style` も引き継ぐ。本文だけを取り出すと文書ルートの
宣言が落ちるが、YouTube は `<html style="font-size:62.5%">` で rem の基準を 10px に落とし、
文字サイズも書体もそこに依存している。捨てると 1rem が 16px に戻って全体が 1.6 倍に膨らみ、
日本語の既定書体（明朝）で組まれて「字組みが崩れた」ように見える（実測: 修正前は
`#related h3` が 16px 明朝、修正後は元サイトと同じ `11.7px` Roboto、`root` は `10px`）。
そこで `document_root_style()` が `html` と `body` のインライン `style` を拾い、魚拓側の
`<html>` に同じ宣言を置く。属性値として危険な並び（タグ境界・`javascript:`）だけは落とす。

#### 配色テーマの属性は残す（`data-bs-theme` など）

`data-*` は追跡用の印が多いのでまとめて落としているが、`data-bs-theme="dark"` のような
**配色テーマを選ぶ属性まで消すと、CSS 変数の解決先が既定（明）に戻ってしまう**。実測では
Bootstrap 5.3 の `navbar` がこれで、保存した魚拓だけブランド名が黒文字になり暗い帯に埋もれた
（live は `--bs-navbar-brand-color:#fff`、魚拓は `rgba(0,0,0,1)`）。

- `sanitize::keeps_data_attribute()` が `data-bs-theme` / `data-theme` / `data-color-mode` /
  `data-color-scheme` / `data-mode` / `data-scheme` の 6 種だけ通す。スクリプトは CSP
  `script-src 'none'` で動かないので、残しても挙動は変わらず配色だけが揃う。
- `document_theme_attrs()` が `html` / `body` に付いていた同属性を拾い、配信時のラッパー
  `<div class="g-page …">` にも同じ属性を置く（本文だけ切り出すと文書ルートの宣言が
  落ちるため。インライン `style` の引き継ぎと同じ理屈）。
- 回帰テスト `theme_data_attributes_survive_but_tracking_ones_do_not` が、テーマ属性は残り
  `data-track-id` / `data-analytics` は落ちることを検査する。
- 属性は**保存時に落ちていた**ので、この修正より前に取った魚拓は再取得が必要（配信側では直せない）。

#### 見た目を決めている `data-*` は、外して確かめてから残す

`data-*` をまとめて落とす方針には、テーマ属性より手前の穴がある。**サイトが JS で付ける
状態属性を落とすと、CSS の既定側（非表示）に落ちる**。実測はニコニコのトップ頁で、
`.ContentsPickupContainer` が `display:none`、`[data-is-visible="true"]` のときだけ
`display:flex` になる作りだった。live は hydration 後に `data-is-visible="true"` が付いて
「ニコニコ運営のおすすめ」のカード 5 枚が `254x251` で並ぶが、魚拓は属性が無いため
カードが全部 `0x0` になり、見出しだけ残っていた。

- どの属性が効くかは**頁ごとに違う**ので、名前で決め打ちしない。取得の直前に、各 `data-*` を
  一時的に外して computed style（`display|visibility|opacity|height`）を比べ、**変わったものだけ**を
  残す（`cdp::STATE_ATTR_JS`）。live のニコニコでは全 1,077 属性を試して 125ms・命中 10 件で、
  大半の `data-gtm-*` / `data-lazy-load` は見た目に効かないので落ちる。
- 命中した名前は要素の `data-gy-keep="data-is-visible …"` に控える（`cdp::freeze_state_attributes`
  が `take_dom` の先頭で走るので、描画経路でも操作経路でも同じように効く）。
  `sanitize::clean_attributes()` は `data-gy-keep` に載っている名前だけ元の値ごと復元し、
  **目印自身は保存物から消す**（内部の実装が頁に漏れない）。
- 走査は 4 秒で打ち切る。属性が多い頁でも取得時間は伸びない。
- 回帰テスト `state_attributes_marked_at_capture_are_restored_but_the_marker_is_not` が、
  目印に載った属性は残り、載っていない `data-gtm-imp` は落ち、`data-gy-keep` 自体は残らないことを
  検査する。`src/cdp.rs` の `runtime_css_and_player_thumbnails_are_taken_before_the_dom` は
  `take_dom` の 3 段（静止画 → 実行時 CSS → 状態属性）の順序も見ている。
- 属性は**保存時に落ちていた**ので、この修正より前に取った魚拓は再取得が必要（配信側では直せない）。

#### 画面外で待機する fixed 要素だけを切り落とす

`.g-page` は `transform:translateZ(0)` で固定配置の基準を内側に閉じ込めている（これが無いと
サイトの `position:fixed` ヘッダーが魚拓の外枠に重なる）。その副作用で、画面外へ逃がしてある
`fixed` の中身まで頁のスクロール幅に算入される。実測では Bootstrap の offcanvas
（`translateX(100%)` で待機する幅 300px のパネル）が効いて、`clientWidth 1425` に対し
`scrollWidth 1725` となり横スクロールバーが出た。

- **無条件の `overflow-x:clip` は使わない**。広い表やコードを横スクロールで読む導線まで切れる。
  また配信 HTML には `.g-page{overflow:visible !important}` を差し込む `g-guard` があるため、
  スタイルシート側で書いても `!important` に負けて computed は `visible` のままだった（実測）。
- 代わりに `src/viewer.rs` の条件付きクリップが、`documentElement.scrollWidth` が
  `clientWidth` を超えているときだけ、溢れている要素を全部走査する。溢れ要素のどれか 1 つでも
  「画面外で待機している」と判定できなければ何もしない。
- 待機中と見なす条件: 自身か祖先（`.g-page` まで）が `position:fixed`/`sticky`、または
  `visibility:hidden`/`collapse`、または `opacity:0`。
- 当てるときは `.g-page` に inline `overflow-x:clip !important` と `data-gy-clip="1"` を付ける。
  実測で 1425/1425 になり横スクロールバーが消え、Google 検索・YouTube・知恵袋の魚拓では
  `data-gy-clip` が付かない（誤爆なし）ことを確認済み。
- 回帰テスト `offscreen_fixed_children_are_clipped_only_when_nothing_else_overflows`。

#### 本文に重なる固定パネルは「畳んで」から配信する

サイトによっては、左レール（絞り込み・モード切替など）を `position:fixed` のまま本文へ
重ねて表示する。ふだんは JS が幅を 0 に畳んで隠しているのを、魚拓は「一時的に開いた状態」で
保存してしまうことがある。すると本文の左端が白いパネルの下に潜り、先頭の数文字が欠けて見える
（実測: Google 検索の魚拓で、AI モードのアイコンレール `width:64px; background:rgb(248,250,252)`
が本文 `#center_col` の左 28px に重なり「AI による概要」が読めなかった）。

- 保存物は書き換えない。配信時の `src/viewer.rs` が `elementFromPoint` で本文左帯を走査し、
  **固定/粘着・不透明・幅 1〜200px・高さ 120px 以上・本文の左 240px 以内**に重なる要素を
  1 個だけ拾う。
- 消すのではなく、サイト自身が通常時に取る畳んだ状態へ戻す:
  `width:0` + `min-width:0` + `overflow:hidden` + `pointer-events:none`。
  実測で `elementFromPoint(40, 400)` が本文（`CITE`/`SPAN`）に変わり、左端の文字が読める。
- 中身（本文）を `margin-left` で押しのける方式は効かない。パネルが本文の**子孫**だと
  一緒に動いて重なったままになる（実測）。`z-index:-1` も透明な当たり判定が残って不可。
- パネルは**画面外の位置**で保存されることがあり、読み込み直後には見えないのに
  スクロールして初めて本文へ乗る。そこで判定は読み込み時（0/400/1500ms）だけでなく
  `scroll`/`resize` のたびに行い、畳めたら以降は止める。

#### 取得時に焼かれた fixed の座標は、配信時に画面基準へ直す

`position:fixed` の要素に inline の `left` / `bottom` が書かれていると、その値は取得した瞬間の
レイアウトを焼き付けたものになる。あとで本文列が確定しても追従しないため、魚拓では
下部の登録誘導バーが本文より 40px 左にずれ、しかも頁の末尾に貼り付いていた
（実測: x.com の未ログイン時 `<aside class="fixed bottom-0 …" style="left: 289.5px; width: 598px; bottom: 0px;">` が
live の `[330, 766, 598, 134]` に対し魚拓は `x=290 / y=3510`）。原因は 2 つ。

1. `left` が取得時の一時的な main 幅（289px 相当）で焼かれている。
2. 祖先の `.g-page` が `transform: matrix(1, 0, 0, 1, 0, 0)` を持つため、
   単位行列でも **fixed の包含ブロック**になり、`bottom: 0` が画面でなく頁の箱の底を指す。

保存物は書き換えない。配信時の `src/viewer.rs`（`window.__gyFixed`）が次の 2 段で直す。

- 横: inline の `left`/`width` が px で、幅 300px を超える祖先（本人と同じ幅±12px）が見つかったら、
  その箱の中央へ `left` を計算し直す（1px 超ずれたときだけ書く・印は `data-gy-anchored`）。
- 縦: `transform`/`filter`/`perspective`/`contain` を持つ祖先（`trappedBy`）に閉じ込められ、
  かつ inline が `bottom` だけで `top` が無い要素は、画面の下辺からの距離に計算し直して
  `bottom` を `auto` にする（印は `data-gy-pinned`）。`scroll` のたびに置き直すので追随する。
- 「`bottom` だけが書かれている」の判定は **inline style** で行う。Chrome の `getComputedStyle` は
  position 指定のある要素の inset を使用値 px（例 `3431.2px`）で返すため、`top === 'auto'` は必ず外れる。
- 実測: 1440×900 で 3 つのスクロール位置（0 / 600 / 頁末尾）すべて `[330, 766, 598, 134]`＝live と一致。
  ニコ動・note.com の魚拓では印が 0 件、横はみ出しも出ない（誤爆なし）。
- 配信側だけで直るので、**すでに取った魚拓も取り直し不要**。
- 回帰テスト `fixed_boxes_burned_at_capture_time_are_reanchored_to_their_column`。
#### カルーセルの矢印は、配信時にその帯を送る

note.com の「今日の注目記事」のような横スクロール帯は、文字の無い `<button>` と
`svg aria-label="右へ"` / `"左へ"` だけを持ち、送りはサイトの JS がやっている。
魚拓ではスクリプトを止めているので、矢印は見えているのに押しても何も起きない。

- 保存物は変えない。配信時の `src/viewer.rs`（`window.__gyCarousel`）が `click` を capture で拾い、
  ボタン自身か子孫の `aria-label` から向きを決める（`左|前へ|前の|prev|left` / `右|次へ|次の|next|right`）。
  文字が無く `svg`・`img` だけのボタンも矢印として扱う。
- 送る帯は祖先を最大 7 段遡って `scrollWidth > clientWidth + 8` かつ `clientWidth >= 160` の要素。
  **ボタンは帯の内側に居る**ので、`ancestor.contains(btn)` で除外すると本物を取りこぼす（実測で踏んだ）。
- 誤爆を避けるため、帯の矩形から縦 ±80px・横 ±240px の範囲のクリックだけ横取りし、
  端（`scrollLeft <= 1` / `>= max - 1`）では素通しする。送り幅は帯幅の 0.8。
- 実測（note.com の魚拓 `uQd_sIUKb7dgq7SkqpUbrw`、1440×900）: 右矢印の実マウス押下で
  先頭の帯だけ `scrollLeft` が 0 → 946（帯幅 1183 の 0.8 倍）。他の 4 本は 0 のまま。

落とし穴: 配信時の注入スクリプトは 1 本なので、IIFE を足したときに閉じの `})();` を落とすと、
Rust の raw string はコンパイルを通るのにブラウザ側では全体が
`SyntaxError: Unexpected end of input` になり、外部リンクの魚拓化・原本ボタン・メニュー再生まで
**全部**沈黙する（実測: `window.__gyLinks` などが `undefined`）。
回帰テスト `every_top_level_iife_in_the_injected_script_is_closed()` が、列 0 の
`(function () {` と `})();` の数一致と、スクリプト末尾が `})();` であることを検査する。

#### charset ヘッダの無い頁は、本文の `<meta charset>` をバイトのまま嗅ぐ

価格.com・ITmedia の魚拓が全編 U+FFFD（置換文字）になっていた。HTTP 応答の
`Content-Type` が `text/html` だけで charset を持たない頁は、本文の `<meta charset>` を
見るしかない。ところが旧 `src/util.rs` の `decode_body` は、嗅ぐ前に
`if let Ok(head) = std::str::from_utf8(&bytes[..head_len])` で先頭 4 KiB の UTF-8 妥当性を
条件にしていた。**直したい頁ほどこの条件で落ちる**: Shift_JIS の頁は先頭 4 KiB が
正しい UTF-8 でないので sniff を飛ばし、そのまま UTF-8 lossy で復号して U+FFFD を焼き込む。

- 修正は「生バイトのまま探す」に一本化。`find_ascii_ci(head, b"charset=")` で先頭 4 KiB を
  走査し、値の前の引用符・空白をスキップ、終端は `;` `"` `'` `>` `/` 空白・改行。
  `<meta charset="shift_jis">` の引用符を終端文字として扱うと値が空文字列になり、
  sniff が無かったことになる（実装中に踏んだ）。
- UTF-8 BOM と HTTP ヘッダの charset は従来どおり優先する。嗅ぐのは「ヘッダに何も無く、
  かつ BOM も無い」ときだけ。
- 回帰テスト `decode_body_sniffs_shift_jis_when_the_header_says_nothing`（`tests/unit.rs`）。
- 実測（再魚拓）: 価格.com `qPuvFwvHHOCNNMBz_OLx9w` で U+FFFD 5,517 → 0、
  ITmedia `1BANvo1UfvYcBh0AWkny9g` で 8,582 → 0。魚拓の本文は live とほぼ一致
  （価格.com 魚拓 txt 5,553 / 要素 1,409 / 高さ 4,201 に対し live は 5,563 / 1,412 / 4,221）。
- 文字化けは**保存済みの HTML に焼き込まれている**ので、配信時の補正では直せない。
  修正前に取った魚拓は取り直しが必要。

#### 入れ子の `<button>` を潰してからパースする

HTML の仕様上 `<button>` は入れ子にできない。ブラウザは「内側の開始タグで外側を閉じる」
というエラー回復をするので、実際の DOM では内側の button が外側の**兄弟**になる。
ところが html5ever（kuchiki）の回復はここでさらにずれ、内側 button の**後ろに続く兄弟まで
親の外へ押し出される**。実測では YouTube の魚拓で `#columns` の中にあった `#secondary`
（関連動画の右カラム）が `ytd-app` 直下へ飛び出し、画面下端まで落ちた。

そこでパース前に `sanitize::flatten_nested_buttons()` で**入れ子になっている内側の button
だけ**を `<span>` へ置換する（タグ名のみ。属性と中身はそのまま）。対応する閉じタグも span に
揃えるので、木構造は素直になり、以降の兄弟は親の中に残る。`<script>`/`<style>`/`<textarea>`/
`<title>` の中身はタグではないので丸ごと読み飛ばす（中の文字列 `'<button>'` を誤認しない）。
入れ子が 1 つも無ければ元の文字列をそのまま使う（`Cow::Borrowed`、複製しない）。

修復後は `#columns` の中に `#secondary` が戻り、1440×900 でプレイヤー 1018×470・
右カラム x=1050・コメント欄 y=901 の 2 カラム配置になる（回帰テスト
`prepare_flattens_nested_buttons_so_siblings_stay_inside`）。

### 空になった枠

`<iframe>`/`<noscript>` などを落とした後、**中身が空になった枠**（広告枠・追従バナー・
閉じるボタンだけの帯）は `prune_empty_box()` / `prune_contentless_overlays()` で親ごと除去する。
`position: fixed` の要素は中身が実質空のときだけ消し、`<a>↑</a>` のような戻るボタンや本文テキストは残す。
「×」だけの閉じるボタンは中身と数えない。

#### 実行時に差し込まれた CSS は、引き取る前に書き戻す

CSS-in-JS（emotion / styled-components など）は `<style>` の本文ではなく
`CSSStyleSheet.insertRule()` で規則を差し込む。このとき `<style>` 要素のテキストは空のままなので、
`outerHTML` の直列化には規則が 1 文字も残らない。保存された頁は「クラス名は付いているのに
そのクラスの規則が無い」状態になり、要素が自然サイズへ膨らむ。

実測（`https://www.nicovideo.jp/`）: live では `#CommonHeader` が高さ 36px・ロゴの SVG が 18×18 だが、
魚拓では同じ DOM の SVG が 1401×1401 に膨れてヘッダーが 5710px になり、本文が画面外へ押し出された。
縮小規則は `<style data-emotion="common-header"></style>`（本文は 0 バイト）に `insertRule` で入っており、
素材（`data/blobs`）にも該当する CSS は無かった。

取得側は `cdp.rs::freeze_runtime_css()` を DOM の引き取り直前に必ず通す。全 `<style>` について
`element.sheet.cssRules` を直列化し、**本文より長いときだけ** `textContent` へ書き戻す（短くしないので
元から本文を持つ要素は変化しない）。`document.adoptedStyleSheets` は新しい `<style>` として head の末尾へ足す。
戻り値 `{sheets, filled, adopted, bytes}` はサーバログに出す。

確認（再取得後、保存 HTML）: 空の `data-emotion="common-header"` が 0 件、`.nico-CommonHeaderRoot svg` の
縮小規則が 1 件。1440×900 の実測は `#CommonHeader` 36px・SVG 18×17・本文 2,693 字・全体 5,635px。
同じ症状は Google ヘルプなど他の CSS-in-JS サイトでも起きる（`src/cdp.rs` の `take_dom()` 経由なので
通常のキャプチャと `render_dom` の両方が対象）。

#### 遅れて読まれる画像は、引き取る前に一度ページを通り抜ける

`IntersectionObserver` で画面に入ってから画像を読む頁は、見えていない部分の絵を持たない。
魚拓の取得には「操作してから引き取る」経路（`cdp::capture`）と「描画した DOM をそのまま引き取る」
経路（`cdp::dump_dom`）があり、スクロールが入っていたのは前者だけだった。
後者を通る頁（`https://www.nicovideo.jp/` はログが「描画 23,419ms / 操作なし」）では
画面外のサムネイルがプレースホルダのまま保存される。しかもプレースホルダも実体のある画像なので、
`/r/` を数える検査では「素材は取れている」と誤判定する（実測: 保存 HTML の `NC-Thumbnail-image` は
`/r/82c51c54…`＝汎用の TV アイコンを指しており、本物の CDN 画像ではなかった）。

取得側は `cdp.rs::take_dom()` の先頭で `reveal_lazy_content()` を必ず通す。0.85 画面ぶんずつ
`window.scrollTo` して 220ms 待ち、本文の高さ（上限 40,000px）まで降りたら先頭へ戻し、
`chromeState()` が 200ms×2 回同じ値になるまで（最大 2,500ms）待って固定ヘッダーの出入りを止める。
9 秒で打ち切り、1 度も動けなかった頁では何もしない（戻り `{pass, y, waited}` はサーバログに出す）。

確認（再取得 `nDrIe_gjRkmXx3V6DGYCnA`）: ログ `{"pass":12,"y":7716,"waited":400}`、素材 61→156 点、
`/r/` の参照 192 回・114 種、プレースホルダ `82c51c54` は 0 件、`[class*=Thumbnail-image]` 138 個
すべての `background-image` が `/r/` を指し空は 0、頁の高さ 7,191px（live 7,843px）。

**あとから増える DOM は、この段では拾えない。** 上の段は「DOM に居るが絵がプレースホルダ」の場合。DOM 自体が後から増える頁は別で、
`wait_for_content()` の静けさ判定（`QUIET_SAMPLES`）と `render::looks_thin()` の薄さ判定が
それぞれ受け持つ。どちらも「引き取った時点の DOM」を対象にするので、取得後に増える分は
このスクロールでは拾えない（拾うには操作段のクリックが要る）。

## 速さ（実測）

release ビルド、127.0.0.1、12 コア機。クライアントは同梱の Rust ロードジェネレータ
（`cargo run --release --bin loadgen -- <url> <接続数> <秒数>`）。

### 読み出し（キャッシュヒット時の HTML）

| 接続数 | スループット | p50 | p99 |
| --- | --- | --- | --- |
| 1 | 9,668 rps | 0.10 ms | — |
| 32 | **100,667 rps** | 0.28 ms | 0.92 ms |
| 64 | 102,387 rps | 0.28 ms | — |
| 128 | 103,716 rps | 0.30 ms | — |

3 秒・32 接続の同時計測: `/healthz` 113,727 / HTML 100,127 / Markdown 109,309 /
API メタ 87,333 / `/llms.txt` 103,537 / `/style.css` 93,829 rps、エラー 0。常駐 RSS 4.7 MB。
1 リクエストあたりサーバ CPU は 66〜83 µs（1 コアあたり約 14,000 rps 相当）。

上の数字は数十 KB の頁での値。**頁のサイズに比例して落ちる**のは当然で、実測では
1.3 MB の YouTube 魚拓が 32 接続で 1,327 rps / p50 23 ms（≒1.7 GB/s、帯域律速）、
577 B の頁が 37,110 rps / p50 0.68 ms（loadavg 6〜8 の時間帯）。

### DB 経由（一覧・検索）

書き込み系の裏側は SQLite(WAL) で、読み出しは接続プール（アイドル最大 16 本、
`spawn_blocking` 内で使い回し、`synchronous=NORMAL`）を通る。毎回 `Connection::open` すると
WAL 索引の読み直しと close 時 checkpoint が直列化するため、これが一覧 API の最大のボトルネックだった。

| エンドポイント | プール導入前 | 導入後（空き時間帯） | 導入後（loadavg 20 の高負荷時） |
| --- | --- | --- | --- |
| `/api/v1/archives?limit=5` | 2,489 rps / p50 12.53 ms | **39,355 rps / p50 0.38 ms** | 9,593〜10,186 rps / p50 0.70 ms |
| `/api/v1/archives?limit=100` | — | 3,585 rps / p50 7.98 ms | — |
| `/recent` | — | 16,459 rps / p50 1.32 ms | 10,892 rps / p50 0.81 ms |
| `/healthz`（DB 不触） | — | 127,517 rps | 72,265 rps / p50 0.18 ms |

検索（`/api/v1/search`、FTS5 trigram）は単発レイテンシで見る:

| クエリ | ヒット数 | 単発 p50 |
| --- | --- | --- |
| `uniq0123`（1 件） | 1 | 1.4 ms |
| ヒット 0 件 | 0 | 0.4 ms |
| `range`（広い語） | 401 | 4.6〜8.2 ms |

広い語が遅いのは FTS5 の `ORDER BY rank` が全マッチを走査するため（bm25 評価で約 2.3 µs/件）で、
`LIMIT 20` では打ち切られない。実測で試して**すべて不採用**にした代替案:

- 候補窓 CTE（`ORDER BY rowid DESC LIMIT 100/400` で絞ってから外側で rank ソート）:
  3.507 / 5.010 ms で素の 2.721 ms より遅い。JOIN 越しだと FTS5 の ranking カーソルが使えない。
- `ORDER BY created_at DESC` への置換: 1,545 rps（rank は 2.4〜3.0k rps）。snippet を全マッチ分計算してから
  ソートするため悪化する。2 段階取得（内側 LIMIT 200 → 外側ソート）は 381 rps で最悪。
- `PRAGMA temp_store=MEMORY`、`prepare_cached`: 効果なし（1.035 ms → 1.065 ms、誤差）。

つまり「関連度順に正しく並べる」ことと「広い語で速い」ことは FTS5 では両立しない。
本実装は並び順の正しさを採り、広い語の遅さは仕様として受け入れている（それでも単発 10 ms 未満）。
計測用のハーネスは `examples/probe.rs`（`cargo run --release --example probe -- <db> <query> <threads>`）で、
上表の変種を全部そのまま再測できる。

> 計測条件の注意: 本機は他作業で常時 loadavg 13〜20（12 コア）で、スループットは同じ設定でも
> run ごとに ±25% ぶれる。上の「空き時間帯」と「高負荷時」はその差をそのまま書いたもの。

#### 外部リンクは「その場で魚拓を取ってから」移る

魚拓の頁で外部リンクをそのまま辿ると、本物のサイトへ出てしまう（魚拓の意味が消える）。
そこで配信時に、外部リンクのクリックを横取りして**リンク先の魚拓を取得し、その魚拓へ移る**。

- 実装は `src/viewer.rs` の冒頭にある独立 IIFE（動画の IIFE とは別。`window.__gyLinks` で二重起動を防ぐ）。
  動画が無い頁でも動くよう、動画側の早期 `return` より前に置いてある。
- 対象は `http`/`https` かつ**origin が配信元と違う**リンクだけ。同一 origin（魚拓内の相対リンクや API）は素通しする。
  `click` と `auxclick` を capture で受け、中ボタン以降は無視し、`<a href>` は `closest` で拾う。
  overlay（`data-gy-link-wait`）の中で押されたものも素通しする。
- 押すと全画面の overlay を出し（「リンク先の魚拓を取っています…」「取得してから、その魚拓へ移ります（10〜60秒）」）、
  経過秒を 500ms ごとに更新する。`fetch('/api/v1/archives', {method:'POST', …body:{url,mode:'snapshot'}})`:123
  の 201 応答 `{id}` で `location.replace('/a/' + id)`。失敗時は message / error / HTTP status を 160 字に切って出し、
  「元のページを開く」「閉じる」を選べるようにする（失敗で行き止まりにしない）。
- 頁のスクリプトは CSP で止めているので、横取りは注入した 1 本の中で完結させる必要がある。
  そのため `viewer::csp()` は `script-src 'none'` を nonce 1 本に開けるのに加えて、
  **`connect-src 'none'` を `connect-src 'self'` にだけ**緩める（`src/routes.rs` の `ARCHIVE_CSP` が元）。
  外部への通信は引き続き遮断される（`img-src`/`media-src`/`style-src` は変更なし）。
- クリック検証は、戻り値が遷移で失われるので**遷移後も読める観測点**で行う:
  `/json/list` の target URL の変化、`/api/v1/archives` の新規レコード、遷移後のスクリーンショット。

実測（1440x900、ローカル 8099）: Google 検索の魚拓で検索結果リンクを押すと overlay が出て**26 秒**で
新魚拓 `5O9DI-hBGil-vE60JN3QVg` へ遷移（`fetch_ms` 22,970 / resources 86）。
別サイト（`support.google.com` のヘルプ）では**6 秒**で `tEuofuHBP4tlfhQx-MLhlQ` へ遷移し、
API にも 200 / UTF-8 / 素材 16 で記録された。

> 既知の穴: JavaScript で組み立てる頁（Google ヘルプセンター等）は、取得した DOM はあるが
> レイアウト用の CSS-in-JS / shadow DOM が復元されず、魚拓側で見た目が崩れることがある
> （この例では `.g-page` の高さが縮み、暗い外枠の背景が見えた）。横取りの挙動とは独立の忠実度の問題。

#### ヘッダーの URL 欄からも魚拓を取れる

魚拓の頁（`/a/{id}`）のヘッダー右端に URL の入力欄を置いてある。何かを見ていて
「この URL も魚拓にしたい」と思ったとき、一覧へ戻らずその場で取れる。

- 生成は `src/service.rs` の `fn render_prefix`。`form.g-quick`（`action=/archive`, `method=post`）に
  `input[type=url][name=url]`（`required`）と `button`（魚拓）、`input[type=hidden][name=go][value=1]`。
  位置は `.g-bar` の flex で `order:1` の nav の直後・meta の手前、`margin-left:10px`。
  幅は input 190px / button 40px で、760px 以下では行を折って入力欄を伸ばす（`src/templates.rs` の `.g-quick`）。
- **素の送信は魚拓頁では通らない**。`src/routes.rs` の `ARCHIVE_CSP` が `form-action 'none'` で、
  これは魚拓本文に残っている「action を剥がされた死んだフォーム」を押したときに 405 へ飛ばさないための設定。
  だから CSP は緩めず、`src/viewer.rs` の注入スクリプトで `submit` を capture で横取りし、
  外部リンクと同じ `take()` 経路（`fetch('/api/v1/archives')` → `location.replace('/a/' + id)`）へ流す。
  対象は `.g-quick` の送信だけで、`.g-page` 内のフォームには触らない。
- サーバ側の受け皿は `src/routes.rs` の `create_form` で、`go=1` のとき `/a/{新 id}` へ 302 する
  （`fn wants_redirect` は `"1"` のときだけ真）。UI の頁は `form-action 'self'` なので素の送信でも通るが、
  魚拓の頁は横取りが無いと送れない（CSP は変えない、という判断のまま）。

実測（1440x900）: `.g-bar` の高さ 27px に `quick=[1175,3,236,20]` / `input=[1175,3,190,20]` /
`button=[1371,3,40,20]`、nav `[947,4,209,18]` と非重複、右端 1411 < 1425 で帯からはみ出さない。
`https://example.com/` を入れて押すと new-tab ではなくその場で取得し、`/a/jNj-JORjYPxyh50l_f8h1A`
（`Example Domain — 魚拓`）へ遷移した。魚拓本文側のフォーム（Google 検索魚拓の `<form>`）は
`requestSubmit()` しても pathname が変わらず、`form-action 'none'` が効いたままであることも確認した。
#### URL を貼り付けるだけで魚拓にする

フォームも API も使わず、**配信元の origin の後ろに元 URL をそのまま貼る**だけで取れる。

```
http://127.0.0.1:8099/https://www.luft.co.jp/cgi/randam.php
http://127.0.0.1:8099/a/https://www.luft.co.jp/cgi/randam.php
http://127.0.0.1:8099/http://127.0.0.1:8099/https://www.luft.co.jp/cgi/randam.php
```

| 形 | 動き |
| --- | --- |
| `/<url>` | **毎回取り直して**新しい魚拓を作る（302 → `/a/{id}`）。中身が変わる頁の撮り直し用。 |
| `/a/<url>` | 同じ URL の魚拓が既にあれば**最新へ 302**（新規取得なし）。無ければ取得して 302。 |
| `.../<自分の origin>/<url>` | 自分の origin を挟んだ形。何段でも剥がすので、上の `a/` と組み合わせても通る。 |

- 実装は `src/routes.rs` の **fallback ハンドラ** `catch_all`。`/a/{id}` と `/a/{*url}` はルータで衝突するため、
  ルートを増やさず fallback に置いた（静的ルートは fallback より優先されるので既存の経路は無傷）。
- 剥がしは純関数 `unwrap_pasted_url` に閉じてあり、`percent_decode` → `/` 除去 → `a/` 剥がし（＝既存優先フラグ）→
  自分の origin 剥がし、を最大 6 回。`127.0.0.1` / `localhost` / `[::1]` はポートが同じなら同一 origin とみなす。
  貼り付け側に `?query` が付いていれば URL の末尾へ回す（パス側に `?` が残っているときは二重付与しない）。
- 剥がした結果が `http(s)://` でなければ従来どおり 404（`/style.css` や `/recent` は今までどおり動く）。
- 失敗（取得できなかった）は 502 で `templates::error("取得できませんでした", …)` を返す。

実測（ローカル 8099、`randam.php` = パスワード生成）:

| 要求 | 結果 |
| --- | --- |
| `/<url>` 1 回目 | 302→`/a/WwVuo05CCCireQ4qFpmE9g` 200、`fetch_ms` 1,797、素材 41 点 |
| `/a/http://127.0.0.1:8099/<url>` | 302→同じ id（**2.5 ms**、取得なし＝既存再利用） |
| `/<url>` 2 回目 | 302→別 id `9Y-2L9BF3sltbUUYc-QNhg`（毎回取り直し） |
| `/nonsense-path` | 404（fallback が URL 以外を弾く） |

回帰テストは `src/routes.rs` の `mod tests`（`pasted_url_is_taken_as_is` / `a_prefixed_pasted_url_prefers_an_existing_archive` /
`own_origin_in_the_middle_is_peeled_off` / `plain_paths_are_not_urls` / `pasted_query_survives` / `percent_encoded_paste_is_decoded`）。
### 魚拓の作成（HTML 1 + 素材 4 の計 5 フェッチ）

| 同時実行 | スループット | p50 | p95 |
| --- | --- | --- | --- |
| 1 | 157.5 rps | 4.4 ms | 6.9 ms |
| 4 | 440.2 rps | 7.2 ms | — |
| 8 | **594.1 rps** | 9.6 ms | 19.5 ms |
| 16 | 496.0 rps | 20.2 ms | — |
| 32 | 521.9 rps | 19.0 ms | 27.7 ms |

1 アーカイブあたり 2.12 ms CPU、RSS 16.7 MB。上限は同一ホストの Python 製オリジン側
（1 コア 112%、2.02 ms/件）で、webfossil 単体は 1 コアで約 470 アーカイブ/秒。

素材取得は `buffer_unordered` で既定 8 並列。RTT が効く実網では並列化が支配的で、
40 ms/リクエストを注入したオリジンでは 1 本あたり 212.6 ms → 87.4 ms（4 クライアントで
16.9 → 40.2 rps、2.4 倍）。RTT がほぼ 0 の同一ホストだけは接続生成コストが勝つため
`WEBFOSSIL_RESOURCE_CONCURRENCY=1` で逐次に落とせる（1..=32 に clamp）。

### 取得を拒否された頁は、ブラウザに取りに行かせる

Google マップの当別駅（`https://www.google.com/maps/place/...`）は、`curl` でも Chrome でも 200 なのに、
アプリの `reqwest` では必ず `403`（1,103B の拒否頁）になっていた。原因はヘッダでも UA でも
HTTP/1.1 でもなく **rustls の TLS 指紋**だった（`examples/fetchvariants.rs` の 4 変種
＝素・`http1_only`・Chrome 相当の `sec-ch-ua`/`sec-fetch-*`・両方、すべて 403）。

- 検出: `src/fetch.rs` の `get` は `!status.is_success()` のとき `Refused { status, url }` を返す
  （`Display` は従来の「upstream returned HTTP 403（サイト側が自動取得を拒否しました…）」のまま）。
- 取り直し: `src/service.rs::create_archive` は `401 | 403 | 429` かつ `render::mode_label() != "off"`
  のときだけ拒否を `refusal` に退避し、空の `Fetched` を合成して描画経路へ合流する。
  `render_document` の `let forced = source.is_empty();` が `want_render` を真にするので、
  素の HTML が 0 バイトでも「薄い頁」判定に落ちずに Chrome で開く。
- 失敗時: 描画が得られなければ退避しておいた拒否をそのまま返す（空の魚拓を成功として保存しない）。
  描画 off・Chrome 不在・取得の失敗は従来どおりエラー。
- サイト名では分岐しない（`fetch` の一般則）。**保存済みの 403 頁は取り直しが要る。**

実測（当別駅）: `201`・26.9 秒・素材 284 本。以前は同じ URL が `502` で、DB に行が 1 つも
作られていなかった。

## エージェント面

「実体の無いものは広告しない」を規約にして、下の URL はすべて実応答で検証済み。

| 経路 | 内容 |
| --- | --- |
| `/llms.txt`, `/llms-full.txt` | 入口と詳細（Markdown） |
| `/openapi.json` | OpenAPI 3.1.0 |
| `/mcp/server-card` + `POST /mcp` | MCP Server Card（SEP-2127、`application/mcp-server-card+json`）と MCP 本体（JSON-RPC 2.0 / `2026-07-28` と `2025-06-18`。`server/discover`・`archive_url` `get_archive` `read_archive` `delete_archive`） |
| `/.well-known/agent-card.json` + `POST /a2a` | A2A 1.0.0（`supportedInterfaces`、`message/send`） |
| `/.well-known/api-catalog` | RFC 9727 `application/linkset+json; profile=…` |
| `/.well-known/ai-catalog.json` | `specVersion: "1.0"` の `entries[]` から MCP カードへ |
| `/.well-known/agent-skills/index.json`, `/.well-known/agent-skills/webfossil-archive/SKILL.md` | エージェント向け手順書（discovery 0.2.0、`digest` 付き） |
| `/auth.md` | 認証（削除トークンの Bearer 方式） |
| `/robots.txt`, `/sitemap.xml` | AI クローラ別グループ・Content-Signal・Sitemap |
| `/.well-known/security.txt`, `/contact.txt`, `/security-policy.txt` | 連絡先・方針（`Expires` は応答時に +180 日で生成） |

ホームと API には `Link: <...>; rel="api-catalog"` などの発見ヘッダを付ける。
コンテンツ Negotiation: `/a/{id}` は `Accept: text/markdown` で Markdown、
`Accept: text/plain` でテキストを返す（`Vary: Accept`）。ブラウザの既定 Accept は HTML のまま。

### API

| メソッド | 経路 | 備考 |
| --- | --- | --- |
| POST | `/api/v1/archives` | `{"url":"...","mode":"snapshot|text"}` → 201 + `delete_token` |
| GET | `/api/v1/archives/{id}` | メタ JSON |
| DELETE | `/api/v1/archives/{id}` | `Authorization: Bearer <delete_token>`。204 / 403 / 404 |
| GET | `/a/{id}` | HTML（Accept で MD/TXT） |
| GET | `/a/{id}/markdown`, `/text` | 常にその形式 |
| GET | `/api/v1/search?q=…` | 本文検索（FTS5 trigram、3 文字以上。2 文字以下は LIKE へ自動 fallback） |
| GET | `/api/v1/archives?limit=…&offset=…&host=…&url=…` | 新しい順の一覧（メタ JSON）。`host` でサイト別、`url` で URL 完全一致に絞れる |
| GET | `/api/v1/archives/{id}/resources` | その魚拓が取り込んだ素材の一覧 |
| GET | `/search?q=…`, `/recent` | 同じ検索・一覧の HTML 面 |
| GET | `/host/{host}` | そのサイトの魚拓履歴（作成日時降順）。各魚拓頁のホスト名と nav の「同じサイト」から辿れる |
| GET | `/url/{url}` | その URL ちょうどの魚拓履歴（作成日時降順）。魚拓頁の nav の「同じURL」と本文上の履歴チップから辿れる（`url` はパーセントエンコード） |
| GET | `/a/{id}.zip` | 自己完結パッケージ。展開して `index.html` を開けば、このサーバ無しで読める |
| GET | `/r/{sha256}` | 素材。`immutable` で 1 年キャッシュ |

削除は存在しない ID でもトークン不正なら 403、トークンが正しく ID が無ければ 404。
ID の存在を推測させないための可視性の揃え方で、トークン照合は定数時間比較。

### 自己完結パッケージ（`/a/{id}.zip`）

魚拓はふだん `data/pages/<id>.html` と `data/blobs/<hash>` と SQLite に分かれて置かれている。
このサーバが消えると読めなくなるので、1 魚拓 = 1 ファイルに畳んだものを `GET /a/{id}.zip` で出す。

中身は `index.html` / `resources/<sha256>.<ext>` / `style.css` / `page.md` / `text.txt` / `meta.json` / `manifest.sha256`。
展開して `index.html` を開けば、そのままオフラインで読める（`manifest.sha256` は全件の検証用）。

- `index.html` は保存 HTML の**派生コピー**。保存物そのものは書き換えない（配信時補正の原則を守る）。
  書き換えるのは参照だけ: `/r/<sha256>` → `resources/<sha256>.<ext>`、`/style.css` → `style.css`、
  自前バーの `/a/<id>` → `index.html`、`/markdown` → `page.md`、`/text` → `text.txt`。
- 文字素材（CSS / SVG）の中の `/r/...` も兄弟名 `url(<sha256>.png)` に畳む。畳めなかった参照は
  `meta.json` の `dangling_refs` に件数で残す。
- ZIP は自前で書く（local / central / EOCD を直接組み立て、deflate は縮むときだけ・CRC32 は crc32fast）。
  外部 crate を増やさないため。Zip64 は非対応なので 4 GiB を超える魚拓は作れない（上限 384 MiB で切る）。
- 応答は `Content-Type: application/zip`、`Content-Disposition: attachment; filename="webfossil-<id>.zip"`、
  `X-WebFossil-Sha256` にパッケージ全体のハッシュ。

導線は 2 通り: `/a/{id}` に `.zip` を付けた形と、`/a/{id}/package.zip`（`/a/{id}/markdown` と同じ段の形）。

実測（nicovideo の魚拓 61 素材）: 66 ファイル・5,189,553 バイト、
`sha256sum -c manifest.sha256` は 65/65 一致、参照される素材 19 種すべて実在、
展開物を `python3 -m http.server` で配信して 1440x900 で目視し、無装飾だった旧版と違って
ロゴ・ヘッダー・ヒーロー画像・ニュース一覧まで本物と同じ見た目で出ることを確認。

つまずいた点: HTML 側は `resources/` を前置し、zip 内の実体も `resources/` の下に置く必要がある。
片方だけ直すと `resources/resources/<hash>.css` になって CSS が 404 し、
ロゴが巨大な黒三角・本文が素のリストまで崩れる（テストの `contains("resources/<hash>.png")` は
部分一致なので、この二重前置を通してしまう。`resources/resources` の否定 assert を足した）。

### 固定性の台帳（`data/ledger.jsonl`）と検算

パッケージは「1 魚拓を持ち出せる」形だが、持ち出したものが**取得時から変わっていない**ことは別に示す必要がある。
そこで取得のたびに 1 行を `data/ledger.jsonl` へ追記し、全行が鎖でつながる台帳にしている。

- 1 行 = 1 取得。`id` / `url` / `final_url` / `captured_at` / `html_sha256` / `resources` / `resource_bytes` /
  `prev` / `hash` を持つ。`hash` は `hash` 以外の本体を JSON 化して sha256 を取ったもの、
  `prev` は 1 つ前の行の `hash`（先頭は 64 個の 0）。
- 行の書き換え・挿入・削除は、その行以降の `prev` が合わなくなるので鎖の検算で必ず露見する。
- 追記に失敗しても魚拓自体は成功扱いにする（`eprintln!` で警告だけ）。台帳の不調で取得を巻き込まない。
- **台帳より前に取った魚拓は `not_in_ledger` として数えるだけで異常にしない**。
  台帳の導入は途中からなので、「無い＝壊れた」にすると過去の魚拓が全部故障扱いになる。
- **削除した魚拓は「削除の印」の行を残す**。削除時に `ledger::tombstone` が最新の行を複製し
  `html_sha256` を空文字にして追記する。検算は最新行が削除の印なら頁の有無を問わないので、
  正しく消えた魚拓を欠落扱いにしない（鎖は壊れない）。台帳に無い id へは印を付けない。
- **台帳導入前の魚拓は `--ledger-backfill` で後から封じる**。DB に残っている魚拓のうち台帳に無いものへ
  現在の保存物の hash で行を付け（`ledger::seal_missing`）、DB に無いのに台帳にある孤児へ削除の印を付ける。
  追記専用なので、誤って付けた印も `reseal` が実 hash の行を足して上書きできる。
  実測: 331 件を補充し孤児 1 件に印を付け、`--verify` は終了コード 0（363 行・頁 361 件・素材 13,761 個すべて一致）。

見る口は 3 つ。

| 口 | 何を見るか | 異常のとき |
| --- | --- | --- |
| `GET /api/v1/ledger?limit=N` | 新しい N 行（既定 20・最大 500）と鎖の状態 | 常に 200（読むだけ） |
| `GET /api/v1/verify` | 鎖 + 台帳にある頁の sha256 | **409** `{"healthy":false,…}` |
| `GET /api/v1/verify?blobs=1` | 上に加えて素材 1 個ずつの sha256 とサイズ | **409** |
| `webfossil --data ./data --verify` | 同上（深い方）を JSON で出して終了 | **終了コード 1** |

`report` の見方: `chain{entries,ok,broken_at,last_hash}` / `pages_checked` / `pages_missing` / `pages_mismatched` /
`blobs_checked` / `blobs_bad` / `not_in_ledger`。`healthy` は鎖が繋がっていて、
`pages_missing`・`pages_mismatched`・`blobs_bad` が空のときだけ true。

実測（3 通りの改竄を順に仕込んで戻した）: 頁を 1 バイト書き換える → 409・`pages_mismatched` に当該 id・終了コード 1。
台帳の 1 行を書き換える → 409・`chain.ok=false` / `broken_at=1`・終了コード 1。
頁を退避する → 409・`pages_missing`。いずれも戻すと 200 に復帰した。
素材まで見る検算は 13,162 個（実測 1.7 秒）を照合し、`sha256` とサイズが全数一致した。

### 持ち出し束（--export / --import）

サーバも DB も無い状態から戻せるように、全件を「そのまま読める束」と「戻すための束」に書き出せる。

- `webfossil --data ./data --base http://127.0.0.1:8099 --export <DIR>` は `zips/<id>.zip`（自己完結 ZIP、
  `saved.html` は生の保存 HTML）・`meta.jsonl`・`index.html`（ブラウザで開ける目次）・
  `source/webfossil-src.zip`（Cargo.toml / Cargo.lock / README.md / src）・`HOW-TO-RESTORE.txt`・
  `manifest.sha256` を書く。
- `webfossil --data <新しい保存先> --import <DIR>` は ZIP を読み、素材・頁・メタ・台帳を作り直す。
  保存先が無ければ自分で作る。既にある id は飛ばす。delete_token は束に入れず、復元先の
  `import-tokens.txt`（0600）へ新しく発行して書く（束を配っても削除権は移らない）。
- 束の中の素材は ZIP 内の相対参照へ畳んである（展開してそのまま開ける）。畳むと内容ハッシュが
  変わる素材は `original/<sha256>` に原本も同梱し、import はそちらを使う（検算が原名と一致する）。

実測: 333 件・resources 37,915（延べ）・1.9 GB・manifest 337 行・`sha256sum -c` 全件一致・
import 333 件 skipped 0・復元先 1011 MB・`--verify` で `blobs_bad` 0 / `not_in_ledger` 0。
復元先で初回起動すると `refresh_stored_chrome` が頁の外枠（取得時刻の表示）を起動時刻で作り直す
（`CHROME_VERSION` の一度きり）。本文と素材は変わらない。この書き換えは改竄ではないので、
`ledger::reseal` が新しい頁ハッシュを台帳へ追記し、検算は id ごとの**最新行**だけを見る
（古い行は鎖として残る）。実測: 復元 333 件の初回起動で 333 行を追記し、chain 666 行・
`--verify` 緑・`pages_mismatched` 0・`blobs_bad` 0、頁と素材は原本と同じ大きさで配信された。

## 構成

    src/util.rs       ID・トークン・ハッシュ・時刻・エスケープ・文字コード判定
    src/db.rs         SQLite（WAL）。archives / resources / archive_resources
    src/fetch.rs      SSRF 対策付き HTTP クライアント（IP ピン留め・手動リダイレクト）
    src/sanitize.rs   無害化・素材抽出・本文テキスト化・Markdown 化
    src/service.rs    取得→無害化→保存の組み立て、頁キャッシュ（TTL 300s / 256 件）
    src/templates.rs  自前ラッパー（元 head は使わない）・一覧/検索頁・CSS
    src/render.rs     ヘッドレス Chrome での JS 描画（CDP ダンプ + UA 偽装）
    src/agent.rs      llms.txt / OpenAPI / MCP / A2A / well-known の本文生成
    src/routes.rs     axum ルータ、Accept 交渉、DELETE、セキュリティヘッダ
    src/package.rs    自己完結 ZIP の組み立て（自前で local/central/EOCD）
    src/ledger.rs     固定性の台帳（追記・鎖の検算・頁と素材の照合）
    src/bundle.rs     持ち出し束の書き出しと復元（--export / --import）
    src/bin/loadgen.rs  同梱のロードジェネレータ

保存は `data/webfossil.sqlite3` + `data/blobs/<先2桁>/<次2桁>/<sha256>`（内容アドレスで重複排除）
+ `data/pages/<id>.{html,md,txt}`。原本も素材もハッシュで共有する。

### SSRF

名前解決した IP を検査し、`resolve_to_addrs` でその IP に固定して接続する（TOCTOU 回避）。
リダイレクトは手動で最大 5 ホップ、各ホップで再検査。既定で private/loopback/link-local を拒否し、
`--allow-private` を明示した時だけ許可する（ローカル検証用）。上限は HTML 8 MiB、
素材 512 点・各 8 MiB・合計 64 MiB、接続 10 秒・全体 25 秒。

1 点の上限を 3 MiB から 8 MiB に広げたのは、Google の製品ロゴ SVG が 3.18 MiB あり
（one.google.com の Gemini アイコン）、超えた分が保存できずに `img` の `src` が落ちて
アイコンだけ欠けたため。総量は合計バイト上限が抑えるので、1 点の枠はここまで緩めてよい。
本数の上限は「1 頁に数百枚のサムネイルを並べるランキング／一覧系」で 48 点では
足りず、半分以上の `img` が `src` を失って空欄になったため広げた
（ikioi-ranking.com は unique 439 枚）。実質の歯止めは合計バイト数のほう。
素材の予算は URL 順ではなく**種類の優先度**（CSS → 画像 → メディア → JS）で配分する。
MediaWiki のように CSS が長いクエリ付き URL（`/load.php?...`）で後方に並ぶ頁でも、
レイアウトを担う CSS が最初に確保される（これが無いと頁が素の serif に崩れる）。

## ログイン必須の頁は、ボランティアの拡張が代行する

- 通常取得はログインしていないため、会員限定・ログイン後だけ描画される頁は魚拓できない。
  その頁は、拡張（`ext/`、MV3）を入れた人のブラウザが描いた形のまま送ってもらう。
  拡張は表示中の頁の `document.documentElement.outerHTML` と、その頁に届く cookie を
  `POST /api/v1/capture` で送り、返ってきた魚拓を新しいタブで開く。
- 受け口は `src/routes.rs` の `capture_api`（この受け口だけ body 上限 16MiB、他は 64KiB のまま）。
  仕上げは通常取得と共通の `finish_capture`（`src/service.rs`）で、描画と素材の先取りだけを飛ばす。
  素材取得は `create_from_upload` が受けた cookie をその場限りで使い、
  **cookie は保存もログ出力もしない**（値は保持せず、本数だけログに残す）。
- 検証（`http://127.0.0.1:8099/api/v1/capture` へ 80,185 バイトの HTML と cookie 1 本を POST）:
  201 で魚拓 `8NLwn89bCUNBKxCd6nt8jw` ができ、素材 1 点（画像）が `/r/<hash>` として保存され、
  cookie の値は保存 HTML にも DB にも残っていないことを確認した（検証用の魚拓とファイルは撤収済み）。

## 制約

- CSS の書き換えは深さ 2・256 参照まで。3 段目以降の `@import` や、CSS 内で組み立てられる
  動的な URL（`url(var(--x))` など）は取り込まない（CSP の `img-src 'self'` により外部への
  読み込みは起きない）。
- `srcset` の候補は取得できたものだけ残す（404 の候補は黙って間引く）。HLS/DASH の
  プレイリスト（`.m3u8`・`.mpd`）は取得できても単なるファイルとして保存するため、ストリーミング
  再生はできない（`<video src>` の直接ファイルは再生できる）。
- JS 描画はヘッドレス Chrome の起動コストを含むため、1 件あたり 0.9〜1.7 秒かかる
  （素の HTML だけなら 0.1〜0.3 秒）。描画が要らないと分かっている相手には `--render off`。
- 描画後の DOM は「その時点の見た目」なので、Cookie バナー・QR コードのような
  JS 生成のオーバーレイは保存されない（除去対象）。また描画は非ログイン状態で行うため、
  ログイン必須の UI（X の左ナビのメニュー等）は元ページでも出ない。
- 配色は取得時のライト固定。元サイトが `prefers-color-scheme` で出し分けている見た目は
  ダーク側を保存しない（閲覧者の OS 設定に左右されないようにするため）。
- 認証・マルチテナント・レート制限は無い。公開するなら前段に置くこと。
- 保持期間・容量の自動削除は無い（`DELETE` とファイル削除のみ）。
- 同時実行の素材取得は最大 `WEBFOSSIL_RESOURCE_CONCURRENCY` 本。上流に優しい既定 8。
- 取得できなかった画像は属性ごと落とす。`src` も `srcset` も無い `<img>` は CSS で非表示に
  するが、`alt` は HTML に残すので本文抽出・Markdown 化・AI からの参照は効く。
- 履歴（`/host/`・`/url/`・`?host=`・`?url=`）の照合キーは `util::url_key` で正規化する。
  WHATWG 直列化（ホスト小文字化・既定ポート省略・非 ASCII のパーセントエンコード）なので、
  `/wiki/メインページ` と `/wiki/%E3%83%A1...` は同じ魚拓列に集まる。

#### 凍結した枠の親のクリップは、差し替え時に外す

`freeze_iframe_frames` は大きな iframe を撮って `<img data-gy-frame>` に差し替える。差し替え後の img は
親要素の `overflow: hidden`（`.bx-viewport` 等）で切り取られて背景が消えていたため、
`IFRAME_REPLACE_JS` で親の overflow を `visible !important` にし、静止画がクリップされないようにする。

#### 枠の写し取りは、重なる文字や操作子を一時的に隠して撮る

`Page.captureScreenshot` はページ表面を撮るため、iframe の上に重なる見出しやボタンまで
焼き込み、配信時に DOM の文字と二重になっていた。写し取りの直前に対象の枠とその祖先以外を
`visibility: hidden !important` で消し（`IFRAME_HIDE_JS`）、撮り終えたら必ず戻す（`IFRAME_SHOW_JS`、
撮り損ねても戻す位置に置く）。レイアウトは変わらず、焼き込みは動画フレームだけになる。
entry.uuum.jp の再取得（`voHuS6D7E1UmhuHv5NDVOQ`）で、魚拓スクリーンショットと凍結 img 単体
（`/tmp/gyw/frame_fixed.jpg`、1446x813）の両方で二重表示の消失と焼き込み無しを確認済み。

#### 枠の写し取りは窓との交わりだけにし、配信時は .g-page 基点に合わせる

枠が窓（1360x900）より広いとき、頁座標の矩形でそのまま撮ると窓の外側が白く焼かれ、
右端に白帯として残った。写し取りは「枠矩形 ∩ 窓矩形」だけを `captureBeyondViewport: false` で
撮り、交わりの大きさとずれ（`window.__gyFrameClip`）を差し替え側へ渡して、その位置に静止画を置く。

配信時も、親（`#tubular-container` 等）が高さ 0 に潰れている頁では `height: 100%` が
頁全体の高さになり絵が潰れる。配信側スクリプトの `fitFrames` は親からはみ出す凍結 img を
`.g-page` の左上原点・幅・元の高さに固定し直す。entry.uuum.jp の再取得
（`ZhZHOyqF3zyy3hDFvuZ2KQ`）で img 矩形 [8,84,1424,813] とスクリーンショットを確認し、
右端の灰帯・白帯の消失とヒーロー写真の全面表示を確認済み。

#### 凍結枠の祖先が狭幅で消えている頁では、配信時に起こして窓高へ合わせる

保存CSSのメディアクエリが凍結元の器（#tubular-container 等）を狭幅で display:none にする
頁では、ライブでは実行時のJSが表示を取り戻すが魚拓では死んだまま消え、凍結 img が
0x0 に潰れていた。配信側の fitFrames は .g-page までの祖先の display:none を
block !important で解除してから配置し直す。

また、背丈が窓に近い凍結枠（ヒーロー背景など）は取得時の高さに固定すると、背の高い窓で
下に帯が出る。初回の高さを dataset.gyH に保存し、初回高さが窓高の6割以上ある枠だけ
（dataset.gyTall）、高さを max(取得時高さ, 窓高/scale) にする。縮小にも追随させるため
初回値を保持する。entry.uuum.jp の魚拓 ZhZHOyqF3zyy3hDFvuZ2KQ で、1920幅では
img 矩形 [8,84,1904,993]（窓高993に追随・灰帯なし）、500幅では [8,144,484,813]
（消えていたヒーロー写真が復活）になることをスクリーンショットで確認済み。

#### 凍結画像だけ伸ばすとヒーロー節からはみ出す。同じ上端・同じ背丈の節も伸ばす

窓高への追随（上節）で凍結 img だけ H へ伸びると、元の背丈のヒーロー節の下へはみ出して
次の節に被さる。fitFrames は dataset.gyTall の枠について、親と同じ上端で元の背丈と
同じ要素（まず .g-page の子、無ければその最外側の候補）を節側のアンカーとして探し、
dataset.gyH に元の背丈を保存した上で高さを H に合わせる。祖先探索では当たらない頁が
あるため兄弟側も見る。entry.uuum.jp の魚拓 bQRXh1XlHUev7N_Dk-JEQA で、1920x1080 では
HEADER 下端と画像下端が 1077 で一致し、1440x900 では従来どおり 897 で一致することを
スクリーンショットで確認済み。

#### 窓が取得時より低いと、ヒーロー側の箱を先に採って伸ばす

上節のアンカー探索（背丈が元の高さと一致する要素）は、窓高より低い窓では当たらない。
ヒーロー側の箱は100vhで窓高にしかならず、取得時の背丈（例: 813px）と合わないため、
画像だけが813pxで残り、窓高768pxの箱の下へ45pxはみ出す（1024x600 では213px）。
対策として、同じ上端で背丈が窓の半分以上・H未満の .g-page 直下の箱を、背丈一致の
探索より先にアンカーとして採り同じ高さへ伸ばす。窓が取得時以上に高いときはこの箱の
背丈=H なので条件（<H）が偽となり無害。entry.uuum.jp の魚拓 bQRXh1XlHUev7N_Dk-JEQA で、
1366x768 と 1024x600 の両方で画像下端と次節上端が揃い（はみ出し0）、1920x1080・
1440x900 では従来どおりの一致を保つことを、幾何プローブとスクリーンショットで確認済み。

#### ヒーローと同じ上端の直下の箱は全部伸ばし、古い inline 高さの箱は丸める

上節の単一アンカーでは、写真と重なる箱を取りこぼすことがある（ユーザー実環境で、
次の節の1行目が写真の下に隠れる症状として再発）。ヒーローの背丈は窓に依存し、
同じ上端を持つ .g-page 直下の箱が複数ある（本体の節・ヘッダー・背景の幕など）ため、
1箱だけ伸ばしても残りの箱との差分がはみ出しや被りになる。対策として、上端の揃った
直下の箱は全部を同じ高さHへ伸ばし（stretch-all）、窓を縮めたときに前回伸ばした高さや
保存HTML由来の inline height が残る箱（条件: inline height あり・背丈がH超）もHへ丸める
（clamp）。entry.uuum.jp の魚拓 bQRXh1XlHUev7N_Dk-JEQA で、1038x562 の直読みと
1440x900 から縮小した両経路で overlap=0・FEATURES ラベルへの灰帯なしを、幾何プローブと
スクリーンショット（ov_fresh_scrolled.png / ov_resized_scrolled.png）で確認済み。

#### サーバー描画の頁で、描画後の同文を殻と誤判定して描き直さない

追い描画の判定 looks_unrendered は「描画後の可視テキストが素のHTML以下なら殻」とみなしていた。
サーバー描画の頁（SSR）は描画後も素のHTMLと同文になるため、1回目の描画が成功していても
毎回もう1回フルレンダリングして、増えていなければ捨てていた（二重払い）。
殻とみなすのは「描画で本文が半分以下に減ったとき」だけに変えた（text_len*2 < plain_text_len）。
entry.uuum.jp の取得は 16.2秒 → 10.71 / 8.41 / 8.46秒（中央値8.46秒）になり、
保存物は従来と同一（31,422バイト・素材44点）だった。x.com の取得（5.57秒）にも影響なし。

#### ヘッダー直下の案内帯とフッター帯には背景を付ける

魚拓ページの外側の body は元のサイトの body（g-body）なので、自前シェル専用の
body.g-app の暗背景は当たらない。背景を書いていなかった .g-note（ヘッダー直下の案内帯）と
.g-foot（最下部の帯）は透明のまま白いキャンバスを透かし、白く抜けていた。
.g-bar / .g-hist と同じ #0d0c0a を付けて暗色に統一した。実測では .g-foot の背景が
rgba(0,0,0,0) から rgb(13,12,10) になり、上部・下部のスクリーンショットでも白帯の消失を確認した。

#### 埋め込み動画の背景は、素材として取り直して自動再生させる

entry.uuum.jp のヒーローは YouTube 動画を背景再生していたが、凍結枠は静止画だったため
魚拓では動かなかった。取得時に iframe の動画IDを data-gy-ytid として刻印し（cdp.rs）、
保存時に yt-dlp で 360p 無音 mp4 を取得して素材として保存、data-gy-vsrc で結線する。
配信時は viewer の swapVideos が凍結 img を video（muted / autoplay / loop /
playsinline、poster は凍結 jpeg）に差し替える。保存 HTML は無改変で、刻印は整形前の写しにだけ書く。

長尺の背景動画は先頭 30 秒だけを切り出してループ素材にする（media.rs: 長さを探針し、
120 秒超なら --download-sections \*0-30 を付ける。全長 360p は数十MB・数十秒かかるため）。
実測ではヒーロー動画 j0FEKN6f1z0（1305 秒・360p 全長なら約 75MB）を 1,865,369 バイト・
30 秒に収めた。取得に失敗した場合は静止画のままフォールバックする。再取得
http://127.0.0.1:8099/a/LJABIf4a4nGHPYBeFqD9mA で配信時の再生を確認した（paused=false、
現在位置が 3.70 秒→6.20 秒へ進み、duration 30.03 秒）。

#### FAQ の＋アイコンを押しても開かない頁では、遡る階層を深くする

配信側アコーディオンブリッジ（viewer.rs の __gyAcd）は、クリック位置から見出しを最大
3 階層まで遡って隣の回答部を探していたため、＋アイコンの内側の span から押すと
.acd_target に届かず無反応だった（entry.uuum.jp の FAQ で発生。質問文なら開いた）。
遡りを 6 階層に延ばし、section 等の大きな器は見出し扱いしないガードを付けた。
実測では、アイコンの実クリックで回答が開き、再クリックで閉じ、質問文クリックでも
開くことを CDP の実 pointer イベントで確認した。

#### 頁の背景が透明に落ちている頁は、最後の通常の背景宣言で塗る

サイト側の CSS が「!important な背景宣言（未定義変数を参照するため無効化され unset になる）」と
「通常の body 相当の背景宣言（var(--secondary)）」を併せ持つ頁では、勝つのは !important の方だが
その値は透明に落ちる。ライブでは html 側の背景が背後を塗るため表面化しないが、魚拓では
シェル側の白が透けてしまう（linux.do の魚拓で発生。dark なのに背景だけ白）。
配信側ブリッジ（viewer.rs の paintBackdrop）は、.g-page の computed 背景が透明な頁だけ、
マッチする規則から最後の非 !important な background / background-color 宣言を探し、
.g-page 内の探針要素の inline style で解決して !important で塗る。サイト名・変数名は使わない。
実測では、該当魚拓 http://127.0.0.1:8099/a/7UwoKFYPhmfPVh2-Fxcl1A が dark エミュレーションで
rgb(34, 34, 34)、light エミュレーションで rgb(255, 255, 255) になった（bgfix=1）。
なおこの魚拓の中身自体は Discourse の not-found 頁（元のトピックは消えたか非公開）であり、
再取得しても同じ殻が返ることを確認した。背景の透明な通常頁（宣言が無く塗るものが無い頁）では
何もしない。

#### 高さ 100% の連鎖が潰れた頁は、先頭要素を実高さ px で留める

実行時 CSS を回収できるようになった頁（Twitch の魚拓
http://127.0.0.1:8099/a/jcUngrG83GOseulsPrYGkg）では、配信側で height:100% の連鎖
（.root → absolute の器 → flex の器）が解決されず本文全体が 0 高さに潰れて真っ白になった。
原因は .g-page の高さが min-height 由来で確定高さが無く、.g-page が flex の頁では先頭要素が
flex item になって % の高さが解決できないこと（実測: .g-page へ height:100% を当てても先頭要素は 0px のまま）。
配信側ブリッジ（viewer.rs の anchorChain）は、.g-page の先頭要素が 0 高さで scrollHeight も 0、
かつ子孫に中身がある頁だけを対象に、.g-page を height:100% にし先頭要素を実高さ px でピン留めする
（resize で追従）。絶対配置の子を包むだけの 0 高さの器（凍結ヒーロー枠など）は scrollHeight に
中身の高さが残るため除外される（entry.uuum.jp の魚拓で誤発火し頁が約2倍に膨らんだ実測あり）。
判定は boot 直後ではなく 600ms 置いてから行う。実測では Twitch の魚拓で連鎖が復活して
UI が描画され、entry と長尺頁では発火しないことを確認した。

#### ルートの font-size が rem 基底の頁は、配信側で基底を付け替える

Twitch の魚拓 http://127.0.0.1:8099/a/jcUngrG83GOseulsPrYGkg では UI 全体がライブの 1.6 倍に膨らんでいた。ライブは html{font-size:62.5%} で rem=10px（body 相当は 1.4rem=14px）だが、保存 CSS のスコープ変換で html セレクタが .g-page へ写り、配信側のルートは自前シェルの 16px のままだったため、rem 寸法が全て 1.6 倍になった。

配信側ブリッジ（viewer.rs の fixRootFs）は、保存 CSS の正確に .g-page の font-size 宣言から基底候補（% / px）を拾い、documentElement へ !important で当てる。勝者の単位で .g-page を守る: % 勝者は基底そのものなら変更前の実サイズを、body 由来なら基底比で再計算してピン留めする。em 勝者は基底×係数。rem / var() 勝者は基底変更でカスケード再計算されるため触らない（Twitch の勝者は var(--font-size-base) で、基底を 10px に付け替えただけで 14px に戻った）。

CSSOM 走査では CSSStyleRule の cssRules（ネスト用・空でも真）を再帰と本体処理に分ける必要がある（本体を処理せず素通りする実測あり）。基底候補が無く従来と同値の頁では何もしない。実測では Twitch の魚拓が html 10px / .g-page 14px / rem 10px（修正前は 16px / 22.4px / 16px）になり、entry.uuum.jp の魚拓では発火せず 16px のままだった。

#### 先頭の aria-hidden 箱は本文の先頭扱いしない（anchorChain）

配信側ブリッジの anchorChain は、.g-page の先頭の描画要素が 0 高さで子孫に高さがある要素を含めば「高さ 100% 連鎖で潰れた先頭」と判定し、.g-page の高さを !important でピン留めする。Airbnb の魚拓では先頭が `<div aria-hidden="true" id="site-skip-links">`（スクリーンリーダー向けスキップリンクを抱える、正当に 0 高さのユーティリティ箱）で、この述語に誤って一致した。結果、本文全体が画面高 813px 分だけ下へ押し出されて真っ白表示になった（保存 HTML に inline style は無く、付与は配信時 JS）。修正は、先頭探索のスキップ条件（LINK/STYLE/SCRIPT）に aria-hidden="true" を同格で加えること。aria-hidden の箱は本文の先頭ではない。実測では先頭 DIV が rect 高さ 0・inline style 無しに戻り、ヘッダーが y=0 から始まることを probe で確認し、上部帯の非白画素も 48/120 点まで回復した。テスト 63/14/66 passed、再起動後 HEALTH 200。対象: http://127.0.0.1:8099/a/Vk92avI18uBFmBmbmKAq1w

#### 素の取得が 5xx で拒否された頁も、ブラウザで取り直す

Amazon.co.jp の検索結果は、素の HTTP クライアント（reqwest）への応答だけが HTTP 503 で即拒否され、魚拓が 502 fetch_failed になった（0.19 秒で失敗）。同じ URL をヘッドレス Chrome で開くと普通に描画できることを実測で確認した。既存の「拒否されたらブラウザで取り直す」フォールバック（src/service.rs の create_archive）は 401 / 403 / 429 しか対象にしておらず、503 は素通りしていた。対象に 500 / 502 / 503 / 504 を加えた。ブラウザでも描けなければ従来どおり元の拒否を返すので、損は遅くなるだけ。実測では Amazon 検索（ワイレスイヤホン）が 201 で保存でき、タイトル「Amazon.co.jp : ワイレスイヤホン」・素材 505 点・3.28 MB、魚拓側でも商品一覧と画像が揃って表示された。テスト 63/14/66 passed。対象: http://127.0.0.1:8099/a/YKx4FK8CbsLAH5w8oMl31Q

#### sweep3 の3件（YouTube 候補凍結・Yahoo 幅膨張・Spotify 本文消滅）を直す

YouTube の検索結果では、検索候補の箱（role=listbox）が開いたまま凍結されていた。フォーカス中の入力にぶら下がる候補は、取得の時点で閉じておくのが正しい。take_dom の冒頭で Escape の keydown を送って blur する dismiss_focus_ui を足した。取り直した魚拓では候補箱は hidden・display:none の閉じた状態で保存され、画面にも候補は出ていない。

Yahoo! JAPAN では #wrapper が 990px 固定のはずが 1581px に膨張していた。ライブは html の font-size が 62.5%（=10px）で、70.6em の幅規則が 990px になる。配信時に .g-page へスコープされた html と body の規則が競合し、1.4rem が勝って 22.4px になるのが芯で、fixRootFs（viewer.rs）はルートを 10px に当て直して再計算させる仕掛けだが、基底候補の選択が reset.cc の font-size:100% を先に拾って 16px のまま早期 return していた。候補はセレクタ単独が正確に .g-page の規則からのみ取るよう限定した。取り直した魚拓では html=10px・.g-page=14px・#wrapper=990px になり、左カラムも元に戻った。

Spotify では本文（人気の楽曲など）を包む器が display:none になって中央が空いていた。ライブ CSS の `body>div:not([id],[class]){display:none}` は body 直下の要素だけを隠す規則だが、scope_selector がルート剥がし後に直後の子結合子を落として `.g-page div:not([id],[class])` にワイド化していた。剥がし時に結合子（> + ~）を保持するよう直した。取り直した魚拓では人気の楽曲・人気のアーティストが表示された。テスト 63/14/66 passed。

対象: http://127.0.0.1:8099/a/vHRN66MvmS59sXlYeG98Lg ・ http://127.0.0.1:8099/a/oFqmrSVh3QA66mFXq7rsPA ・ http://127.0.0.1:8099/a/-I_i17_F0z29IAR3s9Md5w

#### sweep4（NHK・GitHub・TVer・じゃらん）を直す

NHK のトップでは、本文の先頭扱いで高さをピン留めする anchorChain が、絶対配置のスキップリンクを本文と数えていた。in-flow の子孫だけを数えるよう限定し、pinTop は上で並ぶ帯の高さを差し引いて自己膨張を止めた。取り直した魚拓では先頭が高さ 0 にならず、本文が上から始まる。

GitHub のヒーローは、出現アニメーションの開始状態（opacity:0）が凍結されていた。配信側の revealFrozen は、画面に出ている in-flow 要素のうち中身のあるものだけ opacity:1 を !important で当てる（再入ガード付き）。取り直した魚拓ではヒーロー文が表示される。

TVer では遅延読み込みのまま止まった画像が空白になっていた。配信側の eagerLazy は、読み込み完了していない遅延画像を eager へ切り替える。実測では可視画像 46 件の未完了が 0 件になった。

じゃらんのトップは、素の HTML が厚い（可視テキスト 86,680 字）ため描画判定が全て false で、JS 注入でしか存在しないヘッダー・地図・ホテル一覧が欠けたまま保存されていた。document.write を使い、<header> を持たない頁はスクリプト駆動と判定する一般則を looks_script_driven に足した（要素数 60 以上が条件）。取り直した魚拓ではじゃらんロゴと緑のヘッダー、ホテル一覧が描画され、ライブと一致した（地図画像の表示サイズ 0・エリア 45 件もライブ側と同値で、地域タブで切り替わる仕様どおり）。テスト 63/14/66 passed。

対象: http://127.0.0.1:8099/a/CW5h3ZUihW1oH3EYBuJCtw ・ http://127.0.0.1:8099/a/GVXj4jhgv3ko7TcgN4_Mrg ・ http://127.0.0.1:8099/a/rttDmwYAIPGu0npBsCJf_Q ・ http://127.0.0.1:8099/a/TfHj7aQjz8_YRT35xW9p_A

#### sweep5（booking.com のテーマ変数・The Verge の画像取りこぼし）を直す

booking.com では、根要素の data-bui-theme 属性が消毒で落ち、CSS 変数 --bui-* が解決できずテーマが崩れていた。属性だけで始まる先頭コンパウンド（[data-bui-theme=light] 形式）は、スコープ時に自己形へ書き換えても元の属性を参照して壊れるため、元の属性名で判定する形に直した。あわせて、html/body の data-* のうち値が短い識別子トークンのものは、配信時のラッパー要素へ載せ直すよう service 側に足した。取り直した魚拓ではテーマが解決され、ライブと一致した。

対象: http://127.0.0.1:8099/a/kwXRgspTV35tf1ae5Cxeww

The Verge では画像の src ごと消えていた。原因は素材予算の食い潰しだった。ユニーク URL は 1,936 件あり（srcset の各幅の変種を含む）、512 件の枠を「種類の順 → URL の辞書順」で切ると、変種が枠を食い、肝心の src 本体（ヒーロー画像はソート 1,090 番目）が枠の外に出ていた。ResourceRequest に primary フラグを足し、sanitize 側では srcset 変種だけを非 primary、直接参照される URL（img src・link・script・CSS 参照など）を primary として収集し、取得順を「種類 → primary 優先」に変えた。枠に収まらなかった変種は間引きに任せ、src 本体は残る。取り直した魚拓では img 283 件すべてに src が付き（修正前は 282 件中 99 件）、全件が実際に読み込まれることを確認した。テスト 63/14/67 passed。

対象: http://127.0.0.1:8099/a/UGiwclL9TLX59NDZ7XUeKA

#### sweep5 残件その2（Medium の本文が画面外へ押し出される問題）を直す

Medium トップの魚拓では、プライバシーバナー（Ketch）の根要素 #lanyard_root に配信時に `height: 813px !important` が刻印され、本文（Human stories & ideas のヒーロー）が画面1枚分下へ押し出されていた。保存HTML自体は正常で、刻印は配信側 viewer の pinTop によるものだった。pinTop は「高さが潰れた先頭要素」を検出して画面高へピン留めするが、その「フロー内に本文があるか」の判定が要素自身の position だけを見ていたため、fixed バナーの内側にある static のボタンや文字を本文と誤認した。判定を祖先まで遡るよう直し（絶対配置要素の内側の子孫はフロー内と数えない）、刻印されなくなった。既存魚拓のまま直る（取り直し不要）ことを実測し、NHK（pinTop の本来の対象）でも回帰なしを確認した。テスト 63/14/67 passed。

対象: http://127.0.0.1:8099/a/rTbuKCG2RQeI5vE5cvQFCg


#### sweep6（zenn.dev の右半分を覆うグレーの膜）を直す

zenn.dev トップの魚拓では、右側だけがグレーの膜で覆われていた。膜の正体は ReactModal の backdrop（.nT4c5a_overlayBase）で、fixed・半透明（rgba(36,45,51,0.25)）・幅420px・高さ8876px。中身のログイン dialog（ReactModal__Content）はその中央（y=4337）に置かれて画面外にある。配信側 viewer の clampVeils は「幅が画面の9割以上」の覆いだけを1画面分へ戻すため、この狭い帯は素通りしていた。clampVeils に狭い帯の分岐を追加した（幅200px以上・画面幅の9割未満・高さ2画面超・半透明度0.6以下）。この帯は中身ごと残骸なので操作子・テキストの有無で弾かず display:none で隠す（広い方の覆いは従来どおり）。既存魚拓のまま直ることを実測した。テスト 63/14/67 passed。

対象: http://127.0.0.1:8099/a/Dj6TnuV94k7eCI_YCesYBw

#### sweep7（Stack Overflow の CSS が丸ごと入らない問題）を直す

Stack Overflow の魚拓では本体の CSS（stacks.css など）が1本も入らず、無地の素の HTML になっていた。サーバログでは stackoverflow.com/Content/* と i.sstatic.net の取得が全て 0B（失敗）で、curl では同 URL を普通に取れるため、自前の HTTP クライアント（reqwest/rustls）の TLS 指紋を弾いていると確定させた。そこで素材取得で失敗したもの（CSS を先に、次に画像、上限付き）を、対象 URL 自身を開いた Chrome の文脈で取り直すフォールバックを素材取得段に足した（ページ内 fetch→base64 で返す）。保存HTMLは無改変で、取り直し分も通常の素材と同じ置き場所に入る。取り直した魚拓では stacks.css 830,743B・primary.css 383,641B が curl 実測とバイト一致で入り、トップバー・サイドバー・コードの色までライブ通りになった。テスト 66/14/67 passed。

対象: http://127.0.0.1:8099/a/s5g4x99vG-KrNyUxRMQVgA

#### sweep7 その2（NY Times 帯のクリップと cinemagraph の黒矩形）を直す

NY Times トップの魚拓では、上部いっぱいの購読帯（高さ270px）が上半分しか見えず、その下で白く間延びしていた。帯の実体は Google Ad Manager の iframe で、取得時に静止画化した際 in-flow の iframe を外すと親コンテナ（高さ271px）が潰れ、静止画が見切れた。配信側でクリップ祖先（overflow:hidden のコンテナ）が画像下端より短く潰れた場合に画像下端まで戻すとともに、取得側 IFRAME_REPLACE_JS でも枠を外す前に祖先の高さを控え、縮んだ分を戻すようにした。帯は270px全面（山写真＋青い購読ブロック＋「SUBSCRIBE NOW」まで）見えるようになった。

右カラムの「Sunny Florida Backgammon Club」の動画も黒矩形になっていた。素材化動画は保存時に preload=none が付いておりフレームが読まれなかったため、配信側で素材化動画（src が /r/ 始まり）の preload を外し muted を明示する fixLocalVideos を足した。修正後は動画が実際に再生中であることを実測した（canvas 輝度 avg=94、currentTime が進行）。テスト 66/14/67 passed。

対象: http://127.0.0.1:8099/a/EDWcZ3GMbcKCMeWEbvhjtw


#### sweep7 その3（Excalidraw の焼き付け写真が潰れる）を直す

対象は http://127.0.0.1:8099/a/PwGYlN_nHuEfsaXfyDEnOA （https://excalidraw.com/）。
画面の大半を占める canvas の焼き付け（fill 分岐）は置き場所と写真の両方へ `height: 100% !important` を刻んでいた。ライブでは祖先の高さチェーンが効くので問題ないが、保存側ではスコープ化でチェーンが切れ、消毒で canvas 要素が落ちると親の高さが 0 になり、焼き付け写真が 1400x0 に潰れた。空のボードは白なので偶然正しく見えたが、描画入りの canvas では絵が丸ごと消える潜在バグだった。
修正は一般則：fill 分岐で置き場所と写真へ `min-height` に切り取り範囲の高さ（ch px）を床として刻む。チェーンが生きていれば 100% が勝ち、切れていれば床で潰れない。
検証：再取得で焼き付け写真が 1400x813 に戻り、Google マップの再取得でも黒帯なし・マーカー整合を確認。テスト 66 / 14 / 67 passed。

#### sweep7 その4（pixiv サムネイルが Referer 無しで 403）

対象: http://127.0.0.1:8099/a/yKwtQurQaICTYdBt99A8og
（https://www.pixiv.net/ranking.php?mode=daily）

真因: i.pximg.net は Referer ヘッダの無いサブリソース取得を 403 で弾く
（curl 実測: Referer 無し 403/548B、Referer: https://www.pixiv.net/ 付き 200/389575B）。
自前の reqwest 取得は Referer を付けていなかったためサムネイル約100本が全滅し、
ブラウザ再取得フォールバックの画像上限16本では81本が壊れたまま残った。

修正: ブラウザの標準挙動どおり、埋め込み元の頁 URL を Referer として付けて素材を取りに行く
（本体の波は頁の final_url、CSS の入れ子はその CSS 自身、先取りは頁の base）。取得側のみの一般則で、
サイト名による分岐は無い。検証: 再取得で壊れた画像 81→0、目視でサムネイル正常表示。
テスト 67/14/67 passed。

#### sweep8（YouTube / Amazon / Spotify / TikTok / bilibili / NAVER / Discord / LinkedIn / CodePen / Hacker News）を横断確認

新規修正なし。YouTube トップは live でもサムネイル黒（ヘッドレスへの空殻応答）＝魚拓側の崩れではない。
Amazon は偽 ASIN で上流 502、実在 URL では正常。TikTok / Discord / LinkedIn / Hacker News は正常、
Spotify / bilibili / NAVER は SVG ロゴ等の軽微な崩れのみで本文・レイアウトに影響なし。
CodePen は JS 描画エディタの構造的制限。

#### sweep9（Twitch の高さチェーン崩壊）を直す

症状: Twitch トップが極小化して読めない。原因: .g-page 直下の描画ウェルが height:0 に潰れており
（% チェーン切れ）、中身はあるのに画面に出ない。修正は配信側の一般則 fixCollapsedRoot: .g-page の
最初の描画子が高さ 2px 未満かつ子孫に高さ 10px 超の要素があれば min-height:100vh を当てる
（最大 5 回、data-gy-rootfix 刻印）。サイト名による分岐は無い。検証: 再撮影でダークテーマ・
大カード・サイドバー・グリッドが正常描画。通常ページ（HN）の回帰なし。テスト 67/14/67 passed。
同ラウンド確認: ABEMA は地域ブロック画面そのもの、livedoor / weathernews / Hacker News は正常。

#### sweep10（ビューアのヘッダー帯が頁に被覆される）を直す

症状: linear.app / chatgpt.com の魚拓でビューアの黒ヘッダーが見えず頁が画面最上部から始まる。
原因: .g-page の transform:translateZ(0) が stacking context を作るため、中身の relative/fixed
ルートが静的な外枠帯（header / .g-note）より上に描かれる。修正は配信側 CSS の一般則:
body.g-body header と .g-note を position:relative + z-index:2147483000 にし（層の外）、
最前面へ上げる。sticky にはせずスクロール挙動は不変。検証: 既存魚拓2件で帯の hit-test と
行サンプリング（y10〜50 がビューア色 (13,12,10)）を確認。テスト 67/14/67 passed。
同ラウンド確認: vercel / perplexity / deepseek / qiita / zenn / rakuten / duckduckgo /
github（revealFrozen 回帰なし）は正常。figma のヒーロー canvas グラデーションが平坦な
矩形ブロックに劣化（焼成タイミング疑い・軽微）。archive.org は上流 API が headless で
取れず殻のみ（live でも25秒で本文0字＝パイプライン欠陥でない。実ブラウザ拡張の
POST /api/v1/capture 経路で取る）。goo.ne.jp は DNS 解決失敗で取得不可。


### sweep11: Substack 回転見出しの全滅を直す

症状: substack.com の魚拓で回転する見出し (無料でニュースレターを始める 等) が何も見え
ない / 薄く一部分だけ見える。真因は三段だった。
1. 取得側: 見た目を決める data 属性の保持判定が、出現アニメーションの最中 (fill 側
   opacity:0) の computed style を測って「消しても変わらない」と誤判定し、
   data-active を控えなかった。判定前にアニメーションを finish() して終端値で
   測るよう変更し、予算を 4 秒から 10 秒へ。
2. 保存側: 消毒 clean_attributes が data-gy-keep マーカーを消すため、要素へ二度
   当たると二回目で保持判定が空になり属性が落ちた。マーカー除去を末尾の
   strip_keep_markers へ移して冪等にした。
3. 採用側: SSR 頁ではキャプチャが prefer() で不採用 (動画+展開の混入) になると
   凍結マーカーを持たない素の HTML が採用される。その場合でも見出しが全滅しない
   よう、配信側 revealFrozen に回転グループ救済を追加: 親ごとに、同じ tag・class
   の子が並び全員が opacity:0 (display あり) なら先頭の 1 本だけを起こす。
   併せて revealFrozen 本体は inline の opacity:0 だけを戻すよう限定し、規則側で
   正当に隠れた変種を起こして重ならないようにした。
検証: 再取得 zpuRo16zZfexx4XlmDhSYg で、配信ページの回転子が，先頭だけ opacity:1・
他は 0 のままであることをプローブで確認し、スクショでも見出しが一本だけ正常に
表示される。テスト 67/14/67 passed。


### sweep11 残件: Slack の CSS 予算・見出し回転子・Miro アイコン・Supabase メニュー枠

症状: slack.com は上部ナビが無装飾な素の箇条書きリンク、見出しの回転語が重なって
読めない。miro.com は小さい SVG アイコンが画面前面に巨大化して被覆する。
supabase.com は閉じたはずのナビメニュー枠が展開してヒーロー見出しと重なる。
1. 素材の総量予算 (64MiB) は保存順に消費されるため、動画・画像を先に保存すると
   後段の CSS が枠不足で全滅した。保存順を「画像 → CSS 本体 → 子フォント (後段
   キューへ遅延)」に変え、CSS 本体分の枠を予約するよう資料順を組み替えた。
2. Slack の見出し回転子は JS アニメーション (opacity/transform) で隠す設計で、
   静止した保存物では全員 opacity:1 のまま絶対配置で積み重なる。配信側
   revealFrozen に積み重なり解消を追加: 同一親で左上が揃って重なる絶対配置の
   テキスト要素が複数あれば先頭だけ残す (画像・動画・canvas・SVG は対象外)。
3. Miro のアイコンは長い SVG data URI で、配信側の焼き付け地図判定
   (img[src^="data:image/"] が 8192 字以上) に誤認され親枠いっぱいに広げられた。
   SVG data URI は焼き付けではないとして判定から除外した。
4. Supabase のメニュー枠は Radix の data-state=closed で潰れる設計だが、消毒が
   data-state を落とすため 328px のまま展開した。data-state を保持属性に加えた。
検証: 再取得 XC-mehjFMQqw0aWBtadDRg で stylesheet 10 本・フォント/画像/動画と同居し
ナビ正常表示、見出しは先頭の語だけ表示。Miro はアイコンが原寸 (data-gy-baked 消滅)。
Supabase は再取得 P6JapYAxELma9GB3AD29Lw で枠の高さ 1px・見出しの重なり解消。
テスト 67/14/67 passed。
