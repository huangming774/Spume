//! 注册、登录和站长账号的输入规则，与原来的账号接口一致。

use sqlx::PgPool;

/// 邮箱要有本地部分、域名里的点，并且不超过 254 个字符。
pub fn valid_email(email: &str) -> bool {
    if email.is_empty() || email.chars().count() > 254 || email.contains(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.contains('@') {
        return false;
    }
    let Some((host, rest)) = domain.split_once('.') else {
        return false;
    };
    !host.is_empty() && !rest.is_empty()
}

/// 密码至少 8 个字符，字节数不超过 bcrypt 的 72。
pub fn password_message(password: &str) -> Option<&'static str> {
    if password.chars().count() < 8 {
        Some("密码至少 8 位")
    } else if password.len() > 72 {
        Some("密码过长")
    } else {
        None
    }
}

/// 昵称去掉空白后要有内容，最多 12 个字。
pub fn display_name_message(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if name.is_empty() {
        Some("昵称不能为空")
    } else if name.chars().count() > 12 {
        Some("昵称最多 12 个字")
    } else {
        None
    }
}

/// 邮箱 @ 前缀当昵称，最多 12 个字。空邮箱显示「访客」。
pub fn nickname_from_email(email: &str) -> String {
    let email = email.trim();
    let local = match email.split_once('@') {
        Some((local, _)) if !local.is_empty() => local,
        _ => "访客",
    };
    local.chars().take(12).collect()
}

/// 显示名：昵称为空时回退邮箱前缀，超过 12 个字截断。
pub fn display_name_or_email(email: &str, display_name: &str) -> String {
    let name = display_name.trim();
    if name.is_empty() {
        return nickname_from_email(email);
    }
    name.chars().take(12).collect()
}

/// 站长可以用登录名代替邮箱：输入不带 @ 且等于 `login_name`（忽略大小写）
/// 时映射到 `owner_email`；其余输入按邮箱处理（原样转小写）。
pub fn resolve_login_email(input: &str, login_name: &str, owner_email: &str) -> String {
    let input = input.trim();
    let login_name = login_name.trim();
    if !input.contains('@') && !login_name.is_empty() && input.eq_ignore_ascii_case(login_name) {
        return owner_email.trim().to_lowercase();
    }
    input.to_lowercase()
}

/// 站长账号播种结果。
pub enum OwnerSeed {
    /// 库里已经是站长。
    Ready,
    /// 没有 `AUTH_OWNER_PASSWORD`，还不能登录。
    PasswordMissing,
    /// 这次新建了站长账号。
    Created,
}

/// 保证 `email` 是站长。账号不存在且口令可用时才创建。
pub async fn ensure_owner(pool: &PgPool, email: &str) -> Result<OwnerSeed, sqlx::Error> {
    let email = email.trim().to_lowercase();
    if email.is_empty() {
        return Ok(OwnerSeed::Ready);
    }
    let existing: Option<bool> = sqlx::query_scalar("SELECT is_owner FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(pool)
        .await?;
    if let Some(owner) = existing {
        if !owner {
            sqlx::query("UPDATE users SET is_owner = true WHERE email = $1 AND NOT is_owner")
                .bind(&email)
                .execute(pool)
                .await?;
        }
        return Ok(OwnerSeed::Ready);
    }
    let password = std::env::var("AUTH_OWNER_PASSWORD").unwrap_or_default();
    let password = password.trim();
    // 种子密码是运维配置的，不受注册侧 8 位下限约束（用户注册仍走 password_message）。
    if password.is_empty() {
        return Ok(OwnerSeed::PasswordMissing);
    }
    let hash = bcrypt::hash(password, bcrypt::DEFAULT_COST)
        .map_err(|error| sqlx::Error::Protocol(format!("owner password hash failed: {error}")))?;
    let inserted = sqlx::query(
        "INSERT INTO users (email, password_hash, is_owner) VALUES ($1, $2, true)
        ON CONFLICT (email) DO NOTHING",
    )
    .bind(email)
    .bind(hash)
    .execute(pool)
    .await?;
    Ok(if inserted.rows_affected() == 1 {
        OwnerSeed::Created
    } else {
        OwnerSeed::Ready
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_and_password_follow_the_go_rules() {
        assert!(valid_email("owner@example.com"));
        assert!(!valid_email("owner@example"));
        assert!(!valid_email("a@.com"));
        assert!(!valid_email("a@b.c d"));
        assert_eq!(password_message("short"), Some("密码至少 8 位"));
        assert_eq!(password_message(&"a".repeat(73)), Some("密码过长"));
        assert_eq!(password_message("12345678"), None);
        assert_eq!(display_name_message("  "), Some("昵称不能为空"));
        assert_eq!(
            display_name_message(&"名".repeat(13)),
            Some("昵称最多 12 个字")
        );
    }

    #[test]
    fn login_name_maps_to_the_owner_email() {
        assert_eq!(
            resolve_login_email("Admin", "admin", "Owner@Example.com"),
            "owner@example.com"
        );
        // 带 @ 的一律按邮箱处理，不做映射。
        assert_eq!(resolve_login_email("admin@", "admin", "o@e.com"), "admin@");
        assert_eq!(
            resolve_login_email("guest@e.com", "admin", "o@e.com"),
            "guest@e.com"
        );
        // 登录名为空时映射关闭。
        assert_eq!(resolve_login_email("admin", "", "o@e.com"), "admin");
    }
}
