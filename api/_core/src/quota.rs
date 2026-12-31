//! 配额和退款使用同一份凭据。配置了 PostgreSQL 时它是唯一写入端；
//! 只有无数据库部署才使用 Redis 计数。后端故障时不切换到另一份独立额度。
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::AssertSqlSafe;
use std::time::Duration;

use crate::{cache, AppState};

pub(crate) fn business_day(now: DateTime<Utc>) -> NaiveDate {
    (now + chrono::Duration::hours(8)).date_naive()
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Chat,
    Image,
}

pub(crate) struct Bucket {
    kind: Kind,
    identity: String,
    day: NaiveDate,
}

enum Backend {
    Postgres,
    Redis,
    Disabled,
}

// 不实现 Clone：每份凭据只允许被消费一次。
pub(crate) struct Reservation {
    bucket: Bucket,
    backend: Backend,
    pub used: i64,
}

pub(crate) enum Claim {
    Granted(Reservation),
    Denied { used: i64, too_fast: bool },
}

impl Bucket {
    pub fn new(kind: Kind, identity: String) -> Self {
        Self {
            kind,
            identity,
            day: business_day(Utc::now()),
        }
    }

    fn table(&self) -> &'static str {
        match self.kind {
            Kind::Chat => "ai_chat_quota",
            Kind::Image => "ai_image_quota",
        }
    }

    fn suffix(&self) -> String {
        let service = match self.kind {
            Kind::Chat => "chat",
            Kind::Image => "image",
        };
        format!("{service}:{}", cache::sanitize(&self.identity))
    }

    fn redis_key(&self) -> String {
        format!("quota:{}:{}", self.suffix(), self.day)
    }

    pub async fn used(&self, state: &AppState) -> Result<i64, sqlx::Error> {
        if let Some(pool) = &state.db {
            let sql = format!(
                "SELECT used FROM {} WHERE identity_key = $1 AND quota_date = $2",
                self.table()
            );
            if let Some(n) = sqlx::query_scalar::<_, i32>(AssertSqlSafe(sql))
                .bind(&self.identity)
                .bind(self.day)
                .fetch_optional(pool)
                .await?
            {
                return Ok(i64::from(n).max(0));
            }
            if !state.cfg.import_redis_quota {
                return Ok(0);
            }
        }
        // 兼容切换当天的旧 Redis 计数。首次 INSERT 导入一次；之后只认数据库。
        if !state.cfg.redis_ready() {
            return Ok(0);
        }
        cache::get_int(state, &self.redis_key())
            .await
            .map(|n| n.max(0))
            .ok_or_else(|| sqlx::Error::Protocol("quota store unavailable".into()))
    }

    pub async fn claim(
        self,
        state: &AppState,
        limit: i64,
        previous: i64,
    ) -> Result<Claim, sqlx::Error> {
        if limit >= 0 && previous >= limit {
            return Ok(Claim::Denied {
                used: previous,
                too_fast: false,
            });
        }
        let (backend, used) = if let Some(pool) = &state.db {
            // 表名只来自 Kind 枚举。冲突分支用行锁下的实际值，不使用请求前快照。
            let table = self.table();
            let sql = format!(
                "INSERT INTO {table} AS q (identity_key, quota_date, used, last_request_at)
                 VALUES ($1, $2, $3, now())
                 ON CONFLICT (identity_key, quota_date) DO UPDATE
                 SET used = q.used + 1, last_request_at = now()
                 WHERE (q.last_request_at IS NULL OR q.last_request_at <= now() - interval '5 seconds')
                   AND ($4::bigint < 0 OR q.used < $4::bigint)
                 RETURNING used"
            );
            let initial = i32::try_from(previous.saturating_add(1))
                .map_err(|_| sqlx::Error::Protocol("quota counter overflow".into()))?;
            let result = sqlx::query_scalar::<_, i32>(AssertSqlSafe(sql))
                .bind(&self.identity)
                .bind(self.day)
                .bind(initial)
                .bind(limit)
                .fetch_optional(pool)
                .await?;
            let Some(n) = result else {
                // 并发首次写入时旧语句快照可能看不到胜出的行。仅拒绝时重新取快照。
                let sql = format!(
                    "SELECT used, COALESCE(last_request_at > now() - interval '5 seconds', false)
                     FROM {table} WHERE identity_key = $1 AND quota_date = $2"
                );
                let (n, fast) = sqlx::query_as::<_, (i32, bool)>(AssertSqlSafe(sql))
                    .bind(&self.identity)
                    .bind(self.day)
                    .fetch_one(pool)
                    .await?;
                let used = i64::from(n);
                return Ok(Claim::Denied {
                    used,
                    too_fast: fast || limit < 0 || used < limit,
                });
            };
            (Backend::Postgres, i64::from(n))
        } else if state.cfg.redis_ready() {
            let pace = format!("pace:{}", self.suffix());
            let unavailable = || sqlx::Error::Protocol("quota store unavailable".into());
            if !cache::set_nx(state, &pace, Duration::from_secs(5))
                .await
                .ok_or_else(unavailable)?
            {
                return Ok(Claim::Denied {
                    used: previous,
                    too_fast: true,
                });
            }
            let key = self.redis_key();
            let n = cache::incr(state, &key, Duration::from_secs(26 * 3600))
                .await
                .ok_or_else(unavailable)?;
            if limit >= 0 && n > limit {
                cache::decr(state, &key).await.ok_or_else(unavailable)?;
                return Ok(Claim::Denied {
                    used: n - 1,
                    too_fast: false,
                });
            }
            (Backend::Redis, n)
        } else {
            (Backend::Disabled, previous + 1)
        };
        Ok(Claim::Granted(Reservation {
            bucket: self,
            backend,
            used,
        }))
    }
}

impl Reservation {
    pub async fn refund(self, state: &AppState) {
        match self.backend {
            Backend::Postgres => {
                let Some(pool) = &state.db else {
                    tracing::error!("quota refund: original database unavailable");
                    return;
                };
                let sql = format!(
                    "UPDATE {} SET used = used - 1 WHERE identity_key = $1 AND quota_date = $2 AND used > 0",
                    self.bucket.table()
                );
                match sqlx::query(AssertSqlSafe(sql))
                    .bind(&self.bucket.identity)
                    .bind(self.bucket.day)
                    .execute(pool)
                    .await
                {
                    Ok(result) if result.rows_affected() == 1 => {}
                    Ok(_) => tracing::warn!("quota refund: reservation not found"),
                    Err(error) => tracing::warn!(%error, "quota refund failed"),
                }
            }
            Backend::Redis => {
                if cache::decr(state, &self.bucket.redis_key()).await.is_none() {
                    tracing::warn!("redis quota refund failed");
                }
            }
            Backend::Disabled => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refund_key_keeps_original_business_day() {
        let now = "2026-12-30T15:59:59Z".parse().unwrap();
        let day = business_day(now);
        assert_ne!(day, business_day(now + chrono::Duration::seconds(2)));
        let bucket = Bucket {
            kind: Kind::Image,
            identity: "user:4".into(),
            day,
        };
        assert_eq!(bucket.redis_key(), "quota:image:user:4:2026-12-30");
    }
}
