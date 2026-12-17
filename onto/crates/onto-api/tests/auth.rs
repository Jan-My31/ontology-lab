//! 认证接口测试：组织 / 角色 / 成员 / 权限判定（内存 SQLite，独立认证库）。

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

async fn send_raw(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<&str>,
    content_type: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(text) => {
            if content_type {
                builder = builder.header("content-type", "application/json");
            }
            Body::from(text.to_string())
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

async fn send(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    match body {
        Some(v) => {
            let text = v.to_string();
            send_raw(app, method, uri, Some(&text), true).await
        }
        None => send_raw(app, method, uri, None, false).await,
    }
}

#[track_caller]
fn assert_error(resp: (StatusCode, Value), status: StatusCode, code: &str) {
    let (actual, body) = resp;
    assert_eq!(actual, status, "body: {body}");
    let err = body
        .get("error")
        .unwrap_or_else(|| panic!("缺少 error 外壳: {body}"));
    assert_eq!(err["code"], code, "body: {body}");
    assert!(err["message"].is_string(), "缺少 message: {body}");
}

async fn create_org(app: &Router, name: &str) -> Value {
    let (status, body) = send(
        app,
        Method::POST,
        "/api/auth/organizations",
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    body
}

async fn create_role(app: &Router, oid: &str, name: &str, permissions: &[&str]) -> Value {
    let (status, body) = send(
        app,
        Method::POST,
        &format!("/api/auth/organizations/{oid}/roles"),
        Some(json!({"name": name, "permissions": permissions})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {body}");
    body
}

async fn bind_member(app: &Router, oid: &str, actor: &str, roles: &[&str]) -> (StatusCode, Value) {
    send(
        app,
        Method::PUT,
        &format!("/api/auth/organizations/{oid}/members/{actor}"),
        Some(json!({"roles": roles})),
    )
    .await
}

async fn check_resp(
    app: &Router,
    actor: &str,
    permission: &str,
    organization_id: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({"actor": actor, "permission": permission});
    if let Some(oid) = organization_id {
        body["organization_id"] = json!(oid);
    }
    send(app, Method::POST, "/api/auth/check", Some(body)).await
}

// ---------- 1. 组织 ----------

#[tokio::test]
async fn orgs_crud_and_errors() {
    let app = app();

    // 自动生成 org_ id
    let org = create_org(&app, "Acme").await;
    let oid = org["id"].as_str().unwrap().to_string();
    assert!(oid.starts_with("org_"), "id: {oid}");
    assert_eq!(org["name"], "Acme");
    assert_eq!(org["description"], "");
    assert!(org["created_at"].is_string() && org["updated_at"].is_string());

    // 指定 id
    let (status, custom) = send(
        &app,
        Method::POST,
        "/api/auth/organizations",
        Some(json!({"id": "org_custom", "name": "Custom", "description": "自定义"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {custom}");
    assert_eq!(custom["id"], "org_custom");
    assert_eq!(custom["description"], "自定义");

    // 重复 id 409
    assert_error(
        send(
            &app,
            Method::POST,
            "/api/auth/organizations",
            Some(json!({"id": "org_custom", "name": "Dup"})),
        )
        .await,
        StatusCode::CONFLICT,
        "ORG_EXISTS",
    );

    // 非法名字 400
    assert_error(
        send(
            &app,
            Method::POST,
            "/api/auth/organizations",
            Some(json!({"name": "   "})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "INVALID_ORG_NAME",
    );

    // 列表
    let (status, list) = send(&app, Method::GET, "/api/auth/organizations", None).await;
    assert_eq!(status, StatusCode::OK, "body: {list}");
    assert_eq!(list["count"], 2);
    let orgs = list["organizations"].as_array().unwrap();
    assert_eq!(orgs.len(), 2);
    assert!(orgs.iter().any(|o| o["id"] == oid.as_str()));
    assert!(orgs.iter().any(|o| o["id"] == "org_custom"));

    // 单个
    let (status, one) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {one}");
    assert_eq!(one["id"], oid.as_str());
    assert_eq!(one["name"], "Acme");

    // 局部更新：只改 description，name 不变
    let (status, patched) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid}"),
        Some(json!({"description": "更新后的描述"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {patched}");
    assert_eq!(patched["name"], "Acme");
    assert_eq!(patched["description"], "更新后的描述");

    // 再改 name
    let (status, patched) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid}"),
        Some(json!({"name": "Acme2"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {patched}");
    assert_eq!(patched["name"], "Acme2");
    assert_eq!(patched["description"], "更新后的描述");

    // 删除 204 空体
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);

    // 删除后再取 404
    assert_error(
        send(
            &app,
            Method::GET,
            &format!("/api/auth/organizations/{oid}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
        "ORG_NOT_FOUND",
    );
}

// ---------- 2. 角色 ----------

#[tokio::test]
async fn roles_crud_and_errors() {
    let app = app();
    let org = create_org(&app, "Acme").await;
    let oid = org["id"].as_str().unwrap();

    // 建角色：id 自动生成，权限去重保序
    let (status, role) = send(
        &app,
        Method::POST,
        &format!("/api/auth/organizations/{oid}/roles"),
        Some(json!({
            "name": "operator",
            "label": "值班",
            "description": "只读排班",
            "permissions": ["shift:read", "shift:read", "shift:*", "report:export:*"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {role}");
    let rid = role["id"].as_str().unwrap().to_string();
    assert!(rid.starts_with("role_"), "id: {rid}");
    assert_eq!(role["organization_id"], oid);
    assert_eq!(role["name"], "operator");
    assert_eq!(role["label"], "值班");
    assert_eq!(
        role["permissions"],
        json!(["shift:read", "shift:*", "report:export:*"])
    );

    // 非法权限 400
    assert_error(
        send(
            &app,
            Method::POST,
            &format!("/api/auth/organizations/{oid}/roles"),
            Some(json!({"name": "bad", "permissions": ["notaperm"]})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "INVALID_PERMISSION",
    );
    // 非法权限段 400
    assert_error(
        send(
            &app,
            Method::POST,
            &format!("/api/auth/organizations/{oid}/roles"),
            Some(json!({"name": "bad2", "permissions": ["shift:Read"]})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "INVALID_PERMISSION",
    );

    // 同组织重名 409
    assert_error(
        send(
            &app,
            Method::POST,
            &format!("/api/auth/organizations/{oid}/roles"),
            Some(json!({"name": "operator", "permissions": ["shift:read"]})),
        )
        .await,
        StatusCode::CONFLICT,
        "ROLE_NAME_EXISTS",
    );

    // 列表
    let (status, list) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/roles"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {list}");
    assert_eq!(list["count"], 1);
    assert_eq!(list["roles"].as_array().unwrap().len(), 1);
    assert_eq!(list["roles"][0]["id"], rid.as_str());

    // 单个
    let (status, one) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/roles/{rid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {one}");
    assert_eq!(one["id"], rid.as_str());
    assert_eq!(one["label"], "值班");

    // PATCH 改 permissions / label，name 不变
    let (status, patched) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid}/roles/{rid}"),
        Some(json!({"label": "值班员", "permissions": ["invoice:read"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {patched}");
    assert_eq!(patched["name"], "operator");
    assert_eq!(patched["label"], "值班员");
    assert_eq!(patched["permissions"], json!(["invoice:read"]));

    // PATCH 非法权限 400 且不落库
    assert_error(
        send(
            &app,
            Method::PATCH,
            &format!("/api/auth/organizations/{oid}/roles/{rid}"),
            Some(json!({"permissions": ["nope"]})),
        )
        .await,
        StatusCode::BAD_REQUEST,
        "INVALID_PERMISSION",
    );
    let (_, still) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/roles/{rid}"),
        None,
    )
    .await;
    assert_eq!(still["permissions"], json!(["invoice:read"]));

    // DELETE 204
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid}/roles/{rid}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);

    // 删除后 GET 404
    assert_error(
        send(
            &app,
            Method::GET,
            &format!("/api/auth/organizations/{oid}/roles/{rid}"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
        "ROLE_NOT_FOUND",
    );

    // 删除后列表为空
    let (_, list) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/roles"),
        None,
    )
    .await;
    assert_eq!(list["count"], 0);
}

// ---------- 3. 成员 ----------

#[tokio::test]
async fn members_crud_and_errors() {
    let app = app();
    let org = create_org(&app, "Acme").await;
    let oid = org["id"].as_str().unwrap();
    let role = create_role(&app, oid, "reader", &["shift:read"]).await;
    let rid = role["id"].as_str().unwrap();

    // 绑定成员 PUT 200
    let (status, member) = bind_member(&app, oid, "alice", &[rid]).await;
    assert_eq!(status, StatusCode::OK, "body: {member}");
    assert_eq!(member["organization_id"], oid);
    assert_eq!(member["actor"], "alice");
    assert_eq!(member["roles"], json!([rid]));
    assert!(member["created_at"].is_string() && member["updated_at"].is_string());

    // 非法 actor（含空格）400
    assert_error(
        bind_member(&app, oid, "bad%20actor", &[rid]).await,
        StatusCode::BAD_REQUEST,
        "INVALID_ACTOR",
    );

    // 未知角色 400
    assert_error(
        bind_member(&app, oid, "bob", &["role_missing"]).await,
        StatusCode::BAD_REQUEST,
        "ROLE_NOT_IN_ORG",
    );

    // 其它组织的角色也不能绑 400
    let other = create_org(&app, "Other").await;
    let other_oid = other["id"].as_str().unwrap();
    let other_role = create_role(&app, other_oid, "other", &["shift:read"]).await;
    let other_rid = other_role["id"].as_str().unwrap();
    assert_error(
        bind_member(&app, oid, "bob", &[other_rid]).await,
        StatusCode::BAD_REQUEST,
        "ROLE_NOT_IN_ORG",
    );

    // 替换绑定（roles 数组整体替换）
    let (status, replaced) = bind_member(&app, oid, "alice", &[rid]).await;
    assert_eq!(status, StatusCode::OK, "body: {replaced}");
    assert_eq!(replaced["roles"], json!([rid]));

    // GET 单个成员
    let (status, one) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/members/alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {one}");
    assert_eq!(one["actor"], "alice");
    assert_eq!(one["roles"], json!([rid]));

    // GET 成员列表
    let (status, list) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/members"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {list}");
    assert_eq!(list["count"], 1);
    assert_eq!(list["members"].as_array().unwrap().len(), 1);
    assert_eq!(list["members"][0]["actor"], "alice");

    // 未绑定成员 GET 404
    assert_error(
        send(
            &app,
            Method::GET,
            &format!("/api/auth/organizations/{oid}/members/ghost"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
        "MEMBER_NOT_FOUND",
    );

    // 空 roles 绑定也合法（成员存在但无角色）
    let (status, empty) = bind_member(&app, oid, "carol", &[]).await;
    assert_eq!(status, StatusCode::OK, "body: {empty}");
    assert_eq!(empty["roles"], json!([]));

    // DELETE 204 空体
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid}/members/alice"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(body, Value::Null);

    // 删除后 GET 404
    assert_error(
        send(
            &app,
            Method::GET,
            &format!("/api/auth/organizations/{oid}/members/alice"),
            None,
        )
        .await,
        StatusCode::NOT_FOUND,
        "MEMBER_NOT_FOUND",
    );
}

// ---------- 4. 权限判定 ----------

#[tokio::test]
async fn check_permission_matching() {
    let app = app();
    let org = create_org(&app, "Acme").await;
    let oid = org["id"].as_str().unwrap();
    let role = create_role(
        &app,
        oid,
        "operator",
        &["shift:read", "shift:*", "report:export:*"],
    )
    .await;
    let rid = role["id"].as_str().unwrap();
    let (status, _) = bind_member(&app, oid, "alice", &[rid]).await;
    assert_eq!(status, StatusCode::OK);

    // shift:read 命中
    let (status, res) = check_resp(&app, "alice", "shift:read", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    assert_eq!(res["actor"], "alice");
    assert_eq!(res["permission"], "shift:read");
    assert_eq!(res["organization_id"], oid);
    assert_eq!(res["matched_roles"].as_array().unwrap().len(), 1);
    assert_eq!(res["matched_roles"][0], rid);

    // shift:delete 由 shift:* 覆盖
    let (status, res) = check_resp(&app, "alice", "shift:delete", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    assert_eq!(res["matched_roles"], json!([rid]));

    // report:export:pdf 由 report:export:* 覆盖
    let (status, res) = check_resp(&app, "alice", "report:export:pdf", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    assert_eq!(res["matched_roles"], json!([rid]));

    // report:export 段数少于模式，不匹配
    let (status, res) = check_resp(&app, "alice", "report:export", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);
    assert!(res["matched_roles"].as_array().unwrap().is_empty());

    // invoice:read 未授权；未指定 organization_id 时序列化跳过该字段
    let (status, res) = check_resp(&app, "alice", "invoice:read", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);
    assert!(res.get("organization_id").is_none(), "body: {res}");

    // 指定 organization_id 时即使 denied 也回显该组织 id
    let (status, res) = check_resp(&app, "alice", "invoice:read", Some(oid)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);
    assert_eq!(res["organization_id"], oid);

    // 指定不存在的组织 404
    assert_error(
        check_resp(&app, "alice", "shift:read", Some("org_missing")).await,
        StatusCode::NOT_FOUND,
        "ORG_NOT_FOUND",
    );

    // 非法权限字符串 400
    assert_error(
        check_resp(&app, "alice", "notaperm", None).await,
        StatusCode::BAD_REQUEST,
        "INVALID_PERMISSION",
    );

    // 多角色命中时 matched_roles 列出所有授予角色
    let role2 = create_role(&app, oid, "auditor", &["shift:*"]).await;
    let rid2 = role2["id"].as_str().unwrap();
    let (status, _) = bind_member(&app, oid, "multi", &[rid, rid2]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, res) = check_resp(&app, "multi", "shift:read", None).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    let matched: Vec<&str> = res["matched_roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(matched.contains(&rid));
    assert!(matched.contains(&rid2));
}

// ---------- 5. 组织隔离与撤销 ----------

#[tokio::test]
async fn check_org_isolation_and_revocation() {
    let app = app();
    let org_a = create_org(&app, "A").await;
    let oid_a = org_a["id"].as_str().unwrap();
    let org_b = create_org(&app, "B").await;
    let oid_b = org_b["id"].as_str().unwrap();

    let role_a = create_role(&app, oid_a, "reader", &["shift:read"]).await;
    let rid_a = role_a["id"].as_str().unwrap();
    let (status, _) = bind_member(&app, oid_a, "alice", &[rid_a]).await;
    assert_eq!(status, StatusCode::OK);

    // 不在 B 组织的 alice 在 B 内被拒绝（指定组织判定）
    let (status, res) = check_resp(&app, "alice", "shift:read", Some(oid_b)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);
    assert_eq!(res["organization_id"], oid_b);

    // A 的绑定生效
    let (status, res) = check_resp(&app, "alice", "shift:read", Some(oid_a)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    assert_eq!(res["organization_id"], oid_a);

    // B 的独立绑定不泄漏到 A
    let role_b = create_role(&app, oid_b, "billing", &["invoice:read"]).await;
    let rid_b = role_b["id"].as_str().unwrap();
    let (status, _) = bind_member(&app, oid_b, "bob", &[rid_b]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, res) = check_resp(&app, "bob", "invoice:read", Some(oid_b)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    assert_eq!(res["organization_id"], oid_b);
    let (status, res) = check_resp(&app, "bob", "invoice:read", Some(oid_a)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);

    // 删除角色后对应权限立即失效
    let role_tmp = create_role(&app, oid_a, "temp", &["report:read"]).await;
    let rid_tmp = role_tmp["id"].as_str().unwrap();
    let (status, _) = bind_member(&app, oid_a, "carol", &[rid_tmp]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, res) = check_resp(&app, "carol", "report:read", Some(oid_a)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], true);
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid_a}/roles/{rid_tmp}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body}");
    let (status, res) = check_resp(&app, "carol", "report:read", Some(oid_a)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);

    // 移除成员后判定被拒绝
    let (status, _) = bind_member(&app, oid_a, "dave", &[rid_a]).await;
    assert_eq!(status, StatusCode::OK);
    let (_, res) = check_resp(&app, "dave", "shift:read", Some(oid_a)).await;
    assert_eq!(res["allowed"], true);
    let (status, body) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid_a}/members/dave"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {body}");
    let (status, res) = check_resp(&app, "dave", "shift:read", Some(oid_a)).await;
    assert_eq!(status, StatusCode::OK, "body: {res}");
    assert_eq!(res["allowed"], false);

    // 更新角色权限后判定随新权限变化
    let (status, body) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid_a}/roles/{rid_a}"),
        Some(json!({"permissions": ["invoice:read"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (_, res) = check_resp(&app, "alice", "shift:read", Some(oid_a)).await;
    assert_eq!(res["allowed"], false);
    let (_, res) = check_resp(&app, "alice", "invoice:read", Some(oid_a)).await;
    assert_eq!(res["allowed"], true);
}

// ---------- 6. 通用错误外壳与路由 ----------

#[tokio::test]
async fn generic_errors_and_envelope() {
    let app = app();

    // 非法 JSON 400 INVALID_JSON
    assert_error(
        send_raw(
            &app,
            Method::POST,
            "/api/auth/organizations",
            Some("{not json"),
            true,
        )
        .await,
        StatusCode::BAD_REQUEST,
        "INVALID_JSON",
    );

    // check 缺字段也是 INVALID_JSON
    assert_error(
        send_raw(&app, Method::POST, "/api/auth/check", Some("{}"), true).await,
        StatusCode::BAD_REQUEST,
        "INVALID_JSON",
    );

    // 未知路径 404 ROUTE_NOT_FOUND，错误外壳形状 {"error":{"code","message"}}
    let (status, body) = send(&app, Method::GET, "/api/auth/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    let err = body["error"].as_object().expect("缺少 error 对象");
    assert_eq!(err["code"], "ROUTE_NOT_FOUND");
    assert!(err["message"].is_string());
    assert!(body.get("error").is_some());

    // 既有业务错误同样带 error.code/message
    let (status, body) = send(
        &app,
        Method::GET,
        "/api/auth/organizations/org_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body: {body}");
    assert_eq!(body["error"]["code"], "ORG_NOT_FOUND");
    assert!(body["error"]["message"].is_string());
}
