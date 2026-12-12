# 魚拓（webfossil）AIエージェント対応 監査報告

対象: http://127.0.0.1:8099 （デモ稼働中の実サーバ） / ソース: /home/maebahesioru/ダウンロード/gyotaku/ （**読み取りのみ・無改変**）
採取: 2026-11-04 21:27 JST ほか（生ログは /tmp/gyo-raw/ に保存）
監査者: 調査専用エージェント（親セッションからの委譲）

## 0.0 対応状況（2026-11-05 追記）

本監査は 2026-11-04 21:27 時点の読取専用スナップショット。指摘は同日〜翌日にかけてすべてコードへ反映し、`cargo test` 28件（lib 2 / http 11 / unit 15）緑、release バイナリ 7,250,856 バイト、実サーバ（`-p 8101`）で curl による再測まで完了した。**下表の「対応」列が現在の実装**であり、本文（第4章・第5章）は採取時点の記録として残す。

| 指摘 | 対応 | 実装の所在 |
| --- | --- | --- |
| M-1 フェンスの言語タグが改行で落ちる | 修正済み。`fence_join` が先頭要素を言語タグとしてヘッダ行に置く | src/agent.rs `fn fence_join` |
| M-2 MCP Server Card が SEP-2127 非適合 | 修正済み。`GET /mcp/server-card` を新形（$schema / 逆DNS name / version / description / remotes）で配信。CT `application/mcp-server-card+json`、CORS `*`、Cache-Control public max-age=3600、ETag。旧 `/.well-known/mcp/server-card.json` は 308 | src/agent.rs `pub fn mcp_card`、src/routes.rs `async fn mcp_card` / `async fn mcp_card_legacy` |
| M-3 `tools/call` が引数を検証しない | 修正済み。入口で `arguments` がオブジェクトか検査し、必須キー欠落・型不一致は JSON-RPC の `-32602`（`result.isError` ではない） | src/agent.rs `fn invalid_param` / `fn require_arg` / `async fn call_tool` |
| M-4 A2A が欠落を成功で返す／未対応 `message/stream` が 200 | 修正済み。`message/stream` は `-32601`、`parts` 欠落・空は `-32602`、保存失敗は `-32603`、不明 ID は `-32001` | src/agent.rs `pub async fn a2a_handle` |
| D-1 Origin 未検証 | 修正済み。Origin と Host が食い違う POST は `/mcp`・`/a2a` とも 403 | src/routes.rs `fn origin_mismatch` |
| D-2 不正 `MCP-Protocol-Version` でも 400 でない | 修正済み。既知2版（2026-07-28 / 2025-06-18）以外は 400 と本文 `未対応の MCP-Protocol-Version: ...` | src/routes.rs `async fn mcp` |
| D-3 security.txt の Contact が 404 | 修正済み。`/contact.txt`・`/security-policy.txt` を追加し、Contact と Policy を実体へ。`/security.txt` も 200 | src/agent.rs `pub fn security_txt` / `pub fn contact_txt` / `pub fn security_policy_txt`、src/routes.rs |
| D-4 llms.txt の構造 | 修正済み。llmstxt.org 型（H1・blockquote 要約・`## ドキュメント` のリンク列・`## Optional`） | src/agent.rs `pub fn llms_txt` |
| D-5 Link ヘッダ／Accept 交渉 | 修正済み。`/` と `/api/v1/` 配下に `Link: llms.txt rel=describedby, openapi.json rel=service-desc, api-catalog rel=api-catalog`。`/a/{id}` は従来から `Accept: text/markdown` に `Vary: accept` 付きで応答 | src/routes.rs `async fn harden`（`from_fn_with_state` 化） |
| D-6 api-catalog に profile が無い | 修正済み。`application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727"` | src/routes.rs の api-catalog ルート |
| D-7 agent-skills が 0.2.0 非適合 | 修正済み。`$schema`・`type:"skill-md"`・`digest:"sha256:<64hex>"`・`/.well-known/agent-skills/webfossil-archive/SKILL.md` | src/agent.rs `pub fn skills_index` / `pub fn skill_md` |
| D-8 ai-catalog が独自形状 | 修正済み。`specVersion:"1.0"`＋`entries[{identifier:urn:air:...,type:application/mcp-server-card+json,url}]`、CT `application/ai-catalog+json` | src/agent.rs `pub fn ai_catalog` |
| D-9 auth.md の agent_auth が必須キー欠落 | 修正済み。`skill` / `claim_endpoint` / `events_endpoint` / `identity_types_supported` / `events_supported` / `identity_assertion.assertion_types_supported` を追加（**RFC ではなく参照実装互換のための追加**） | src/agent.rs `pub fn auth_md` |

**追加で入れたもの（監査の指摘外）**: `/sitemap.xml`、A2A 1.0.0（`supportedInterfaces` / `capabilities.streaming=false` / `skills[]`、旧 `url` キーは削除）、noindex 三重矛盾の解消（発見面は `x-robots-tag` を付けない・robots は `Content-Signal: search=yes, ai-input=yes, ai-train=no`・AI クローラ10種の明示グループ）。

**実測（2026-11-05 01:10 JST、release バイナリ・127.0.0.1:8101）**:

| 確認項目 | 結果 |
| --- | --- |
| `GET /` の Link | `rel="describedby"` `rel="service-desc"` `rel="api-catalog"` の3本 |
| `tools/call` で `id` 欠落 | `{"error":{"code":-32602,"message":"Invalid params: missing \"id\""}}` |
| 未知の `MCP-Protocol-Version` | 400 ＋ `未対応の MCP-Protocol-Version: 1999-01-01` |
| `message/stream` | `-32601`（`capabilities.streaming=false` と一致） |
| `message/send` で `parts:[]` | `-32602` |
| `/auth.md` | `skill` / `claim_endpoint` / `events_endpoint` / `identity_types_supported` / `assertion_types_supported` を確認 |
| `/mcp/server-card` | CT `application/mcp-server-card+json`、`access-control-allow-origin: *`、`cache-control: public, max-age=3600`、ETag あり、`x-robots-tag` なし |
| `/llms.txt` | `x-robots-tag` なし（本文系は従来どおり noindex） |
| `/sitemap.xml` `/contact.txt` `/security-policy.txt` `/.well-known/security.txt` | すべて 200 |
| MCP 経由の保存→取得→読み出し | `archive_url` で作成（example.com）、`get_archive` が JSON、`read_archive` が Markdown、`/a/{id}` `/a/{id}/markdown` `/a/{id}/text` は 200、`Accept: text/markdown` で本文が Markdown |

**残る未確認**: GPTBot の一次ドキュメント（platform.openai.com の cross-origin redirect で取得不能）、contentsignals.org 本文（JS レンダリング）、isitagentready の合否ロジック。これらは「準拠していない」ではなく「一次仕様を確認できていない」項目。

再採点は行っていない（採取時スコアは 6.0 / 10）。

---

## 0. 要旨

**結論から言うと、「エージェント向けの面」は極めて丁寧に作られているが、「エージェントが実際に手を動かす瞬間」に3か所で壊れる。**

- 12本のエージェント向けエンドポイントは**すべて 200** で返り、内容も空ではない。A2A Agent Card は公式 JSON Schema で **0 errors**、MCP の inputSchema は draft 2020-12 / draft-07 のどちらでも**妥当**。ここは素直に評価できる。
- しかし **コードブロックの言語タグが改行で落ちている**ため（3ファイル共通・テンプレート関数のバグ）、SKILL.md の手順をそのままコピペすると `sh: command not found` で失敗する。エージェントの「最初の一歩」が壊れている。
- **MCP はヘッダ検査がゼロ**（Origin / Accept / Content-Type / MCP-Protocol-Version を一切見ない）。仕様が MUST で要求する2点（Origin 検証・不正版数の 400）に違反。
- **A2A は入力検証がゼロ**で、params 欠落も不明 ID も「HTTP 200 + 正常な Message」で返る。SDK ベースのクライアントは**失敗を検知できない**。
- 発見面（llms.txt / server-card / agent-skills / ai-catalog）は、**2026年前半の慣習（Cloudflare ブログの例）に忠実だが、現行仕様から遅れている**箇所が複数ある。

集計: **重大 4件 / 中 11件 / 軽 5件 / スコア 6.0 / 10**（第9章）。

---

## 1. 監査条件

| 項目 | 値 |
|---|---|
| 対象 | http://127.0.0.1:8099 （既に起動済み。再起動・データ操作はしていない） |
| ソース | /home/maebahesioru/ダウンロード/gyotaku/ （src/ は読了のみ、編集なし） |
| 取得方法 | curl（ヘッダは `-D-`、本文は生のまま）。Content-Type / ステータス / バイト数を全件記録 |
| 生ログ | /tmp/gyo-raw/e0.txt〜e11.txt、probe2.sh、仕様一次資料の転写 |
| 仕様確認 | 2026-11-04 時点で取得できた一次資料のみ。取得できなかったものは「未確認」と明記（第2章） |

---

## 2. 一次仕様の確認状況

**推測で埋めていない。** 「確認済」は逐語を取得できたもの、「未確認」は取得できなかったもの。

| 仕様 | 判定 | 根拠（一次URL） |
|---|---|---|
| MCP 2025-06-18 Streamable HTTP transport | **確認済**（逐語取得） | https://modelcontextprotocol.io/specification/2025-06-18/basic/transports |
| MCP 2025-06-18 tools（エラー規約） | **確認済** | https://modelcontextprotocol.io/specification/2025-06-18/server/tools |
| MCP Server Card（正式フォーマットの有無） | **確認済**（SEP-2127 = Final, Extensions Track） | https://modelcontextprotocol.io/specification/2025-06-18/basic/discovery |
| A2A Agent Card 必須項目 | **確認済**（v0.3.0 仕様＋公式 JSON Schema） | https://a2a-protocol.org/latest/specification/ |
| A2A message/send の必須 params | **確認済**（MessageSendParams.message が REQUIRED） | https://github.com/a2aproject/A2A/blob/main/specification/json/a2a.json |
| llms.txt | **確認済** | https://llmstxt.org/ |
| RFC 9727 API catalog | **確認済** | https://www.rfc-editor.org/rfc/rfc9727.html |
| RFC 9264 linkset | **確認済**（構造のみ。第5章 D-6 で引用） | https://www.rfc-editor.org/rfc/rfc9264.html |
| /.well-known/ai-catalog.json の慣習 | **部分確認**（提唱リポジトリは確認、**正式標準かは未確認**） | https://github.com/Agent-Card/ai-catalog |
| agent-skills の index.json / SKILL.md | **確認済**（Draft RFC v0.2.0） | https://github.com/cloudflare/agent-skills-discovery-rfc ／ https://agentskills.io/specification |
| auth.md（agent auth） | **未確認（RFC ではない）** | 参照実装 https://github.com/workos/auth.md ／ https://auth-md.com/ のみ。IETF 文書は見つからず |
| isitagentready.com の採点項目 | **実在は確認・採点実行は未確認** | https://isitagentready.com/ ／ https://blog.cloudflare.com/agent-readiness/ 。**ローカルホストは外部スキャンできないため、webfossil の実スコアは測定不能**（本章末の★） |

★ isitagentready.com は公開URLを外部から取りに行くサービスなので、`http://127.0.0.1:8099` は原理的に採点できない。本報告のスコアは**仕様適合の手動判定**であり、同サイトのスコアではない。

### 2.1 MCP 仕様の逐語（判定の土台）

`/tmp/gyo-raw/raw_transports.mdx` より（行番号は保存ファイル基準）:

> L76: Servers **MUST** validate the `Origin` header on all incoming connections to prevent DNS rebinding attacks

> L88: The client **MUST** include an `Accept` header, listing both `application/json` and `text/event-stream` as supported content types.

> L92-94: If the server accepts the input, the server **MUST** return HTTP status code `202 Accepted` with no body. / If the server cannot accept the input, it **MUST** return an HTTP error status code

> L98-99: return `Content-Type: text/event-stream`, to initiate an SSE stream, or `Content-Type: application/json`, to return one JSON object.

> L176: A server using the Streamable HTTP transport **MAY** assign a session ID at initialization time, by including it in an `Mcp-Session-Id` header

> L186-187: Servers that require a session ID **SHOULD** respond to requests without an `Mcp-Session-Id` header (other than initialization) with HTTP 400 Bad Request.

> L196: The server **MAY** respond to this request with HTTP 405 Method Not Allowed （※ DELETE の話）

> L251-254: If no `MCP-Protocol-Version` header is included, the server **SHOULD** assume protocol version `2025-03-26`.

> L256-257: If the server receives a request with an invalid or unsupported `MCP-Protocol-Version`, it **MUST** respond with `400 Bad Request`.

`server/tools` 仕様より:

> Tools use two error reporting mechanisms:
> 1. **Protocol Errors**: Standard JSON-RPC errors for issues like: * Unknown tools * Invalid arguments * Server errors
> 2. **Tool Execution Errors**: Reported in tool results with `isError: true`: * API failures * Invalid input data * Business logic errors

### 2.2 A2A 仕様の逐語

> L1263: Fields marked with **REQUIRED** indicate that the field **MUST** be present and set in valid messages. Implementations SHOULD validate these requirements and reject messages with missing required fields.

> L1980: A2A Servers **MUST** make an Agent Card available.

公式 JSON Schema（`a2a.json`, 93 definitions）の required:

| 定義 | required |
|---|---|
| AgentCard | `capabilities`, `defaultInputModes`, `defaultOutputModes`, `description`, `name`, `protocolVersion`, `skills`, `url`, `version` |
| MessageSendParams | `message` |
| Message | `kind`, `messageId`, `parts`, `role` |
| Task | `contextId`, `id`, `kind`, `status` |
| AgentSkill | `description`, `id`, `name`, `tags` |


### 2.3 llms.txt の逐語（https://llmstxt.org/）

> An H1 with the name of the project or site. **This is the only required section.**

> Zero or more markdown sections delimited by **H2** headers, **containing file lists of URLs** where further detail is available

> Each file list is a markdown list, containing a required markdown hyperlink `[name](url)`, then optionally a `:` and notes about the file.

> The **Optional** section is used, by convention, for secondary information: links an agent can skip when a shorter context is needed.

> we recommend using standard link relations: `rel=alternate type=text/markdown` … and `rel=describedby` points to the llms.txt file that covers it. … These links can be provided as HTML `<link>` elements, or as an **HTTP `Link:` response header**.

### 2.4 RFC 9727 の逐語

> The API catalog **MUST** be named `api-catalog` in a well-known location

> The Publisher **MUST** publish the API catalog document in the Linkset format `application/linkset+json`

> The Linkset **SHOULD** include a `profile` parameter … with a Profile URI value of `https://www.rfc-editor.org/info/rfc9727`

---

## 3. 実測一覧（13本／全件実際に GET）

| # | エンドポイント | Status | Content-Type | Bytes |
|---|---|---|---|---|
| 1 | /llms.txt | 200 | text/plain; charset=utf-8 | 1526 |
| 2 | /llms-full.txt | 200 | text/plain; charset=utf-8 | 3519 |
| 3 | /openapi.json | 200 | application/json | 4547 |
| 4 | /auth.md | 200 | text/markdown; charset=utf-8 | 1570 |
| 5 | /robots.txt | 200 | text/plain; charset=utf-8 | 203 |
| 6 | /.well-known/security.txt | 200 | text/plain; charset=utf-8 | 218 |
| 7 | /.well-known/api-catalog | 200 | **application/linkset+json** ✅ | 664 |
| 8 | /.well-known/ai-catalog.json | 200 | application/json | 870 |
| 9 | /.well-known/mcp/server-card.json | 200 | application/json | 857 |
| 10 | /.well-known/agent-card.json | 200 | application/json | 1119 |
| 11 | /.well-known/agent-skills/index.json | 200 | application/json | 297 |
| 12 | /webfossil-archive/SKILL.md | 200 | text/markdown; charset=utf-8 | 1146 |
| 13 | **/security.txt**（security.txt の Contact が指す先） | **404** | text/html; charset=utf-8 | — |

共通セキュリティヘッダ（全応答に付与・良好）:

```
x-robots-tag: noindex, nofollow, noarchive, noimageindex
x-content-type-options: nosniff
referrer-policy: no-referrer
cross-origin-opener-policy: same-origin
cross-origin-resource-policy: same-origin
permissions-policy: geolocation=(), microphone=(), camera=(), payment=(), usb=()
x-frame-options: DENY
```


### 3.1 MCP 実測（POST /mcp）

| # | 試行 | 結果 | 判定 |
|---|---|---|---|
| M-1 | initialize（`Accept: application/json`） | 200 / application/json / 274B、正常な result | ✅ |
| M-2 | initialize（`Accept: application/json, text/event-stream`） | 200 / **content-type: application/json**（SSE にならない） | 仕様内（二択の一方）／下記注 |
| M-3 | initialize（`Accept` ヘッダ無し） | 200 正常 | 仕様上は client 側 MUST 違反なので減点対象外 |
| M-4 | initialize（`Content-Type: text/plain`） | **200**（415 を返さない） | 軽 L-1 |
| M-5 | initialize（`Origin: http://evil.example`） | **200**、続く tools/list も 200 で全ツール列挙 | **重大相当 → 中 D-1** |
| M-6 | initialize（クライアントが `protocolVersion: "2024-11-05"`） | サーバは **"2025-06-18"** を返す | ✅ 仕様どおり |
| M-7 | Mcp-Session-Id の返却有無 | **返らない**（ステートレス） | ✅ 仕様上 MAY なので合法 |
| M-8 | notifications/initialized（id 無し） | **202 Accepted** / content-length: 0 | ✅ 逐語 L92-94 どおり |
| M-9 | tools/list（session 無し・ヘッダ無し） | 200 正常 | ✅ |
| M-10 | tools/list（`MCP-Protocol-Version: 1999-01-01`） | **200 正常応答** | **重大相当 → 中 D-2** |
| M-11 | tools/list（`Mcp-Session-Id: deadbeef`） | 200（無視） | 許容（ステートレス） |
| M-12 | GET /mcp | **405** / `allow: POST` / 本文「このエンドポイントは POST のみ受け付けます。」 | ✅ 仕様の MAY 内 |
| M-13 | DELETE /mcp | 405 / allow: POST | ✅ 仕様の MAY 内 |
| M-14 | OPTIONS /mcp（CORS プリフライト相当） | **405 / allow: POST**、ACAO ヘッダ無し | **中 D-11** |
| M-15 | tools/call 未知ツール | 200 + `{"error":{"code":-32602,"message":"未知のツール: nope"}}` | ✅ |
| M-16 | tools/call `{"name":"get_archive","arguments":{}}`（必須 id 欠落） | 200 + `{"content":[{"text":"魚拓が見つかりません: ","type":"text"}],"isError":true}` | **重大 M-3** |
| M-17 | JSON パース不能な本文 | **HTTP 200** + `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,…}}` | 軽（HTTP は 400 が望ましい） |

initialize の生応答（M-1）:

```json
{"id":1,"jsonrpc":"2.0","result":{"capabilities":{"tools":{"listChanged":false}},"instructions":"archive_url で保存し、get_archive / read_archive で読み、delete_archive で消す。","protocolVersion":"2025-06-18","serverInfo":{"name":"webfossil","version":"1.0.0"}}}
```

**M-2 の補足**: 仕様は「SSE を開始するか、単一 JSON を返すか」の二択なので、`Accept` に `text/event-stream` が含まれていても JSON を返すことは逐語違反ではない。ただし MCP クライアントには「`Accept` に SSE を入れたら SSE が来る」前提の実装があり、その場合**パースに失敗してツール一覧が取れない**ことがある。実害は中位。

**M-16 の実害**: 引数スキーマ違反（`id` 欠落）を「ツール実行エラー（`isError: true`）」として返している。仕様（2.1 の逐語）は **Invalid arguments を Protocol Error（-32602）** に分類している。結果としてエージェントは「引数が足りない」ではなく「その id の魚拓が無い」と解釈し、**同じ誤引数で無限にリトライ**する。


### 3.2 A2A 実測（POST /a2a）

| # | 試行 | 結果 | 判定 |
|---|---|---|---|
| A-1 | message/send（正常な URL） | 200 / application/json / result は `kind:"message"` | ✅（result は Task でも Message でも可） |
| A-2 | message/send（存在しない id） | 200 + `kind:"message"`「そのidの魚拓は見つかりません: …」 | 設計判断（下記） |
| A-3 | message/send（`params:{}` = message 欠落） | **200 + 正常な agent Message**（案内文） | **重大 M-4** |
| A-4 | 未知メソッド tasks/get | `{"error":{"code":-32601,"message":"未対応のmethod: tasks/get"}}` | ✅ |
| A-5 | message/stream（AgentCard は `streaming:false`） | **200 / application/json** | **重大 M-4 の一部** |
| A-6 | GET /a2a | 405 / allow: POST | ✅ |

message/send の生応答（A-3・必須欠落）:

```json
{"id":2,"jsonrpc":"2.0","result":{"contextId":"88iyAA61yyGiKCeidQaIqw","kind":"message","messageId":"lrW8gELAYPvnONSuv-eLOQ","parts":[{"kind":"text","text":"URLを送ってもらえば魚拓にします（例: https://example.com）。保存済みの魚拓は id を送ってください。"}],"role":"agent"}}
```

A-2 は「ID が見つからない」を JSON-RPC エラーにせず**正常な Message として返している**。A2A では業務上の失敗を Message で返す設計も成立するので**違反ではない**が、SDK 側は `kind:"message"` を「タスク完了・成功」と扱うため、失敗の伝播には注意が要る（M-4 と同根）。

### 3.3 スキーマ検証（jsonschema 4.26.0 で実行）

| 対象 | スキーマ | 結果 |
|---|---|---|
| MCP tools × 4 の inputSchema | JSON Schema draft 2020-12 | **4/4 妥当** |
| 同上 | draft-07 互換 | **4/4 妥当** |
| A2A AgentCard（/.well-known/agent-card.json） | 公式 a2a.json AgentCard | **0 errors** |
| A2A SendMessageResponse（A-1 の生応答） | 公式 a2a.json SendMessageResponse | **0 errors** |

入力スキーマの実物（archive_url）:

```json
{"type":"object","additionalProperties":false,"required":["url"],"properties":{"url":{"type":"string","format":"uri","description":"魚拓を取得するWebページのURL"},"mode":{"type":"string","enum":["snapshot","markdown"],"default":"snapshot"}}}
```

### 3.4 llms.txt の 7リンクを全件 GET

**7本すべて 200**（openapi.json / llms-full.txt / auth.md / mcp/server-card.json / agent-card.json / agent-skills/index.json / api-catalog）。リンク切れゼロ。**ただしリンク先の media type や中身の正しさは別問題**（第4〜5章）。


---

## 4. 重大（エージェントが実際に失敗する）

### M-1. コードフェンスの言語タグが改行で落ちている（3ファイル・計8ブロック）

**現物**: SKILL.md の14行目がフェンス、**15行目が `sh`**、16行目から curl。

```
14:```
15:sh
16:curl -s -X POST http://127.0.0.1:8099/api/v1/archives \
```

同じ壊れ方が /llms-full.txt（36→37 `http`、46→47 `json`、65→66 `http`）と /auth.md（29→30 `json`）にもある。**計8ブロック**。

**実害**: エージェントが SKILL.md の手順をそのままコピペすると、1行目が `sh` というコマンドとして実行され `sh: command not found` になる。Markdown レンダラでもコードブロック1行目に `sh` が literal で表示され、言語ハイライトも効かない。**「エージェント向け手順書」という製品の中核が壊れている**ので重大。

**原因（ソースで確定）**: /home/maebahesioru/ダウンロード/gyotaku/src/agent.rs:7-18

```rust
fn fence_join(lines: &[&str]) -> String {
    let mut o = String::new();
    o.push_str(FENCE);
    o.push('\n');          // ← 言語タグを受ける口が無い
    for l in lines { o.push_str(l); o.push('\n'); }
    o
}
```

呼び出し側が先頭要素に `"http"` / `"json"` / `"sh"` を渡している（src/agent.rs:75, 83, 97 の llms_full_txt、:297 の auth_md、:482, 490, 497 の skill_md）。`FENCE` は src/agent.rs:5 の `pub const FENCE: &str = "```";`（3連バッククォート）。

**修正案**: シグネチャを `fn fence_join(lang: &str, lines: &[&str]) -> String` にして `o.push_str(FENCE); o.push_str(lang); o.push('\n');` とする。呼び出し8か所の先頭要素を第1引数へ移す。**数分で直り、8ブロック同時に治る**。

### M-2. MCP Server Card が現行仕様（SEP-2127）に非適合

**現物**（/.well-known/mcp/server-card.json, 857B, application/json）:

```json
{"capabilities":{"prompts":{},"resources":{},"tools":{"listChanged":false}},
 "protocolVersion":"2025-06-18",
 "serverInfo":{"name":"webfossil","version":"1.0.0"},
 "tools":[{"name":"archive_url","description":"…"}, …4件],
 "transport":{"contentType":"application/json","methods":["POST"],"type":"streamable-http","url":"http://127.0.0.1:8099/mcp"}}
```

**仕様**（SEP-2127, Status: **Final**, Extensions Track, Extension Identifier `io.modelcontextprotocol/server-card`。https://modelcontextprotocol.io/specification/2025-06-18/basic/discovery と https://github.com/modelcontextprotocol/modelcontextprotocol/tree/main/seps）：

| 項目 | 仕様 | webfossil | 判定 |
|---|---|---|---|
| `$schema` | root の required に含まれる | **無し** | ✗ |
| `name` | 逆DNS形式 `^[a-zA-Z0-9.-]+/[a-zA-Z0-9._-]+$`（スラッシュ1個必須） | `"webfossil"`（スラッシュ無し） | **✗ パターン違反** |
| `description` / `version` | required | あり / あり | ✓ |
| 接続情報 | `remotes[]`（各要素 required: `type`, `url`） | `transport{…}` のみ、`remotes` 無し | ✗ |
| tools/resources/prompts | "Server Cards **do not enumerate primitives** (tools, resources, prompts)" | `tools[]` に4件列挙 | **✗ 明示的否定** |
| media type | `application/mcp-server-card+json` | `application/json` | ✗ |
| 配置 | 推奨は `<streamable-http-url>/server-card`。docs は ".well-known URI (e.g., /.well-known/mcp/server-card)" を **not recommended** と明記 | `/.well-known/mcp/server-card.json` | ✗（非推奨配置） |
| CORS | カード配信に CORS ヘッダ MUST | ACAO 無し | ✗ |

**出所の推定**: この形は 2026-04-17 の Cloudflare ブログ（https://blog.cloudflare.com/agent-readiness/）が "a proposal currently in draft" として紹介した **SEP-1649 系のドラフト例の直系**。SEP-1649 はその後 closed / 廃案になり、現行は上表の仕様に置き換わっている。**当時は正しく、今は古い**という類の差分。

**修正案**: (a) 仕様準拠に作り直す（`$schema` / 逆DNS名 / `remotes[]` / tools 列挙の削除 / market type / 推奨配置）か、(b) 誤情報を出さないために**いったん削除**して llms.txt と agent-card.json に集約する。どちらでもよいが、**現状のまま残すのは「古い仕様を信じたエージェント」に誤った接続情報を与える**ので避けたい。


### M-3. `tools/call` が引数を検証せず、失敗を「ツール実行エラー」に丸める

**現物**（必須 `id` を欠いた呼び出し）:

```
$ curl -s -X POST http://127.0.0.1:8099/mcp -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_archive","arguments":{}}}'
{"jsonrpc":"2.0","id":5,"result":{"content":[{"text":"魚拓が見つかりません: ","type":"text"}],"isError":true}}
```

`"arguments":"x"`（オブジェクトですらない）でも同型の 200 + `isError: true` が返る。

**仕様**（第2.1節の逐語）:

> **Protocol Errors**: Standard JSON-RPC errors for issues like: * Unknown tools * **Invalid arguments** * Server errors

> **Tool Execution Errors**: Reported in tool results with `isError: true`: * API failures * Invalid input data * Business logic errors

**なぜ重大か**: エージェントは `isError: true` を見ると「ツールは動いたが対象が無かった」と解釈し、**同じ誤った引数のまま再試行を繰り返す**。`-32602` なら「引数が悪い」と分かり、スキーマを見直して自己修正できる。差は無限ループか1回の修正か。

**修正案**: `call_tool`（src/agent.rs:580）の入口で、ツールごとの必須キーと型を検査し、不一致なら `{"code":-32602,"message":"Invalid params: missing \\"id\\""}` を返す。将来は `jsonschema` クレートで inputSchema そのものを検証すれば、スキーマと実装が乖離しない。

（src/routes.rs:466 の a2a と同様、mcp ハンドラも常に 200 を返す設計なので、JSON-RPC エラーでも HTTP 200 になる。これは MCP では一般的で許容。）

### M-4. A2A が必須パラメータ欠落を「成功」で返す／宣言していない `message/stream` が 200

**現物**（`params:{}` = `MessageSendParams.message` 欠落）:

```json
{"id":2,"jsonrpc":"2.0","result":{"contextId":"…","kind":"message","messageId":"…",
 "parts":[{"kind":"text","text":"URLを送ってもらえば魚拓にします（例: https://example.com）。…"}],"role":"agent"}}
```

**仕様**:

> MessageSendParams required: `message`

> L1263: Fields marked with **REQUIRED** … Implementations **SHOULD validate** these requirements and **reject messages with missing required fields**.

さらに AgentCard は `capabilities.streaming: false` と宣言しているのに、`message/stream` を投げると **200 / application/json** が返る。

**なぜ重大か**: A2A 公式 SDK の `sendMessage` は結果の `kind` を見て「`message` なら正常完了」と扱う。つまり**呼び出し側のコードはエラーを検知できず**、案内文を「保存結果」として後続処理に渡してしまう。ストリーミングも同様に、存在しないメソッドがエラーを返さないので、クライアントの能力判定が壊れる。

**修正案**:
1. `params.message` が無い／`parts` が空 → JSON-RPC `-32602 InvalidParams`。
2. 保存処理が失敗した場合は、`Message` ではなく `Task`（`status.state: "failed"`）で返すか、JSON-RPC エラーにする。少なくとも「成功した Message」と同じ形で返さない。
3. `message/stream` は `-32601 Method not found` を返す（`streaming: false` の宣言と実装を一致させる）。

**根本**: src/routes.rs:466 の `a2a` ハンドラは `Json(agent::a2a_handle(&st, &parsed).await)` を**無条件に 200** で返す。`a2a_handle`（src/agent.rs:754）側で `id` / `method` / `params† の存在検査をしていない。


---

## 5. 中（相互運用で劣化する）

### D-1. Origin ヘッダを検証していない（DNS リバインディング）

**現物**: `Origin: http://evil.example` を付けた initialize → **HTTP 200**、続く tools/list も 200 で全ツール列挙。

**仕様逐語**（transports L76）:

> Servers **MUST** validate the `Origin` header on all incoming connections to prevent DNS rebinding attacks

**原因**: src/routes.rs:420 の `mcp` ハンドラは引数に `HeaderMap` を取っていない（ヘッダ検査がゼロ）。**修正**: 許可 Origin（`http://127.0.0.1:8099` と同一オリジンのみ）以外を 403 で弾く。

### D-2. 不正な `MCP-Protocol-Version` でも 400 を返さない

**現物**: `MCP-Protocol-Version: 1999-01-01` を付けた tools/list → **HTTP 200 + 正常な result**。

**仕様逐語**（L256-257）:

> If the server receives a request with an invalid or unsupported `MCP-Protocol-Version`, it **MUST** respond with `400 Bad Request`.

**修正**: 受付版の集合（`2025-06-18`、未指定時は `2025-03-26` とみなす）を定義して照合し、外れたら 400。

### D-3. security.txt の `Contact:` が指す URL が 404

**現物**:

```
$ curl -s http://127.0.0.1:8099/.well-known/security.txt
Contact: http://127.0.0.1:8099/security.txt#contact
Expires: 2027-05-03T10:56:14Z
Preferred-Languages: ja, en
Canonical: http://127.0.0.1:8099/.well-known/security.txt
Policy: http://127.0.0.1:8099/llms.txt

$ curl -s -o /dev/null -w '%{http_code} %{content_type}\n' http://127.0.0.1:8099/security.txt
404 text/html; charset=utf-8
```

**仕様**: RFC 9116 は `Contact` を必須とし、その値は連絡手段として実際に到達できるものでなければならない。**現状は必須項目が死んでいる**。

**原因（ソースで確定）**: src/agent.rs:327 の `security_txt` が `{base}/security.txt#contact` を出力するが、src/routes.rs:34-39 にあるルートは `/.well-known/security.txt` のみ。

**修正**: `Contact: mailto:…` にするか、`{base}/.well-known/security.txt#contact` に直してアンカーを本文に置く。

### D-4. llms.txt の構造が仕様の「H2 = ファイルリスト」原則に反する

**現物**（/llms.txt の骨格）:

```
# 魚拓 / webfossil
> Webページの現在の見た目を取得して保存する読み取り専用アーカイブ。…
## 使い方
（散文・説明文）
## 制約
（散文・箇条書き）
## インデックス
- [OpenAPI](http://127.0.0.1:8099/openapi.json)
- [LLM向け全文](…/llms-full.txt)
… 7本すべて絶対URL
```

**仕様逐語**（2.3節）:

> Zero or more markdown sections delimited by **H2** headers, **containing file lists of URLs** where further detail is available

つまり H2 の下に来てよいのは**リンクのリスト**で、散文は H2 より前に置く。webfossil は「使い方」「制約」を H2 で書いて散文を置いている。加えて `## Optional` 節が無く、各リンクに `: 注記` も無い。

**実害**: llms.txt パーサは H2 セクションを「ファイルリスト」として解釈するため、「使い方」節の中の箇条書きを**リンク集として誤読**しうる（現状はリンクが無いので実害は小さい）。**修正**: 散文は H1 の blockquote 直後（H2 より前）に移し、H2 は `## ドキュメント` / `## Optional` の2節だけにして、各リンクに「何が書いてあるか」の注記を付ける。

### D-5. `Link:` ヘッダが無く、`Accept: text/markdown` に応答しない

**現物**: ホーム `GET /` に `Accept: text/markdown` → **200 / text/html**。レスポンスに `Link` ヘッダ無し。

**仕様逐語**（2.3節）:

> we recommend using standard link relations: `rel=alternate type=text/markdown` … and `rel=describedby` points to the llms.txt file … These links can be provided as HTML `<link>` elements, or as an **HTTP `Link:` response header**.

**位置づけ**: 仕様は recommend なので**違反ではない**。ただし Cloudflare の Agent Readiness は Discoverability の主要項目として `Link` ヘッダ（RFC 8288）を採点する。**修正**: 全 HTML 応答に `Link: </llms.txt>; rel="describedby", </a/{id}.md>; rel="alternate"; type="text/markdown"` を付ける。Markdown 交渉まで実装するならなお良い。

### D-6. api-catalog に `profile` が無い／`anchor` がカタログ自身を指していない

**現物**（664B, application/linkset+json ✅）:

```json
{"linkset":[{"anchor":"http://127.0.0.1:8099/",
 "api-catalog":[{"href":"http://127.0.0.1:8099/.well-known/api-catalog"}],
 "describedby":[{"href":"…/llms.txt","type":"text/plain"}],
 "service-desc":[{"href":"…/openapi.json","type":"application/vnd.oai.openapi+json;version=3.1"}],
 "service-doc":[{"href":"…/llms-full.txt"},{"href":"…/auth.md"}],
 "service-meta":[{"href":"…/llms.txt"},{"href":"…/.well-known/ai-catalog.json"}]}]}
```

**仕様逐語**（2.4節）:

> The Linkset **SHOULD** include a `profile` parameter … with a Profile URI value of `https://www.rfc-editor.org/info/rfc9727`

**判定**: 必須（MUST）項目（`api-catalog` という名前・`application/linkset+json`・GET と HEAD・`href` 必須）は**すべて満たしている**（HEAD も 200 を実測）。`profile` 欠落は SHOULD 違反。`anchor` は RFC の例では**カタログ自身の URL** を指すが、webfossil はサイトルート `/`。これは「このカタログはサイト全体を記述する」という意図表現としては成立するが、ツールによっては anchor の取り方が変わる。

**修正**: `profile` を追加（1行）。anchor は `/.well-known/api-catalog` に変えるか、サイトルートのままにする意図をコメントで残す。


### D-7. agent-skills の index.json が Draft RFC v0.2.0 に非適合

**現物**（/.well-known/agent-skills/index.json, 297B）:

```json
{"skills":[{"api":{"openapi":"http://127.0.0.1:8099/openapi.json"},
 "contentType":"text/markdown","description":"魚拓APIでWebページを保存し、Markdownで読み出す手順",
 "name":"webfossil-archive","type":"skill","url":"http://127.0.0.1:8099/webfossil-archive/SKILL.md","version":"1.0.0"}]}
```

**仕様**（Cloudflare 発 Draft RFC v0.2.0, https://github.com/cloudflare/agent-skills-discovery-rfc）:

| 項目 | 仕様 | webfossil | 判定 |
|---|---|---|---|
| 配置 | "Publishers **MUST** provide an index at: `/.well-known/agent-skills/index.json`" | 一致 | ✅ |
| バージョン | `version` は廃止され `$schema` に置換（`https://schemas.agentskills.io/discovery/0.2.0/schema.json`） | `version: "1.0.0"` のみ、`$schema` 無し | ✗ |
| `type` | enum は `"skill-md"` か `"archive"` | `"skill"`（enum 外） | ✗ |
| `digest` | SHA-256 必須 | 無し | ✗ |
| SKILL.md の `name` | 親ディレクトリ名と一致必須 | `webfossil-archive` = ディレクトリ名 | ✅ |

**位置づけ**: Draft なので拘束力は弱い。ただし「v0.2.0 のスキーマで検証する実装」に対しては**3点で落ちる**。v0.1 系の書き方（`version` / `type: "skill"`）をしているので、**古いドラフト準拠**。修正は `$schema` 追加・`type: "skill-md"`・`digest`（SKILL.md の SHA-256）追加の3点。

### D-8. `/.well-known/ai-catalog.json` が提唱元の構造と一致しない

**現物**（870B）: ルートに `capabilities` / `description` / `documentation` / `entrypoints[{kind,url,description}]` / `name` / `policies{…}` / `url` / `version`。

**提唱元の構造**（https://github.com/Agent-Card/ai-catalog, Linux Foundation の一時作業リポジトリ）: ルートは `specVersion` と `entries[]` が **MUST**、各エントリは `identifier` / `type` / `url` か `data`。

**判定**: フィールド名が全く噛み合わないため、提唱元スキーマで**パースできない**。ただしこの慣習は**正式標準ではなく**、提唱元リポジトリにも schema.json が無い（手動判定）。「Google 提唱」という説明は二次情報にしか当たらず、**本監査では断定しない**。

**位置づけ**: 中。§ D-8 の価値は「ai-catalog.json という名前を名乗るなら、その名前を期待するツールに期待どおり読まれない」点。**修正**: 提唱元構造に寄せるか、いっそ `/.well-known/agent-card.json` と api-catalog に一本化して削除する。

### D-9. auth.md の `agent_auth` が参照実装の必須キーを欠く

**現物**（/auth.md 内のコードブロック）:

```json
{"agent_auth":{"identity_endpoint":"http://127.0.0.1:8099/api/v1/archives",
 "registration_methods":["none"],"credential_types":["bearer"],
 "instructions":"http://127.0.0.1:8099/llms-full.txt",
 "note":"作成は認証不要。削除トークンは作成時にしか受け取れない"}}
```

**参照実装**（WorkOS, https://github.com/workos/auth.md / auth-md.com）: `agent_auth` の必須キーは `skill` / `identity_endpoint` / `claim_endpoint` / `events_endpoint` / `identity_types_supported` / `identity_assertion.assertion_types_supported` / `events_supported`。

**判定**: `identity_endpoint` 以外は独自キーで、`claim_endpoint` と `events_endpoint` が無い。**ただし auth.md は RFC ではなく単一ベンダーの参照実装**なので、「違反」ではなく「互換性が低い」が正確。プローズ部分（認証表・delete_token の設計）は読みやすく、**トークン設計（32バイト乱数 base64url・SHA-256 の16進のみ保存・再発行不可・Authorization: Bearer）は合格点**。

**修正**: `claim_uri` は既に表にあるので、`agent_auth` の JSON にも `claim_endpoint` として入れ、`events_endpoint` / `identity_types_supported` を追加する（値は `"none"` / `["bearer"]` 系でよい）。

