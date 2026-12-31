use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub database_url: Option<String>,
    pub session_secret: String,
    pub owner_email: String,
    pub owner_security_question: String,
    pub owner_security_answer: String,
    /// 站长登录名。不带 @ 的登录输入等于它时按站长邮箱处理。
    pub owner_login_name: String,
    pub cookie_secure: bool,
    pub allowed_origins: Vec<String>,
    pub deepseek_api_key: String,
    pub deepseek_model: String,
    pub deepseek_base_url: String,
    pub dashscope_api_key: String,
    pub dashscope_base_url: String,
    pub dashscope_image_model: String,
    pub agnes_api_key: String,
    pub agnes_base_url: String,
    pub agnes_image_model: String,
    /// Workers AI 和 R2 同一个 Cloudflare 账号，账号 ID 缺省复用 R2 的。
    pub cloudflare_account_id: String,
    pub cloudflare_ai_token: String,
    pub cloudflare_ai_model: String,
    pub bilibili_uid: String,
    /// OpenStreetMap 瓦片服务地址（无需密钥）。测试时换成本地 mock 地址。
    pub osm_tile_host: String,
    pub r2_account_id: String,
    pub r2_access_key: String,
    pub r2_secret_key: String,
    pub r2_bucket: String,
    pub r2_public_base: String,
    pub redis_url: String,
    pub redis_token: String,
    /// 旧部署切换日兼容。所有实例切换并跨过北京时间零点后即可关闭。
    pub import_redis_quota: bool,
    /// Zilliz Cloud 集群公共 REST 端点，例如 `https://xxxx.zillizcloud.com`。
    pub vector_uri: String,
    /// Zilliz Cloud API Key，REST 调用走 `Authorization: Bearer`。
    pub vector_token: String,
    /// 站内内容检索用的 collection 名。
    pub vector_collection: String,
    pub qstash_signing_key: String,
    pub qstash_next_signing_key: String,
    /// QStash 发布令牌（入队用）。空则异步任务回退进程内 spawn。
    pub qstash_token: String,
    pub public_origin: String,
    pub allow_unsigned_internal: bool,
    pub github_token: String,
    pub github_repo: String,
    pub github_branch: String,
    /// `uid:名字,uid:名字`。空字符串表示用内置的四位 UP。
    pub radar_creators: String,
    pub mail_notify_to: String,
    pub smtp_host: String,
    pub smtp_port: String,
    pub smtp_user: String,
    pub smtp_pass: String,
    pub smtp_from: String,
    /// 仓库根目录。空字符串时从当前目录逐级向上寻找 `blog/source/_posts`。
    pub content_root: String,
    /// 仅显式配置才清理旧日配额；不影响日统计和审计日志。
    pub quota_retention_days: Option<u32>,
    /// 主留言区是否接受新留言。友链分区不受这个开关影响。
    pub guestbook_main_posts: bool,
    /// 手动同步口令。空字符串时只接受站长会话。
    pub sync_trigger_token: String,
    /// 会话、数据库和外部请求的截止时间。
    pub timeouts: Timeouts,
}

impl Config {
    /// 启动时读取 `.env` 文件补全环境变量，行为和 Go 版 `loadOptionalEnvFiles` 一致：
    /// 依次尝试 `/opt/acg-api/.env`、`.env` 和 `../.env`，已有的环境变量不会被覆盖。
    /// `dotenvy` 本身就不覆盖已存在的变量，所以直接按顺序加载即可。
    /// 地图瓦片走 OpenStreetMap，无需密钥；要换瓦片源时在 `.env` 配 `OSM_TILE_HOST`。
    pub fn load_env_files() {
        for path in ["/opt/acg-api/.env", ".env", "../.env"] {
            if !std::path::Path::new(path).exists() {
                continue;
            }
            match dotenvy::from_path(path) {
                Ok(_) => tracing::info!("env: loaded {path}"),
                Err(error) => tracing::warn!("env: {path}: {error}"),
            }
        }
    }

    pub fn from_env() -> Self {
        Self::load_env_files();
        Self {
            bind: nonempty("PORT")
                .map(|port| format!(":{port}"))
                .unwrap_or_else(|| env("ACG_API_ADDR", ":8080")),
            database_url: nonempty("DATABASE_URL"),
            session_secret: env("SESSION_SECRET", "dev-session-secret"),
            owner_email: env("OWNER_EMAIL", "").to_lowercase(),
            owner_security_question: env("OWNER_SECURITY_QUESTION", "你现在的学号"),
            owner_security_answer: env_first(&[
                "OWNER_SECURITY_ANSWER",
                "AUTH_OWNER_SECURITY_ANSWER",
            ]),
            owner_login_name: env("OWNER_LOGIN_NAME", "admin"),
            cookie_secure: env("AUTH_COOKIE_SECURE", "true") != "false",
            // 分隔符和 Go 的 configuredCORSOrigins 一致：逗号、空格、换行、制表符。
            allowed_origins: env(
                "ACG_ALLOWED_ORIGINS",
                "https://www.miku.coffee,http://localhost:5173,http://127.0.0.1:5173",
            )
            .split([',', ' ', '\n', '\t'])
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect(),
            deepseek_api_key: env("DEEPSEEK_API_KEY", ""),
            deepseek_model: env("DEEPSEEK_MODEL", "deepseek-v4-flash"),
            deepseek_base_url: env("DEEPSEEK_BASE_URL", "https://api.deepseek.com")
                .trim_end_matches('/')
                .to_string(),
            dashscope_api_key: env_first(&["DASHSCOPE_API_KEY", "ALIYUN_BAILIAN_API_KEY"]),
            dashscope_base_url: env(
                "DASHSCOPE_BASE_URL",
                "https://dashscope.aliyuncs.com/api/v1",
            )
            .trim_end_matches('/')
            .to_string(),
            dashscope_image_model: env("AI_IMAGE_MODEL", "z-image-turbo"),
            agnes_api_key: env("AGNES_API_KEY", ""),
            agnes_base_url: env("AGNES_BASE_URL", "https://apihub.agnes-ai.com")
                .trim_end_matches('/')
                .to_string(),
            agnes_image_model: agnes_model_from_env(),
            cloudflare_account_id: env_first(&["CLOUDFLARE_ACCOUNT_ID", "R2_ACCOUNT_ID"]),
            cloudflare_ai_token: env_first(&["CLOUDFLARE_AI_TOKEN", "CLOUDFLARE_API_TOKEN"]),
            cloudflare_ai_model: env(
                "CLOUDFLARE_AI_MODEL",
                "@cf/black-forest-labs/flux-1-schnell",
            ),
            bilibili_uid: env("BILIBILI_UID", "1061280173"),
            osm_tile_host: env("OSM_TILE_HOST", "https://tile.openstreetmap.org")
                .trim_end_matches('/')
                .to_string(),
            r2_account_id: env("R2_ACCOUNT_ID", ""),
            r2_access_key: env("R2_ACCESS_KEY_ID", ""),
            r2_secret_key: env("R2_SECRET_ACCESS_KEY", ""),
            r2_bucket: env("R2_BUCKET", "rustblog"),
            r2_public_base: env("R2_PUBLIC_BASE", "https://fs.964643.xyz")
                .trim_end_matches('/')
                .to_string(),
            redis_url: env("UPSTASH_REDIS_REST_URL", ""),
            redis_token: env("UPSTASH_REDIS_REST_TOKEN", ""),
            import_redis_quota: env("ACG_IMPORT_REDIS_QUOTA", "true") != "false",
            vector_uri: env("ZILLIZ_URI", ""),
            vector_token: env_first(&["ZILLIZ_TOKEN", "ZILLIZ_API_KEY"]),
            vector_collection: env("ZILLIZ_COLLECTION", "taozhiyy_search"),
            qstash_signing_key: env("QSTASH_CURRENT_SIGNING_KEY", ""),
            qstash_next_signing_key: env("QSTASH_NEXT_SIGNING_KEY", ""),
            qstash_token: env("QSTASH_TOKEN", ""),
            public_origin: env("ACG_PUBLIC_ORIGIN", "https://www.miku.coffee")
                .trim_end_matches('/')
                .to_string(),
            allow_unsigned_internal: env("ACG_ALLOW_UNSIGNED_INTERNAL", "false") == "true",
            github_token: env("GITHUB_TOKEN", ""),
            github_repo: env("GITHUB_REPO", ""),
            github_branch: env("OWNER_PUBLISH_GITHUB_BRANCH", "main"),
            radar_creators: env("RADAR_CREATORS", ""),
            mail_notify_to: env("MAIL_NOTIFY_TO", ""),
            smtp_host: env("SMTP_HOST", ""),
            smtp_port: env("SMTP_PORT", "587"),
            smtp_user: env("SMTP_USER", ""),
            smtp_pass: env("SMTP_PASS", ""),
            smtp_from: env("SMTP_FROM", ""),
            content_root: env("ACG_CONTENT_ROOT", ""),
            quota_retention_days: env("ACG_QUOTA_RETENTION_DAYS", "")
                .parse::<u32>()
                .ok()
                .filter(|days| (30..=3650).contains(days)),
            guestbook_main_posts: crate::guestbook::posts_enabled(
                &std::env::var("GUESTBOOK_MAIN_POSTS_ENABLED").unwrap_or_default(),
            ),
            sync_trigger_token: env("SYNC_TRIGGER_TOKEN", ""),
            timeouts: Timeouts::from_env(),
        }
    }

    pub fn for_test() -> Self {
        Self {
            bind: "127.0.0.1:0".into(),
            database_url: None,
            session_secret: "test-secret".into(),
            owner_email: "owner@example.com".into(),
            owner_security_question: "你现在的学号".into(),
            owner_security_answer: String::new(),
            owner_login_name: "admin".into(),
            cookie_secure: false,
            allowed_origins: vec!["http://127.0.0.1:5173".into()],
            deepseek_api_key: String::new(),
            deepseek_model: "deepseek-v4-flash".into(),
            deepseek_base_url: "https://api.deepseek.com".into(),
            dashscope_api_key: String::new(),
            dashscope_base_url: "https://dashscope.aliyuncs.com/api/v1".into(),
            dashscope_image_model: "z-image-turbo".into(),
            agnes_api_key: String::new(),
            agnes_base_url: "https://apihub.agnes-ai.com".into(),
            agnes_image_model: "agnes-image-2.1-flash".into(),
            cloudflare_account_id: String::new(),
            cloudflare_ai_token: String::new(),
            cloudflare_ai_model: "@cf/black-forest-labs/flux-1-schnell".into(),
            bilibili_uid: "1061280173".into(),
            osm_tile_host: "https://tile.openstreetmap.org".into(),
            r2_account_id: "account".into(),
            r2_access_key: "access".into(),
            r2_secret_key: "secret".into(),
            r2_bucket: "rustblog".into(),
            r2_public_base: "https://fs.964643.xyz".into(),
            redis_url: String::new(),
            redis_token: String::new(),
            import_redis_quota: true,
            vector_uri: String::new(),
            vector_token: String::new(),
            vector_collection: "taozhiyy_search".into(),
            qstash_signing_key: String::new(),
            qstash_next_signing_key: String::new(),
            qstash_token: String::new(),
            public_origin: "https://www.miku.coffee".into(),
            allow_unsigned_internal: false,
            github_token: String::new(),
            github_repo: String::new(),
            github_branch: "main".into(),
            radar_creators: String::new(),
            mail_notify_to: String::new(),
            smtp_host: String::new(),
            smtp_port: "587".into(),
            smtp_user: String::new(),
            smtp_pass: String::new(),
            smtp_from: String::new(),
            content_root: String::new(),
            quota_retention_days: None,
            guestbook_main_posts: true,
            sync_trigger_token: String::new(),
            timeouts: Timeouts::for_test(),
        }
    }

    pub fn r2_ready(&self) -> bool {
        !self.r2_account_id.is_empty()
            && !self.r2_access_key.is_empty()
            && !self.r2_secret_key.is_empty()
    }

    pub fn redis_ready(&self) -> bool {
        !self.redis_url.is_empty() && !self.redis_token.is_empty()
    }

    pub fn vector_ready(&self) -> bool {
        !self.vector_uri.is_empty() && !self.vector_token.is_empty()
    }
}

pub fn bind_addr(raw: &str) -> String {
    if let Some(port) = raw.strip_prefix(':') {
        format!("0.0.0.0:{port}")
    } else {
        raw.to_string()
    }
}

/// 请求截止时间。已开始的请求沿用启动时读到的值。
#[derive(Clone, Debug)]
pub struct Timeouts {
    /// `/api/auth/me` 查会话的上限。
    pub session: Duration,
    /// 从连接池取连接的上限。
    pub db_acquire: Duration,
    /// 单条 SQL 在 Postgres 侧的上限。
    pub db_statement: Duration,
    /// 单个天气数据源的上限。
    pub weather: Duration,
    /// 健康快照的刷新间隔。
    pub health_refresh: Duration,
}

impl Timeouts {
    pub fn from_env() -> Self {
        Self {
            session: duration_ms("ACG_SESSION_TIMEOUT_MS", 4_000, 500, 15_000),
            db_acquire: duration_ms("ACG_DB_ACQUIRE_TIMEOUT_MS", 10_000, 1_000, 30_000),
            db_statement: duration_ms("ACG_DB_STATEMENT_TIMEOUT_MS", 15_000, 1_000, 60_000),
            weather: duration_ms("ACG_WEATHER_TIMEOUT_MS", 4_000, 500, 15_000),
            health_refresh: duration_ms("ACG_HEALTH_REFRESH_MS", 15_000, 5_000, 120_000),
        }
    }

    pub fn for_test() -> Self {
        Self {
            session: Duration::from_secs(4),
            db_acquire: Duration::from_secs(10),
            db_statement: Duration::from_secs(15),
            weather: Duration::from_secs(4),
            health_refresh: Duration::from_secs(15),
        }
    }
}

fn duration_ms(key: &str, default_ms: u64, min_ms: u64, max_ms: u64) -> Duration {
    let parsed = std::env::var(key)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok());
    Duration::from_millis(parsed.unwrap_or(default_ms).clamp(min_ms, max_ms))
}

fn env(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_first(keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| nonempty(key))
        .unwrap_or_default()
}

fn agnes_model_from_env() -> String {
    if let Some(model) = nonempty("AGNES_IMAGE_MODEL") {
        return model;
    }
    if let Some(model) = nonempty("AI_IMAGE_MODEL") {
        if model.to_ascii_lowercase().starts_with("agnes-") {
            return model;
        }
    }
    "agnes-image-2.1-flash".to_string()
}
