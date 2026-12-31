use std::str::FromStr;
use std::time::Duration;

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};

// 已部署的 001 继续沿用原指纹和键名。
const MIGRATIONS: [(&str, &str); 2] = [
    (
        "schema:001_init",
        include_str!("../migrations/001_init.sql"),
    ),
    (
        "schema:002_read_indexes",
        include_str!("../migrations/002_read_indexes.sql"),
    ),
];

/// 每个实例的连接上限。生产跑在 Vercel，实例会并发好几个，
/// 每个实例占 8 条会挤爆 Supabase 免费版的连接池（15 条）。
const MAX_CONNECTIONS: u32 = 3;

/// 空闲连接尽快归还，别让闲着的实例占着上游连接。
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// 建懒连接池：这里不连库，第一次查询时才建连接。
/// 启动时数据库暂时连不上，不会把整个实例变成“永久没有数据库”，
/// 后续请求会自己重连。只有 URL 本身写错才返回 Err。
pub fn pool(url: &str, acquire: Duration, statement: Duration) -> Result<PgPool, sqlx::Error> {
    let url = prefer_transaction_pooler(url);
    let statement_ms = statement.as_millis().max(1).to_string();
    // 事务模式下 Supavisor 会忽略 startup options，此时走角色默认的 statement_timeout。
    let options = PgConnectOptions::from_str(&url)?
        .statement_cache_capacity(0)
        .options([("statement_timeout", statement_ms.as_str())]);
    Ok(PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .min_connections(0)
        .acquire_timeout(acquire)
        .idle_timeout(IDLE_TIMEOUT)
        .max_lifetime(Duration::from_secs(300))
        .connect_lazy_with(options))
}

/// Supabase Session pooler（:5432）每个客户端连接独占一条 Postgres 连接，
/// 免费版总共 15 条，serverless 多实例很快就挤满，新实例连不上。
/// 同一主机的 Transaction pooler（:6543）只在事务期间占连接，统一切过去。
/// 需要保持 session 模式时设 ACG_DB_KEEP_SESSION_POOLER=1。
fn prefer_transaction_pooler(url: &str) -> String {
    let keep = std::env::var("ACG_DB_KEEP_SESSION_POOLER")
        .map(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false);
    if keep {
        return url.to_string();
    }
    switch_session_pooler(url)
}

fn switch_session_pooler(url: &str) -> String {
    const SESSION: &str = ".pooler.supabase.com:5432/";
    const TRANSACTION: &str = ".pooler.supabase.com:6543/";
    if url.contains(SESSION) {
        tracing::info!(
            "db: switching Supabase session pooler (:5432) to transaction pooler (:6543)"
        );
        url.replacen(SESSION, TRANSACTION, 1)
    } else {
        url.to_string()
    }
}

/// 常规冷启动只读一次版本表；只有缺表才按空库处理。
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    let versions = MIGRATIONS.map(|(key, sql)| (key, schema_fingerprint(sql)));
    let keys: Vec<_> = versions.iter().map(|(key, _)| *key).collect();
    let read = || {
        sqlx::query_as::<_, (String, String)>(
            "SELECT key, value FROM site_settings WHERE key = ANY($1::text[])",
        )
        .bind(&keys)
    };
    let matches = |rows: &[(String, String)], key: &str, version: &str| {
        rows.iter().any(|(k, v)| k == key && v == version)
    };
    match read().fetch_all(pool).await {
        Ok(rows) if versions.iter().all(|(k, v)| matches(&rows, k, v)) => return Ok(()),
        Ok(_) => {}
        Err(sqlx::Error::Database(err)) if err.code().as_deref() == Some("42P01") => {}
        Err(err) => return Err(err),
    }
    let mut tx = pool.begin().await?;
    // 事务级互斥兼容事务连接池；拿锁后重新检查，避免多实例重复迁移。
    sqlx::query("SELECT pg_advisory_xact_lock(190232, 1)")
        .execute(&mut *tx)
        .await?;
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('site_settings') IS NOT NULL")
        .fetch_one(&mut *tx)
        .await?;
    let current = if exists {
        read().fetch_all(&mut *tx).await?
    } else {
        Vec::new()
    };
    for ((key, sql), (_, version)) in MIGRATIONS.into_iter().zip(&versions) {
        if matches(&current, key, version) {
            continue;
        }
        // 每个版本仅发一批内嵌的静态 SQL，不能含请求参数或事务外命令。
        sqlx::raw_sql(sql).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO site_settings (key, value, updated_at) VALUES ($1, $2, now())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
        )
        .bind(key)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// FNV-1a，只用来判断迁移 SQL 有没有变，不需要加密强度。
fn schema_fingerprint(sql: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in sql.replace("\r\n", "\n").bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::switch_session_pooler;

    #[test]
    fn session_pooler_is_switched_to_transaction_pooler() {
        let url =
            "postgres://postgres.ref:pw@aws-0-ap-northeast-2.pooler.supabase.com:5432/postgres";
        assert_eq!(
            switch_session_pooler(url),
            "postgres://postgres.ref:pw@aws-0-ap-northeast-2.pooler.supabase.com:6543/postgres"
        );
    }

    #[test]
    fn other_urls_are_untouched() {
        for url in [
            "postgres://postgres:pw@db.ref.supabase.co:5432/postgres",
            "postgres://u:pw@aws-0-x.pooler.supabase.com:6543/postgres",
            "postgres://u:pw@localhost:5432/app",
        ] {
            assert_eq!(switch_session_pooler(url), url);
        }
    }
}
