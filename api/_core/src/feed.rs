//! 番剧和雷达同步。
//!
//! 雷达默认跟踪 Go 版写死的四位 UP。`RADAR_CREATORS` 用 `uid:名字` 逗号分隔来替换。
//! 封面只保留 `i*.hdslb.com` 的地址。列表接口把它换成 `/api/v1/acg/image/` 下的同源路径。

use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use thiserror::Error;

use crate::bili::remote_cover;
use crate::AppState;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

const DEFAULT_CREATORS: &[(&str, &str)] = &[
    ("517327498", "罗翔说刑法"),
    ("431073645", "你的影月月"),
    ("37974444", "黑马程序员"),
    ("398915225", "挪威的月亮"),
];

/// 一位要跟踪的 UP。名字和 uid 是这次同步自己的数据。
pub struct Creator {
    /// B 站数字 uid。
    pub uid: String,
    /// 显示名，不含 `UP ·` 前缀。
    pub name: String,
}

/// 雷达同步结果。失败的 UP 留在 `failed` 里，不把已经写进数据库的条目回滚。
pub struct RadarReport {
    /// 成功写入的 UP 数。
    pub saved: usize,
    /// 每个失败 UP 的原因。
    pub failed: Vec<String>,
}

/// 一条番剧。
pub struct BangumiItem {
    /// `s` 加 season id。
    pub id: String,
    /// 番剧标题。
    pub title: String,
    /// 已看集数。
    pub watched: i32,
    /// 总集数。
    pub total: i32,
    /// 最新一集。
    pub latest_episode: i32,
    /// hdslb 封面，没有时为空。
    pub cover: String,
    /// 播放页。不是 http(s) 时为空。
    pub link: String,
}

/// 同步或解析失败。
#[derive(Debug, Error)]
pub enum FeedError {
    /// 没有数据库。
    #[error("数据库还没有连上")]
    NoDatabase,
    /// 配置或响应结构不对。
    #[error("{0}")]
    Invalid(&'static str),
    /// B 站拒绝或没有内容。
    #[error("{0}")]
    Upstream(String),
    /// 数据库写入失败。
    #[error("{0}")]
    Database(String),
}

/// 解析雷达 UP 配置。空字符串使用内置四位 UP。
pub fn creators(raw: &str) -> Result<Vec<Creator>, FeedError> {
    if raw.trim().is_empty() {
        return Ok(DEFAULT_CREATORS
            .iter()
            .map(|(uid, name)| Creator {
                uid: (*uid).to_string(),
                name: (*name).to_string(),
            })
            .collect());
    }
    let mut parsed = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((uid, name)) = part.split_once(':') else {
            return Err(FeedError::Invalid("雷达 UP 要写成 uid:名字"));
        };
        let uid = uid.trim();
        let name = name.trim();
        if !valid_uid(uid) || name.is_empty() {
            return Err(FeedError::Invalid("雷达 UP 的 uid 或名字无效"));
        }
        parsed.push(Creator {
            uid: uid.to_string(),
            name: name.to_string(),
        });
    }
    if parsed.is_empty() {
        return Err(FeedError::Invalid("雷达 UP 列表是空的"));
    }
    Ok(parsed)
}

/// 先完成上游请求再写库，不在等待网络时占用连接。
pub async fn sync_radar(state: &AppState, now: DateTime<Utc>) -> Result<RadarReport, FeedError> {
    let pool = state.db.as_ref().ok_or(FeedError::NoDatabase)?;
    let list = creators(&state.cfg.radar_creators)?;
    let mut received = std::collections::BTreeMap::new();
    let mut failed = Vec::new();
    for creator in &list {
        match fetch_latest(state, &creator.uid).await {
            Ok(post) => {
                received.insert(&creator.uid, (creator, post));
            }
            Err(error) => failed.push(format!("{}: {error}", creator.name)),
        }
    }
    let received: Vec<_> = received.into_values().collect();
    let mut saved = 0;
    for chunk in received.chunks(500) {
        if save_radar(pool, chunk, now).await.is_ok() {
            saved += chunk.len();
        } else {
            // 单条坏数据不应阻断其他 UP 的更新。
            for item in chunk {
                match save_radar(pool, std::slice::from_ref(item), now).await {
                    Ok(()) => saved += 1,
                    Err(error) => failed.push(format!("{}: {error}", item.0.name)),
                }
            }
        }
    }
    if saved > 0 {
        sqlx::query("DELETE FROM radar_feed WHERE id LIKE 'seed_%'")
            .execute(pool)
            .await
            .map_err(|error| {
                FeedError::Database(format!("已写入 {saved} 条，清理示例数据失败: {error}"))
            })?;
    }
    if saved == 0 && !failed.is_empty() {
        return Err(FeedError::Upstream(failed.join("; ")));
    }
    Ok(RadarReport { saved, failed })
}

/// 拉取站长追番快照。空列表保留原来的缓存。
pub async fn sync_bangumi(state: &AppState) -> Result<usize, FeedError> {
    let pool = state.db.as_ref().ok_or(FeedError::NoDatabase)?;
    let rows = fetch_bangumi(state).await?;
    save_bangumi(pool, &rows)
        .await
        .map_err(|error| FeedError::Database(error.to_string()))
}

async fn save_bangumi(pool: &sqlx::PgPool, rows: &[BangumiItem]) -> Result<usize, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let unique: std::collections::BTreeMap<_, _> =
        rows.iter().map(|item| (item.id.as_str(), item)).collect();
    let ids: Vec<_> = unique.keys().copied().collect();
    let rows: Vec<_> = unique.into_values().collect();
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(190232, 3)")
        .execute(&mut *tx)
        .await?;
    for chunk in rows.chunks(500) {
        let mut batch = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "INSERT INTO bangumi_items AS b
                (id, title, watched, total, latest_episode, cover_path, link_url) ",
        );
        batch.push_values(chunk, |mut row, item| {
            row.push_bind(&item.id)
                .push_bind(&item.title)
                .push_bind(item.watched)
                .push_bind(item.total)
                .push_bind(item.latest_episode)
                .push_bind(&item.cover)
                .push_bind(&item.link);
        });
        batch.push(
            " ON CONFLICT (id) DO UPDATE SET
              title = EXCLUDED.title, watched = EXCLUDED.watched, total = EXCLUDED.total,
              latest_episode = EXCLUDED.latest_episode, cover_path = EXCLUDED.cover_path,
              link_url = EXCLUDED.link_url, updated_at = now()
              WHERE (b.title,b.watched,b.total,b.latest_episode,b.cover_path,b.link_url)
              IS DISTINCT FROM (EXCLUDED.title,EXCLUDED.watched,EXCLUDED.total,
                                EXCLUDED.latest_episode,EXCLUDED.cover_path,EXCLUDED.link_url)",
        );
        batch.build().execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM bangumi_items WHERE NOT (id = ANY($1))")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(ids.len())
}

/// 表是空的时候写入 Go 版那组占位番剧和雷达。同步到真实数据后会被替换。
pub async fn seed_defaults(pool: &sqlx::PgPool) -> Result<(bool, bool), sqlx::Error> {
    let (has_shows, has_radar): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM bangumi_items), EXISTS(SELECT 1 FROM radar_feed)",
    )
    .fetch_one(pool)
    .await?;
    let mut bangumi_seeded = false;
    let mut radar_seeded = false;
    if !has_shows {
        bangumi_seeded = sqlx::query(
            "INSERT INTO bangumi_items (id, title, watched, total, latest_episode)
             SELECT * FROM (VALUES
                ('b1','A Certain Scientific Railgun',12,24,24),
                ('b2','Healing Sketchbook',8,12,10),
                ('b3','Chronicles of Creation',3,13,7),
                ('b4','Reimu Garden',6,12,9)
             ) AS defaults WHERE NOT EXISTS(SELECT 1 FROM bangumi_items)
             ON CONFLICT (id) DO NOTHING",
        )
        .execute(pool)
        .await?
        .rows_affected()
            > 0;
    }
    if !has_radar {
        radar_seeded = sqlx::query(
            "INSERT INTO radar_feed (id, up_uid, creator_name, latest_text, link_url, is_new, published_at)
             SELECT id, uid, name, body, 'https://space.bilibili.com/', fresh, now() - age
             FROM (VALUES
                ('seed_r1','seed_tech_lullaby','UP · TechLullaby','Posted a calm devlog with a fresh cover — worth a peek tonight.',true,interval '2 hours'),
                ('seed_r2','seed_systems_garden','UP · SystemsGarden','New video: stream caches, latency tuning, no ads.',false,interval '26 hours'),
                ('seed_r3','seed_mythic_coder','UP · MythicCoder','Radar sync: 3 creators added to the watch list.',true,interval '5 hours'),
                ('seed_r4','seed_calm_canvas','UP · CalmCanvas','Mobile grid polish for ACG navigation cards.',false,interval '48 hours')
             ) AS defaults(id,uid,name,body,fresh,age) WHERE NOT EXISTS(SELECT 1 FROM radar_feed)
             ON CONFLICT (id) DO NOTHING",
        ).execute(pool).await?.rows_affected() > 0;
    }
    Ok((bangumi_seeded, radar_seeded))
}

/// 投稿是否落在现在往前 24 小时内。
pub fn is_fresh(published: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let age = now.signed_duration_since(published);
    // Go 把未来时间戳也算新，只判 24 小时内。
    age <= chrono::Duration::hours(24)
}

struct LatestPost {
    title: String,
    cover: String,
    published_at: DateTime<Utc>,
    link: String,
}

async fn fetch_latest(state: &AppState, uid: &str) -> Result<LatestPost, FeedError> {
    let (img, sub) = crate::wbi::keys(&state.http)
        .await
        .map_err(FeedError::Upstream)?;
    let query = crate::wbi::signed_query(
        &[("mid", uid), ("pn", "1"), ("ps", "1"), ("order", "pubdate")],
        &img,
        &sub,
        Utc::now().timestamp(),
    );
    let url = format!("https://api.bilibili.com/x/space/wbi/arc/search?{query}");
    let body = bili_json(state, &url, &format!("https://space.bilibili.com/{uid}/")).await?;
    parse_latest(uid, &body)
}

/// 有可用封面时返回同源代理路径，否则返回空字符串。
pub fn proxied_cover(name: &str, remote: &str) -> String {
    if remote_cover(remote).is_some() {
        format!("/api/v1/acg/image/{name}.jpg")
    } else {
        String::new()
    }
}

async fn fetch_bangumi(state: &AppState) -> Result<Vec<BangumiItem>, FeedError> {
    let uid = &state.cfg.bilibili_uid;
    let url = format!("https://api.bilibili.com/x/space/bangumi/follow/list?vmid={uid}&type=1&follow_status=0&pn=1&ps=30");
    let body = bili_json(state, &url, &format!("https://space.bilibili.com/{uid}/")).await?;
    parse_bangumi(&body)
}

async fn bili_json(state: &AppState, url: &str, referer: &str) -> Result<Value, FeedError> {
    let response = state
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(10))
        .header("User-Agent", UA)
        .header("Referer", referer)
        .send()
        .await
        .map_err(|error| FeedError::Upstream(error.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(FeedError::Upstream(format!(
            "B站返回 HTTP {}",
            status.as_u16()
        )));
    }
    response
        .json()
        .await
        .map_err(|error| FeedError::Upstream(error.to_string()))
}

fn parse_latest(uid: &str, body: &Value) -> Result<LatestPost, FeedError> {
    let code = body
        .get("code")
        .and_then(Value::as_i64)
        .ok_or(FeedError::Invalid("投稿响应缺少状态码"))?;
    if code != 0 {
        return Err(FeedError::Upstream(format!("B站返回 {code}")));
    }
    let row = body
        .get("data")
        .and_then(|item| item.get("list"))
        .and_then(|item| item.get("vlist"))
        .and_then(Value::as_array)
        .ok_or(FeedError::Invalid("投稿列表缺失"))?
        .first()
        .ok_or_else(|| FeedError::Upstream("这个 UP 没有投稿".into()))?;
    let title = row
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if title.is_empty() {
        return Err(FeedError::Invalid("投稿标题是空的"));
    }
    let created = row
        .get("created")
        .and_then(Value::as_i64)
        .ok_or(FeedError::Invalid("投稿缺少发布时间"))?;
    let published_at = Utc
        .timestamp_opt(created, 0)
        .single()
        .ok_or(FeedError::Invalid("投稿发布时间无效"))?;
    let bvid = row.get("bvid").and_then(Value::as_str).unwrap_or("");
    let link = if bvid.len() == 12 && bvid.starts_with("BV") {
        format!("https://www.bilibili.com/video/{bvid}")
    } else {
        format!("https://space.bilibili.com/{uid}")
    };
    let cover =
        remote_cover(row.get("pic").and_then(Value::as_str).unwrap_or("")).unwrap_or_default();
    Ok(LatestPost {
        title: title.to_string(),
        cover,
        published_at,
        link,
    })
}

/// 解析追番列表。测试和同步共用。
pub fn parse_bangumi(body: &Value) -> Result<Vec<BangumiItem>, FeedError> {
    let code = body
        .get("code")
        .and_then(Value::as_i64)
        .ok_or(FeedError::Invalid("番剧响应缺少状态码"))?;
    if code != 0 {
        return Err(FeedError::Upstream(format!("B站返回 {code}")));
    }
    let list = body
        .get("data")
        .and_then(|item| item.get("list"))
        .and_then(Value::as_array)
        .ok_or(FeedError::Invalid("番剧列表缺失"))?;
    let mut rows = Vec::with_capacity(list.len());
    for row in list {
        let season = row
            .get("season_id")
            .and_then(Value::as_i64)
            .ok_or(FeedError::Invalid("番剧缺少 season_id"))?;
        if season <= 0 {
            return Err(FeedError::Invalid("番剧 season_id 无效"));
        }
        let title = row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if title.is_empty() {
            return Err(FeedError::Invalid("番剧标题是空的"));
        }
        let total_count = row.get("total_count").and_then(Value::as_i64).unwrap_or(0);
        let formal = row
            .get("formal_ep_count")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let total = if total_count > 0 { total_count } else { formal };
        let total = i32::try_from(total).map_err(|_| FeedError::Invalid("番剧集数超出范围"))?;
        let new_ep = row.get("new_ep");
        let latest = episode(text(new_ep, "title"), text(new_ep, "index_show"));
        rows.push(BangumiItem {
            id: format!("s{season}"),
            title: title.to_string(),
            watched: first_number(row.get("progress").and_then(Value::as_str).unwrap_or("")),
            total,
            latest_episode: latest,
            cover: remote_cover(row.get("cover").and_then(Value::as_str).unwrap_or(""))
                .unwrap_or_default(),
            link: public_link(row.get("url").and_then(Value::as_str).unwrap_or("")),
        });
    }
    Ok(rows)
}

/// `value` 活得比这次解析久。找不到字段时返回 `'static` 空串，可以缩短成 `'a`。
fn text<'a>(value: Option<&'a Value>, key: &str) -> &'a str {
    value
        .and_then(|item| item.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

async fn save_radar(
    pool: &sqlx::PgPool,
    rows: &[(&Creator, LatestPost)],
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut batch = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "INSERT INTO radar_feed AS r
            (id, up_uid, creator_name, latest_text, cover_path, link_url, is_new, published_at) ",
    );
    batch.push_values(rows, |mut row, (creator, post)| {
        row.push_bind(format!("r_{}", creator.uid))
            .push_bind(&creator.uid)
            .push_bind(format!("UP · {}", creator.name))
            .push_bind(&post.title)
            .push_bind(&post.cover)
            .push_bind(&post.link)
            .push_bind(is_fresh(post.published_at, now))
            .push_bind(post.published_at);
    });
    batch.push(
        " ON CONFLICT (id) DO UPDATE SET creator_name = EXCLUDED.creator_name,
          latest_text = EXCLUDED.latest_text, cover_path = EXCLUDED.cover_path,
          link_url = EXCLUDED.link_url, is_new = EXCLUDED.is_new,
          published_at = EXCLUDED.published_at, updated_at = now()
          WHERE (r.creator_name,r.latest_text,r.cover_path,r.link_url,r.is_new,r.published_at)
          IS DISTINCT FROM (EXCLUDED.creator_name,EXCLUDED.latest_text,EXCLUDED.cover_path,
                            EXCLUDED.link_url,EXCLUDED.is_new,EXCLUDED.published_at)",
    );
    batch.build().execute(pool).await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn check_snapshot(pool: &sqlx::PgPool) {
    let (a, b) = tokio::join!(seed_defaults(pool), seed_defaults(pool));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a.0 ^ b.0);
    assert!(a.1 ^ b.1);
    assert_eq!(seed_defaults(pool).await.unwrap(), (false, false));
    let rows = parse_bangumi(&serde_json::json!({"code":0,"data":{"list":[
        {"season_id":1,"title":"old"}, {"season_id":2,"title":"keep"},
        {"season_id":1,"title":"new"}
    ]}}))
    .unwrap();
    assert_eq!(save_bangumi(pool, &rows).await.unwrap(), 2);
    let snapshot = || {
        sqlx::query_as::<_, (String, DateTime<Utc>)>(
            "SELECT title, updated_at FROM bangumi_items ORDER BY id",
        )
        .fetch_all(pool)
    };
    let first = snapshot().await.unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].0, "new");
    save_bangumi(pool, &rows).await.unwrap();
    assert_eq!(save_bangumi(pool, &[]).await.unwrap(), 0);
    assert_eq!(snapshot().await.unwrap(), first);
    save_bangumi(pool, &rows[..1]).await.unwrap();
    let last = snapshot().await.unwrap();
    assert_eq!(last.len(), 1);
    assert_eq!(last[0].0, "old");

    let now = Utc::now();
    let list = creators("123:one,124:two").unwrap();
    let posts: Vec<_> = list
        .iter()
        .map(|c| {
            (
                c,
                LatestPost {
                    title: "post".into(),
                    cover: String::new(),
                    link: String::new(),
                    published_at: now,
                },
            )
        })
        .collect();
    save_radar(pool, &posts, now).await.unwrap();
    let fresh = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM radar_feed WHERE up_uid IN ('123','124') AND is_new",
        )
        .fetch_one(pool)
    };
    assert_eq!(fresh().await.unwrap(), 2);
    save_radar(pool, &posts[..1], now + chrono::Duration::hours(25))
        .await
        .unwrap();
    assert_eq!(fresh().await.unwrap(), 1);
}

fn episode(title: &str, index_show: &str) -> i32 {
    for part in [title, index_show] {
        let number = last_number(part);
        if number > 0 {
            return number;
        }
    }
    0
}

fn first_number(value: &str) -> i32 {
    scan_number(value, true)
}

fn last_number(value: &str) -> i32 {
    scan_number(value, false)
}

fn scan_number(value: &str, first: bool) -> i32 {
    let mut digits = String::new();
    let mut found = 0;
    let mut saw = false;
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if let Some(number) = finish_digits(&mut digits) {
            if first {
                return number;
            }
            found = number;
            saw = true;
        }
    }
    if let Some(number) = finish_digits(&mut digits) {
        return number;
    }
    if saw {
        found
    } else {
        0
    }
}

fn finish_digits(digits: &mut String) -> Option<i32> {
    if digits.is_empty() {
        return None;
    }
    let parsed = digits.parse().ok();
    digits.clear();
    parsed
}

fn public_link(value: &str) -> String {
    let value = value.trim();
    if value.starts_with("https://") || value.starts_with("http://") {
        value.to_string()
    } else {
        String::new()
    }
}

fn valid_uid(uid: &str) -> bool {
    let mut chars = uid.chars();
    matches!(chars.next(), Some('1'..='9'))
        && chars.all(|ch| ch.is_ascii_digit())
        && uid.len() <= 19
        && uid.parse::<i64>().is_ok()
}
