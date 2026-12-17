//! onto-api 接口测试：用内存 SQLite + `tower::ServiceExt::oneshot` 打路由，
//! 不绑端口、不起进程，逐个断言状态码与响应体。

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use onto_api::router;
use onto_auth::AuthStore;
use onto_exec::Executor;
use onto_exec::ledger::Ledger;
use onto_store::sql::{SqlStore, Sqlite};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn app() -> Router {
    let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
    let exec = Executor::new(Ledger::open(":memory:").unwrap());
    let auth = AuthStore::open(":memory:").unwrap();
    router(
        Arc::new(Mutex::new(store)),
        Arc::new(Mutex::new(exec)),
        Arc::new(Mutex::new(auth)),
    )
}

async fn send(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

fn demo() -> Value {
    json!({
        "id": "onto_demo",
        "name": "组织与任职",
        "version": "1.0.0",
        "object_types": [
            {
                "id": "person",
                "name": "Person",
                "properties": [
                    {"name": "name", "data_type": "string", "required": true, "unique": true},
                    {"name": "note", "data_type": "text"}
                ]
            },
            {
                "id": "org",
                "name": "Organization",
                "properties": [
                    {"name": "name", "data_type": "string", "required": true}
                ]
            }
        ],
        "relation_types": [
            {
                "id": "serves",
                "name": "serves",
                "source": "person",
                "target": "org",
                "cardinality": "many_to_one",
                "properties": [
                    {"name": "duty", "data_type": "string", "required": true},
                    {"name": "valid_from", "data_type": "date"},
                    {"name": "valid_to", "data_type": "date"}
                ]
            }
        ]
    })
}

async fn put_demo(app: &Router) {
    let (status, body) = send(app, Method::PUT, "/api/ontologies/onto_demo", Some(demo())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["warnings"], json!([]));
}

async fn insert_person(app: &Router, name: &str) -> String {
    let (status, body) = send(
        app,
        Method::POST,
        "/api/ontologies/onto_demo/records",
        Some(json!({"object_type": "person", "data": {"name": name}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_str().unwrap().to_string()
}

async fn insert_org(app: &Router, name: &str) -> String {
    let (status, body) = send(
        app,
        Method::POST,
        "/api/ontologies/onto_demo/records",
        Some(json!({"object_type": "org", "data": {"name": name}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    body["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn ontology_save_read_list_and_validate() {
    let app = app();

    // 未保存前 404
    let (status, body) = send(&app, Method::GET, "/api/ontologies/onto_demo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "NOT_FOUND");

    // 保存
    put_demo(&app).await;

    // 读取与列表
    let (status, body) = send(&app, Method::GET, "/api/ontologies/onto_demo", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], "onto_demo");
    assert_eq!(body["version"], "1.0.0");
    assert_eq!(body["object_types"][0]["properties"][0]["name"], "name");
    assert_eq!(body["object_types"][0]["properties"][0]["unique"], true);
    assert_eq!(body["relation_types"][0]["source"], "person");
    // 读回来的本体再存一遍应当幂等
    let (status, again) = send(&app, Method::PUT, "/api/ontologies/onto_demo", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{again}");

    let (status, body) = send(&app, Method::GET, "/api/ontologies", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 1);
    assert_eq!(body["ontologies"][0]["id"], "onto_demo");

    // 结构不合法的本体：422，不入库
    let mut bad = demo();
    bad["id"] = json!("onto_bad");
    bad["relation_types"][0]["source"] = json!("ghost");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_bad", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["code"], "VALIDATION_FAILED");
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "unknown_relation_source")
    );
    let (status, _) = send(&app, Method::GET, "/api/ontologies/onto_bad", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 路径与请求体 id 不一致：400
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/other", Some(demo())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "ONTOLOGY_ID_MISMATCH");
}

#[tokio::test]
async fn diff_reports_breaking_change_and_impacted_types() {
    let app = app();
    put_demo(&app).await;

    // 加一个可选备注字段：非破坏
    let mut add_note = demo();
    add_note["version"] = json!("1.1.0");
    add_note["object_types"][1]["properties"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "city", "data_type": "string"}));
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/diff",
        Some(add_note),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["breaking"], false);
    assert_eq!(body["impacted"], json!([]));
    assert_eq!(body["changes"][0]["kind"], "added");

    // 删掉 person.note 属性：破坏性，且 person 在影响面里
    let mut remove = demo();
    remove["version"] = json!("2.0.0");
    remove["object_types"][0]["properties"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["name"] != "note");
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/diff",
        Some(remove),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["breaking"], true);
    assert_eq!(body["from_version"], "1.0.0");
    assert_eq!(body["to_version"], "2.0.0");
    assert!(
        body["impacted"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "person")
    );

    // 差异接口不改已存的本体
    let (_, stored) = send(&app, Method::GET, "/api/ontologies/onto_demo", None).await;
    assert_eq!(stored["version"], "1.0.0");

    // 不存在的本体做差异：404
    let (status, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/ghost/diff",
        Some(demo()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn record_crud_validates_and_keeps_provenance() {
    let app = app();
    put_demo(&app).await;

    // 缺必填字段：422 带 issue
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/records",
        Some(json!({"object_type": "person", "data": {"note": "无姓名"}})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["code"], "VALIDATION_FAILED");
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "required_missing")
    );

    // 带来源写入
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/records",
        Some(json!({
            "object_type": "person",
            "data": {"name": "张维明"},
            "provenance": [{
                "property": "name",
                "source": "hr-doc",
                "source_field": "姓名",
                "source_value": "张维明",
                "batch_id": "batch-1"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("rec_"));
    assert_eq!(body["data"]["name"], "张维明");

    // 读取 + 列表
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["name"], "张维明");

    let (status, body) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_demo/records?object_type=person&limit=10",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["limit"], 10);
    assert_eq!(body["records"][0]["id"], id.as_str());

    // 局部更新：只覆盖 patch 里的键
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/ontologies/onto_demo/records/{id}"),
        Some(json!({"patch": {"note": "行长"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["name"], "张维明");
    assert_eq!(body["data"]["note"], "行长");

    // 来源血缘
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{id}/provenance"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["provenance"][0]["source"], "hr-doc");
    assert_eq!(body["provenance"][0]["batch_id"], "batch-1");

    // 删除：204，之后 404，来源也不再返回
    let (status, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/ontologies/onto_demo/records/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "NOT_FOUND");

    let (status, _) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{id}/provenance"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 不存在的本体下列记录：404 而不是空列表
    let (status, _) = send(&app, Method::GET, "/api/ontologies/ghost/records", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unique_violation_is_409() {
    let app = app();
    put_demo(&app).await;
    insert_person(&app, "张维明").await;

    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/records",
        Some(json!({"object_type": "person", "data": {"name": "张维明"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "UNIQUE_VIOLATION");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("张维明")
    );

    // 不同值可以写
    insert_person(&app, "李振国").await;
}

#[tokio::test]
async fn relation_endpoints_and_as_of_neighbors() {
    let app = app();
    put_demo(&app).await;
    let person = insert_person(&app, "张维明").await;
    let org1 = insert_org(&app, "济南城商银行").await;
    let org2 = insert_org(&app, "齐鲁银行").await;

    // 关系属性缺必填 duty：422
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/relations",
        Some(json!({
            "relation_type": "serves",
            "source_id": person,
            "target_id": org1,
            "data": {"valid_from": "2021-03-01"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["code"], "VALIDATION_FAILED");

    // 两端类型不匹配：409
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/relations",
        Some(json!({
            "relation_type": "serves",
            "source_id": org1,
            "target_id": person,
            "data": {"duty": "行长"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "RELATION_SOURCE_MISMATCH");

    // 第一段任职：2021-03-01 → 2026-08-31
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/relations",
        Some(json!({
            "relation_type": "serves",
            "source_id": person,
            "target_id": org1,
            "data": {
                "duty": "行长",
                "valid_from": "2021-03-01",
                "valid_to": "2026-08-31"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body["id"].as_str().unwrap().starts_with("rel_"));

    // 第二段任职：2026-09-01 → 至今
    let (status, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_demo/relations",
        Some(json!({
            "relation_type": "serves",
            "source_id": person,
            "target_id": org2,
            "data": {"duty": "行长", "valid_from": "2026-09-01"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    // as-of 2024-06-01：只有济南城商银行
    let (status, body) = send(
        &app,
        Method::GET,
        &format!(
            "/api/ontologies/onto_demo/records/{person}/neighbors?relation_type=serves&direction=out&as_of=2024-06-01"
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1);
    assert_eq!(
        body["neighbors"][0]["record"]["data"]["name"],
        "济南城商银行"
    );
    assert_eq!(body["neighbors"][0]["relation"]["data"]["duty"], "行长");

    // as-of 2026-12-17：只有齐鲁银行
    let (status, body) = send(
        &app,
        Method::GET,
        &format!(
            "/api/ontologies/onto_demo/records/{person}/neighbors?relation_type=serves&direction=out&as_of=2026-12-17"
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["neighbors"][0]["record"]["data"]["name"], "齐鲁银行");

    // 不带 as_of：两段都在
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{person}/neighbors?direction=out"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 2);

    // 反向：从齐鲁银行查在任的人
    let (status, body) = send(
        &app,
        Method::GET,
        &format!(
            "/api/ontologies/onto_demo/records/{org2}/neighbors?direction=in&as_of=2026-12-17"
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["neighbors"][0]["record"]["data"]["name"], "张维明");

    // 非法方向：400
    let (status, body) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_demo/records/{person}/neighbors?direction=sideways"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_DIRECTION");

    // 不存在的记录：404
    let (status, _) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_demo/records/rec_missing/neighbors",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn malformed_requests_return_json_errors() {
    let app = app();

    // 坏 JSON 体
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/ontologies/onto_demo/records")
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "INVALID_JSON");

    // 坏的查询参数
    put_demo(&app).await;
    let (status, body) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_demo/records?limit=abc",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_QUERY");

    // 未知路由也是 JSON
    let (status, body) = send(&app, Method::GET, "/api/does-not-exist", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "ROUTE_NOT_FOUND");

    // 健康检查
    let (status, body) = send(&app, Method::GET, "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
}
