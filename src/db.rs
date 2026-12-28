use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArchiveMeta {
    pub id: String,
    pub url: String,
    pub final_url: String,
    pub title: String,
    pub description: String,
    pub host: String,
    pub mode: String,
    pub status: u16,
    pub content_type: String,
    pub size: u64,
    pub created_at: i64,
    pub fetch_ms: u64,
    pub resource_count: usize,
    pub resource_bytes: u64,
    pub lang: String,
    /// 公開範囲: "public"（一覧・検索に載る）か "unlisted"（リンクを知る人だけ）。
    /// 旧データの JSON には無いので、欠けていたら "public" として読む。
    #[serde(default = "default_visibility")]
    pub visibility: String,
}

fn default_visibility() -> String {
    "public".to_string()
}

impl ArchiveMeta {
    pub fn is_unlisted(&self) -> bool {
        self.visibility == "unlisted"
    }
}

/// 作成入力の公開範囲を正規化する。"unlisted" 以外はすべて "public"。
pub fn normalize_visibility(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("unlisted") {
        "unlisted".to_string()
    } else {
        "public".to_string()
    }
}

#[derive(Clone, Debug)]
pub struct StoredArchive {
    pub meta: ArchiveMeta,
    pub delete_hash: String,
}

#[derive(Clone, Debug)]
pub struct NewResource {
    pub hash: String,
    pub mime: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct ResourceInfo {
    pub mime: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResourceEntry {
    pub hash: String,
    pub mime: String,
    pub size: u64,
    pub path: String,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub meta: ArchiveMeta,
    pub snippet: String,
}

pub enum DeleteOutcome {
    Deleted(Vec<String>),
    NotFound,
    InvalidToken,
}

/// プールに残す待機接続の上限。超えた分は drop して閉じる。
const MAX_IDLE: usize = 16;

#[derive(Clone)]
pub struct Db {
    path: PathBuf,
    fts: Arc<AtomicBool>,
    /// 使い終わった接続の置き場。毎リクエスト Connection::open すると
    /// WAL の索引読み直しと close 時 checkpoint が直列化して遅くなるため、
    /// 開いたままの接続を使い回す（rusqlite は !Sync なので Mutex で保護）。
    idle: Arc<Mutex<Vec<Connection>>>,
}

impl Db {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            fts: Arc::new(AtomicBool::new(false)),
            idle: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// プールから1本取り出す。空ならその場で開いて接続単位の PRAGMA を当てる。
    fn checkout(idle: &Arc<Mutex<Vec<Connection>>>, path: &PathBuf) -> Result<Connection> {
        if let Some(c) = idle.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Ok(c);
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL は DB ヘッダに永続するが、synchronous と foreign_keys は接続ごとの設定。
        conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        Ok(conn)
    }

    fn checkin(idle: &Arc<Mutex<Vec<Connection>>>, conn: Connection) {
        let mut v = idle.lock().unwrap_or_else(|e| e.into_inner());
        if v.len() < MAX_IDLE {
            v.push(conn);
        }
    }

    pub(crate) async fn with<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T> + Send + 'static,
    {
        let idle = self.idle.clone();
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || -> Result<T> {
            let conn = Db::checkout(&idle, &path)?;
            let out = f(&conn);
            if out.is_ok() {
                Db::checkin(&idle, conn);
            }
            out
        })
        .await?
    }
    pub async fn init(&self) -> Result<()> {
        let fts = self.fts.clone();
        self.with(move |conn| {
            conn.execute_batch(
                "PRAGMA journal_mode=WAL;
                 PRAGMA synchronous=NORMAL;
                 PRAGMA foreign_keys=ON;
                 CREATE TABLE IF NOT EXISTS archives(
                    id TEXT PRIMARY KEY,
                    delete_hash TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    data TEXT NOT NULL,
                    host TEXT NOT NULL DEFAULT '',
                    url_key TEXT NOT NULL DEFAULT ''
                 );
                 CREATE TABLE IF NOT EXISTS resources(
                    hash TEXT PRIMARY KEY,
                    mime TEXT NOT NULL,
                    size INTEGER NOT NULL,
                    refs INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS archive_resources(
                    archive_id TEXT NOT NULL REFERENCES archives(id) ON DELETE CASCADE,
                    hash TEXT NOT NULL,
                    PRIMARY KEY(archive_id, hash)
                 );
                 CREATE INDEX IF NOT EXISTS idx_archive_resources_hash ON archive_resources(hash);
                 CREATE TABLE IF NOT EXISTS deletion_requests(
                    id TEXT PRIMARY KEY,
                    archive_ref TEXT NOT NULL DEFAULT '',
                    target_url TEXT NOT NULL DEFAULT '',
                    reason TEXT NOT NULL DEFAULT '',
                    detail TEXT NOT NULL DEFAULT '',
                    contact TEXT NOT NULL DEFAULT '',
                    source TEXT NOT NULL DEFAULT '',
                    created_at INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'open'
                 );
                 CREATE INDEX IF NOT EXISTS idx_deletion_requests_created
                    ON deletion_requests(created_at DESC);",
            )?;
            // 既存DBの移行: host 列を足して JSON から埋め戻す（サイト別の履歴に使う）。
            conn.execute_batch("ALTER TABLE archives ADD COLUMN host TEXT NOT NULL DEFAULT '';")
                .ok();
            conn.execute_batch(
                "UPDATE archives SET host = COALESCE(json_extract(data, '$.host'), '')
                 WHERE host = '' AND COALESCE(json_extract(data, '$.host'), '') <> '';
                 CREATE INDEX IF NOT EXISTS idx_archives_host_created
                    ON archives(host, created_at DESC);",
            )?;
            // 既存DBの移行: url_key 列を足して JSON から埋め戻す（同一URLの履歴に使う）。
            conn.execute_batch(
                "ALTER TABLE archives ADD COLUMN url_key TEXT NOT NULL DEFAULT '';",
            )
            .ok();
            conn.execute_batch(
                "UPDATE archives SET url_key = COALESCE(json_extract(data, '$.url'), '')
                 WHERE url_key = '' AND COALESCE(json_extract(data, '$.url'), '') <> '';
                 CREATE INDEX IF NOT EXISTS idx_archives_url_created
                    ON archives(url_key, created_at DESC);",
            )?;
            // 既存DBの移行: visibility 列を足して JSON から埋め戻す（公開範囲の絞り込みに使う）。
            // 旧データの JSON には visibility が無いので、その分は 'public' のまま。
            conn.execute_batch(
                "ALTER TABLE archives ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';",
            )
            .ok();
            conn.execute_batch(
                "UPDATE archives SET visibility = COALESCE(json_extract(data, '$.visibility'), 'public')
                 WHERE COALESCE(json_extract(data, '$.visibility'), 'public') <> 'public';
                 CREATE INDEX IF NOT EXISTS idx_archives_visibility_created
                    ON archives(visibility, created_at DESC);",
            )?;
            // url_key は「URL として正規化した形」に統一する（user_version で一度だけ実施）。
            // 旧データは生の文字列のままなので、日本語URL（/wiki/メインページ 等）で
            // 履歴が引けなかった。ここで全行を util::url_key で再計算して揃える。
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version < 1 {
                let rows: Vec<(String, String, String)> = {
                    let mut st = conn.prepare("SELECT id, url_key, data FROM archives")?;
                    let it = st.query_map([], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                    })?;
                    it.filter_map(|r| r.ok()).collect()
                };
                let mut fixed = 0usize;
                for (id, old, data) in rows {
                    let url = serde_json::from_str::<ArchiveMeta>(&data)
                        .map(|m| m.url)
                        .unwrap_or_default();
                    let new = crate::util::url_key(&url);
                    if new != old {
                        conn.execute(
                            "UPDATE archives SET url_key = ?1 WHERE id = ?2",
                            params![new, id],
                        )?;
                        fixed += 1;
                    }
                }
                conn.execute_batch("PRAGMA user_version = 1;")?;
                if fixed > 0 {
                    eprintln!("[webfossil] url_key を正規化しました: {fixed} 件");
                }
            }
            // 本文検索: FTS5 trigram（日本語の部分一致も引ける）。使えない環境では LIKE に落ちる。
            match conn.execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS archive_fts USING fts5(
                    id UNINDEXED, url, title, description, body, tokenize='trigram'
                 );",
            ) {
                Ok(()) => fts.store(true, Ordering::Relaxed),
                Err(e) => eprintln!("[webfossil] FTS5 を初期化できません（LIKE 検索に切替）: {e}"),
            }
            Ok(())
        })
        .await
    }

    pub async fn insert_archive(
        &self,
        meta: &ArchiveMeta,
        delete_hash: &str,
        resources: &[NewResource],
        body: &str,
    ) -> Result<()> {
        let meta = meta.clone();
        let use_fts = self.fts.load(Ordering::Relaxed);
        let delete_hash = delete_hash.to_string();
        let resources = resources.to_vec();
        let body = index_body(body);
        self.with(move |conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let json = serde_json::to_string(&meta)?;
            // 履歴の照合キーは正規化した形で持つ（照合側も util::url_key を通す）。
            let url_key = crate::util::url_key(&meta.url);
            tx.execute(
                "INSERT INTO archives(id, delete_hash, created_at, data, host, url_key, visibility)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    meta.id,
                    delete_hash,
                    meta.created_at,
                    json,
                    meta.host,
                    url_key,
                    normalize_visibility(&meta.visibility)
                ],
            )?;
            for r in &resources {
                tx.execute(
                    "INSERT INTO resources(hash, mime, size, refs) VALUES (?1, ?2, ?3, 1)
                     ON CONFLICT(hash) DO UPDATE SET refs = refs + 1",
                    params![r.hash, r.mime, r.size as i64],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO archive_resources(archive_id, hash) VALUES (?1, ?2)",
                    params![meta.id, r.hash],
                )?;
            }
            if use_fts {
                tx.execute("DELETE FROM archive_fts WHERE id = ?1", params![meta.id])?;
                tx.execute(
                    "INSERT INTO archive_fts(id, url, title, description, body)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![meta.id, meta.url, meta.title, meta.description, body],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn get_archive(&self, id: &str) -> Result<Option<StoredArchive>> {
        let id = id.to_string();
        self.with(move |conn| {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT delete_hash, data FROM archives WHERE id = ?1",
                    [&id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                None => Ok(None),
                Some((delete_hash, data)) => {
                    let meta: ArchiveMeta = serde_json::from_str(&data)?;
                    Ok(Some(StoredArchive { meta, delete_hash }))
                }
            }
        })
        .await
    }

    pub async fn delete_archive(&self, id: &str, token_hash: &str) -> Result<DeleteOutcome> {
        let id = id.to_string();
        let token_hash = token_hash.to_string();
        self.with(move |conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let stored: Option<String> = tx
                .query_row("SELECT delete_hash FROM archives WHERE id = ?1", [&id], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(stored) = stored else {
                return Ok(DeleteOutcome::NotFound);
            };
            if !crate::util::ct_eq_hex(&stored, &token_hash) {
                return Ok(DeleteOutcome::InvalidToken);
            }
            let hashes: Vec<String> = {
                let mut st = tx.prepare("SELECT hash FROM archive_resources WHERE archive_id = ?1")?;
                let it = st.query_map([&id], |r| r.get::<_, String>(0))?;
                it.collect::<std::result::Result<Vec<_>, _>>()?
            };
            tx.execute("DELETE FROM archives WHERE id = ?1", [&id])?;
            // FTS5 は通常テーブルではないので CASCADE が効かない。明示的に消す。
            let _ = tx.execute("DELETE FROM archive_fts WHERE id = ?1", [&id]);
            for h in &hashes {
                tx.execute("UPDATE resources SET refs = refs - 1 WHERE hash = ?1", [h])?;
            }
            let dead: Vec<String> = {
                let mut st = tx.prepare("SELECT hash FROM resources WHERE refs <= 0")?;
                let it = st.query_map([], |r| r.get::<_, String>(0))?;
                it.collect::<std::result::Result<Vec<_>, _>>()?
            };
            tx.execute("DELETE FROM resources WHERE refs <= 0", [])?;
            tx.commit()?;
            Ok(DeleteOutcome::Deleted(dead))
        })
        .await
    }

    /// 削除依頼（権利侵害・個人情報・除外依頼）の受け付け記録。
    /// 人間が使える削除窓口（/deletion-request フォームと API）から書き込む。
    pub async fn insert_deletion_request(
        &self,
        archive_ref: &str,
        target_url: &str,
        reason: &str,
        detail: &str,
        contact: &str,
        source: &str,
    ) -> Result<String> {
        let id = crate::util::new_id();
        let ret = id.clone();
        let archive_ref = archive_ref.to_string();
        let target_url = target_url.to_string();
        let reason = reason.to_string();
        let detail = detail.to_string();
        let contact = contact.to_string();
        let source = source.to_string();
        self.with(move |conn| {
            conn.execute(
                "INSERT INTO deletion_requests (id, archive_ref, target_url, reason, detail, contact, source, created_at, status) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open')",
                params![id, archive_ref, target_url, reason, detail, contact, source, crate::util::now_ts()],
            )?;
            Ok(())
        })
        .await?;
        Ok(ret)
    }

    /// 同じ送信元からの直近の削除依頼数（フォームの連投抑制に使う）。
    pub async fn count_recent_deletion_requests(&self, source: &str, since: i64) -> Result<i64> {
        let source = source.to_string();
        self.with(move |conn| {
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM deletion_requests WHERE source = ?1 AND created_at >= ?2",
                params![source, since],
                |r| r.get(0),
            )?;
            Ok(n)
        })
        .await
    }

    pub async fn get_resource(&self, hash: &str) -> Result<Option<ResourceInfo>> {
        let hash = hash.to_string();
        self.with(move |conn| {
            let row: Option<(String, i64)> = conn
                .query_row("SELECT mime, size FROM resources WHERE hash = ?1", [&hash], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            Ok(row.map(|(mime, size)| ResourceInfo {
                mime,
                size: size.max(0) as u64,
            }))
        })
        .await
    }

    /// 新しい順の一覧（履歴用）。limit は 1..=100、offset は 0 起点。
    /// unlisted は一覧に出さない（直接URLでのみ開ける）。
    pub async fn list_archives(&self, limit: usize, offset: usize) -> Result<Vec<ArchiveMeta>> {
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        self.with(move |conn| {
            let mut st = conn.prepare(
                "SELECT data FROM archives WHERE visibility = 'public'
                 ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2",
            )?;
            let it = st.query_map(params![limit, offset], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in it {
                let data = row?;
                if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
                    out.push(meta);
                }
            }
            Ok(out)
        })
        .await
    }

    /// 総件数と一覧を1往復で取る（履歴ページが COUNT と SELECT を往復しないため）。
    pub async fn list_with_total(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<(u64, Vec<ArchiveMeta>)> {
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        self.with(move |conn| {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM archives WHERE visibility = 'public'",
                [],
                |r| r.get(0),
            )?;
            let mut st = conn.prepare(
                "SELECT data FROM archives WHERE visibility = 'public'
                 ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2",
            )?;
            let it = st.query_map(params![limit, offset], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in it {
                let data = row?;
                if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
                    out.push(meta);
                }
            }
            Ok((total.max(0) as u64, out))
        })
        .await
    }

    /// 全件のメタ情報（created_at 昇順）。起動時の一括補正で使うので上限を設けない。
    pub async fn all_meta(&self) -> Result<Vec<ArchiveMeta>> {
        self.with(|conn| {
            let mut st = conn.prepare("SELECT data FROM archives ORDER BY created_at ASC, id ASC")?;
            let it = st.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in it {
                let data = row?;
                if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
                    out.push(meta);
                }
            }
            Ok(out)
        })
        .await
    }

    /// data ディレクトリの整形版（PRAGMA user_version）。
    pub async fn user_version(&self) -> Result<i64> {
        self.with(|conn| {
            let v: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            Ok(v)
        })
        .await
    }

    pub async fn set_user_version(&self, version: i64) -> Result<()> {
        self.with(move |conn| {
            conn.execute_batch(&format!("PRAGMA user_version = {version};"))?;
            Ok(())
        })
        .await
    }

    /// ホスト別の履歴。host は完全一致（保存時に小文字化した正規化済みの値）。
    pub async fn list_by_host_with_total(
        &self,
        host: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(u64, Vec<ArchiveMeta>)> {
        let host = host.to_string();
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        self.with(move |conn| {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM archives WHERE host = ?1 AND visibility = 'public'",
                [&host],
                |r| r.get(0),
            )?;
            let mut st = conn.prepare(
                "SELECT data FROM archives WHERE host = ?1 AND visibility = 'public'
                 ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3",
            )?;
            let it = st.query_map(params![host, limit, offset], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in it {
                let data = row?;
                if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
                    out.push(meta);
                }
            }
            Ok((total.max(0) as u64, out))
        })
        .await
    }

    /// 同一URLの履歴。url_key は保存時の正規化済みURL（完全一致）。
    pub async fn list_by_url_with_total(
        &self,
        url_key: &str,
        limit: usize,
        offset: usize,
    ) -> Result<(u64, Vec<ArchiveMeta>)> {
        let url_key = url_key.to_string();
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        self.with(move |conn| {
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM archives WHERE url_key = ?1 AND visibility = 'public'",
                [&url_key],
                |r| r.get(0),
            )?;
            let mut st = conn.prepare(
                "SELECT data FROM archives WHERE url_key = ?1 AND visibility = 'public'
                 ORDER BY created_at DESC, id DESC LIMIT ?2 OFFSET ?3",
            )?;
            let it = st.query_map(params![url_key, limit, offset], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in it {
                let data = row?;
                if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
                    out.push(meta);
                }
            }
            Ok((total.max(0) as u64, out))
        })
        .await
    }

    pub async fn count_archives(&self) -> Result<u64> {
        self.with(move |conn| {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM archives", [], |r| r.get(0))?;
            Ok(n.max(0) as u64)
        })
        .await
    }

    /// 本文検索。FTS5 trigram が使えれば部分一致（3文字以上）、
    /// 使えない・短すぎる場合はタイトルと URL の LIKE に落ちる。
    pub async fn search_archives(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<SearchHit>> {
        let q = query.trim().to_string();
        if q.is_empty() {
            return Ok(Vec::new());
        }
        let use_fts = self.fts.load(Ordering::Relaxed) && q.chars().count() >= 3;
        let limit = limit.clamp(1, 100) as i64;
        let offset = offset as i64;
        self.with(move |conn| {
            if use_fts {
                let matched = {
                    let m = format!("\"{}\"", q.replace('"', "\"\""));
                    let mut st = conn.prepare(
                        "SELECT a.data, snippet(archive_fts, 4, '<<', '>>', '…', 40)
                         FROM archive_fts JOIN archives a ON a.id = archive_fts.id
                         WHERE archive_fts MATCH ?1 AND a.visibility = 'public'
                         ORDER BY rank LIMIT ?2 OFFSET ?3",
                    )?;
                    let it = st.query_map(params![m, limit, offset], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?;
                    it.collect::<std::result::Result<Vec<_>, _>>()
                };
                match matched {
                    Ok(rows) => return Ok(hits_from_rows(rows)),
                    Err(e) => eprintln!("[webfossil] FTS 検索に失敗、LIKE に切替: {e}"),
                }
            }
            let pat = format!("%{}%", like_escape(&q));
            let mut st = conn.prepare(
                "SELECT data, json_extract(data, '$.title')
                 FROM archives
                 WHERE visibility = 'public'
                   AND (json_extract(data, '$.title') LIKE ?1 ESCAPE '\\'
                    OR json_extract(data, '$.url') LIKE ?1 ESCAPE '\\'
                    OR json_extract(data, '$.final_url') LIKE ?1 ESCAPE '\\')
                 ORDER BY created_at DESC LIMIT ?2 OFFSET ?3",
            )?;
            let it = st.query_map(params![pat, limit, offset], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })?;
            let mut rows = Vec::new();
            for row in it {
                let (data, title) = row?;
                rows.push((data, title.unwrap_or_default()));
            }
            Ok(hits_from_rows(rows))
        })
        .await
    }

    /// 魚拓が参照している素材の一覧（元 URL は保存していないので /r/{hash} だけ返す）。
    pub async fn resources_of(&self, id: &str) -> Result<Vec<ResourceEntry>> {
        let id = id.to_string();
        self.with(move |conn| {
            let mut st = conn.prepare(
                "SELECT r.hash, r.mime, r.size FROM archive_resources ar
                 JOIN resources r ON r.hash = ar.hash
                 WHERE ar.archive_id = ?1 ORDER BY r.hash",
            )?;
            let it = st.query_map([&id], |r| {
                Ok(ResourceEntry {
                    hash: r.get(0)?,
                    mime: r.get(1)?,
                    size: r.get::<_, i64>(2)?.max(0) as u64,
                    path: String::new(),
                })
            })?;
            let mut out = it.collect::<std::result::Result<Vec<_>, _>>()?;
            for e in &mut out {
                e.path = format!("/r/{}", e.hash);
            }
            Ok(out)
        })
        .await
    }

    /// FTS 索引がまだ無い魚拓（既存 DB のバックフィル用）。
    pub async fn ids_without_fts(&self, limit: usize) -> Result<Vec<String>> {
        let limit = limit.clamp(1, 10_000) as i64;
        self.with(move |conn| {
            let mut st = conn.prepare(
                "SELECT a.id FROM archives a LEFT JOIN archive_fts f ON f.id = a.id
                 WHERE f.id IS NULL ORDER BY a.created_at DESC LIMIT ?1",
            )?;
            let it = st.query_map(params![limit], |r| r.get::<_, String>(0))?;
            Ok(it.collect::<std::result::Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn index_archive(
        &self,
        id: &str,
        url: &str,
        title: &str,
        description: &str,
        body: &str,
    ) -> Result<()> {
        if !self.fts.load(Ordering::Relaxed) {
            return Ok(());
        }
        let id = id.to_string();
        let url = url.to_string();
        let title = title.to_string();
        let description = description.to_string();
        let body = index_body(body);
        self.with(move |conn| {
            conn.execute("DELETE FROM archive_fts WHERE id = ?1", [&id])?;
            conn.execute(
                "INSERT INTO archive_fts(id, url, title, description, body) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, url, title, description, body],
            )?;
            Ok(())
        })
        .await
    }
}

/// スニペットの端（…の側）で英単語が途中で切れていたら、近い空白まで後退させる。
/// 日本語は空白で区切らないのでそのままにする。
fn tidy_snippet(s: &str) -> String {
    let mut t = s.trim().to_string();
    if t.starts_with('…') {
        let rest = &t['…'.len_utf8()..];
        if rest.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
            if let Some(pos) = rest.find(char::is_whitespace) {
                if pos <= 40 {
                    t = format!("…{}", rest[pos..].trim_start());
                }
            }
        }
    }
    if t.ends_with('…') {
        let body = &t[..t.len() - '…'.len_utf8()];
        if body.chars().last().is_some_and(|c| c.is_ascii_alphanumeric()) {
            if let Some(pos) = body.rfind(char::is_whitespace) {
                if body.len() - pos <= 40 {
                    t = format!("{}…", body[..pos].trim_end());
                }
            }
        }
    }
    t
}

fn hits_from_rows(rows: Vec<(String, String)>) -> Vec<SearchHit> {
    let mut out = Vec::with_capacity(rows.len());
    for (data, snippet) in rows {
        if let Ok(meta) = serde_json::from_str::<ArchiveMeta>(&data) {
            out.push(SearchHit {
                meta,
                snippet: tidy_snippet(&snippet),
            });
        }
    }
    out
}

fn like_escape(q: &str) -> String {
    q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// FTS に投入する本文は先頭 200k 文字まで（索引サイズと遅延の上限）。
fn index_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len().min(200_000));
    for (n, ch) in body.chars().enumerate() {
        if n >= 200_000 {
            break;
        }
        if ch == '\u{0}' {
            continue;
        }
        out.push(ch);
    }
    out
}
