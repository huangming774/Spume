//! QStash 调用的维护、索引和生图补存。
//!
//! 读 Markdown 用的是普通文件读取。一次索引只有几十篇短文，不单独开阻塞线程池。

use std::path::{Path, PathBuf};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use thiserror::Error;

use crate::image_store::{self, ImageStoreError};
use crate::AppState;

const CHUNK_CHARS: usize = 700;

/// 一条要写入向量索引的文档。
pub struct ContentDoc {
    /// `blog:slug:0` 这种稳定 id。
    pub id: String,
    /// 交给 BM25 分词索引的文本（标题 + 正文块）。
    pub data: String,
    /// 搜索结果标题。
    pub title: String,
    /// 站内路径。
    pub url: String,
    /// 摘要。
    pub excerpt: String,
    /// `blog` 或 `journal`。
    pub kind: String,
}

/// 维护或索引失败。
#[derive(Debug, Error)]
pub enum JobError {
    /// 没有数据库。
    #[error("数据库还没有连上")]
    NoDatabase,
    /// 数据库语句失败。
    #[error("{0}")]
    Database(String),
    /// 内容目录或文件读不出来。
    #[error("{0}")]
    Content(String),
    /// 向量库没配或拒绝了请求。
    #[error("{0}")]
    Vector(String),
    /// 图片记录不存在。
    #[error("图片不存在")]
    NotFound,
    /// 转存失败。
    #[error("{0}")]
    Image(String),
}

/// 每次每表至多 1000 行，跳过其他任务已锁定的记录。日统计和审计日志不清理。
pub async fn maintain(state: &AppState) -> Result<Value, JobError> {
    let pool = state.db.as_ref().ok_or(JobError::NoDatabase)?;
    let now = Utc::now();
    let cutoff = (now - Duration::days(120))
        .format("%Y-%m-%dT%H")
        .to_string();
    let (sessions, challenges, hourly): (i64, i64, i64) = sqlx::query_as(
        "WITH s AS (
            DELETE FROM sessions WHERE id IN (
                SELECT id FROM sessions WHERE expires_at < now()
                ORDER BY expires_at LIMIT 1000 FOR UPDATE SKIP LOCKED
            ) RETURNING 1
         ), c AS (
            DELETE FROM login_challenges WHERE token IN (
                SELECT token FROM login_challenges WHERE expires_at < now()
                ORDER BY expires_at LIMIT 1000 FOR UPDATE SKIP LOCKED
            ) RETURNING 1
         ), h AS (
            DELETE FROM ai_chat_hourly WHERE bucket IN (
                SELECT bucket FROM ai_chat_hourly WHERE bucket < $1
                ORDER BY bucket LIMIT 1000 FOR UPDATE SKIP LOCKED
            ) RETURNING 1
         ) SELECT (SELECT count(*) FROM s), (SELECT count(*) FROM c), (SELECT count(*) FROM h)",
    )
    .bind(cutoff)
    .fetch_one(pool)
    .await
    .map_err(db_error)?;
    let mut counts = json!({"sessions": sessions, "challenges": challenges, "hourly": hourly});
    if let Some(days) = state
        .cfg
        .quota_retention_days
        .filter(|d| (30..=3650).contains(d))
    {
        let before = crate::quota::business_day(now) - Duration::days(i64::from(days));
        for table in ["ai_chat_quota", "ai_image_quota"] {
            let sql = format!(
                "DELETE FROM {table} WHERE (identity_key, quota_date) IN (
                    SELECT identity_key, quota_date FROM {table} WHERE quota_date < $1
                    ORDER BY quota_date LIMIT 1000 FOR UPDATE SKIP LOCKED
                 )"
            );
            let result = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(before)
                .execute(pool)
                .await
                .map_err(db_error)?;
            counts[table] = json!(result.rows_affected());
        }
    }
    Ok(counts)
}

/// 把文章和建站日志写入 Zilliz Cloud（Milvus BM25 全文检索）。
/// 先建好 collection 并按前缀删掉旧条目，再整批写入。
pub async fn index_content(state: &AppState) -> Result<usize, JobError> {
    if !state.cfg.vector_ready() {
        return Err(JobError::Vector("向量库还没有配置".into()));
    }
    let root = content_root(&state.cfg.content_root)?;
    let mut docs = Vec::new();
    collect_dir(&root.join("blog/source/_posts"), "blog", "/blog", &mut docs)?;
    collect_dir(
        &root.join("build/content/articles"),
        "journal",
        "/build/post",
        &mut docs,
    )?;
    ensure_collection(state).await?;
    delete_prefix(state, "blog:").await?;
    delete_prefix(state, "journal:").await?;
    insert_docs(state, &docs).await?;
    Ok(docs.len())
}

// 数据库文章使用独立命名空间，避免 Markdown 全量任务清掉刚发布的条目。
// 正文是只增、删除的不可变记录；重试按当前数据库状态同步，不信任队列里的正文。
fn entry_docs(id: i64, kind: &str, title: &str, body: &str) -> Vec<ContentDoc> {
    let (category, path) = match kind {
        "article" => ("blog", "/blog"),
        "journal" => ("journal", "/build/post"),
        _ => return Vec::new(),
    };
    split_documents(
        category,
        &format!("entry:{id}"),
        &format!("{path}/{id}"),
        title,
        body,
    )
}

pub(crate) async fn index_entry(state: &AppState, id: i64) -> Result<usize, JobError> {
    if id <= 0 {
        return Err(JobError::NotFound);
    }
    if !state.cfg.vector_ready() {
        return Err(JobError::Vector("向量库还没有配置".into()));
    }
    let pool = state.db.as_ref().ok_or(JobError::NoDatabase)?;
    let row = sqlx::query_as::<_, (String, String, String)>(
        "SELECT kind, title, body FROM site_entries WHERE id = $1 AND kind IN ('article','journal')",
    ).bind(id).fetch_optional(pool).await.map_err(db_error)?;
    ensure_collection(state).await?;
    let Some((kind, title, body)) = row else {
        delete_prefix(state, &format!("entry:{id}:")).await?;
        return Ok(0);
    };
    let docs = entry_docs(id, &kind, &title, &body);
    insert_docs(state, &docs).await?;
    // 发布和删除可能并发；索引写入期间若已删除，补偿清除刚写入的分片。
    reconcile_deletions(state, pool, &[id]).await?;
    Ok(docs.len())
}

async fn reconcile_deletions(
    state: &AppState,
    pool: &sqlx::PgPool,
    ids: &[i64],
) -> Result<(), JobError> {
    let missing = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM unnest($1::bigint[]) AS batch(id)
         WHERE NOT EXISTS (SELECT 1 FROM site_entries s WHERE s.id = batch.id)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(db_error)?;
    for id in missing {
        delete_prefix(state, &format!("entry:{id}:")).await?;
    }
    Ok(())
}

/// 仅手动全量任务补建数据库文章；定时 Markdown 任务不扫描内容表。
pub(crate) async fn index_entries(state: &AppState) -> Result<usize, JobError> {
    let Some(pool) = state.db.as_ref() else {
        return Ok(0);
    };
    if !state.cfg.vector_ready() {
        return Err(JobError::Vector("向量库还没有配置".into()));
    }
    ensure_collection(state).await?;
    // 清理前验证读权限。清理后再取首页，避免漏掉两步之间发布的记录。
    sqlx::query("SELECT id, kind, title, body FROM site_entries LIMIT 0")
        .execute(pool)
        .await
        .map_err(db_error)?;
    delete_prefix(state, "entry:").await?;
    let mut cursor = 0i64;
    let mut total = 0;
    loop {
        let rows = sqlx::query_as::<_, (i64, String, String, String)>(
            "SELECT id, kind, title, body FROM site_entries
             WHERE id > $1 AND kind IN ('article', 'journal') ORDER BY id LIMIT 32",
        )
        .bind(cursor)
        .fetch_all(pool)
        .await
        .map_err(db_error)?;
        let Some(last) = rows.last() else { break };
        cursor = last.0;
        let ids: Vec<_> = rows.iter().map(|row| row.0).collect();
        let docs: Vec<_> = rows
            .into_iter()
            .flat_map(|(id, kind, title, body)| entry_docs(id, &kind, &title, &body))
            .collect();
        insert_docs(state, &docs).await?;
        reconcile_deletions(state, pool, &ids).await?;
        total += docs.len();
        if ids.len() < 32 {
            break;
        }
    }
    Ok(total)
}

/// 生成图的索引文档：prompt 作为可搜索文本，url 指向图片本身。
pub fn image_doc(id: i64, prompt: &str, url: &str, author: &str) -> ContentDoc {
    let title: String = prompt.chars().take(80).collect();
    let excerpt: String = prompt.chars().take(200).collect();
    ContentDoc {
        id: format!("image:{id}"),
        data: format!("{prompt}\n{author}"),
        title,
        url: url.to_string(),
        excerpt,
        kind: "image".into(),
    }
}

/// 生图成功后异步写入同一主键，重试不重复。
pub async fn index_image(
    state: &AppState,
    id: i64,
    prompt: &str,
    url: &str,
    author: &str,
) -> Result<(), JobError> {
    if !state.cfg.vector_ready() {
        return Err(JobError::Vector("向量库还没有配置".into()));
    }
    ensure_collection(state).await?;
    insert_docs(state, &[image_doc(id, prompt, url, author)]).await
}

/// 仅手动重建遍历图库。清理前检查读权限，再按主键顺序分批取图。
pub async fn index_images(state: &AppState) -> Result<usize, JobError> {
    if !state.cfg.vector_ready() {
        return Err(JobError::Vector("向量库还没有配置".into()));
    }
    let pool = state.db.as_ref().ok_or(JobError::NoDatabase)?;
    ensure_collection(state).await?;
    sqlx::query("SELECT id, prompt, image_url, author FROM ai_images LIMIT 0")
        .execute(pool)
        .await
        .map_err(db_error)?;
    delete_prefix(state, "image:").await?;
    let mut cursor = 0i64;
    let mut total = 0;
    loop {
        let rows = sqlx::query_as::<_, (i64, String, String, String)>(
            "SELECT id, prompt, image_url, author FROM ai_images WHERE id > $1 ORDER BY id LIMIT 100",
        ).bind(cursor).fetch_all(pool).await.map_err(db_error)?;
        let Some(last) = rows.last() else { break };
        cursor = last.0;
        let docs: Vec<_> = rows
            .iter()
            .map(|(id, prompt, url, author)| image_doc(*id, prompt, url, author))
            .collect();
        insert_docs(state, &docs).await?;
        total += docs.len();
        if docs.len() < 100 {
            break;
        }
    }
    Ok(total)
}

/// 如果这张生成图还停在临时地址，就再转存一次到 R2。已经有对象键则直接返回。
pub async fn restock_image(state: &AppState, id: i64) -> Result<Value, JobError> {
    let pool = state.db.as_ref().ok_or(JobError::NoDatabase)?;
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT image_url, object_key FROM ai_images WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|error| JobError::Database(error.to_string()))?;
    let Some((url, key)) = row else {
        return Err(JobError::NotFound);
    };
    if !key.is_empty() {
        return Ok(json!({"id": id, "stored": true, "url": url, "path": key}));
    }
    let stored = image_store::store_remote_image(state, &url)
        .await
        .map_err(store_error)?;
    sqlx::query("UPDATE ai_images SET image_url = $1, object_key = $2 WHERE id = $3")
        .bind(&stored.url)
        .bind(&stored.key)
        .bind(id)
        .execute(pool)
        .await
        .map_err(|error| JobError::Database(error.to_string()))?;
    Ok(json!({"id": id, "stored": true, "url": stored.url, "path": stored.key}))
}

/// 探测一个已配置服务。没配返回 `missing`，请求失败或状态不是成功返回 `down`。
pub async fn probe(
    state: &AppState,
    url: &str,
    token: &str,
    client_error_is_up: bool,
) -> &'static str {
    if url.is_empty() {
        return "missing";
    }
    let mut request = state
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(3));
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    match request.send().await {
        Ok(response) if response.status().is_success() => "up",
        Ok(response) if client_error_is_up && response.status().is_client_error() => "up",
        _ => "down",
    }
}

/// 从一篇 Markdown 切出索引文档。
pub fn documents(kind: &str, slug: &str, url: &str, markdown: &str) -> Vec<ContentDoc> {
    let (title, body) = title_and_body(markdown, slug);
    split_documents(kind, &format!("{kind}:{slug}"), url, &title, &body)
}

fn split_documents(
    kind: &str,
    prefix: &str,
    url: &str,
    title: &str,
    body: &str,
) -> Vec<ContentDoc> {
    let excerpt = excerpt_of(body);
    let pieces = chunks(body);
    let pieces = if pieces.is_empty() {
        vec![title.to_string()]
    } else {
        pieces
    };
    pieces
        .into_iter()
        .enumerate()
        .map(|(index, piece)| ContentDoc {
            id: format!("{prefix}:{index}"),
            data: format!("{title}\n\n{piece}"),
            title: title.to_string(),
            url: url.to_string(),
            excerpt: excerpt.clone(),
            kind: kind.to_string(),
        })
        .collect()
}

fn store_error(error: ImageStoreError) -> JobError {
    JobError::Image(error.to_string())
}

fn db_error(error: sqlx::Error) -> JobError {
    JobError::Database(error.to_string())
}

fn content_root(configured: &str) -> Result<PathBuf, JobError> {
    if !configured.trim().is_empty() {
        let path = PathBuf::from(configured.trim());
        return if path.join("blog/source/_posts").is_dir() {
            Ok(path)
        } else {
            Err(JobError::Content(format!(
                "{} 下面没有 blog/source/_posts",
                path.display()
            )))
        };
    }
    // 没配就从当前目录逐级向上找第一个含 `blog/source/_posts` 的目录。
    // 以前只看 `.` 和 `..`，`cd api/_core && cargo run` 这种嵌套启动必现找不到。
    let start = std::env::current_dir()
        .map_err(|error| JobError::Content(format!("读取当前目录失败: {error}")))?;
    for ancestor in start.ancestors() {
        if ancestor.join("blog/source/_posts").is_dir() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err(JobError::Content(
        "没有找到文章目录。设置 ACG_CONTENT_ROOT 指向仓库根目录。".into(),
    ))
}

fn collect_dir(
    dir: &Path,
    kind: &str,
    url_prefix: &str,
    docs: &mut Vec<ContentDoc>,
) -> Result<(), JobError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let entries = std::fs::read_dir(dir)
        .map_err(|error| JobError::Content(format!("{}: {error}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|error| JobError::Content(error.to_string()))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let slug = path
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("")
            .trim();
        if slug.is_empty() {
            return Err(JobError::Content(format!("{} 没有文件名", path.display())));
        }
        let markdown = std::fs::read_to_string(&path)
            .map_err(|error| JobError::Content(format!("{}: {error}", path.display())))?;
        docs.extend(documents(
            kind,
            slug,
            &format!("{url_prefix}/{slug}"),
            &markdown,
        ));
    }
    Ok(())
}

/// 建 collection（幂等）并加载。BM25 检索需要：text 开启分词、
/// SparseFloatVector 承载稀疏向量、BM25 Function 自动把文本编成稀疏向量。
async fn ensure_collection(state: &AppState) -> Result<(), JobError> {
    let name = &state.cfg.vector_collection;
    let create = json!({
        "collectionName": name,
        "schema": {
            "autoId": false,
            "enabledDynamicField": false,
            "fields": [
                {"fieldName": "id", "dataType": "VarChar", "isPrimary": true,
                 "elementTypeParams": {"max_length": 128}},
                // analyzer_params 在 elementTypeParams 里是字符串值（JSON 编码），
                // 用内置 chinese 分词器，中文正文才拆得开词。
                {"fieldName": "text", "dataType": "VarChar",
                 "elementTypeParams": {"max_length": 8192, "enable_analyzer": true,
                    "analyzer_params": "{\"type\":\"chinese\"}"}},
                {"fieldName": "title", "dataType": "VarChar",
                 "elementTypeParams": {"max_length": 512}},
                {"fieldName": "url", "dataType": "VarChar",
                 "elementTypeParams": {"max_length": 512}},
                {"fieldName": "excerpt", "dataType": "VarChar",
                 "elementTypeParams": {"max_length": 2048}},
                {"fieldName": "type", "dataType": "VarChar",
                 "elementTypeParams": {"max_length": 32}},
                {"fieldName": "sparse", "dataType": "SparseFloatVector"}
            ],
            "functions": [
                {"name": "text_bm25", "type": "BM25",
                 "inputFieldNames": ["text"], "outputFieldNames": ["sparse"], "params": {}}
            ]
        },
        "indexParams": [
            {"fieldName": "sparse", "indexName": "sparse_idx", "metricType": "BM25",
             "indexType": "SPARSE_INVERTED_INDEX", "params": {}}
        ]
    });
    if let Err(error) = vector_post(state, "v2/vectordb/collections/create", &create).await {
        // 已经建过就继续；其它建表失败直接抛给调用方记日志。
        let message = error.to_string();
        if !message.contains("already exist") && !message.contains("duplicated") {
            return Err(error);
        }
    }
    // 加载失败不影响写入；重复 load 服务端也可能报错，记日志即可。
    if let Err(error) = vector_post(
        state,
        "v2/vectordb/collections/load",
        &json!({"collectionName": name}),
    )
    .await
    {
        tracing::warn!(error = %error, "zilliz load collection failed");
    }
    Ok(())
}

/// 前缀只能来自固定命名空间和解析为 i64 的主键，不能拼入外部文本。
async fn delete_prefix(state: &AppState, prefix: &str) -> Result<(), JobError> {
    let filter = format!("id like \"{prefix}%\"");
    vector_post(
        state,
        "v2/vectordb/entities/delete",
        &json!({"collectionName": state.cfg.vector_collection, "filter": filter}),
    )
    .await
    .map(|_| ())
}

/// 固定主键分批 upsert，避免重复投递产生重复结果或覆盖整库。
async fn insert_docs(state: &AppState, docs: &[ContentDoc]) -> Result<(), JobError> {
    for batch in docs.chunks(100) {
        let rows: Vec<Value> = batch
            .iter()
            .map(|doc| {
                json!({"id": doc.id, "text": doc.data, "title": doc.title, "url": doc.url,
                       "excerpt": doc.excerpt, "type": doc.kind})
            })
            .collect();
        vector_post(
            state,
            "v2/vectordb/entities/upsert",
            &json!({"collectionName": state.cfg.vector_collection, "data": rows}),
        )
        .await?;
    }
    Ok(())
}

/// 健康探测：列出 collection 成功就算 up。
pub async fn vector_probe(state: &AppState) -> &'static str {
    if !state.cfg.vector_ready() {
        return "missing";
    }
    match vector_post(state, "v2/vectordb/collections/list", &json!({})).await {
        Ok(_) => "up",
        Err(_) => "down",
    }
}

/// 调 Zilliz Cloud（Milvus REST v2）。`path` 形如 `v2/vectordb/entities/insert`。
async fn vector_post(state: &AppState, path: &str, body: &Value) -> Result<Value, JobError> {
    let url = format!("{}/{}", state.cfg.vector_uri.trim_end_matches('/'), path);
    let response = state
        .http
        .post(url)
        .bearer_auth(&state.cfg.vector_token)
        .json(body)
        .send()
        .await
        .map_err(|error| JobError::Vector(error.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| JobError::Vector(error.to_string()))?;
    if !status.is_success() {
        return Err(JobError::Vector(format!(
            "向量库返回 HTTP {}: {}",
            status.as_u16(),
            trim_text(&text)
        )));
    }
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|error| JobError::Vector(error.to_string()))?;
    // Milvus REST v2 的业务错误也可能走 HTTP 200，靠 body 里的 code/message 区分。
    if let Some(code) = value.get("code").and_then(Value::as_i64) {
        if code != 0 && code != 200 {
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("未知错误");
            return Err(JobError::Vector(format!(
                "向量库返回 code {code}: {message}"
            )));
        }
    }
    Ok(value)
}

fn title_and_body(markdown: &str, slug: &str) -> (String, String) {
    let normalized = markdown
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n");
    let (front, body) = split_front(&normalized);
    let title = front_value(front, "title")
        .filter(|value| !value.is_empty())
        .or_else(|| heading(body))
        .unwrap_or_else(|| slug.to_string());
    (title, body.trim().to_string())
}

fn split_front(content: &str) -> (&str, &str) {
    let Some(rest) = content.strip_prefix("---\n") else {
        return ("", content);
    };
    if let Some(end) = rest.find("\n---\n") {
        return (&rest[..end], &rest[end + 5..]);
    }
    ("", content)
}

fn front_value(front: &str, key: &str) -> Option<String> {
    for line in front.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim() == key {
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn heading(body: &str) -> Option<String> {
    body.lines().find_map(|line| {
        line.strip_prefix("# ")
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty())
    })
}

fn excerpt_of(body: &str) -> String {
    body.chars()
        .filter(|ch| !ch.is_control())
        .take(160)
        .collect::<String>()
        .trim()
        .to_string()
}

fn chunks(body: &str) -> Vec<String> {
    let chars: Vec<char> = body.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = (start + CHUNK_CHARS).min(chars.len());
        let piece: String = chars[start..end].iter().collect();
        let piece = piece.trim().to_string();
        if !piece.is_empty() {
            out.push(piece);
        }
        if end == chars.len() {
            break;
        }
        start = end;
    }
    out
}

fn trim_text(value: &str) -> String {
    value.chars().take(180).collect()
}
