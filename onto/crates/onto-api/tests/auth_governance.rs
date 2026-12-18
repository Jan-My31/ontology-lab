//! onto-api 认证三期 HTTP 测试：平台管理员守卫、角色继承、口令与会话管理。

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

async fn create_org(app: &Router, name: &str, token: Option<&str>) -> Resp {
    send(
        app,
        Method::POST,
        "/api/auth/organizations",
        Some(json!({"name": name})),
        token,
    )
    .await
}

async fn create_role(app: &Router, oid: &str, body: Value, token: Option<&str>) -> Resp {
    send(
        app,
        Method::POST,
        &format!("/api/auth/organizations/{oid}/roles"),
        Some(body),
        token,
    )
    .await
}

async fn check_permission(app: &Router, actor: &str, permission: &str) -> Value {
    let (status, body, _) = send(
        app,
        Method::POST,
        "/api/auth/check",
        Some(json!({"actor": actor, "permission": permission})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body
}

// ---------- 1. 强制鉴权下的管理员守卫与引导 ----------

#[tokio::test]
async fn enforced_auth_requires_admin_for_management_but_allows_self_service() {
    let app = app(true);

    // 首个账号无令牌引导建号，自动成为平台管理员
    let (status, admin, _) =
        create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {admin}");
    assert_eq!(admin["is_admin"], true);
    let admin_id = admin["id"].as_str().unwrap().to_string();

    // 已有用户后：无令牌建号 401；有令牌的非管理员建号 403
    let resp = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    let admin_token = login_token(&app, "admin@example.com", "password123").await;
    let (status, bob, _) = create_user(
        &app,
        "bob@example.com",
        "bob",
        "password123",
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {bob}");
    assert_eq!(bob["is_admin"], false);
    let bob_id = bob["id"].as_str().unwrap().to_string();
    let bob_token = login_token(&app, "bob@example.com", "password123").await;

    // 非管理员访问管理接口全部 403 ADMIN_REQUIRED
    let resp = create_org(&app, "Acme", Some(&bob_token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");
    for (method, uri) in [
        (Method::GET, "/api/auth/organizations".to_string()),
        (Method::GET, "/api/auth/users".to_string()),
        (Method::GET, format!("/api/auth/users/{admin_id}")),
        (Method::GET, "/api/auth/audit".to_string()),
        (Method::POST, "/api/auth/users".to_string()),
    ] {
        let body = if method == Method::POST {
            Some(json!({"email": "eve@example.com", "actor": "eve", "password": "password123"}))
        } else {
            None
        };
        let resp = send(&app, method, &uri, body, Some(&bob_token)).await;
        assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");
    }
    let resp = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{bob_id}"),
        Some(json!({"is_admin": true})),
        Some(&bob_token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");
    let resp = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{bob_id}/password"),
        Some(json!({"new_password": "newpassword1"})),
        Some(&bob_token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");

    // 管理员可管理组织/用户
    let (status, org, _) = create_org(&app, "Acme", Some(&admin_token)).await;
    assert_eq!(status, StatusCode::CREATED, "body: {org}");
    let oid = org["id"].as_str().unwrap();
    let (status, role, _) = create_role(
        &app,
        oid,
        json!({"name": "operator", "permissions": ["shift:read"]}),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {role}");

    // 非管理员的本人接口仍可用：/me、/sessions、/me/password
    let (status, me, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&bob_token)).await;
    assert_eq!(status, StatusCode::OK, "body: {me}");
    assert_eq!(me["user"]["is_admin"], false);
    let (status, sessions, _) = send(
        &app,
        Method::GET,
        "/api/auth/sessions",
        None,
        Some(&bob_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {sessions}");
    assert_eq!(sessions["count"], 1);
    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "password123", "new_password": "bobpass456"})),
        Some(&bob_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // 自助改密保留当前会话
    let (status, _, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&bob_token)).await;
    assert_eq!(status, StatusCode::OK);

    // 管理员重置口令：撤销目标全部会话
    let (status, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{bob_id}/password"),
        Some(json!({"new_password": "bobpass789"})),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&bob_token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
    assert_eq!(body["error"]["code"], "SESSION_REVOKED");
    let bob_new = login_token(&app, "bob@example.com", "bobpass789").await;

    // 审计记录管理员操作与自助改密
    let (status, audit, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?limit=200",
        None,
        Some(&admin_token),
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
        "auth.user.password.reset",
        "auth.password.change",
        "auth.login",
    ] {
        assert!(actions.contains(&expected), "缺少审计 {expected}: {audit}");
    }
    assert!(bob_new.len() == 64);
}

// ---------- 2. 用户管理 HTTP ----------

#[tokio::test]
async fn user_admin_update_and_last_admin_protection_over_http() {
    let app = app(false);

    let (_, bob, _) = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    let (_, admin, _) = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    // 默认模式下首个用户也是管理员；第二个不是
    let bob_id = bob["id"].as_str().unwrap();
    let admin_id = admin["id"].as_str().unwrap();
    assert_eq!(bob["is_admin"], true);
    assert_eq!(admin["is_admin"], false);

    let (status, got, _) = send(
        &app,
        Method::GET,
        &format!("/api/auth/users/{admin_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {got}");
    assert_eq!(got["actor"], "admin");

    // 提升为管理员；更新名称保留空白裁剪
    let (status, patched, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{admin_id}"),
        Some(json!({"name": "  Admin Two  ", "is_admin": true})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {patched}");
    assert_eq!(patched["name"], "Admin Two");
    assert_eq!(patched["is_admin"], true);

    // 两个管理员时可以降级一个；最后一个管理员不可降级
    let (status, demoted, _) = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{bob_id}"),
        Some(json!({"is_admin": false})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {demoted}");
    assert_eq!(demoted["is_admin"], false);
    let resp = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{admin_id}"),
        Some(json!({"is_admin": false})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::CONFLICT, "LAST_ADMIN");

    // 非法名称 / 不存在用户 / 坏 JSON
    let resp = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{bob_id}"),
        Some(json!({"name": "   "})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_USER_NAME");
    let resp = send(&app, Method::GET, "/api/auth/users/usr_nope", None, None).await;
    assert_error(&resp, StatusCode::NOT_FOUND, "USER_NOT_FOUND");
    let resp = request(
        &app,
        Method::PATCH,
        &format!("/api/auth/users/{bob_id}"),
        Some("{bad"),
        &[],
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_JSON");
}

// ---------- 3. 角色继承 HTTP ----------

#[tokio::test]
async fn role_inheritance_over_http_grants_permissions_and_validates_cycles() {
    let app = app(false);
    let (_, org, _) = create_org(&app, "Acme", None).await;
    let oid = org["id"].as_str().unwrap();

    let (status, parent, _) = create_role(
        &app,
        oid,
        json!({"name": "base", "permissions": ["shift:read", "report:*"]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {parent}");
    let parent_id = parent["id"].as_str().unwrap().to_string();

    let (status, child, _) = create_role(
        &app,
        oid,
        json!({"name": "dispatch", "permissions": ["shift:approve"], "inherits": [parent_id]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {child}");
    assert_eq!(child["inherits"], json!([parent_id]));
    let child_id = child["id"].as_str().unwrap().to_string();

    let (_, grandchild, _) = create_role(
        &app,
        oid,
        json!({"name": "lead", "permissions": [], "inherits": [child_id]}),
        None,
    )
    .await;
    let grandchild_id = grandchild["id"].as_str().unwrap().to_string();

    let (status, member, _) = send(
        &app,
        Method::PUT,
        &format!("/api/auth/organizations/{oid}/members/alice"),
        Some(json!({"roles": [grandchild_id]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {member}");

    let check = check_permission(&app, "alice", "shift:read").await;
    assert_eq!(check["allowed"], true);
    assert_eq!(check["matched_roles"], json!([parent_id]));
    let check = check_permission(&app, "alice", "shift:approve").await;
    assert_eq!(check["allowed"], true);
    assert_eq!(check["matched_roles"], json!([child_id]));
    let check = check_permission(&app, "alice", "report:export:pdf").await;
    assert_eq!(check["allowed"], true);
    assert_eq!(check["matched_roles"], json!([parent_id]));

    // 不存在的继承目标 / 自继承 / 成环
    let resp = create_role(
        &app,
        oid,
        json!({"name": "bad", "inherits": ["role_nope"]}),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "ROLE_NOT_IN_ORG");
    let resp = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid}/roles/{parent_id}"),
        Some(json!({"inherits": [parent_id]})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "ROLE_INHERITANCE_CYCLE");
    let resp = send(
        &app,
        Method::PATCH,
        &format!("/api/auth/organizations/{oid}/roles/{parent_id}"),
        Some(json!({"inherits": [child_id]})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "ROLE_INHERITANCE_CYCLE");

    // 删除父角色：继承引用被清理，权限随之失效
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/{oid}/roles/{parent_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, role_after, _) = send(
        &app,
        Method::GET,
        &format!("/api/auth/organizations/{oid}/roles/{child_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(role_after["inherits"], json!([]));
    let check = check_permission(&app, "alice", "shift:read").await;
    assert_eq!(check["allowed"], false);
    let check = check_permission(&app, "alice", "shift:approve").await;
    assert_eq!(check["allowed"], true);
}

// ---------- 4. 自助改密与管理员重置 HTTP ----------

#[tokio::test]
async fn password_change_and_admin_reset_over_http() {
    let app = app(false);
    let (_, bob, _) = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    let bob_id = bob["id"].as_str().unwrap().to_string();

    let t1 = login_token(&app, "bob@example.com", "password123").await;
    let t2 = login_token(&app, "bob@example.com", "password123").await;

    // 无会话 → 401；当前密码错 → 400；新口令太短 → 400
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "password123", "new_password": "newpassword1"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "wrong-password", "new_password": "newpassword1"})),
        Some(&t1),
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_CURRENT_PASSWORD");
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "password123", "new_password": "short"})),
        Some(&t1),
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_PASSWORD");

    // 成功：204；当前会话保留，另一个会话被撤销；旧口令失效
    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "password123", "new_password": "newpassword1"})),
        Some(&t1),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&t1)).await;
    assert_eq!(status, StatusCode::OK);
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&t2)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    let resp = login(&app, "bob@example.com", "password123").await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
    let t3 = login_token(&app, "bob@example.com", "newpassword1").await;

    // 管理员重置（默认模式接口开放）：成功 204 并撤销 bob 当前全部会话
    let (status, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{bob_id}/password"),
        Some(json!({"new_password": "resetpass789"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    for token in [&t1, &t3] {
        let resp = send(&app, Method::GET, "/api/auth/me", None, Some(token)).await;
        assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    }
    let _ = login_token(&app, "bob@example.com", "resetpass789").await;

    // 审计
    let (_, audit, _) = send(&app, Method::GET, "/api/auth/audit?limit=200", None, None).await;
    let actions: Vec<&str> = audit["audit"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert!(actions.contains(&"auth.password.change"), "{audit}");
    assert!(actions.contains(&"auth.user.password.reset"), "{audit}");
}

// ---------- 5. 会话列表与撤销 HTTP ----------

#[tokio::test]
async fn session_listing_and_revocation_over_http() {
    let app = app(false);
    let (_, admin, _) = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    let admin_id = admin["id"].as_str().unwrap().to_string();
    let (_, bob, _) = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    let bob_id = bob["id"].as_str().unwrap().to_string();
    assert_eq!(admin["is_admin"], true);

    let a_token = login_token(&app, "admin@example.com", "password123").await;
    let _a2 = login_token(&app, "admin@example.com", "password123").await;
    let b_token = login_token(&app, "bob@example.com", "password123").await;

    // 无会话 401
    let resp = send(&app, Method::GET, "/api/auth/sessions", None, None).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "AUTH_REQUIRED");

    // bob 只能看自己的会话；查他人 403
    let (status, mine, _) = send(
        &app,
        Method::GET,
        "/api/auth/sessions",
        None,
        Some(&b_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {mine}");
    assert_eq!(mine["count"], 1);
    assert_eq!(mine["sessions"][0]["user_id"], bob_id);
    assert!(mine["current_session_id"].is_string());
    let resp = send(
        &app,
        Method::GET,
        &format!("/api/auth/sessions?user_id={admin_id}"),
        None,
        Some(&b_token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");

    // 管理员可查任意用户会话
    let (status, admin_sessions, _) = send(
        &app,
        Method::GET,
        &format!("/api/auth/sessions?user_id={admin_id}"),
        None,
        Some(&a_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {admin_sessions}");
    assert_eq!(admin_sessions["count"], 2);
    let current_id = admin_sessions["current_session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 管理员撤销 bob 的会话 → bob 令牌失效
    let bob_session_id = mine["sessions"][0]["id"].as_str().unwrap().to_string();
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/sessions/{bob_session_id}"),
        None,
        Some(&a_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&b_token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");

    // 非管理员撤销他人会话 403；未知会话 404
    let resp = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/sessions/{current_id}"),
        None,
        Some(&b_token),
    )
    .await;
    // bob 的令牌已撤销 → 401
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    let b2 = login_token(&app, "bob@example.com", "password123").await;
    let resp = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/sessions/{current_id}"),
        None,
        Some(&b2),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ADMIN_REQUIRED");
    let resp = send(
        &app,
        Method::DELETE,
        "/api/auth/sessions/ses_nope",
        None,
        Some(&a_token),
    )
    .await;
    assert_error(&resp, StatusCode::NOT_FOUND, "SESSION_NOT_FOUND");

    // 撤销当前会话后该令牌失效
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/sessions/{current_id}"),
        None,
        Some(&a_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&a_token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
}
