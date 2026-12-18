//! 账号、登录会话、强制鉴权与多级会签 HTTP 层测试（内存 SQLite + 内存账本 + 内存认证库）。
//!
//! 覆盖：建号/登录/登出/`/me`/审计、`require_auth` 下的引导与守卫、业务写接口冒名校验、
//! 审批身份推导、多级会签 202/200 语义与审计过滤。

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use onto_api::{ApiOptions, router_with_options};
use onto_auth::AuthStore;
use onto_exec::Executor;
use onto_exec::ledger::Ledger;
use onto_store::sql::{SqlStore, Sqlite};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

fn app(require_auth: bool) -> Router {
    let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
    let exec = Executor::new(Ledger::open(":memory:").unwrap());
    let auth = AuthStore::open(":memory:").unwrap();
    router_with_options(
        Arc::new(Mutex::new(store)),
        Arc::new(Mutex::new(exec)),
        Arc::new(Mutex::new(auth)),
        ApiOptions {
            require_auth,
            session_ttl_seconds: 3600,
            ..ApiOptions::default()
        },
    )
}

type Resp = (StatusCode, Value, Option<String>);

async fn request(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<&str>,
    headers: &[(&str, &str)],
) -> Resp {
    let mut builder = Request::builder().method(method).uri(uri);
    for &(name, value) in headers {
        builder = builder.header(name, value);
    }
    let body = match body {
        Some(text) => {
            builder = builder.header("content-type", "application/json");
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
    let set_cookie = response
        .headers()
        .get("set-cookie")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value, set_cookie)
}

/// 以 `Authorization: Bearer <token>` 发请求；`token` 为 `None` 时不带认证头。
async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> Resp {
    let auth_value;
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(token) = token {
        auth_value = format!("Bearer {token}");
        headers.push(("authorization", auth_value.as_str()));
    }
    match body {
        Some(v) => {
            let text = v.to_string();
            request(app, method, uri, Some(&text), &headers).await
        }
        None => request(app, method, uri, None, &headers).await,
    }
}

/// 以 `Cookie: onto_session=<token>` 发请求。
async fn send_cookie(
    app: &Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
    token: &str,
) -> Resp {
    let cookie = format!("onto_session={token}");
    match body {
        Some(v) => {
            let text = v.to_string();
            request(
                app,
                method,
                uri,
                Some(&text),
                &[("cookie", cookie.as_str())],
            )
            .await
        }
        None => request(app, method, uri, None, &[("cookie", cookie.as_str())]).await,
    }
}

/// 带原始请求体（用于非法 JSON 测试），默认 `content-type: application/json`。
async fn send_raw(app: &Router, method: Method, uri: &str, raw: &str) -> Resp {
    request(app, method, uri, Some(raw), &[]).await
}

#[track_caller]
fn assert_error(resp: &Resp, status: StatusCode, code: &str) {
    let (actual, body, _) = resp;
    assert_eq!(*actual, status, "body: {body}");
    let err = body
        .get("error")
        .unwrap_or_else(|| panic!("缺少 error 外壳: {body}"));
    assert_eq!(err["code"], code, "body: {body}");
    assert!(err["message"].is_string(), "缺少 message: {body}");
}

async fn create_user(
    app: &Router,
    email: &str,
    actor: &str,
    password: &str,
    token: Option<&str>,
) -> Resp {
    send(
        app,
        Method::POST,
        "/api/auth/users",
        Some(json!({"email": email, "actor": actor, "password": password})),
        token,
    )
    .await
}

async fn login(app: &Router, email: &str, password: &str) -> Resp {
    send(
        app,
        Method::POST,
        "/api/auth/login",
        Some(json!({"email": email, "password": password})),
        None,
    )
    .await
}

async fn login_token(app: &Router, email: &str, password: &str) -> String {
    let (status, body, _) = login(app, email, password).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body["token"].as_str().unwrap().to_string()
}

/// 最小本体：订单（name 必填唯一、promised_date 日期）+ 三个动作（直接执行 / 单级审批 / 两级会签）。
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
                {"name": "promised_date", "data_type": "date"}
            ]
        }],
        "relation_types": [{
            "id": "depends_on",
            "name": "depends_on",
            "source": "order",
            "target": "order",
            "cardinality": "many_to_one"
        }],
        "actions": [
            {
                "id": "change_date",
                "name": "changeDate",
                "label": "改交付日期",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "params.new_date"}]
            },
            {
                "id": "change_request",
                "name": "changeRequest",
                "label": "申请改期（需审批）",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "params.new_date"}],
                "approval": {"when": "true", "approvers": ["head"]}
            },
            {
                "id": "staged_change",
                "name": "stagedChange",
                "label": "多级会签改期",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "params.new_date"}],
                "approval": {
                    "when": "true",
                    "stages": [
                        {"name": "组长", "approvers": ["lead"]},
                        {"name": "交付负责人", "approvers": ["head"]}
                    ]
                }
            }
        ]
    })
}

fn record_body(name: &str, date: &str) -> Value {
    json!({"object_type": "order", "data": {"name": name, "promised_date": date}})
}

// ---------- 1. 用户与登录全流程 ----------

#[tokio::test]
async fn user_login_flow_cookie_and_audit() {
    let app = app(false);

    // 非法邮箱 / 短密码 400；建号 201，邮箱归一为小写，name 缺省回退 actor
    let resp = create_user(&app, "not-an-email", "admin", "password123", None).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_EMAIL");
    let resp = create_user(&app, "admin@example.com", "admin", "short", None).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_PASSWORD");

    let (status, created, _) =
        create_user(&app, "Admin@Example.com", "admin", "password123", None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {created}");
    assert_eq!(created["email"], "admin@example.com");
    assert_eq!(created["name"], "admin");
    assert_eq!(created["actor"], "admin");
    assert!(created["id"].as_str().unwrap().starts_with("usr_"));
    assert!(created.get("password_hash").is_none());
    assert!(created.get("password").is_none());
    assert!(!created.to_string().contains("password_hash"));

    // 重复邮箱 / 重复 actor 409
    let resp = create_user(&app, "admin@example.com", "other", "password123", None).await;
    assert_error(&resp, StatusCode::CONFLICT, "EMAIL_EXISTS");
    let resp = create_user(&app, "other@example.com", "admin", "password123", None).await;
    assert_error(&resp, StatusCode::CONFLICT, "ACTOR_TAKEN");

    // 错密码 / 未知邮箱 401
    let resp = login(&app, "admin@example.com", "wrong-password").await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
    let resp = login(&app, "ghost@example.com", "password123").await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");

    // 正确登录 200：令牌 64 位 hex，session.id 以 ses_ 开头，Set-Cookie 带 HttpOnly/SameSite=Lax
    let resp = login(&app, "admin@example.com", "password123").await;
    let (status, login_body, cookie) = &resp;
    assert_eq!(*status, StatusCode::OK, "body: {login_body}");
    let token = login_body["token"].as_str().unwrap().to_string();
    assert_eq!(token.len(), 64, "token: {token}");
    assert!(
        token.chars().all(|c| c.is_ascii_hexdigit()),
        "token: {token}"
    );
    let session_id = login_body["session"]["id"].as_str().unwrap();
    assert!(session_id.starts_with("ses_"), "session id: {session_id}");
    assert_eq!(login_body["session"]["actor"], "admin");
    assert_eq!(login_body["session"]["user_id"], created["id"]);
    assert_eq!(login_body["user"]["email"], "admin@example.com");
    assert!(login_body.get("password_hash").is_none());
    let set_cookie = cookie.as_deref().expect("登录应下发 Set-Cookie");
    assert!(
        set_cookie.starts_with(&format!("onto_session={token};")),
        "cookie: {set_cookie}"
    );
    assert!(set_cookie.contains("Path=/"), "cookie: {set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "cookie: {set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "cookie: {set_cookie}");
    assert!(set_cookie.contains("Max-Age=3600"), "cookie: {set_cookie}");

    // /me：Bearer 与 Cookie 都能用；无令牌 401 AUTH_REQUIRED
    let (status, me, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {me}");
    assert_eq!(me["user"]["actor"], "admin");
    assert_eq!(me["session"]["id"], session_id);

    let (status, me_cookie, _) = send_cookie(&app, Method::GET, "/api/auth/me", None, &token).await;
    assert_eq!(status, StatusCode::OK, "body: {me_cookie}");
    assert_eq!(me_cookie["user"]["actor"], "admin");

    let resp = send(&app, Method::GET, "/api/auth/me", None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // Bearer 前缀大小写不敏感；Cookie 可夹在其它 Cookie 中间
    let lower = format!("bearer {token}");
    let (status, _, _) = request(
        &app,
        Method::GET,
        "/api/auth/me",
        None,
        &[("authorization", lower.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mixed_cookie = format!("foo=bar; onto_session={token}; baz=1");
    let (status, _, _) = request(
        &app,
        Method::GET,
        "/api/auth/me",
        None,
        &[("cookie", mixed_cookie.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 用户列表带令牌 200，响应不含密码材料
    let (status, users, _) = send(&app, Method::GET, "/api/auth/users", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {users}");
    assert_eq!(users["count"], 1);
    assert_eq!(users["users"][0]["actor"], "admin");
    assert!(users["users"][0].get("password").is_none());
    assert!(!users.to_string().contains("password_hash"));

    // 登出 204 + 清 Cookie；幂等；之后 /me 401 SESSION_REVOKED
    let (status, logout_body, clear_cookie) =
        send(&app, Method::POST, "/api/auth/logout", None, Some(&token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "body: {logout_body}");
    assert_eq!(logout_body, Value::Null);
    let clear = clear_cookie.as_deref().expect("登出应下发 Set-Cookie");
    assert!(clear.starts_with("onto_session=;"), "cookie: {clear}");
    assert!(clear.contains("Max-Age=0"), "cookie: {clear}");
    assert!(clear.contains("HttpOnly"), "cookie: {clear}");

    let (status, _, _) = send(&app, Method::POST, "/api/auth/logout", None, Some(&token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");

    // 审计：登录成功/失败、建号、登出都留痕
    let (status, audit, _) = send(&app, Method::GET, "/api/auth/audit?limit=100", None, None).await;
    assert_eq!(status, StatusCode::OK, "body: {audit}");
    let entries = audit["audit"].as_array().unwrap();
    assert_eq!(audit["count"], entries.len());
    let has = |action: &str, outcome: Option<&str>| {
        entries
            .iter()
            .any(|e| e["action"] == action && outcome.is_none_or(|o| e["outcome"] == o))
    };
    assert!(has("auth.login", Some("failed")), "audit: {audit}");
    assert!(has("auth.login", Some("ok")), "audit: {audit}");
    assert!(has("auth.user.create", Some("ok")), "audit: {audit}");
    assert!(has("auth.logout", Some("ok")), "audit: {audit}");
}

// ---------- 2. 强制鉴权下的引导与认证管理 ----------

#[tokio::test]
async fn enforced_auth_bootstrap_and_admin_endpoints() {
    let app = app(true);

    // 无用户时：无令牌允许引导建首个账号
    let resp = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(resp.0, StatusCode::CREATED, "body: {}", resp.1);

    // 已有用户后：无令牌再建号 401
    let resp = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // 无令牌读用户列表、读写组织都 401
    let resp = send(&app, Method::GET, "/api/auth/users", None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let resp = send(&app, Method::GET, "/api/auth/organizations", None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/organizations",
        Some(json!({"name": "Acme"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    let token = login_token(&app, "admin@example.com", "password123").await;

    // 带 token 再建用户 201
    let (status, bob, _) =
        create_user(&app, "bob@example.com", "bob", "password123", Some(&token)).await;
    assert_eq!(status, StatusCode::CREATED, "body: {bob}");
    assert_eq!(bob["actor"], "bob");

    let (status, users, _) = send(&app, Method::GET, "/api/auth/users", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK, "body: {users}");
    assert_eq!(users["count"], 2);

    // 带 token 建组织 / 角色 / 绑定成员
    let (status, org, _) = send(
        &app,
        Method::POST,
        "/api/auth/organizations",
        Some(json!({"name": "Acme"})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {org}");
    let oid = org["id"].as_str().unwrap().to_string();

    let (status, role, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/organizations/{oid}/roles"),
        Some(json!({"name": "operator", "permissions": ["shift:read"]})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {role}");
    let rid = role["id"].as_str().unwrap().to_string();

    let (status, member, _) = send(
        &app,
        Method::PUT,
        &format!("/api/auth/organizations/{oid}/members/alice"),
        Some(json!({"roles": [rid]})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {member}");
    assert_eq!(member["actor"], "alice");

    // 无令牌读单个组织/成员 401；带 token 200
    let resp = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}"),
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let resp = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/members"),
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, orgs, _) = send(
        &app,
        Method::GET,
        "/api/auth/organizations",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {orgs}");
    assert_eq!(orgs["count"], 1);

    // /api/auth/check 无令牌仍 200
    let (status, check, _) = send(
        &app,
        Method::POST,
        "/api/auth/check",
        Some(json!({"actor": "alice", "permission": "shift:read"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {check}");
    assert_eq!(check["allowed"], true);

    // 审计含建号/建组织/建角色/绑定成员；无令牌查审计 401
    let (status, audit, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?limit=100",
        None,
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {audit}");
    let actions: Vec<&str> = audit["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    for expected in [
        "auth.user.create",
        "auth.org.create",
        "auth.role.create",
        "auth.member.set",
    ] {
        assert!(actions.contains(&expected), "缺少 {expected}: {audit}");
    }
    let resp = send(&app, Method::GET, "/api/auth/audit", None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
}

// ---------- 3. 强制鉴权下的业务写接口 ----------

#[tokio::test]
async fn enforced_auth_business_writes_and_impersonation() {
    let app = app(true);
    let resp = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(resp.0, StatusCode::CREATED, "body: {}", resp.1);
    let token = login_token(&app, "admin@example.com", "password123").await;

    // PUT 本体：无令牌 401，带 token 200
    let resp = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, saved, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {saved}");

    // 建记录：无令牌 401，带 token 201
    let resp = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-1", "2027-01-10")),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, rec, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-1", "2027-01-10")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");
    let rec_id = rec["id"].as_str().unwrap().to_string();
    let (status, rec2, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-2", "2027-01-10")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec2}");
    let rec2_id = rec2["id"].as_str().unwrap().to_string();
    let (status, rec3, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-3", "2027-01-10")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec3}");
    let rec3_id = rec3["id"].as_str().unwrap().to_string();

    // 单条执行
    let exec_uri = "/api/ontologies/onto_order/actions/change_date/execute";
    let exec_body = |actor: &str, key: &str| {
        json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-01-20"},
            "request_key": key,
            "actor": actor
        })
    };
    let resp = send(
        &app,
        Method::POST,
        exec_uri,
        Some(exec_body("admin", "A0")),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // 带 token 但冒名 mallory → 403 ACTOR_MISMATCH
    let resp = send(
        &app,
        Method::POST,
        exec_uri,
        Some(exec_body("mallory", "A1")),
        Some(&token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ACTOR_MISMATCH");
    assert!(
        resp.1["error"]["message"]
            .as_str()
            .unwrap()
            .contains("不一致"),
        "body: {}",
        resp.1
    );

    // 留空 → 以会话身份 admin 执行
    let (status, out, _) = send(
        &app,
        Method::POST,
        exec_uri,
        Some(exec_body("", "A2")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {out}");
    assert_eq!(out["receipt"]["actor"], "admin");
    assert_eq!(out["receipt"]["status"], "succeeded");

    // 显式等于会话身份也放行
    let (status, out, _) = send(
        &app,
        Method::POST,
        exec_uri,
        Some(exec_body("admin", "A3")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {out}");
    assert_eq!(out["receipt"]["actor"], "admin");

    // 局部更新：无令牌 401，带 token 200
    let rec_uri = format!("/api/ontologies/onto_order/records/{rec_id}");
    let resp = send(
        &app,
        Method::PATCH,
        &rec_uri,
        Some(json!({"patch": {"promised_date": "2027-01-20"}})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, patched, _) = send(
        &app,
        Method::PATCH,
        &rec_uri,
        Some(json!({"patch": {"promised_date": "2027-01-20"}})),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {patched}");
    assert_eq!(patched["data"]["promised_date"], "2027-01-20");

    // 批量执行：无令牌 401、冒名 403、留空 200 且回执 actor=admin
    let batch_uri = "/api/ontologies/onto_order/actions/change_date/execute-batch";
    let batch_body = |actor: &str| {
        json!({
            "actor": actor,
            "items": [{
                "record_id": rec_id,
                "params": {"new_date": "2027-01-21"},
                "request_key": "B1"
            }]
        })
    };
    let resp = send(
        &app,
        Method::POST,
        batch_uri,
        Some(batch_body("admin")),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let resp = send(
        &app,
        Method::POST,
        batch_uri,
        Some(batch_body("mallory")),
        Some(&token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ACTOR_MISMATCH");
    let (status, batch, _) = send(
        &app,
        Method::POST,
        batch_uri,
        Some(batch_body("")),
        Some(&token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {batch}");
    assert_eq!(batch["succeeded"], 1);
    assert_eq!(batch["results"][0]["ok"], true);
    assert_eq!(batch["results"][0]["outcome"]["receipt"]["actor"], "admin");

    // 关系：无令牌 401，带 token 201
    let rel_uri = "/api/ontologies/onto_order/relations";
    let rel_body = json!({
        "relation_type": "depends_on",
        "source_id": rec_id,
        "target_id": rec2_id
    });
    let resp = send(&app, Method::POST, rel_uri, Some(rel_body.clone()), None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, rel, _) = send(&app, Method::POST, rel_uri, Some(rel_body), Some(&token)).await;
    assert_eq!(status, StatusCode::CREATED, "body: {rel}");

    // 补偿：无令牌 401
    let resp = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/receipts/A2/compensate",
        Some(json!({"reason": "无令牌"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // 删除：无令牌 401，带 token 204
    let rec3_uri = format!("/api/ontologies/onto_order/records/{rec3_id}");
    let resp = send(&app, Method::DELETE, &rec3_uri, None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let (status, _, _) = send(&app, Method::DELETE, &rec3_uri, None, Some(&token)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

// ---------- 4. 强制鉴权下的审批接口 ----------

#[tokio::test]
async fn enforced_auth_approval_flow() {
    let app = app(true);
    let resp = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(resp.0, StatusCode::CREATED, "body: {}", resp.1);
    let admin = login_token(&app, "admin@example.com", "password123").await;

    let (status, saved, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {saved}");
    let (status, rec, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-1", "2027-01-10")),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");
    let rec_id = rec["id"].as_str().unwrap().to_string();

    // admin 发起需审批动作（actor 留空 → 会话身份）
    let (status, out, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/change_request/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-02-10"},
            "request_key": "AP1",
            "actor": ""
        })),
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {out}");
    assert_eq!(out["outcome"], "awaiting_approval");
    assert_eq!(out["approval"]["actor"], "admin");
    let approval_id = out["approval"]["id"].as_str().unwrap().to_string();
    let approve_uri = format!("/api/ontologies/onto_order/approvals/{approval_id}/approve");

    // 无令牌审批 401
    let resp = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // admin 令牌但 body.approver=head → 403 ACTOR_MISMATCH
    let resp = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head"})),
        Some(&admin),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ACTOR_MISMATCH");

    // 管理员 token 建 head 账号并登录
    let (status, head_user, _) = create_user(
        &app,
        "head@example.com",
        "head",
        "password123",
        Some(&admin),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {head_user}");
    let head = login_token(&app, "head@example.com", "password123").await;

    // head 留空 approver → 以会话身份 head 批准
    let (status, approved, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "", "note": "同意"})),
        Some(&head),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {approved}");
    assert_eq!(approved["pending"], false);
    assert_eq!(approved["approval"]["status"], "approved");
    assert_eq!(approved["approval"]["decided_by"], "head");
    assert_eq!(approved["receipt"]["approved_by"], "head");
    assert_eq!(approved["receipt"]["actor"], "admin");
    assert_eq!(approved["receipt"]["via_approval"], approval_id.as_str());

    let (_, record, _) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_order/records/{rec_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(record["data"]["promised_date"], "2027-02-10");
}

// ---------- 5. 多级会签 HTTP 语义 ----------

#[tokio::test]
async fn multi_stage_approval_http_semantics() {
    let app = app(false);
    let (status, saved, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {saved}");
    let (status, rec, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-1", "2027-01-10")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");
    let rec_id = rec["id"].as_str().unwrap().to_string();
    let rec_uri = format!("/api/ontologies/onto_order/records/{rec_id}");

    let (status, out, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/staged_change/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-03-01"},
            "request_key": "MS1",
            "actor": "alice"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {out}");
    assert_eq!(out["outcome"], "awaiting_approval");
    assert_eq!(out["approval"]["current_stage"], 0);
    assert_eq!(out["approval"]["stages"].as_array().unwrap().len(), 2);
    let approval_id = out["approval"]["id"].as_str().unwrap().to_string();
    let approve_uri = format!("/api/ontologies/onto_order/approvals/{approval_id}/approve");

    // head 不是第 0 级审批人 → 403
    let resp = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "NOT_AN_APPROVER");

    // lead 批第 0 级：202、pending=true、无 receipt、current_stage=1，记录未改
    let (status, first, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "lead", "note": "组长同意"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {first}");
    assert_eq!(first["pending"], true);
    assert!(first.get("receipt").is_none(), "body: {first}");
    assert_eq!(first["approval"]["status"], "pending");
    assert_eq!(first["approval"]["current_stage"], 1);
    assert_eq!(first["approval"]["decisions"].as_array().unwrap().len(), 1);

    let (_, record, _) = send(&app, Method::GET, &rec_uri, None, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-01-10");
    let resp = send(
        &app,
        Method::PATCH,
        &rec_uri,
        Some(json!({"patch": {"promised_date": "2027-01-15"}})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::CONFLICT, "RECORD_LOCKED");

    // head 批最终级：200、pending=false、带 receipt，记录写回
    let (status, second, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head", "note": "负责人同意"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {second}");
    assert_eq!(second["pending"], false);
    assert_eq!(second["approval"]["status"], "approved");
    assert_eq!(second["receipt"]["approved_by"], "head");
    assert_eq!(second["receipt"]["via_approval"], approval_id.as_str());

    let (_, record, _) = send(&app, Method::GET, &rec_uri, None, None).await;
    assert_eq!(record["data"]["promised_date"], "2027-03-01");

    // 已决审批再批 409
    let resp = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::CONFLICT, "APPROVAL_ALREADY_DECIDED");
}

// ---------- 6. 审批不存在 / 审计过滤 / 非法输入 ----------

#[tokio::test]
async fn approval_not_found_audit_filter_and_invalid_json() {
    let app = app(false);
    let (status, _, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 审批不存在 404
    let resp = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/approvals/apr_missing/approve",
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::NOT_FOUND, "APPROVAL_NOT_FOUND");
    let resp = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/approvals/apr_missing/reject",
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::NOT_FOUND, "APPROVAL_NOT_FOUND");

    // 造两条 auth.login（失败 + 成功）与一条 auth.user.create
    let resp = create_user(&app, "alice@example.com", "alice", "password123", None).await;
    assert_eq!(resp.0, StatusCode::CREATED, "body: {}", resp.1);
    let resp = login(&app, "alice@example.com", "wrong-password").await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
    let (status, _, _) = login(&app, "alice@example.com", "password123").await;
    assert_eq!(status, StatusCode::OK);

    // action 过滤 + limit 生效
    let (status, filtered, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?action=auth.login&limit=10",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {filtered}");
    let rows = filtered["audit"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "body: {filtered}");
    assert_eq!(filtered["count"], 2);
    assert!(rows.iter().all(|e| e["action"] == "auth.login"));
    let outcomes: Vec<&str> = rows
        .iter()
        .map(|e| e["outcome"].as_str().unwrap())
        .collect();
    assert!(
        outcomes.contains(&"failed") && outcomes.contains(&"ok"),
        "body: {filtered}"
    );

    let (status, limited, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?action=auth.login&limit=1",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {limited}");
    assert_eq!(limited["audit"].as_array().unwrap().len(), 1);

    let (status, created_audit, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?action=auth.user.create",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {created_audit}");
    assert_eq!(created_audit["count"], 1);
    assert_eq!(created_audit["audit"][0]["action"], "auth.user.create");
    assert!(
        created_audit["audit"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("email=alice@example.com"),
        "body: {created_audit}"
    );

    let (status, none, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?action=auth.logout",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {none}");
    assert_eq!(none["count"], 0);

    // 非法 query 400 INVALID_QUERY
    let resp = send(&app, Method::GET, "/api/auth/audit?limit=abc", None, None).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_QUERY");

    // 非法 JSON 400 INVALID_JSON
    let resp = send_raw(&app, Method::POST, "/api/auth/users", "{not json").await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_JSON");
    let resp = send_raw(&app, Method::POST, "/api/auth/login", "{not json").await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_JSON");
    let resp = send_raw(&app, Method::POST, "/api/auth/login", "{}").await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_JSON");
    let resp = send_raw(&app, Method::PUT, "/api/ontologies/onto_order", "{not json").await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_JSON");
}

// ---------- 7. 未强制鉴权时保持旧行为 ----------

#[tokio::test]
async fn legacy_body_actor_without_enforcement() {
    let app = app(false);
    let (status, _, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_order",
        Some(ontology()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, rec, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/records",
        Some(record_body("SO-1", "2027-01-10")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");
    let rec_id = rec["id"].as_str().unwrap().to_string();

    // 无令牌执行仍按 body.actor 生效
    let (status, out, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/change_date/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-01-20"},
            "request_key": "L1",
            "actor": "alice"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {out}");
    assert_eq!(out["receipt"]["actor"], "alice");

    // 即使带了无效 Bearer 也不校验
    let text = json!({
        "record_id": rec_id,
        "params": {"new_date": "2027-01-21"},
        "request_key": "L2",
        "actor": "bob"
    })
    .to_string();
    let (status, out, _) = request(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/change_date/execute",
        Some(&text),
        &[("authorization", "Bearer not-a-real-token")],
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {out}");
    assert_eq!(out["receipt"]["actor"], "bob");

    // 审批按 body.approver 生效
    let (status, pending, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/change_request/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-02-10"},
            "request_key": "L3",
            "actor": "alice"
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {pending}");
    let approval_id = pending["approval"]["id"].as_str().unwrap().to_string();
    let approve_uri = format!("/api/ontologies/onto_order/approvals/{approval_id}/approve");
    let (status, approved, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "head"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {approved}");
    assert_eq!(approved["pending"], false);
    assert_eq!(approved["receipt"]["approved_by"], "head");
    assert_eq!(approved["receipt"]["actor"], "alice");

    // 批量同样按 body.actor
    let (status, batch, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_order/actions/change_date/execute-batch",
        Some(json!({
            "actor": "batch-user",
            "items": [{
                "record_id": rec_id,
                "params": {"new_date": "2027-01-25"},
                "request_key": "L4"
            }]
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {batch}");
    assert_eq!(
        batch["results"][0]["outcome"]["receipt"]["actor"],
        "batch-user"
    );
}
