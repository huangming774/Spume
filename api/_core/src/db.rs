use std::str::FromStr;
use std::time::Duration;

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};

const SCHEMA: &str = include_str!("../migrations/001_init.sql");

/// site_settings 里记录已应用的表结构指纹，指纹没变就跳过整套 DDL。
const SCHEMA_KEY: &str = "schema:001_init";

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
        tracing::info!("db: switching Supabase session pooler (:5432) to transaction pooler (:6543)");
        url.replacen(SESSION, TRANSACTION, 1)
    } else {
        url.to_string()
    }
}

/// 补建表结构。指纹和上次一致时只花一次查询；失败只返回 Err，
/// 调用方记日志即可，连接池照常可用。
pub async fn migrate(pool: &PgPool) -> Result<(), sqlx::Error> {
    let fingerprint = schema_fingerprint();
    let applied: Option<String> =
        sqlx::query_scalar("SELECT value FROM site_settings WHERE key = $1")
            .bind(SCHEMA_KEY)
            .fetch_optional(pool)
            .await
            .unwrap_or(None);
    if applied.as_deref() == Some(fingerprint.as_str()) {
        tracing::info!("db: schema up to date, migration skipped");
        return Ok(());
    }
    let started = std::time::Instant::now();
    for statement in split_statements(SCHEMA) {
        if skip_statement(statement) {
            continue;
        }
        sqlx::query(statement).execute(pool).await?;
    }
    sqlx::query(
        "INSERT INTO site_settings (key, value, updated_at) VALUES ($1, $2, now())
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
    )
    .bind(SCHEMA_KEY)
    .bind(&fingerprint)
    .execute(pool)
    .await?;
    tracing::info!(elapsed_ms = started.elapsed().as_millis() as u64, "db: schema applied");
    Ok(())
}

/// FNV-1a，只用来判断迁移 SQL 有没有变，不需要加密强度。
fn schema_fingerprint() -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in SCHEMA.replace("\r\n", "\n").bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 把迁移 SQL 切成语句。`;` 在行注释、块注释、字符串和 `$$(函数体)$$` 里
/// 不是切分点，这样函数体和注释里的分号不会把语句切碎。空段直接丢掉。
fn split_statements(sql: &str) -> Vec<&str> {
    let mut statements = Vec::new();
    let bytes = sql.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'$' => {
                // $tag$ ... $tag$，tag 是空或标识符字符。
                let mut end = i + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end < bytes.len() && bytes[end] == b'$' {
                    let tag = &sql[i..=end];
                    let body = end + 1;
                    i = match sql[body..].find(tag) {
                        Some(offset) => body + offset + tag.len(),
                        None => bytes.len(),
                    };
                } else {
                    i += 1;
                }
            }
            b';' => {
                let statement = sql[start..i].trim();
                if !statement.is_empty() {
                    statements.push(statement);
                }
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let statement = sql[start..].trim();
    if !statement.is_empty() {
        statements.push(statement);
    }
    statements
}

/// 建函数、存储过程、触发器的语句不执行：迁移只需要表结构，
/// 而且运行账号通常没有建函数的权限，执行失败会拖垮整次建表。
fn skip_statement(statement: &str) -> bool {
    const SKIPPED: [&str; 6] = [
        "CREATE FUNCTION",
        "CREATE OR REPLACE FUNCTION",
        "CREATE PROCEDURE",
        "CREATE OR REPLACE PROCEDURE",
        "CREATE TRIGGER",
        "CREATE OR REPLACE TRIGGER",
    ];
    let head = statement.trim_start().to_ascii_uppercase();
    let skipped = SKIPPED.iter().any(|prefix| head.starts_with(prefix));
    if skipped {
        tracing::warn!("db: skipping function/trigger statement in migration");
    }
    skipped
}

#[cfg(test)]
mod tests {
    use super::switch_session_pooler;

    #[test]
    fn session_pooler_is_switched_to_transaction_pooler() {
        let url = "postgres://postgres.ref:pw@aws-0-ap-northeast-2.pooler.supabase.com:5432/postgres";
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
