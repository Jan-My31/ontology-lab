//! onto-api 服务入口：SQLite 单文件启动。
//!
//! `ONTO_DB` 指定数据库文件（默认 `onto.db`），`ONTO_AUTH_DB` 指定认证库文件（默认 `onto-auth.db`），
//! `ONTO_ADDR` 指定监听地址（默认 `127.0.0.1:8787`）。
//! `ONTO_AUTH_REQUIRED` 为 `1`/`true`/`yes`（忽略大小写与空白）时开启强制鉴权，默认关闭；
//! `ONTO_SESSION_TTL` 指定登录会话有效期（秒），解析失败用 `onto-auth` 默认值。

use onto_api::{ApiOptions, router_with_options};
use onto_auth::{AuthStore, DEFAULT_SESSION_TTL_SECONDS};
use onto_exec::Executor;
use onto_exec::ledger::Ledger;
use onto_store::sql::{SqlStore, Sqlite};
use std::sync::{Arc, Mutex};

#[tokio::main]
async fn main() {
    let db = std::env::var("ONTO_DB").unwrap_or_else(|_| "onto.db".into());
    let ledger_path = std::env::var("ONTO_LEDGER").unwrap_or_else(|_| "onto-exec.db".into());
    let auth_db = std::env::var("ONTO_AUTH_DB").unwrap_or_else(|_| "onto-auth.db".into());
    let addr = std::env::var("ONTO_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
    let require_auth = std::env::var("ONTO_AUTH_REQUIRED")
        .map(|v| {
            let v = v.trim().to_ascii_lowercase();
            matches!(v.as_str(), "1" | "true" | "yes")
        })
        .unwrap_or(false);
    let session_ttl_seconds = std::env::var("ONTO_SESSION_TTL")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_SESSION_TTL_SECONDS);

    let driver = Sqlite::open(&db).expect("打开 SQLite 失败");
    let store = SqlStore::new(driver).expect("初始化表结构失败");
    // 账本独立成库：对象存储与执行流水互不阻塞，各自一个连接 + 锁
    let ledger = Ledger::open(&ledger_path).expect("打开执行账本失败");
    let exec = Arc::new(Mutex::new(Executor::new(ledger)));
    // 认证库独立：组织/角色/成员/用户/会话/审计与权限判定互不阻塞对象存储与执行账本
    let auth = AuthStore::open(&auth_db).expect("打开认证库失败");
    let auth = Arc::new(Mutex::new(auth));
    let options = ApiOptions {
        require_auth,
        session_ttl_seconds,
    };
    let app: axum::Router = router_with_options(Arc::new(Mutex::new(store)), exec, auth, options);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("绑定监听地址失败");
    let local = listener.local_addr().expect("读取监听地址失败");
    println!(
        "onto-api listening on http://{local} (db: {db}, ledger: {ledger_path}, auth: {auth_db}, auth_required: {require_auth})"
    );

    axum::serve(listener, app).await.expect("服务异常退出");
}
