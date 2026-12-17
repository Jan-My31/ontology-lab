//! onto-api 服务入口：SQLite 单文件启动。
//!
//! `ONTO_DB` 指定数据库文件（默认 `onto.db`），`ONTO_AUTH_DB` 指定认证库文件（默认 `onto-auth.db`），
//! `ONTO_ADDR` 指定监听地址（默认 `127.0.0.1:8787`）。

use onto_api::router;
use onto_auth::AuthStore;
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

    let driver = Sqlite::open(&db).expect("打开 SQLite 失败");
    let store = SqlStore::new(driver).expect("初始化表结构失败");
    // 账本独立成库：对象存储与执行流水互不阻塞，各自一个连接 + 锁
    let ledger = Ledger::open(&ledger_path).expect("打开执行账本失败");
    let exec = Arc::new(Mutex::new(Executor::new(ledger)));
    // 认证库独立：组织/角色/成员与权限判定互不阻塞对象存储与执行账本
    let auth = AuthStore::open(&auth_db).expect("打开认证库失败");
    let auth = Arc::new(Mutex::new(auth));
    let app: axum::Router = router(Arc::new(Mutex::new(store)), exec, auth);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("绑定监听地址失败");
    let local = listener.local_addr().expect("读取监听地址失败");
    println!(
        "onto-api listening on http://{local} (db: {db}, ledger: {ledger_path}, auth: {auth_db})"
    );

    axum::serve(listener, app).await.expect("服务异常退出");
}
