//! onto-api 服务入口：SQLite 单文件启动。
//!
//! `ONTO_DB` 指定数据库文件（默认 `onto.db`），`ONTO_ADDR` 指定监听地址（默认 `127.0.0.1:8787`）。

use onto_api::router;
use onto_store::sql::{SqlStore, Sqlite};
use std::sync::{Arc, Mutex};

#[tokio::main]
async fn main() {
    let db = std::env::var("ONTO_DB").unwrap_or_else(|_| "onto.db".into());
    let addr = std::env::var("ONTO_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());

    let driver = Sqlite::open(&db).expect("打开 SQLite 失败");
    let store = SqlStore::new(driver).expect("初始化表结构失败");
    let app: axum::Router = router(Arc::new(Mutex::new(store)));

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("绑定监听地址失败");
    let local = listener.local_addr().expect("读取监听地址失败");
    println!("onto-api listening on http://{local} (db: {db})");

    axum::serve(listener, app).await.expect("服务异常退出");
}
