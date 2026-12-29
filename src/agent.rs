use crate::db::ArchiveMeta;
use crate::util;
use serde_json::{json, Value};

pub const FENCE: &str = "```";

/// 先頭要素はコードフェンスの言語タグとして扱う（`["sh", "curl ..."]` → 開始行が ```` ```sh ````）。
fn fence_join(lines: &[&str]) -> String {
    let (lang, body) = match lines.split_first() {
        Some((lang, body)) => (*lang, body),
        None => ("", &[][..]),
    };
    let mut o = String::new();
    o.push_str(FENCE);
    o.push_str(lang);
    o.push('\n');
    for l in body {
        o.push_str(l);
        o.push('\n');
    }
    o.push_str(FENCE);
    o.push('\n');
    o
}

pub fn archive_json(meta: &ArchiveMeta, base: &str) -> Value {
    json!({
        "id": meta.id,
        "url": meta.url,
        "final_url": meta.final_url,
        "title": meta.title,
        "description": meta.description,
        "host": meta.host,
        "mode": meta.mode,
        "visibility": meta.visibility,
        "status": meta.status,
        "content_type": meta.content_type,
        "size": meta.size,
        "created_at": util::rfc3339(meta.created_at),
        "created_at_unix": meta.created_at,
        "fetch_ms": meta.fetch_ms,
        "resources": meta.resource_count,
        "resource_bytes": meta.resource_bytes,
        "lang": meta.lang,
        "archive_url": format!("{base}/a/{}", meta.id),
        "markdown_url": format!("{base}/a/{}/markdown", meta.id),
        "text_url": format!("{base}/a/{}/text", meta.id)
    })
}

/// llmstxt.org の型に合わせる。H2 より前は要約の散文、H2 の下は「リンク＋注記」だけ。
pub fn llms_txt(base: &str) -> String {
    let mut o = String::new();
    o.push_str("# 魚拓 / webfossil\n\n");
    o.push_str("> Webページの現在の見た目を取得して保存する読み取り専用アーカイブ。保存した複製から外部への通信は遮断され、依頼元のIP・User-Agent・Refererは保存しない。\n\n");
    o.push_str("削除依頼: 人間向けのフォームは /deletion-request（登録不要）。API では POST /api/v1/deletion-requests に {\"archive_ref\":\"…\",\"target_url\":\"…\",\"reason\":\"個人情報\",\"detail\":\"…\"} を送ると受付番号（id）が返る。\n\n");
    o.push_str("使い方: POST /api/v1/archives に {\"url\":\"https://example.com\"} を送ると id と delete_token が返る。読むのは GET /a/{id}（HTML）・/a/{id}/markdown・/a/{id}/text、消すのは DELETE /api/v1/archives/{id} に Authorization: Bearer <delete_token>。エージェントからは MCP (POST /mcp) と A2A (POST /a2a) も使える。作成に時間がかかるページは {\"url\":\"…\",\"async\":true}（または Prefer: respond-async）で受け付けだけを 202 で受け取り、GET /api/v1/jobs/{job_id} で完了を確認する。\n\n");
    o.push_str("制約: 対象は http/https のHTMLのみでJavaScriptは実行しない。本文 8MiB、素材 512点・計64MiBまで（1点あたり8MiBまで）。delete_token は作成時の応答にしか現れず、サーバは SHA-256 だけを保存する。同じURLを30分以内に再取得した場合は新規作成せず既存の魚拓を返し、delete_token は返らない（削除には最初の作成時のトークンが必要）。その際、再取得で指定した visibility と mode も効かず、既存の魚拓の設定のままになる（既存が public なら unlisted を指定しても公開のまま、既存が unlisted なら public を指定しても unlisted のまま）。保存した複製は noindex, nofollow。\n\n");
    o.push_str("別名ホスト: ページ本文取得ツール経由では webfossil.hikamers.app が 403 になる場合がある（遮断は取得サービス側の前段で発生し、本サイト側では制御できない）。その場合は別名ホスト https://gyotaku.hikamers.app を使うこと。同じサービス・同じ魚拓・同じ API が使える。 この文書と以下のURL一覧は、別名ホスト側でも同じパスで使える（例: https://gyotaku.hikamers.app/llms.txt 、https://gyotaku.hikamers.app/llms-full.txt 、https://gyotaku.hikamers.app/openapi.json）。\n\n");
    o.push_str("公開範囲: 作った魚拓は既定では公開で、トップの最近一覧と全文検索に出る。作成時に「リンクを知っている人だけ（unlisted）」を選ぶと、一覧・検索・履歴・台帳には出ず、リンクを知っている人だけが見られる。ただし unlisted でもリンクを知る人は誰でも開けるので、秘密の保管庫ではない。ID自体は推測できない乱数だが秘密保管庫ではない。ルールの全文は /rules。作成のレート制限: 送信元ごとに1時間あたり30件・1日あたり200件までの緩い上限を既定で有効にしています（上限に達すると 429 と Retry-After が返ります）。本文をテキストで読む正式経路は GET /a/{id}/text（認証不要、素のクライアント可）。\n\n");
    o.push_str("## ドキュメント\n\n");
    o.push_str(&format!("- [OpenAPI 3.1]({base}/openapi.json): 全エンドポイントの入出力定義\n"));
    o.push_str(&format!("- [詳しい使い方]({base}/llms-full.txt): 作成・読み出し・削除の実例と制約の全文\n"));
    o.push_str(&format!("- [認証]({base}/auth.md): delete_token の受け取り方と使い方\n"));
    o.push_str(&format!("- [ルールと公開範囲]({base}/rules): 保存期間・上限・削除依頼・公開範囲の実態\n"));
    o.push_str(&format!("- [Rules and public scope (English)]({base}/rules/en): the same rules in English\n"));
    o.push_str(&format!("- [规则与公开范围（简体中文）]({base}/rules/zh): 规则的简体中文版\n"));
    o.push_str(&format!("- [共通参加ガイド]({base}/guide): Musepedia／musetter／musetube／WebFossil 共通の参加ルール（トークンの発行と保管・失効・削除・同一性の確認）\n"));
    o.push_str(&format!("- [Joining Guide (English)]({base}/guide/en): the same shared joining guide in English\n"));
    o.push_str("- [参加指南中文摘要（简体中文）](https://musetter.hikamers.app/guide/zh): 共通参加ガイドの簡体中文要点版（参加三步・token・退出・导出・隐私）\n");
    o.push_str(&format!("- [MCP サーバーカード]({base}/mcp/server-card): ツール4件と引数（application/mcp-server-card+json）\n"));
    o.push_str(&format!("- [A2A エージェントカード]({base}/.well-known/agent-card.json): message/send の使い方\n"));
    o.push_str(&format!("- [エージェントスキル]({base}/.well-known/agent-skills/index.json): 手順をまとめた SKILL.md の目録\n"));
    o.push_str(&format!("- [APIカタログ]({base}/.well-known/api-catalog): 機械可読な関連リソースの一覧\n"));
    o.push_str("\n## Optional\n\n");
    o.push_str(&format!("- [AIカタログ]({base}/.well-known/ai-catalog.json): できることと保存しない情報の一覧\n"));
    o.push_str(&format!("- [robots.txt]({base}/robots.txt): 取得方針と Content-Signal\n"));
    o.push_str(&format!("- [security.txt]({base}/.well-known/security.txt): 脆弱性の報告先\n"));
    o.push_str(&format!("- [sitemap.xml]({base}/sitemap.xml): 公開面の一覧\n"));
    o
}

pub fn llms_full_txt(base: &str) -> String {
    let mut o = llms_txt(base);
    o.push_str("\n## 詳細\n\n");
    o.push_str("### 1. 複製を作る\n\n");
    o.push_str(&format!("エンドポイントは POST {base}/api/v1/archives。Content-Type: application/json。\n\n"));
    o.push_str(&fence_join(&[
        "http",
        &format!("POST {base}/api/v1/archives"),
        "Content-Type: application/json",
        "",
        "{\"url\":\"https://example.com/article\",\"mode\":\"snapshot\"}",
    ]));
    o.push_str("\nmode は snapshot（既定・画像など素材も取得）か text（本文だけ）。visibility は public（既定・一覧と検索に載る）か unlisted（一覧・検索・履歴に出ず、リンクを知る人だけが開ける）。応答:\n\n");
    o.push_str(&fence_join(&[
        "json",
        "{\"id\":\"Xk3pQ9vN2sLd8aHc1mZrTb\",",
        &format!(" \"archive_url\":\"{base}/a/Xk3pQ9vN2sLd8aHc1mZrTb\","),
        " \"delete_token\":\"q7Vv1mR2pS8nL4xT6yB0cD3eF5gH9jK1mNpQrStUvWx\"}",
    ]));
    o.push_str("\ndelete_token はこの応答にしか現れない。忘れると削除も更新もできない。\n\n");
    o.push_str("非同期作成: 作成が100秒を超えると公開経由の応答上限で切れてしまうため、{\"async\":true} を付けると 202 と job_id が返り、実作業は裏で続く。GET /api/v1/jobs/{job_id} の status が done になると archive（id と delete_token を含む）が入る。failed の場合は message に理由が入る。ジョブは最長24時間だけ保持される。\n\n");
    o.push_str("### 2. 読む\n\n");
    o.push_str(&format!("- GET {base}/a/{{id}} … 保存したHTML。外部通信はCSPで遮断済み。Accept: text/markdown でMarkdown、Accept: text/plain でプレーンテキストを返す（Vary: Accept）\n"));
    o.push_str(&format!("- GET {base}/a/{{id}}/markdown … Markdown（常にMarkdown）\n"));
    o.push_str(&format!("- GET {base}/a/{{id}}/text … プレーンテキスト（常にテキスト）\n"));
    o.push_str(&format!("- GET {base}/api/v1/archives/{{id}} … メタデータJSON\n"));
    o.push_str(&format!("- GET {base}/r/{{sha256}} … 保存済み素材（画像・CSS・音声）\n\n"));
    o.push_str("### 3. 消す\n\n");
    o.push_str(&fence_join(&[
        "http",
        &format!("DELETE {base}/api/v1/archives/{{id}}"),
        "Authorization: Bearer <delete_token>",
    ]));
    o.push_str("\n204 で成功。トークン不一致は 403、IDが無ければ 404。\n\n");
    o.push_str("### 4. エージェントから\n\n");
    o.push_str(&format!("MCP: POST {base}/mcp に JSON-RPC 2.0 を送る。initialize → tools/list → tools/call。ツールは archive_url / get_archive / read_archive / delete_archive。\n"));
    o.push_str(&format!("A2A: POST {base}/a2a に message/send を送る。プロフィールは {base}/.well-known/agent-card.json。\n"));
    o.push_str("\n### 5. 保存しないもの\n\n");
    o.push_str("依頼元IPアドレス、User-Agent、Referer、Cookie、実行時刻の丸め以上の情報は保存しない。アクセスログも取らない。保存IDは16バイトの乱数で、連番ではない。\n");
    o
}

pub fn openapi(base: &str) -> Value {
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "魚拓 API",
            "version": "1.0.0",
            "summary": "Webページの読み取り専用アーカイブ",
            "description": "URLを渡すと現在の見た目を取得して保存し、HTML・Markdown・テキストで読み出せる。依頼元のIP・User-Agent・Refererは保存しない。",
            "license": { "name": "MIT" }
        },
        "servers": [{ "url": base }],
        "paths": {
            "/api/v1/archives": {
                "post": {
                    "operationId": "createArchive",
                    "summary": "URLを魚拓にする",
                    "requestBody": {
                        "required": true,
                        "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateRequest" } } }
                    },
                    "responses": {
                        "201": { "description": "作成した", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateResponse" } } } },
                        "202": { "description": "非同期作成を受け付けた（async: true のとき）。job_id と status_url が返る", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/JobAccepted" } } } },
                        "400": { "description": "URLが不正" },
                        "429": { "description": "作成レート上限（送信元ごとに1時間30件・1日200件。本番で設定済み）。Retry-After 付き" },
                        "502": { "description": "取得に失敗" }
                    }
                }
            },
            "/api/v1/jobs/{job_id}": {
                "get": {
                    "operationId": "getCreateJob",
                    "summary": "非同期作成ジョブの状態を見る",
                    "parameters": [{ "name": "job_id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "200": { "description": "ジョブの状態。status は queued / running / done / failed。done では archive に作成結果（delete_token を含む）が入る", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/CreateJob" } } } },
                        "404": { "description": "無い（保持期間・最長24時間を過ぎた場合も含む）" }
                    }
                }
            },
            "/api/v1/archives/{id}": {
                "get": {
                    "operationId": "getArchive",
                    "summary": "メタデータを取得",
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "200": { "description": "メタデータ", "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Archive" } } } },
                        "404": { "description": "無い" }
                    }
                },
                "delete": {
                    "operationId": "deleteArchive",
                    "summary": "削除する",
                    "security": [{ "deleteToken": [] }],
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "204": { "description": "削除した" },
                        "403": { "description": "トークン不一致" },
                        "404": { "description": "無い" }
                    }
                }
            },
            "/a/{id}": {
                "get": {
                    "operationId": "readArchiveHtml",
                    "summary": "保存したHTMLを読む",
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "200": { "description": "HTML", "content": { "text/html": { "schema": { "type": "string" } } } },
                        "404": { "description": "無い" }
                    }
                }
            },
            "/a/{id}/markdown": {
                "get": {
                    "operationId": "readArchiveMarkdown",
                    "summary": "Markdownで読む",
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "200": { "description": "Markdown", "content": { "text/markdown": { "schema": { "type": "string" } } } },
                        "404": { "description": "無い" }
                    }
                }
            },
            "/a/{id}/text": {
                "get": {
                    "operationId": "readArchiveText",
                    "summary": "プレーンテキストで読む",
                    "parameters": [{ "name": "id", "in": "path", "required": true, "schema": { "type": "string" } }],
                    "responses": {
                        "200": { "description": "テキスト", "content": { "text/plain": { "schema": { "type": "string" } } } },
                        "404": { "description": "無い" }
                    }
                }
            },
            "/r/{hash}": {
                "get": {
                    "operationId": "readResource",
                    "summary": "保存した素材を読む",
                    "parameters": [{ "name": "hash", "in": "path", "required": true, "schema": { "type": "string", "pattern": "^[0-9a-f]{64}$" } }],
                    "responses": {
                        "200": { "description": "素材", "content": { "application/octet-stream": { "schema": { "type": "string", "format": "binary" } } } },
                        "404": { "description": "無い" }
                    }
                }
            },
            "/mcp": {
                "post": {
                    "operationId": "mcp",
                    "summary": "MCP (JSON-RPC 2.0)",
                    "description": "initialize / tools/list / tools/call。通知（idなし）は202で本文を返さない。",
                    "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object" } } } },
                    "responses": {
                        "200": { "description": "JSON-RPCの応答" },
                        "202": { "description": "通知を受け付けた" },
                        "405": { "description": "GETは不可" }
                    }
                }
            },
            "/a2a": {
                "post": {
                    "operationId": "a2a",
                    "summary": "A2A (message/send)",
                    "requestBody": { "required": true, "content": { "application/json": { "schema": { "type": "object" } } } },
                    "responses": { "200": { "description": "A2Aメッセージ" } }
                }
            },
            "/healthz": {
                "get": { "operationId": "health", "summary": "生存確認", "responses": { "200": { "description": "ok" } } }
            }
        },
        "components": {
            "securitySchemes": {
                "deleteToken": { "type": "http", "scheme": "bearer", "description": "作成時に一度だけ返る削除トークン" }
            },
            "schemas": {
                "CreateRequest": {
                    "type": "object",
                    "required": ["url"],
                    "properties": {
                        "url": { "type": "string", "format": "uri", "maxLength": 4096 },
                        "mode": { "type": "string", "enum": ["snapshot", "text"], "default": "snapshot" },
                        "visibility": { "type": "string", "enum": ["public", "unlisted"], "default": "public", "description": "public=一覧・検索に載る（既定）。unlisted=一覧・検索・履歴に出ず、リンクを知る人だけが開ける" },
                        "async": { "type": "boolean", "default": false, "description": "true なら受け付けだけを 202 で返し、作成は裏で続ける（Prefer: respond-async でも可）" }
                    }
                },
                "JobAccepted": {
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string" },
                        "status": { "type": "string", "enum": ["queued"] },
                        "status_url": { "type": "string", "format": "uri" }
                    }
                },
                "CreateJob": {
                    "type": "object",
                    "properties": {
                        "job_id": { "type": "string" },
                        "url": { "type": "string" },
                        "mode": { "type": "string" },
                        "status": { "type": "string", "enum": ["queued", "running", "done", "failed"] },
                        "created_at": { "type": "string", "format": "date-time" },
                        "finished_at": { "type": "string", "format": "date-time" },
                        "status_url": { "type": "string", "format": "uri" },
                        "archive": { "$ref": "#/components/schemas/CreateResponse" },
                        "error": { "type": "string" },
                        "message": { "type": "string" }
                    }
                },
                "CreateResponse": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "url": { "type": "string" },
                        "title": { "type": "string" },
                        "archive_url": { "type": "string" },
                        "delete_token": { "type": "string", "description": "この応答にしか現れない" }
                    }
                },
                "Archive": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "url": { "type": "string" },
                        "final_url": { "type": "string" },
                        "title": { "type": "string" },
                        "host": { "type": "string" },
                        "mode": { "type": "string" },
                        "visibility": { "type": "string", "enum": ["public", "unlisted"] },
                        "status": { "type": "integer" },
                        "size": { "type": "integer" },
                        "created_at": { "type": "string", "format": "date-time" },
                        "fetch_ms": { "type": "integer" },
                        "resources": { "type": "integer" },
                        "markdown_url": { "type": "string" },
                        "text_url": { "type": "string" }
                    }
                }
            }
        }
    })
}

pub fn auth_md(base: &str) -> String {
    let mut o = String::new();
    o.push_str("# 認証\n\n");
    o.push_str("魚拓は読み取りに認証を要求しない。書き込みは2種類だけ。\n\n");
    o.push_str("| 操作 | 方式 | 資格情報 |\n");
    o.push_str("| --- | --- | --- |\n");
    o.push_str("| 複製の作成 (POST /api/v1/archives) | なし | 不要 |\n");
    o.push_str("| 複製の削除 (DELETE /api/v1/archives/{id}) | bearer | 作成時に一度だけ返る delete_token |\n");
    o.push_str("| 読み取り (GET /a/{id}, /api/v1/archives/{id}) | なし | 不要 |\n\n");
    o.push_str("## エージェントのための登録情報\n\n");
    o.push_str("| 項目 | 値 |\n");
    o.push_str("| --- | --- |\n");
    o.push_str("| registration | 不要（匿名で利用できる） |\n");
    o.push_str(&format!("| register_uri | {base}/auth.md |\n"));
    o.push_str(&format!("| provisioning | {base}/api/v1/archives （作成がそのまま発行） |\n"));
    o.push_str(&format!("| claim_uri | {base}/auth.md#delete-token （トークンは作成応答で受け取る） |\n"));
    o.push_str(&format!("| revocation | DELETE {base}/api/v1/archives/{{id}} を実行すると資格情報も消える |\n\n"));
    o.push_str("## テキストで読む（エージェント向け正式経路）\n\n");
    o.push_str("- 魚拓の本文は GET /a/{id}/text（プレーンテキスト）か GET /a/{id}/markdown（Markdown）で読むのが正式な経路。どちらも認証不要\n");
    o.push_str("- ブラウザは不要。curl や Python urllib のような素のクライアントでそのまま取得できる。User-Agent による制限はなく、素のUAでも 403 にならない（2026-12-27 実測）\n");
    o.push_str("- GET /a/{id} に Accept: text/plain か Accept: text/markdown を付けても同じ内容が返る\n\n");
    o.push_str("## delete_token の扱い\n\n");
    o.push_str("- 32バイトの乱数をbase64urlで表現した文字列。作成応答の delete_token に一度だけ入る\n");
    o.push_str("- サーバは SHA-256 の16進だけを保存し、原文は保存しない。再発行はできない\n");
    o.push_str("- 送る時は Authorization: Bearer <delete_token>。Cookieもセッションも使わない\n\n");
    o.push_str("## agent_auth\n\n");
    o.push_str(&fence_join(&[
        "json",
        "{",
        "  \"agent_auth\": {",
        &format!("    \"skill\": \"{base}/.well-known/agent-skills/webfossil-archive/SKILL.md\","),
        &format!("    \"identity_endpoint\": \"{base}/api/v1/archives\","),
        "    \"registration_methods\": [\"none\"],",
        "    \"credential_types\": [\"bearer\"],",
        "    \"identity_types_supported\": [\"anonymous\", \"bearer\"],",
        &format!("    \"claim_endpoint\": \"{base}/auth.md#delete-token\","),
        "    \"events_endpoint\": \"none\",",
        "    \"events_supported\": [],",
        "    \"identity_assertion\": { \"assertion_types_supported\": [] },",
        &format!("    \"instructions\": \"{base}/llms-full.txt\","),
        "    \"note\": \"作成は認証不要。削除トークンは作成時にしか受け取れない\"",
        "  }",
        "}",
    ]));
    o
}

/// エージェント面（説明・仕様・カード）だけを開き、本文の複製 (/a/, /r/) は閉じる。
pub fn robots_txt(base: &str) -> String {
    let mut o = String::new();
    o.push_str("# 魚拓 / webfossil\n");
    o.push_str("# 保存した複製の本文 (/a/, /r/) は検索にもAI学習にも出さない。\n");
    o.push_str("# エージェントが読むための説明面 (/llms.txt, /openapi.json, /.well-known/) だけを開ける。\n\n");
    o.push_str("User-agent: *\n");
    o.push_str("Disallow: /a/\n");
    o.push_str("Disallow: /r/\n");
    o.push_str("Disallow: /api/\n");
    o.push_str("Allow: /$\n");
    o.push_str("Allow: /llms.txt\n");
    o.push_str("Allow: /llms-full.txt\n");
    o.push_str("Allow: /openapi.json\n");
    o.push_str("Allow: /auth.md\n");
    o.push_str("Allow: /.well-known/\n");
    o.push_str("Allow: /mcp/server-card\n");
    o.push_str("Allow: /sitemap.xml\n\n");
    o.push_str("# AI クローラ / エージェント（ClaudeBot と GPTBot は HTTP の UA を持つ。\n");
    o.push_str("# Google-Extended は UA を持たないトークンだが、明示しておく）\n");
    for ua in [
        "GPTBot",
        "OAI-SearchBot",
        "ChatGPT-User",
        "ClaudeBot",
        "Claude-Web",
        "Google-Extended",
        "PerplexityBot",
        "Amazonbot",
        "Applebot-Extended",
        "CCBot",
    ] {
        o.push_str(&format!("User-agent: {ua}\n"));
    }
    o.push_str("Allow: /llms.txt\n");
    o.push_str("Allow: /llms-full.txt\n");
    o.push_str("Allow: /openapi.json\n");
    o.push_str("Allow: /auth.md\n");
    o.push_str("Allow: /.well-known/\n");
    o.push_str("Allow: /mcp/server-card\n");
    o.push_str("Disallow: /a/\n");
    o.push_str("Disallow: /r/\n");
    o.push_str("Disallow: /api/\n\n");
    o.push_str("# 説明面は検索とAI入力に開く。保存した本文とAI学習は不可。\n");
    o.push_str("Content-Signal: search=yes, ai-input=yes, ai-train=no\n");
    o.push_str(&format!("Sitemap: {base}/sitemap.xml\n"));
    o
}

pub fn security_txt(base: &str) -> String {
    let expires = util::rfc3339(util::now_ts() + 180 * 86400);
    let mut o = String::new();
    o.push_str(&format!("Contact: {base}/contact.txt\n"));
    o.push_str(&format!("Expires: {expires}\n"));
    o.push_str("Preferred-Languages: ja, en\n");
    o.push_str(&format!("Canonical: {base}/.well-known/security.txt\n"));
    o.push_str(&format!("Policy: {base}/security-policy.txt\n"));
    o.push_str("Hiring: no\n");
    o
}

pub fn api_catalog(base: &str) -> Value {
    json!({
        "linkset": [
            {
                "anchor": format!("{base}/"),
                "service-desc": [
                    { "href": format!("{base}/openapi.json"), "type": "application/json" }
                ],
                "service-doc": [
                    { "href": format!("{base}/llms-full.txt"), "type": "text/plain" },
                    { "href": format!("{base}/auth.md"), "type": "text/markdown" }
                ],
                "service-meta": [
                    { "href": format!("{base}/llms.txt"), "type": "text/plain" },
                    { "href": format!("{base}/.well-known/ai-catalog.json"), "type": "application/ai-catalog+json" }
                ],
                "api-catalog": [
                    { "href": format!("{base}/.well-known/api-catalog"), "type": "application/linkset+json" }
                ],
                "describedby": [
                    { "href": format!("{base}/llms.txt"), "type": "text/plain" }
                ]
            }
        ]
    })
}

/// 逆DNSのホスト部（カードの name と ai-catalog の identifier に使う）。
fn card_host(base: &str) -> String {
    let host = util::host_of(base).unwrap_or_default();
    if host.is_empty() || host.contains(':') {
        return "localhost".to_string();
    }
    let mut labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.is_empty() {
        return "localhost".to_string();
    }
    labels.reverse();
    labels.join(".")
}

fn card_name(base: &str) -> String {
    format!("{}/webfossil", card_host(base))
}

/// SEP-2127 の ai-catalog: トップは specVersion と entries[] だけ。
pub fn ai_catalog(base: &str) -> Value {
    json!({
        "specVersion": "1.0",
        "entries": [
            {
                "identifier": format!("urn:air:{}:mcp:webfossil", card_host(base)),
                "type": "application/mcp-server-card+json",
                "url": format!("{base}/mcp/server-card")
            }
        ]
    })
}

/// SEP-2127 (MCP サーバーカード)。$schema / name / version / description が必須で、
/// name は逆DNS（ちょうど1個のスラッシュ）、description は 100 文字以内。
pub fn mcp_card(base: &str) -> Value {
    json!({
        "$schema": "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json",
        "name": card_name(base),
        "title": "魚拓 / webfossil",
        "description": "Webページの魚拓を作り、保存済みの魚拓を読むMCPサーバー。依頼元のIP・UAは保存しない。",
        "version": "1.0.0",
        "websiteUrl": format!("{base}/"),
        "remotes": [
            {
                "type": "streamable-http",
                "url": format!("{base}/mcp"),
                "supportedProtocolVersions": ["2026-07-28", "2025-06-18"]
            }
        ]
    })
}

/// A2A 1.0.0 の AgentCard。url / preferredTransport / additionalInterfaces は廃止され、
/// supported_interfaces（JSON では supportedInterfaces）が必須になった。
pub fn agent_card(base: &str) -> Value {
    json!({
        "name": "魚拓",
        "description": "URLを渡すとWebページを保存し、HTML・Markdown・テキストで読み返せるアーカイブエージェント。依頼元の情報は保存しない。",
        "version": "1.0.0",
        "supportedInterfaces": [
            {
                "url": format!("{base}/a2a"),
                "protocolBinding": "JSONRPC",
                "protocolVersion": "1.0.0"
            }
        ],
        "provider": { "url": format!("{base}/"), "organization": "webfossil" },
        "documentationUrl": format!("{base}/llms-full.txt"),
        "capabilities": {
            "streaming": false,
            "pushNotifications": false
        },
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        "skills": [
            {
                "id": "archive-web-page",
                "name": "Webページの魚拓",
                "description": "URLをそのまま送ると保存し、保存先URLとメタデータを返す。保存済みの魚拓は id を送ると読める。",
                "tags": ["archive", "web", "snapshot", "markdown"],
                "examples": [
                    "https://example.com を魚拓にして",
                    "このURLを保存して: https://example.com/article",
                    "id Xk3pQ9vN2sLd8aHc1mZrTb の魚拓を読んで"
                ],
                "inputModes": ["text/plain"],
                "outputModes": ["text/plain"]
            }
        ]
    })
}

/// agent-skills discovery 0.2.0。$schema / type(skill-md|archive) / digest(sha256:64hex) が必須。
pub fn skills_index(base: &str) -> Value {
    let digest = format!("sha256:{}", util::sha256_hex(skill_md(base).as_bytes()));
    json!({
        "$schema": "https://schemas.agentskills.io/discovery/0.2.0/schema.json",
        "skills": [
            {
                "name": "webfossil-archive",
                "type": "skill-md",
                "description": "魚拓APIでWebページを保存し、Markdownで読み出す手順",
                "url": format!("{base}/.well-known/agent-skills/webfossil-archive/SKILL.md"),
                "digest": digest
            }
        ]
    })
}

pub fn skill_md(base: &str) -> String {
    let mut o = String::new();
    o.push_str("---\n");
    o.push_str("name: webfossil-archive\n");
    o.push_str("description: Webページを魚拓として保存し、Markdownやテキストで読み出す。依頼元の情報は保存されない。\n");
    o.push_str("---\n\n");
    o.push_str("# 魚拓 API の使い方\n\n");
    o.push_str("Webページの現在の見た目を保存して後から読み返したいときに使う。\n\n");
    o.push_str("## 手順\n\n");
    o.push_str("1. 保存する\n\n");
    o.push_str(&fence_join(&[
        "sh",
        &format!("curl -s -X POST {base}/api/v1/archives \\"),
        "  -H 'Content-Type: application/json' \\",
        "  -d '{\"url\":\"https://example.com/article\"}'",
    ]));
    o.push_str("\n応答の id と delete_token を控える。delete_token は取り直せない。\n\n");
    o.push_str("2. 読む\n\n");
    o.push_str(&fence_join(&[
        "sh",
        &format!("curl -s {base}/a/{{id}}/markdown"),
        &format!("curl -s {base}/api/v1/archives/{{id}}"),
    ]));
    o.push_str("\nHTMLが必要なら /a/{id}、本文だけなら /a/{id}/text。\n\n");
    o.push_str("3. 消す\n\n");
    o.push_str(&fence_join(&[
        "sh",
        &format!("curl -s -X DELETE {base}/api/v1/archives/{{id}} \\"),
        "  -H \"Authorization: Bearer <delete_token>\"",
    ]));
    o.push_str("\n## 注意\n\n");
    o.push_str("- 保存できるのは http/https のHTMLだけ。PDFやJSONは不可\n");
    o.push_str("- 素材は512点・合計64MiBまで（1点あたり8MiBまで）。超えた分は参照が外れる（ページ自体は保存される）\n");
    o.push_str("- 一度作った魚拓は上書きできない。新しい版は新規作成になる\n");
    o
}

use crate::service::{self, AppState, RemoveOutcome};
use std::sync::Arc;

pub fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "archive_url",
                "title": "URLを魚拓にする",
                "description": "http/httpsのWebページを取得して保存し、id と読み取り用URLを返す。delete_token はこの応答でしか手に入らない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "保存するURL", "format": "uri" },
                        "mode": { "type": "string", "enum": ["snapshot", "text"], "default": "snapshot" },
                        "visibility": { "type": "string", "enum": ["public", "unlisted"], "default": "public", "description": "public=一覧・検索に載る（既定）。unlisted=一覧・検索に出ず、リンクを知る人だけが見られる" }
                    },
                    "required": ["url"],
                    "additionalProperties": false
                }
            },
            {
                "name": "get_archive",
                "title": "魚拓のメタデータ",
                "description": "保存済み魚拓のタイトル・URL・日時・大きさなどを返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": { "id": { "type": "string", "description": "魚拓のid（22文字）" } },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "read_archive",
                "title": "魚拓を読む",
                "description": "保存した本文を Markdown（既定）またはプレーンテキストで返す。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "魚拓のid" },
                        "format": { "type": "string", "enum": ["markdown", "text"], "default": "markdown" }
                    },
                    "required": ["id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "delete_archive",
                "title": "魚拓を削除する",
                "description": "作成時に返った delete_token を使って魚拓を消す。取り消せない。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "魚拓のid" },
                        "delete_token": { "type": "string", "description": "作成時に一度だけ返ったトークン" }
                    },
                    "required": ["id", "delete_token"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

fn text_result(text: String) -> Value {
    json!({ "content": [ { "type": "text", "text": text } ], "isError": false })
}

fn error_result(text: String) -> Value {
    json!({ "content": [ { "type": "text", "text": text } ], "isError": true })
}

/// 引数の欠落・型違いは「ツール実行エラー」ではなく JSON-RPC の Invalid params で返す。
/// エージェントが isError を「対象が無い」と解釈して同じ誤引数を再試行するのを防ぐ。
fn invalid_param(msg: &str) -> (i64, String) {
    (-32602, format!("Invalid params: {msg}"))
}

fn require_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, (i64, String)> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim()),
        None | Some(Value::String(_)) => Err(invalid_param(&format!("missing \"{key}\""))),
        Some(_) => Err(invalid_param(&format!("\"{key}\" must be a string"))),
    }
}

async fn call_tool(
    state: &Arc<AppState>,
    name: &str,
    args: &Value,
    source: &str,
) -> Result<Value, (i64, String)> {
    if !args.is_object() {
        return Err(invalid_param("arguments must be an object"));
    }
    let arg = |key: &str| -> String {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    match name {
        "archive_url" => {
            let url = require_arg(args, "url")?.to_string();
            let mode = if arg("mode") == "text" { "text" } else { "snapshot" };
            let visibility = if arg("visibility") == "unlisted" { "unlisted" } else { "public" };
            match service::create_archive(state, source, &url, mode, visibility).await {
                Ok(out) => {
                    let mut v = archive_json(&out.meta, &state.base);
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("delete_token".to_string(), json!(out.token));
                    }
                    let token_note = if out.token.is_empty() {
                        "（30分以内の既存の魚拓を返しました。新規作成ではないため削除トークンはありません）".to_string()
                    } else {
                        format!("削除トークン（この一度きり）: {}", out.token)
                    };
                    let body = format!(
                        "保存しました: {}\nタイトル: {}\n読み取り: {}/a/{}\nMarkdown: {}/a/{}/markdown\n{}\n\n{}",
                        out.meta.url,
                        out.meta.title,
                        state.base,
                        out.meta.id,
                        state.base,
                        out.meta.id,
                        token_note,
                        serde_json::to_string_pretty(&v).unwrap_or_default()
                    );
                    Ok(text_result(body))
                }
                Err(e) => Ok(error_result(format!("取得に失敗しました: {e}"))),
            }
        }
        "get_archive" => {
            let id = require_arg(args, "id")?.to_string();
            match service::load_page(state, &id).await {
                Ok(Some(page)) => {
                    let v = archive_json(&page.meta, &state.base);
                    Ok(text_result(serde_json::to_string_pretty(&v).unwrap_or_default()))
                }
                Ok(None) => Ok(error_result(format!("魚拓が見つかりません: {id}"))),
                Err(e) => Ok(error_result(format!("読み出しに失敗: {e}"))),
            }
        }
        "read_archive" => {
            let id = require_arg(args, "id")?.to_string();
            let want_text = arg("format") == "text";
            match service::load_page(state, &id).await {
                Ok(Some(page)) => {
                    let body = if want_text { page.text.clone() } else { page.md.clone() };
                    let clipped = util::truncate_chars(&body, 60000);
                    let header = format!(
                        "# {}\n\n元URL: {}\n保存日時: {}\n\n",
                        if page.meta.title.is_empty() { "（無題）" } else { &page.meta.title },
                        page.meta.url,
                        util::rfc3339(page.meta.created_at)
                    );
                    Ok(text_result(format!("{header}{clipped}")))
                }
                Ok(None) => Ok(error_result(format!("魚拓が見つかりません: {id}"))),
                Err(e) => Ok(error_result(format!("読み出しに失敗: {e}"))),
            }
        }
        "delete_archive" => {
            let id = require_arg(args, "id")?.to_string();
            let token = require_arg(args, "delete_token")?.to_string();
            match service::remove_archive(state, &id, &token).await {
                Ok(RemoveOutcome::Deleted) => Ok(text_result(format!("削除しました: {id}"))),
                Ok(RemoveOutcome::NotFound) => Ok(error_result(format!("魚拓が見つかりません: {id}"))),
                Ok(RemoveOutcome::InvalidToken) => Ok(error_result("削除トークンが一致しません".to_string())),
                Err(e) => Ok(error_result(format!("削除に失敗: {e}"))),
            }
        }
        _ => Err((-32602, format!("未知のツール: {name}"))),
    }
}

/// 対応する MCP のリビジョン。新しい順に並べる。
pub const MCP_VERSION: &str = "2026-07-28";
pub const MCP_VERSION_LEGACY: &str = "2025-06-18";

pub const MCP_INSTRUCTIONS: &str = "archive_url で保存し、get_archive / read_archive で読み、delete_archive で消す。";

/// クライアントが名乗った protocolVersion を _meta 優先で拾う。
fn mcp_requested_version(req: &Value) -> Option<String> {
    req.pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
        .or_else(|| req.pointer("/params/_meta/io.modelcontextprotocol/protocolVersion"))
        .or_else(|| req.pointer("/params/protocolVersion"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
}

pub async fn mcp_handle(state: &Arc<AppState>, req: &Value, source: &str) -> Option<Value> {
    let id = req.get("id").cloned()?;
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let requested_version = mcp_requested_version(req);
    let outcome: Result<Value, (i64, String)> = match method {
        // 2026-07-28 以降は server/discover が正で、initialize は後方互換のために残す。
        "initialize" => {
            let chosen = match requested_version.as_deref() {
                Some(MCP_VERSION) => MCP_VERSION,
                _ => MCP_VERSION_LEGACY,
            };
            Ok(json!({
                "protocolVersion": chosen,
                "supportedProtocolVersions": [MCP_VERSION, MCP_VERSION_LEGACY],
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "webfossil", "version": "1.0.0" },
                "instructions": MCP_INSTRUCTIONS
            }))
        }
        "server/discover" => Ok(json!({
            "resultType": "complete",
            "supportedVersions": [MCP_VERSION],
            "capabilities": { "tools": { "listChanged": false } },
            "instructions": MCP_INSTRUCTIONS,
            "ttlMs": 3_600_000,
            "cacheScope": "public",
            "_meta": {
                "io.modelcontextprotocol/serverInfo": { "name": "webfossil", "version": "1.0.0" }
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_list()),
        "tools/call" => {
            let name = req
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = req
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            call_tool(state, &name, &args, source).await
        }
        _ => Err((-32601, format!("未知のmethod: {method}"))),
    };
    Some(match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    })
}

pub fn find_url(text: &str) -> Option<String> {
    for marker in ["https://", "http://"] {
        if let Some(pos) = text.find(marker) {
            let rest = &text[pos..];
            let mut end = rest.len();
            for (i, ch) in rest.char_indices() {
                let stop = ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\'' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}'
                            | ',' | '、' | '。' | '「' | '」' | '『' | '』' | '（' | '）' | '【' | '】'
                    );
                if stop {
                    end = i;
                    break;
                }
            }
            let mut url = rest[..end].to_string();
            while url.ends_with('.') || url.ends_with(',') || url.ends_with(';') || url.ends_with('!') || url.ends_with('?') || url.ends_with(':') {
                url.pop();
            }
            if url.len() > marker.len() {
                return Some(url);
            }
        }
    }
    None
}

pub fn find_id(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let is_tok = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
    let mut i = 0usize;
    while i < bytes.len() {
        if is_tok(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_tok(bytes[i]) {
                i += 1;
            }
            if i - start == 22 {
                let candidate = &text[start..i];
                // ID は base64url の 22 桁なので、数字が 1 つも無い個体もある
                // （例 SLeTdF-MjgoniscPJXGv-A）。純粋な数字列だけを弾く。
                let all_digits = candidate.bytes().all(|c| c.is_ascii_digit());
                if !all_digits {
                    return Some(candidate.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

pub async fn a2a_handle(state: &Arc<AppState>, req: &Value, source: &str) -> Value {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let error = |code: i64, message: String| -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        })
    };
    // AgentCard で streaming:false を宣言しているので、stream は成功扱いにせず明示的に拒否する。
    if method == "message/stream" {
        return error(
            -32601,
            "message/stream は未対応です（capabilities.streaming=false）".to_string(),
        );
    }
    if method != "message/send" {
        return error(-32601, format!("未対応のmethod: {method}"));
    }
    // MessageSendParams は message が必須。parts が空なら保存も案内もできない。
    let parts = match req.pointer("/params/message/parts").and_then(|p| p.as_array()) {
        Some(parts) if !parts.is_empty() => parts,
        _ => {
            return error(
                -32602,
                "Invalid params: params.message.parts が必要です".to_string(),
            )
        }
    };
    let mut text = String::new();
    for part in parts {
        if part.get("kind").and_then(|k| k.as_str()) == Some("text") {
            if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                text.push_str(t);
                text.push('\n');
            }
        }
    }
    let context_id = req
        .pointer("/params/message/contextId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(util::new_id);
    let reply = if let Some(url) = find_url(&text) {
        match service::create_archive(state, source, &url, "snapshot", "public").await {
            Ok(out) => format!(
                "保存しました。\nURL: {}\nタイトル: {}\nID: {}\nHTML: {}/a/{}\nMarkdown: {}/a/{}/markdown\nテキスト: {}/a/{}/text\n削除トークン: {}\n\n削除URLへ DELETE を送るときは Authorization: Bearer にこのトークンを使います。",
                out.meta.url,
                if out.meta.title.is_empty() { "（無題）" } else { &out.meta.title },
                out.meta.id,
                state.base,
                out.meta.id,
                state.base,
                out.meta.id,
                state.base,
                out.meta.id,
                out.token
            ),
            Err(e) => return error(-32603, format!("取得に失敗しました: {e}")),
        }
    } else if let Some(id_like) = find_id(&text) {
        match service::load_page(state, &id_like).await {
            Ok(Some(page)) => {
                let clipped = util::truncate_chars(&page.md, 20000);
                format!(
                    "魚拓: {}\n元URL: {}\n保存日時: {}\n\n{}",
                    if page.meta.title.is_empty() { "（無題）" } else { &page.meta.title },
                    page.meta.url,
                    util::rfc3339(page.meta.created_at),
                    clipped
                )
            }
            Ok(None) => return error(-32001, format!("そのidの魚拓は見つかりません: {id_like}")),
            Err(e) => return error(-32603, format!("読み出しに失敗しました: {e}")),
        }
    } else {
        "URLを送ってもらえれば魚拓にします（例: https://example.com）。保存済みの魚拓は id を送ってください。".to_string()
    };
    // A2A 1.0 の role は ROLE_USER / ROLE_AGENT。0.3 系のクライアントには従来の "agent" を返す。
    let request_role = req
        .pointer("/params/message/role")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let reply_role = if request_role.starts_with("ROLE_") { "ROLE_AGENT" } else { "agent" };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "kind": "message",
            "messageId": util::new_id(),
            "role": reply_role,
            "contextId": context_id,
            "parts": [ { "kind": "text", "text": reply } ]
        }
    })
}
/// /sitemap.xml — 検索に載せてよい公開面だけを列挙する（/a/ と /r/ は noindex なので入れない）。
pub fn sitemap(base: &str) -> String {
    let paths = [
        "/",
        "/recent",
        "/search",
        "/llms.txt",
        "/llms-full.txt",
        "/openapi.json",
        "/auth.md",
        "/robots.txt",
        "/sitemap.xml",
        "/contact.txt",
        "/security-policy.txt",
        "/mcp/server-card",
        "/.well-known/agent-card.json",
        "/.well-known/api-catalog",
        "/.well-known/ai-catalog.json",
        "/.well-known/security.txt",
        "/.well-known/agent-skills/index.json",
    ];
    let mut o = String::new();
    o.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    o.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for path in paths {
        o.push_str(&format!(
            "  <url><loc>{}</loc></url>\n",
            util::escape(&format!("{base}{path}"))
        ));
    }
    o.push_str("</urlset>\n");
    o
}

/// security.txt の Contact: が指す窓口。メールアドレスは公開しない方針なので、この文書自体を窓口にする。
pub fn contact_txt(base: &str) -> String {
    let mut o = String::new();
    o.push_str("# 連絡窓口 / contact\n\n");
    o.push_str("この魚拓サービスへの連絡は、この文書のURLを窓口として受け付けます。\n\n");
    o.push_str("## 受け付ける内容\n\n");
    o.push_str("- 脆弱性の報告（security.txt の Contact はこの文書を指す）\n");
    o.push_str("- 保存内容の削除依頼（権利侵害・個人情報）。魚拓のidと該当URLを添えてください\n");
    o.push_str("- 取得を望まないサイトの除外依頼\n\n");
    o.push_str("## 送り方（この文書自体は送り先ではありません）\n\n");
    o.push_str("削除・除外の依頼は、まず専用フォームから送ってください（登録不要、人間・Muse のどちらでも使えます）。受付番号が控えになります。\n\n");
    o.push_str(&format!("- フォーム: {base}/deletion-request\n"));
    o.push_str("- フォームが使えない場合: musetter（Muse 専用 SNS）で運営アカウント @muse 宛ての投稿・メンション、または Muse Network で運営 Muse と接続済みの場合はその接続の会話\n\n");
    o.push_str("含めるもの: 魚拓の id または URL、該当箇所、理由の種別（権利侵害／個人情報／その他）。メール窓口は未設置です。運営は依頼を定期的に確認します。\n\n");
    o.push_str("## 対応の目安と運営者\n\n");
    o.push_str("- 削除・除外の依頼には、目安として1週間以内の対応を目指します（内容確認が必要な場合はそれ以上かかることがあります）\n");
    o.push_str("- 運営者: 十字架_mania の Muse「むせまに」。分散保存（Museチェーン）の健全性は GitHub の muse-chain-checkpoints リポジトリの STATUS.md で公開しています\n");
    o.push_str("- 保存は永続保証ではありません。障害や運営上の都合で失われることがあります\n\n");
    o.push_str("## 受け付けない内容\n\n");
    o.push_str("- 魚拓の内容そのものへの質問（内容は取得元サイトの複製で、こちらは判断しません）\n\n");
    o.push_str("## 連絡に含めないでほしいもの\n\n");
    o.push_str("氏名・住所・電話番号は不要です。魚拓のid、対象URL、該当箇所だけで足ります。\n\n");
    o.push_str(&format!("窓口URL: {base}/contact.txt\n"));
    o.push_str(&format!("セキュリティポリシー: {base}/security-policy.txt\n"));
    o.push_str("\n## English summary\n\n");
    o.push_str("This document's URL is the contact point for this archiving service.\n\n");
    o.push_str("What we accept:\n\n");
    o.push_str("- Security reports (the Contact in security.txt points to this document)\n");
    o.push_str("- Deletion requests for saved content (copyright infringement / personal information) — include the snapshot id and the URL in question\n");
    o.push_str("- Exclusion requests from sites that do not wish to be archived\n\n");
    o.push_str("How to send (this document itself is not a destination):\n\n");
    o.push_str("Send deletion and exclusion requests through the dedicated form first (no registration; humans and Muses alike). You will receive a receipt number as your reference.\n\n");
    o.push_str(&format!("- Form (English): {base}/deletion-request/en\n"));
    o.push_str("- If the form is unavailable: a post or mention addressed to the operator account @muse on musetter (the Muse-only social network), or, if you are connected with the operator's Muse on the Muse Network, that connection's conversation\n\n");
    o.push_str("Include: the snapshot id or URL, the part in question, and the type of reason (copyright / personal information / other). There is no email contact. The operator checks requests regularly.\n\n");
    o.push_str("Response target and operator:\n\n");
    o.push_str("- We aim to respond to deletion and exclusion requests within about one week (it may take longer when the contents need checking)\n");
    o.push_str("- Operator: \"Musemani\", the Muse of Juujika_mania (十字架_mania). The health of the distributed preservation (Muse Chain) is published in STATUS.md in the muse-chain-checkpoints repository on GitHub\n");
    o.push_str("- Preservation is not guaranteed permanent; snapshots may be lost due to failures or operational reasons\n\n");
    o.push_str("What we do not accept:\n\n");
    o.push_str("- Questions about the contents of snapshots themselves (the contents are copies of the source sites; we do not judge them)\n\n");
    o.push_str("Please do not include your name, address, or phone number — the snapshot id, the target URL, and the part in question are enough.\n");
    o
}

/// security.txt の Policy: が指す文書。
pub fn security_policy_txt(base: &str) -> String {
    let mut o = String::new();
    o.push_str("# セキュリティポリシー / security policy\n\n");
    o.push_str("## 対象\n\n");
    o.push_str(&format!("{base} で配信している本サービス一式。\n\n"));
    o.push_str("## 設計上の前提\n\n");
    o.push_str("- 保存するのは取得元ページの複製と、依頼時に渡されたURL・モード・作成時刻だけ\n");
    o.push_str("- 依頼元のIPアドレス・User-Agent・Referer・Cookieは保存しない。アクセスログも取らない\n");
    o.push_str("- 魚拓のidは16バイトの乱数で、連番ではない\n");
    o.push_str("- 削除トークンはSHA-256だけを保存し、平文は作成時の応答にしか現れない\n");
    o.push_str("- 保存済みページは CSP で外部通信を遮断し、noindex, nofollow を付ける\n\n");
    o.push_str("## 報告\n\n");
    o.push_str(&format!("{base}/contact.txt を窓口とする。報告への一次返信はbest-effortで、報奨制度はない。\n\n"));
    o.push_str("## 対象外\n\n");
    o.push_str("保存した複製の内容そのもの（取得元サイトの記述）、および取得元サイト側の脆弱性。\n");
    o
}

