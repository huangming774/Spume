//! 站长发布的正文。图片文件在 S3，这里只保存正文和图片地址。

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use thiserror::Error;

const KINDS: [&str; 8] = [
    "about", "gallery", "moment", "bili", "article", "journal", "project", "friend",
];

/// 一条待写入的内容。
pub struct NewEntry {
    /// `about`、`gallery`、`moment`、`bili`、`article`、`journal`、`project`。
    pub kind: String,
    /// 标题。相册用相册名，碎语用分类。
    pub title: String,
    /// 正文。相册可以空。
    pub body: String,
    /// S3 公开地址。没有图片时为空。
    pub image_url: String,
    /// 栏目自己的字段，例如 BV 号、相册 id。
    pub extra: Value,
}

/// 已经落库的一条内容。
#[derive(Clone)]
pub struct Entry {
    /// 数据库 id。
    pub id: i64,
    /// 栏目。
    pub kind: String,
    /// 标题。
    pub title: String,
    /// 正文。
    pub body: String,
    /// 图片地址。
    pub image_url: String,
    /// 附加字段。
    pub extra: Value,
    /// 写入时间。
    pub created_at: DateTime<Utc>,
}

/// 内容没有写上。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum StoreError {
    /// 草稿本身不能保存。
    #[error("{0}")]
    Invalid(&'static str),
    /// 数据库拒绝了写入或查询。
    #[error("{0}")]
    Database(String),
}

/// 这种栏目是否允许公开读取。
pub fn known_kind(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// site_entries 查询行：id, kind, title, body, image_url, extra::text, created_at。
type EntryRow = (i64, String, String, String, String, String, DateTime<Utc>);

/// 检查草稿。通过后的字符串已经去掉首尾空白。
pub fn prepare(entry: NewEntry) -> Result<NewEntry, StoreError> {
    checked(entry)
}
pub async fn insert(pool: &PgPool, entry: NewEntry) -> Result<Entry, StoreError> {
    let entry = checked(entry)?;
    let extra = serde_json::to_string(&entry.extra).unwrap_or_else(|_| "{}".to_string());
    let row = sqlx::query_as::<_, (i64, DateTime<Utc>)>(
        "INSERT INTO site_entries (kind, title, body, image_url, extra) VALUES ($1, $2, $3, $4, $5::jsonb) RETURNING id, created_at",
    )
    .bind(&entry.kind)
    .bind(&entry.title)
    .bind(&entry.body)
    .bind(&entry.image_url)
    .bind(extra)
    .fetch_one(pool)
    .await
    .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(Entry {
        id: row.0,
        kind: entry.kind,
        title: entry.title,
        body: entry.body,
        image_url: entry.image_url,
        extra: entry.extra,
        created_at: row.1,
    })
}

pub(crate) async fn friend_exists(pool: &PgPool, url: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM site_entries WHERE kind = 'friend'
            AND lower(rtrim(extra->>'url', '/')) = lower(rtrim($1, '/')))",
    )
    .bind(url)
    .fetch_one(pool)
    .await
}

/// 按栏目列出内容，新的在前。
pub async fn list(pool: &PgPool, kind: &str) -> Result<Vec<Entry>, StoreError> {
    if !known_kind(kind) {
        return Err(StoreError::Invalid("栏目无效"));
    }
    let rows = sqlx::query_as::<_, EntryRow>(
        "SELECT id, kind, title, body, image_url, extra::text, created_at FROM site_entries WHERE kind = $1 ORDER BY created_at DESC, id DESC",
    )
    .bind(kind)
    .fetch_all(pool)
    .await
    .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(rows.into_iter().map(entry_from_row).collect())
}

/// 详情按主键查一条，再核对栏目；列表不需要读回所有正文。
pub async fn find(pool: &PgPool, kind: &str, id: i64) -> Result<Option<Entry>, StoreError> {
    if !known_kind(kind) || id <= 0 {
        return Ok(None);
    }
    let row = sqlx::query_as::<_, EntryRow>(
        "SELECT id, kind, title, body, image_url, extra::text, created_at
         FROM site_entries WHERE id = $1 AND kind = $2",
    )
    .bind(id)
    .bind(kind)
    .fetch_optional(pool)
    .await
    .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(row.map(entry_from_row))
}

/// 列表只返回展示字段。最近更新不计算字数，也不传图片和 extra。
pub async fn summaries(pool: &PgPool, kind: Option<&str>) -> Result<Vec<Value>, StoreError> {
    type SummaryRow = (
        i64,
        String,
        String,
        String,
        String,
        Option<i32>,
        DateTime<Utc>,
    );
    // 与前端 /\s/ 一致，不依赖数据库的 LC_CTYPE。
    const SPACES: &str = " \t\n\r\u{000b}\u{000c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
    let query = if let Some(kind) = kind {
        if !known_kind(kind) {
            return Err(StoreError::Invalid("栏目无效"));
        }
        sqlx::query_as::<_, SummaryRow>(
            "SELECT id, kind, title,
                    CASE WHEN kind = 'journal' THEN left(body, 80)
                         ELSE left(regexp_replace(body, '[' || $1 || ']+', ' ', 'g'), 120) END,
                    image_url,
                    CASE WHEN kind = 'journal' THEN char_length(translate(body, $1, '')) END,
                    created_at
             FROM site_entries WHERE kind = $2 ORDER BY created_at DESC, id DESC",
        )
        .bind(SPACES)
        .bind(kind)
    } else {
        sqlx::query_as::<_, SummaryRow>(
            "SELECT id, kind, title,
                    left(btrim(regexp_replace(body, '[' || $1 || ']+', ' ', 'g')), 42),
                    ''::text, NULL::int, created_at
             FROM site_entries ORDER BY created_at DESC, id DESC LIMIT 30",
        )
        .bind(SPACES)
    };
    let rows = query
        .fetch_all(pool)
        .await
        .map_err(|e| StoreError::Database(e.to_string()))?;
    Ok(rows
        .into_iter()
        .map(|(id, kind, title, excerpt, image, words, created)| {
            json!({"id": id, "kind": kind, "title": title, "excerpt": excerpt,
            "imageUrl": image, "words": words,
            "createdAt": created.to_rfc3339_opts(SecondsFormat::Secs, true)})
        })
        .collect())
}

/// 各栏目的篇数和字数。
pub struct KindCensus {
    /// 栏目名。
    pub kind: String,
    /// 篇数。
    pub count: i64,
    /// 正文字符数。
    pub words: i64,
}

/// 全站内容规模。
pub struct Census {
    /// 各栏目统计。
    pub kinds: Vec<KindCensus>,
    /// 最早一条内容的时间。
    pub first_at: Option<DateTime<Utc>>,
    /// 最近一条内容的时间。
    pub last_at: Option<DateTime<Utc>>,
}

/// 汇总 `site_entries`。库是空的时两个时间都是 `None`。
pub async fn census(pool: &PgPool) -> Result<Census, StoreError> {
    let rows = sqlx::query_as::<_, (String, i64, i64, DateTime<Utc>, DateTime<Utc>)>(
        "SELECT kind, COUNT(*), SUM(char_length(body)), MIN(created_at), MAX(created_at)
         FROM site_entries GROUP BY kind ORDER BY kind",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(Census {
        first_at: rows.iter().map(|row| row.3).min(),
        last_at: rows.iter().map(|row| row.4).max(),
        kinds: rows
            .into_iter()
            .map(|(kind, count, words, _, _)| KindCensus { kind, count, words })
            .collect(),
    })
}

/// 跨栏目列出最近发布的内容。
pub async fn list_recent(pool: &PgPool, limit: i64) -> Result<Vec<Entry>, StoreError> {
    let limit = limit.clamp(1, 40);
    let rows = sqlx::query_as::<_, EntryRow>(
        "SELECT id, kind, title, body, image_url, extra::text, created_at FROM site_entries ORDER BY created_at DESC, id DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(rows.into_iter().map(entry_from_row).collect())
}

fn entry_from_row((id, kind, title, body, image_url, extra, created_at): EntryRow) -> Entry {
    Entry {
        id,
        kind,
        title,
        body,
        image_url,
        extra: serde_json::from_str(&extra).unwrap_or_else(|_| json!({})),
        created_at,
    }
}

/// 按 id 删除一条内容。栏目不匹配时不删。
pub async fn delete(pool: &PgPool, id: i64, kind: &str) -> Result<bool, StoreError> {
    if id <= 0 || !known_kind(kind) {
        return Err(StoreError::Invalid("要删除的内容无效"));
    }
    let result = sqlx::query("DELETE FROM site_entries WHERE id = $1 AND kind = $2")
        .bind(id)
        .bind(kind)
        .execute(pool)
        .await
        .map_err(|error| StoreError::Database(error.to_string()))?;
    Ok(result.rows_affected() > 0)
}

/// 给接口用的 JSON。
pub fn entry_json(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "kind": entry.kind,
        "title": entry.title,
        "body": entry.body,
        "imageUrl": entry.image_url,
        "extra": entry.extra,
        "createdAt": entry.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

fn checked(entry: NewEntry) -> Result<NewEntry, StoreError> {
    let kind = entry.kind.trim();
    if !known_kind(kind) {
        return Err(StoreError::Invalid("栏目无效"));
    }
    let title = entry.title.trim();
    let body = entry.body.trim();
    let image_url = entry.image_url.trim();
    if title.chars().count() > 120 {
        return Err(StoreError::Invalid("标题不能超过 120 个字"));
    }
    if body.len() > 200_000 {
        return Err(StoreError::Invalid("正文过长"));
    }
    if !image_url.is_empty() && !public_http_url(image_url) {
        return Err(StoreError::Invalid(
            "图片地址必须是公开的 http 或 https 地址",
        ));
    }
    let needs_title = !matches!(kind, "gallery");
    if needs_title && title.is_empty() {
        return Err(StoreError::Invalid("标题不能为空"));
    }
    let needs_body = matches!(kind, "about" | "moment" | "article" | "journal" | "project");
    if needs_body && body.is_empty() {
        return Err(StoreError::Invalid("正文不能为空"));
    }
    if matches!(kind, "gallery" | "project") && image_url.is_empty() {
        return Err(StoreError::Invalid("请先把图片上传到 S3"));
    }
    if kind == "bili" {
        let bvid = entry
            .extra
            .get("bvid")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !bvid.starts_with("BV")
            || !(6..=16).contains(&bvid.len())
            || !bvid.chars().all(|ch| ch.is_ascii_alphanumeric())
        {
            return Err(StoreError::Invalid("哔哩视频需要 BV 号"));
        }
    }
    Ok(NewEntry {
        kind: kind.to_string(),
        title: title.to_string(),
        body: body.to_string(),
        image_url: image_url.to_string(),
        extra: if entry.extra.is_object() {
            entry.extra
        } else {
            json!({})
        },
    })
}

fn public_http_url(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    !host.is_empty() && !host.starts_with(':')
}
