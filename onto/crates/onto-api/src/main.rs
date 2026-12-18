//! onto-api 服务入口：SQLite 单文件启动。
//!
//! `ONTO_DB` 指定数据库文件（默认 `onto.db`），`ONTO_AUTH_DB` 指定认证库文件（默认 `onto-auth.db`），
//! `ONTO_ADDR` 指定监听地址（默认 `127.0.0.1:8787`）。
//! `ONTO_AUTH_REQUIRED` 为 `1`/`true`/`yes`（忽略大小写与空白）时开启强制鉴权，默认关闭；
//! `ONTO_SESSION_TTL` 指定登录会话有效期（秒），解析失败用 `onto-auth` 默认值。
//!
//! 四期认证库选项（均可选，解析失败回退默认值）：
//! - 会话：`ONTO_SESSION_SLIDING`（登录成功会话滑动过期）；`ONTO_SESSION_TTL`；
//! - 口令策略：`ONTO_PASSWORD_MIN_LENGTH`、`ONTO_PASSWORD_MAX_LENGTH`、
//!   `ONTO_PASSWORD_MIN_CLASSES`、`ONTO_PASSWORD_MAX_AGE_DAYS`（0 表示永不过期）；
//! - 登录防护：`ONTO_MAX_FAILED_ATTEMPTS`、`ONTO_LOCK_SECONDS`、`ONTO_CAPTCHA_THRESHOLD`、
//!   `ONTO_CAPTCHA_TTL`；
//! - OIDC/SSO：`ONTO_OIDC_ISSUER`、`ONTO_OIDC_AUDIENCE`、`ONTO_OIDC_HS256_SECRET`、
//!   `ONTO_OIDC_AUTO_PROVISION`；
//! - 忘记密码联调：`ONTO_EXPOSE_RESET_CODE`（为真时 `/api/auth/password/forgot` 回显验证码）。

use onto_api::{ApiOptions, router_with_options};
use onto_auth::{AuthOptions, AuthStore, DEFAULT_SESSION_TTL_SECONDS, OidcConfig};
use onto_exec::Executor;
use onto_exec::ledger::Ledger;
use onto_store::sql::{SqlStore, Sqlite};
use std::sync::{Arc, Mutex};

fn env_bool(name: &str, default: bool) -> bool {
    std::env::var(name)
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            matches!(v.as_str(), "1" | "true" | "yes")
        })
        .unwrap_or(default)
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<T>().ok())
}

fn auth_options_from_env() -> AuthOptions {
    let defaults = AuthOptions::default();
    let policy = &defaults.password_policy;
    AuthOptions {
        sliding_sessions: env_bool("ONTO_SESSION_SLIDING", defaults.sliding_sessions),
        password_policy: onto_auth::PasswordPolicy {
            min_length: env_parse("ONTO_PASSWORD_MIN_LENGTH").unwrap_or(policy.min_length),
            max_length: env_parse("ONTO_PASSWORD_MAX_LENGTH").unwrap_or(policy.max_length),
            min_classes: env_parse("ONTO_PASSWORD_MIN_CLASSES").unwrap_or(policy.min_classes),
            max_age_days: env_parse("ONTO_PASSWORD_MAX_AGE_DAYS").unwrap_or(policy.max_age_days),
        },
        max_failed_attempts: env_parse("ONTO_MAX_FAILED_ATTEMPTS")
            .unwrap_or(defaults.max_failed_attempts),
        lock_seconds: env_parse("ONTO_LOCK_SECONDS").unwrap_or(defaults.lock_seconds),
        captcha_threshold: env_parse("ONTO_CAPTCHA_THRESHOLD")
            .unwrap_or(defaults.captcha_threshold),
        captcha_ttl_seconds: env_parse("ONTO_CAPTCHA_TTL").unwrap_or(defaults.captcha_ttl_seconds),
    }
}

#[tokio::main]
async fn main() {
    let db = std::env::var("ONTO_DB").unwrap_or_else(|_| "onto.db".into());
    let ledger_path = std::env::var("ONTO_LEDGER").unwrap_or_else(|_| "onto-exec.db".into());
    let auth_db = std::env::var("ONTO_AUTH_DB").unwrap_or_else(|_| "onto-auth.db".into());
    let addr = std::env::var("ONTO_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let require_auth = env_bool("ONTO_AUTH_REQUIRED", false);
    let session_ttl_seconds =
        env_parse::<i64>("ONTO_SESSION_TTL").unwrap_or(DEFAULT_SESSION_TTL_SECONDS);
    let auth_options = auth_options_from_env();
    let oidc = OidcConfig::from_env();
    let oidc_enabled = oidc.enabled();
    let expose_reset_code = env_bool("ONTO_EXPOSE_RESET_CODE", false);

    let driver = Sqlite::open(&db).expect("打开 SQLite 失败");
    let store = SqlStore::new(driver).expect("初始化表结构失败");
    // 账本独立成库：对象存储与执行流水互不阻塞，各自一个连接 + 锁
    let ledger = Ledger::open(&ledger_path).expect("打开执行账本失败");
    let exec = Arc::new(Mutex::new(Executor::new(ledger)));
    // 认证库独立：组织/角色/成员/用户/会话/审计与权限判定互不阻塞对象存储与执行账本
    let auth = AuthStore::open_with_options(&auth_db, auth_options).expect("打开认证库失败");
    let auth = Arc::new(Mutex::new(auth));
    let options = ApiOptions {
        require_auth,
        session_ttl_seconds,
        oidc,
        expose_reset_code,
    };
    let app: axum::Router = router_with_options(Arc::new(Mutex::new(store)), exec, auth, options);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("绑定监听地址失败");
    let local = listener.local_addr().expect("读取监听地址失败");
    println!(
        "onto-api listening on http://{local} (db: {db}, ledger: {ledger_path}, auth: {auth_db}, auth_required: {require_auth}, oidc: {})",
        if oidc_enabled { "enabled" } else { "disabled" }
    );

    axum::serve(listener, app).await.expect("服务异常退出");
}
