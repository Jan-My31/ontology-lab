//! 动作执行、幂等账本、审批锁定与补偿的 HTTP 层测试（内存 SQLite + 内存账本）。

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

fn ontology() -> Value {
    json!({
        "id": "onto_order",
        "name": "订单交付",
        "version": "1.0.0",
        "object_types": [{
            "id": "order",
            "name": "Order",
            "properties": [
                {"name": "name", "data_type": "string", "required": true, "unique": true},
                {"name": "status", "data_type": "string"},
                {"name": "promised_date", "data_type": "date"},
                {"name": "requested_date", "data_type": "date"},
                {"name": "change_reason", "data_type": "text"},
                {"name": "note", "data_type": "text"}
            ]
        }],
        "functions": [
            {
                "id": "fn_is_big_shift",
                "name": "isBigShift",
                "label": "是否大跨度延期",
                "params": [
                    {"name": "from_date", "data_type": "date"},
                    {"name": "to_date", "data_type": "date"}
                ],
                "expression": "daysBetween(params.from_date, params.to_date) > 14"
            }
        ],
        "actions": [
            {
                "id": "change_date",
                "name": "changeDate",
                "label": "改交付日期",
                "object_type": "order",
                "params": [
                    {"name": "new_date", "data_type": "date", "required": true},
                    {"name": "reason", "data_type": "string"}
                ],
                "condition": "record.status != \"closed\"",
                "assignments": [
                    {"property": "promised_date", "expression": "params.new_date"},
                    {"property": "change_reason", "expression": "params.reason"}
                ],
                "ai": {"exposed": true, "requires_confirmation": true}
            },
            {
                "id": "request_extension",
                "name": "requestExtension",
                "label": "申请延期",
                "object_type": "order",
                "params": [
                    {"name": "new_date", "data_type": "date", "required": true},
                    {"name": "reason", "data_type": "string", "required": true}
                ],
                "condition": "record.status != \"closed\"",
                "assignments": [
                    {"property": "promised_date", "expression": "params.new_date"},
                    {"property": "requested_date", "expression": "params.new_date"},
                    {"property": "change_reason", "expression": "params.reason"}
                ],
                "approval": {
                    "when": "isBigShift(record.promised_date, params.new_date)",
                    "approvers": ["delivery_head"]
                }
            }
        ]
    })
}

async fn setup(app: &Router) -> (String, String) {
    let (status, body) = send(
        app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = send(
        app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(json!({"object_type": "order", "data": {"name": "SO-1", "status": "open", "promised_date": "2027-01-10"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id1 = body["id"].as_str().unwrap().to_string();
    let (status, body) = send(
        app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(json!({"object_type": "order", "data": {"name": "SO-2", "status": "open", "promised_date": "2027-01-10"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id2 = body["id"].as_str().unwrap().to_string();
    (id1, id2)
}

fn exec_body(record: &str, params: Value, key: &str, actor: &str, as_agent: bool) -> Value {
    json!({"record_id": record, "params": params, "request_key": key, "actor": actor, "as_agent": as_agent})
}

const EXEC_CHANGE: &str = "/api/ontologies/onto_order/actions/change_date/execute";
const EXEC_EXTEND: &str = "/api/ontologies/onto_order/actions/request_extension/execute";

#[tokio::test]
async fn save_rejects_bad_action_expression() {
    let app = app();
    let mut bad = ontology();
    bad["actions"][0]["condition"] = json!("record.status ==");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"]["code"], "VALIDATION_FAILED");
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "invalid_condition_expression")
    );

    // 结构问题（赋值目标不是属性）同样拦
    let mut bad2 = ontology();
    bad2["actions"][0]["assignments"][0]["property"] = json!("ghost");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad2)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "unknown_assignment_property")
    );
    let (status, _) = send(&app, Method::GET, "/api/ontologies/onto_order", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn execute_replays_and_conflicts() {
    let app = app();
    let (rec, _) = setup(&app).await;

    // 首次执行 201
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-01-20", "reason": "客户要求"}),
            "K1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["outcome"], "done");
    assert_eq!(body["idempotent"], false);
    assert_eq!(body["receipt"]["status"], "succeeded");
    assert_eq!(body["receipt"]["before"]["promised_date"], "2027-01-10");
    assert_eq!(body["receipt"]["after"]["promised_date"], "2027-01-20");
    let first_receipt = body["receipt"].clone();

    // 同键同参数（键顺序不同）重放：200 + 首次回执
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"reason": "客户要求", "new_date": "2027-01-20"}),
            "K1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["idempotent"], true);
    assert_eq!(body["receipt"], first_receipt);

    // 同键换参数：409
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-01-25"}),
            "K1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "IDEMPOTENCY_KEY_REUSED");

    // 智能体直调需确认动作：428，无写入无回执
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-01-28"}),
            "A1",
            "agent",
            true,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED, "{body}");
    assert_eq!(body["error"]["code"], "ACTION_CONFIRMATION_REQUIRED");
    assert!(body["error"]["message"].as_str().unwrap().contains("不要"));

    // 缺必填参数：422 带 issues
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"reason": "漏了日期"}),
            "K2",
            "alice",
            false,
        )),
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

    // 账本只有一条成功回执，记录停在 2027-01-20
    let (status, body) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_order/receipts",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["receipts"][0]["request_key"], "K1");
    let (_, record) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_order/records/{rec}"),
        None,
    )
    .await;
    assert_eq!(record["data"]["promised_date"], "2027-01-20");
    assert_eq!(record["data"]["change_reason"], "客户要求");
}

#[tokio::test]
async fn approval_flow_locks_record_then_writes() {
    let app = app();
    let (rec, _) = setup(&app).await;

    // 31 天跨度：202 待审批，记录不动
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_EXTEND,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-02-10", "reason": "客户整批调整"}),
            "E1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["outcome"], "awaiting_approval");
    assert_eq!(body["idempotent"], false);
    assert_eq!(body["approval"]["status"], "pending");
    let approval_id = body["approval"]["id"].as_str().unwrap().to_string();
    let record_uri = format!("/api/ontologies/onto_order/records/{rec}");
    let (_, record) = send(&app, Method::GET, &record_uri, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-01-10");

    // 审批期间 PATCH 被锁：409 RECORD_LOCKED
    let (status, body) = send(
        &app,
        Method::PATCH,
        &record_uri,
        Some(json!({"patch": {"note": "想趁审批改备注"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "RECORD_LOCKED");

    // 同键同参数重放：202 + 同一张审批单（不是 RECORD_LOCKED）
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_EXTEND,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-02-10", "reason": "客户整批调整"}),
            "E1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["idempotent"], true);
    assert_eq!(body["approval"]["id"], approval_id.as_str());

    // 非审批人批准：403
    let approve_uri = format!("/api/ontologies/onto_order/approvals/{approval_id}/approve");
    let (status, body) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "bob"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "NOT_AN_APPROVER");

    // 审批人批准：写记录 + 补回执
    let (status, body) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "delivery_head", "note": "同意顺延"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["approval"]["status"], "approved");
    assert_eq!(body["receipt"]["via_approval"], approval_id.as_str());
    assert_eq!(body["receipt"]["approved_by"], "delivery_head");
    assert_eq!(body["receipt"]["request_key"], "E1");

    let (_, record) = send(&app, Method::GET, &record_uri, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-02-10");
    assert_eq!(record["data"]["requested_date"], "2027-02-10");
    assert_eq!(record["data"]["change_reason"], "客户整批调整");

    // 锁已释放
    let (status, _) = send(
        &app,
        Method::PATCH,
        &record_uri,
        Some(json!({"patch": {"note": "审批结束"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 重复审批：409
    let (status, body) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "delivery_head"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "APPROVAL_ALREADY_DECIDED");

    // 审批列表与回执列表
    let (_, approvals) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_order/approvals",
        None,
    )
    .await;
    assert_eq!(approvals["count"], 1);
    assert_eq!(approvals["approvals"][0]["decision_reason"], "同意顺延");
    let (_, receipts) = send(
        &app,
        Method::GET,
        "/api/ontologies/onto_order/receipts",
        None,
    )
    .await;
    assert_eq!(receipts["count"], 1);
    assert_eq!(receipts["receipts"][0]["status"], "succeeded");
}

#[tokio::test]
async fn reject_unlocks_record_and_blocks_delete_while_pending() {
    let app = app();
    let (rec, _) = setup(&app).await;

    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_EXTEND,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-03-01", "reason": "再推"}),
            "E2",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let approval_id = body["approval"]["id"].as_str().unwrap().to_string();
    let record_uri = format!("/api/ontologies/onto_order/records/{rec}");

    // 待审批期间删记录：409
    let (status, body) = send(&app, Method::DELETE, &record_uri, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "RECORD_LOCKED");

    // 驳回：200，锁释放，记录不变
    let reject_uri = format!("/api/ontologies/onto_order/approvals/{approval_id}/reject");
    let (status, body) = send(
        &app,
        Method::POST,
        &reject_uri,
        Some(json!({"approver": "delivery_head", "note": "幅度太大"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["approval"]["status"], "rejected");

    let (_, record) = send(&app, Method::GET, &record_uri, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-01-10");
    assert_eq!(record["data"]["requested_date"], Value::Null);

    // 被驳回的请求编号不能复用
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_EXTEND,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-03-01", "reason": "再推"}),
            "E2",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "APPROVAL_ALREADY_DECIDED");

    // 解锁后可删除
    let (status, _) = send(&app, Method::DELETE, &record_uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn compensate_restores_record_and_guards_conflict() {
    let app = app();
    let (rec, _) = setup(&app).await;
    let record_uri = format!("/api/ontologies/onto_order/records/{rec}");

    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-01-20", "reason": "先改"}),
            "K1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // 外部又改了同一字段 → 补偿冲突 409
    let (status, _) = send(
        &app,
        Method::PATCH,
        &record_uri,
        Some(json!({"patch": {"promised_date": "2027-01-25"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let compensate_uri = "/api/ontologies/onto_order/receipts/K1/compensate";
    let (status, body) = send(
        &app,
        Method::POST,
        compensate_uri,
        Some(json!({"reason": "客户取消"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "COMPENSATION_CONFLICT");

    // 调回回执写入值后可补偿
    let (status, _) = send(
        &app,
        Method::PATCH,
        &record_uri,
        Some(json!({"patch": {"promised_date": "2027-01-20"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = send(
        &app,
        Method::POST,
        compensate_uri,
        Some(json!({"reason": "客户取消"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["already_compensated"], false);
    assert_eq!(body["receipt"]["status"], "compensated");
    assert_eq!(body["receipt"]["compensation_reason"], "客户取消");
    let (_, record) = send(&app, Method::GET, &record_uri, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-01-10");
    assert_eq!(record["data"]["change_reason"], Value::Null);

    // 再次补偿：幂等
    let (status, body) = send(
        &app,
        Method::POST,
        compensate_uri,
        Some(json!({"reason": "再撤一次"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["already_compensated"], true);
    assert_eq!(body["receipt"]["compensation_reason"], "客户取消");

    // 已补偿的请求编号不能重放执行
    let (status, body) = send(
        &app,
        Method::POST,
        EXEC_CHANGE,
        Some(exec_body(
            &rec,
            json!({"new_date": "2027-01-20", "reason": "先改"}),
            "K1",
            "alice",
            false,
        )),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "REQUEST_KEY_COMPENSATED");

    // 不存在的回执：404
    let (status, body) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/receipts/nope/compensate",
        Some(json!({"reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "RECEIPT_NOT_FOUND");
}

const BATCH_CHANGE: &str = "/api/ontologies/onto_order/actions/change_date/execute-batch";
const BATCH_EXTEND: &str = "/api/ontologies/onto_order/actions/request_extension/execute-batch";

#[tokio::test]
async fn save_rejects_bad_function_library() {
    let app = app();

    let mut bad = ontology();
    bad["functions"][0]["expression"] = json!("daysBetween(");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "invalid_function_expression")
    );

    let mut bad = ontology();
    bad["functions"][0]["name"] = json!("daysBetween");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "invalid_function_name")
    );

    let mut bad = ontology();
    bad["functions"][0]["expression"] = json!("record.status == \"open\"");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "invalid_expression_identifier"
                && i["path"] == "function:fn_is_big_shift")
    );

    let mut bad = ontology();
    bad["actions"][0]["condition"] = json!("noSuchFn(record.status)");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["code"] == "unknown_function"
            && i["path"] == "action:change_date.condition"));

    let mut bad = ontology();
    bad["functions"][0]["expression"] = json!("isBigShift(params.from_date, params.to_date)");
    let (status, body) = send(&app, Method::PUT, "/api/ontologies/onto_order", Some(bad)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        body["error"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "recursive_function" && i["path"] == "function:fn_is_big_shift")
    );

    // 校验失败的本体一条都没落库
    let (status, _) = send(&app, Method::GET, "/api/ontologies/onto_order", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn execute_batch_over_http_reports_per_item_results() {
    let app = app();
    let (rec, rec2) = setup(&app).await;
    let rec_uri = format!("/api/ontologies/onto_order/records/{rec}");
    let rec2_uri = format!("/api/ontologies/onto_order/records/{rec2}");

    // 关闭 SO-2，让批量里有一条被前置条件拦下
    let (status, body) = send(
        &app,
        Method::PATCH,
        &rec2_uri,
        Some(json!({"patch": {"status": "closed"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let body = json!({
        "actor": "alice",
        "items": [
            {"record_id": rec, "params": {"new_date": "2027-01-20", "reason": "批量改期"}, "request_key": "HB1"},
            {"record_id": rec2, "params": {"new_date": "2027-01-21", "reason": "批量改期"}, "request_key": "HB2"},
            {"record_id": "missing", "params": {"new_date": "2027-01-22", "reason": "批量改期"}, "request_key": "HB3"}
        ]
    });
    let (status, result) = send(&app, Method::POST, BATCH_CHANGE, Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["total"], 3);
    assert_eq!(result["succeeded"], 1);
    assert_eq!(result["failed"], 2);
    assert_eq!(result["awaiting_approval"], 0);
    assert_eq!(result["idempotent"], 0);
    let results = result["results"].as_array().unwrap();
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[0]["status"], 201);
    assert_eq!(results[0]["outcome"]["outcome"], "done");
    assert_eq!(results[0]["outcome"]["receipt"]["status"], "succeeded");
    assert_eq!(results[1]["ok"], false);
    assert_eq!(results[1]["status"], 422);
    assert_eq!(results[1]["error"]["code"], "PRECONDITION_FAILED");
    assert_eq!(results[2]["status"], 404);
    assert_eq!(results[2]["error"]["code"], "RECORD_NOT_FOUND");

    let (_, so1) = send(&app, Method::GET, &rec_uri, None).await;
    assert_eq!(so1["data"]["promised_date"], "2027-01-20");
    let (_, so2) = send(&app, Method::GET, &rec2_uri, None).await;
    assert_eq!(so2["data"]["promised_date"], "2027-01-10");

    // 重放同一批：第一条幂等 200 不再写，后两条仍失败
    let (status, replay) = send(&app, Method::POST, BATCH_CHANGE, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["succeeded"], 1);
    assert_eq!(replay["failed"], 2);
    assert_eq!(replay["idempotent"], 1);
    assert_eq!(replay["results"][0]["status"], 200);
    assert_eq!(replay["results"][0]["outcome"]["idempotent"], true);

    // 信封级错误：批量内请求编号重复 → 整批 400 且一条都不写
    let dup = json!({"actor": "alice", "items": [
        {"record_id": rec, "params": {"new_date": "2027-02-01", "reason": "dupe"}, "request_key": "D0"},
        {"record_id": rec, "params": {"new_date": "2027-02-02", "reason": "dupe"}, "request_key": "D0"}
    ]});
    let (status, err) = send(&app, Method::POST, BATCH_CHANGE, Some(dup)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "DUPLICATE_REQUEST_KEY");
    let (_, still) = send(&app, Method::GET, &rec_uri, None).await;
    assert_eq!(still["data"]["promised_date"], "2027-01-20");

    // 空 items → 400
    let (status, err) = send(
        &app,
        Method::POST,
        BATCH_CHANGE,
        Some(json!({"actor": "alice", "items": []})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "BATCH_EMPTY");

    // 智能体调需人工确认的动作 → 整批 428，无写入
    let agent = json!({"actor": "agent-1", "as_agent": true, "items": [
        {"record_id": rec, "params": {"new_date": "2027-02-05", "reason": "agent"}, "request_key": "A0"}
    ]});
    let (status, err) = send(&app, Method::POST, BATCH_CHANGE, Some(agent)).await;
    assert_eq!(status, StatusCode::from_u16(428).unwrap());
    assert_eq!(err["error"]["code"], "ACTION_CONFIRMATION_REQUIRED");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("不要换用其他工具绕过")
    );

    // 再建一张 open 订单，用于同一批里同时覆盖 202 待审批与 201 直接执行
    let (status, created) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(json!({"object_type": "order", "data": {"name": "SO-3", "status": "open", "promised_date": "2027-01-10"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let rec3 = created["id"].as_str().unwrap().to_string();
    let batch_ext = json!({"actor": "alice", "items": [
        {"record_id": rec, "params": {"new_date": "2027-03-01", "reason": "大批量"}, "request_key": "HE1"},
        {"record_id": rec3, "params": {"new_date": "2027-01-21", "reason": "小改"}, "request_key": "HE2"}
    ]});
    let (status, ext) = send(&app, Method::POST, BATCH_EXTEND, Some(batch_ext)).await;
    assert_eq!(status, StatusCode::OK, "{ext}");
    assert_eq!(ext["awaiting_approval"], 1);
    assert_eq!(ext["succeeded"], 1);
    assert_eq!(ext["failed"], 0);
    assert_eq!(ext["results"][0]["status"], 202);
    assert_eq!(ext["results"][0]["outcome"]["outcome"], "awaiting_approval");
    assert_eq!(ext["results"][1]["status"], 201);
    assert_eq!(ext["results"][1]["outcome"]["outcome"], "done");

    // 待审批的那条锁住记录：PATCH 409；审批通过后按快照写回
    let approval_id = ext["results"][0]["outcome"]["approval"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (status, locked) = send(
        &app,
        Method::PATCH,
        &rec_uri,
        Some(json!({"patch": {"note": "先改备注"}})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(locked["error"]["code"], "RECORD_LOCKED");
    let (status, approved) = send(
        &app,
        Method::POST,
        &format!("/api/ontologies/onto_order/approvals/{approval_id}/approve"),
        Some(json!({"approver": "delivery_head", "note": "同意"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (_, so1b) = send(&app, Method::GET, &rec_uri, None).await;
    assert_eq!(so1b["data"]["promised_date"], "2027-03-01");
    assert_eq!(so1b["data"]["requested_date"], "2027-03-01");
    assert_eq!(so1b["data"]["change_reason"], "大批量");
}
