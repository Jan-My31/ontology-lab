//! onto-api 四期 HTTP 测试：成员单角色/组织层级配额/用户停用删除、忘记密码与验证码、
//! 刷新令牌与登出其它设备、CSRF、审计校验/归档/导出/读审计、动作权限点与动态审批角色、
//! OIDC/SSO 登录与强制改密拦截。

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use onto_api::{ApiOptions, router_with_options};
use onto_auth::{AuthOptions, AuthStore, OidcConfig, sign_jwt_hs256};
use onto_exec::Executor;
use onto_exec::ledger::Ledger;
use onto_store::sql::{SqlStore, Sqlite};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tower::ServiceExt;

fn app(require_auth: bool) -> Router {
    app_with(require_auth, AuthOptions::default(), ApiOptions::default())
}

fn app_with(require_auth: bool, auth_options: AuthOptions, api: ApiOptions) -> Router {
    let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
    let exec = Executor::new(Ledger::open(":memory:").unwrap());
    let auth = AuthStore::open_with_options(":memory:", auth_options).unwrap();
    router_with_options(
        Arc::new(Mutex::new(store)),
        Arc::new(Mutex::new(exec)),
        Arc::new(Mutex::new(auth)),
        ApiOptions {
            require_auth,
            session_ttl_seconds: 3600,
            ..api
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
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value, set_cookie)
}

async fn raw_request(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, String, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        content_type,
        String::from_utf8_lossy(&bytes).to_string(),
    )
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

async fn login_body(app: &Router, email: &str, password: &str, extra: Value) -> Resp {
    let mut body = json!({"email": email, "password": password});
    if let (Some(target), Some(src)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in src {
            target.insert(k.clone(), v.clone());
        }
    }
    send(app, Method::POST, "/api/auth/login", Some(body), None).await
}

async fn login_token(app: &Router, email: &str, password: &str) -> String {
    let (status, body, _) = login_body(app, email, password, json!({})).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    body["token"].as_str().unwrap().to_string()
}

async fn create_org(app: &Router, body: Value, token: Option<&str>) -> Resp {
    send(
        app,
        Method::POST,
        "/api/auth/organizations",
        Some(body),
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

fn parse_captcha_answer(question: &str) -> String {
    question
        .trim_start_matches("计算：")
        .trim_end_matches(" = ?")
        .split(" + ")
        .map(|n| n.parse::<u32>().unwrap())
        .sum::<u32>()
        .to_string()
}

// ---------- 1. 成员单角色、组织层级与配额、用户停用/删除、分页搜索 ----------

#[tokio::test]
async fn member_roles_org_hierarchy_users_and_pagination_over_http() {
    let app = app(false);
    let (status, admin, _) =
        create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {admin}");
    let admin_token = login_token(&app, "admin@example.com", "password123").await;

    // 组织层级 + 配额
    let (status, hq, _) = create_org(
        &app,
        json!({"id": "org-hq", "name": "HQ", "role_quota": 1, "member_quota": 1}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {hq}");
    assert_eq!(hq["role_quota"], 1);
    let (status, sub, _) = create_org(
        &app,
        json!({"id": "org-sub", "name": "Sub", "parent_id": "org-hq"}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {sub}");
    assert_eq!(sub["parent_id"], "org-hq");
    let resp = create_org(
        &app,
        json!({"id": "org-bad", "name": "Bad", "parent_id": "org-missing"}),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "ORG_PARENT_INVALID");
    let resp = send(
        &app,
        Method::PATCH,
        "/api/auth/organizations/org-hq",
        Some(json!({"parent_id": "org-sub"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "ORG_HIERARCHY_CYCLE");

    // 角色配额 1
    let (status, role, _) = create_role(
        &app,
        "org-hq",
        json!({"name": "hq-reader", "permissions": ["shift:read"]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {role}");
    let role_id = role["id"].as_str().unwrap().to_string();
    let resp = create_role(&app, "org-hq", json!({"name": "second"}), None).await;
    assert_error(&resp, StatusCode::CONFLICT, "ORG_QUOTA_EXCEEDED");

    // 成员单角色增删 + 配额
    let (status, member, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/organizations/org-hq/members/alice/roles/{role_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {member}");
    assert_eq!(member["roles"], json!([role_id]));
    let resp = send(
        &app,
        Method::POST,
        &format!("/api/auth/organizations/org-hq/members/bob/roles/{role_id}"),
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::CONFLICT, "ORG_QUOTA_EXCEEDED");

    // 子组织判定继承父组织成员角色
    let (status, check, _) = send(
        &app,
        Method::POST,
        "/api/auth/check",
        Some(json!({"actor": "alice", "permission": "shift:read", "organization_id": "org-sub"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {check}");
    assert_eq!(check["allowed"], true);
    assert_eq!(check["organization_id"], "org-sub");

    let (status, removed, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/org-hq/members/alice/roles/{role_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {removed}");
    assert_eq!(removed["roles"], json!([]));
    let resp = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/organizations/org-hq/members/alice/roles/{role_id}"),
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::NOT_FOUND, "ROLE_NOT_ASSIGNED");

    // 用户：停用 / 启用 / 删除；最后一个管理员保护；不能删除自己
    let (_, bob, _) = create_user(&app, "bob@example.com", "bob", "password123", None).await;
    let bob_id = bob["id"].as_str().unwrap().to_string();
    let bob_token = login_token(&app, "bob@example.com", "password123").await;
    let (status, disabled, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{bob_id}/disable"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {disabled}");
    assert_eq!(disabled["disabled"], true);
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&bob_token)).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ACCOUNT_DISABLED");
    let resp = login_body(&app, "bob@example.com", "password123", json!({})).await;
    assert_error(&resp, StatusCode::FORBIDDEN, "ACCOUNT_DISABLED");
    let (status, enabled, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{bob_id}/enable"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {enabled}");
    assert_eq!(enabled["disabled"], false);
    assert!(
        login_body(&app, "bob@example.com", "password123", json!({}))
            .await
            .1["token"]
            .is_string()
    );

    let admin_id = admin["id"].as_str().unwrap().to_string();
    let resp = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{admin_id}/disable"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_error(&resp, StatusCode::CONFLICT, "LAST_ADMIN");
    let resp = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/users/{admin_id}"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "CANNOT_DELETE_SELF");
    let (status, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/auth/users/{bob_id}"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let resp = send(
        &app,
        Method::GET,
        &format!("/api/auth/users/{bob_id}"),
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::NOT_FOUND, "USER_NOT_FOUND");

    // 列表分页与模糊搜索
    let (_, carol, _) = create_user(&app, "carol@example.com", "carol", "password123", None).await;
    assert_eq!(carol["actor"], "carol");
    let (status, users, _) = send(
        &app,
        Method::GET,
        "/api/auth/users?q=carol&limit=1&offset=0",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {users}");
    assert_eq!(users["total"], 1);
    assert_eq!(users["count"], 1);
    assert_eq!(users["limit"], 1);
    assert_eq!(users["users"][0]["actor"], "carol");
    let (_, orgs, _) = send(
        &app,
        Method::GET,
        "/api/auth/organizations?q=HQ&limit=10",
        None,
        None,
    )
    .await;
    // org-hq 自身与 org-sub（parent_id=org-hq）都匹配 HQ
    assert_eq!(orgs["total"], 2);
    assert_eq!(orgs["organizations"].as_array().unwrap().len(), 2);
    let (_, orgs_page, _) = send(
        &app,
        Method::GET,
        "/api/auth/organizations?q=HQ&limit=1&offset=1",
        None,
        None,
    )
    .await;
    assert_eq!(orgs_page["total"], 2);
    assert_eq!(orgs_page["count"], 1);
    assert_eq!(orgs_page["offset"], 1);
}

// ---------- 2. 忘记密码验证码、算术验证码与登录锁定 ----------

#[tokio::test]
async fn password_forgot_reset_captcha_and_lockout_over_http() {
    let auth_options = AuthOptions {
        max_failed_attempts: 4,
        lock_seconds: 600,
        captcha_threshold: 2,
        ..AuthOptions::default()
    };
    let api_options = ApiOptions {
        expose_reset_code: true,
        ..ApiOptions::default()
    };
    let app = app_with(false, auth_options, api_options);
    let (_, admin, _) = create_user(&app, "admin@example.com", "admin", "Admin123", None).await;
    assert_eq!(admin["email"], "admin@example.com");

    // 忘记密码：未知邮箱不泄露；已知邮箱返回验证码（联调回显）
    let (status, ghost, _) = send(
        &app,
        Method::POST,
        "/api/auth/password/forgot",
        Some(json!({"email": "ghost@example.com"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {ghost}");
    assert_eq!(ghost["sent"], true);
    assert!(ghost.get("code").is_none());
    let (status, forgot, _) = send(
        &app,
        Method::POST,
        "/api/auth/password/forgot",
        Some(json!({"email": "ADMIN@example.com"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {forgot}");
    let code = forgot["code"].as_str().expect("应回显验证码").to_string();
    assert_eq!(code.len(), 6);

    // 错码 400；正确码 204；旧密码失效；新密码可登录
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/password/reset",
        Some(json!({"email": "admin@example.com", "code": "000000", "new_password": "Reset123"})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_RESET_CODE");
    let (status, _, _) = send(
        &app,
        Method::POST,
        "/api/auth/password/reset",
        Some(json!({"email": "admin@example.com", "code": code, "new_password": "Reset123"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        login_body(&app, "admin@example.com", "Admin123", json!({}))
            .await
            .0
            == StatusCode::UNAUTHORIZED
    );
    let token = login_token(&app, "admin@example.com", "Reset123").await;
    assert_eq!(token.len(), 64);

    // 连续失败 2 次后要求验证码
    for _ in 0..2 {
        let resp = login_body(&app, "admin@example.com", "WrongPass1", json!({})).await;
        assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
    }
    let resp = login_body(&app, "admin@example.com", "Reset123", json!({})).await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "CAPTCHA_REQUIRED");

    // 获取挑战，错答案 400 CAPTCHA_INVALID
    let (status, challenge, _) = send(&app, Method::POST, "/api/auth/captcha", None, None).await;
    assert_eq!(status, StatusCode::OK, "body: {challenge}");
    let cid = challenge["id"].as_str().unwrap().to_string();
    let resp = login_body(
        &app,
        "admin@example.com",
        "Reset123",
        json!({"captcha_id": cid, "captcha_answer": "999"}),
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "CAPTCHA_INVALID");

    // 新挑战 + 正确答案：密码正确 → 200 并清除失败计数
    let (_, challenge, _) = send(&app, Method::POST, "/api/auth/captcha", None, None).await;
    let cid = challenge["id"].as_str().unwrap().to_string();
    let answer = parse_captcha_answer(challenge["question"].as_str().unwrap());
    let (status, ok, _) = login_body(
        &app,
        "admin@example.com",
        "Reset123",
        json!({"captcha_id": cid, "captcha_answer": answer}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {ok}");

    // 4 次失败后锁定 429
    for i in 0..2 {
        let resp = login_body(&app, "admin@example.com", "WrongPass1", json!({})).await;
        assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
        let _ = i;
    }
    for _ in 0..2 {
        let (_, challenge, _) = send(&app, Method::POST, "/api/auth/captcha", None, None).await;
        let cid = challenge["id"].as_str().unwrap().to_string();
        let answer = parse_captcha_answer(challenge["question"].as_str().unwrap());
        let resp = login_body(
            &app,
            "admin@example.com",
            "WrongPass1",
            json!({"captcha_id": cid, "captcha_answer": answer}),
        )
        .await;
        assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS");
    }
    let resp = login_body(&app, "admin@example.com", "Reset123", json!({})).await;
    assert_error(&resp, StatusCode::TOO_MANY_REQUESTS, "ACCOUNT_LOCKED");
}

// ---------- 3. 刷新令牌、登出其它设备、批量撤销与 CSRF ----------

#[tokio::test]
async fn refresh_logout_others_admin_revoke_and_csrf_over_http() {
    let app = app(true);
    let (status, admin, _) =
        create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {admin}");
    let admin_id = admin["id"].as_str().unwrap().to_string();

    // 记住我登录：返回刷新令牌与 Cookie
    let (status, first, cookie) = login_body(
        &app,
        "admin@example.com",
        "password123",
        json!({"remember_me": true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {first}");
    let token = first["token"].as_str().unwrap().to_string();
    let refresh = first["refresh_token"].as_str().unwrap().to_string();
    assert!(cookie.unwrap().starts_with("onto_session="));

    // 刷新：旋转访问令牌与刷新令牌
    let (status, refreshed, _) = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        Some(json!({"refresh_token": refresh})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {refreshed}");
    let token2 = refreshed["token"].as_str().unwrap().to_string();
    let refresh2 = refreshed["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(token, token2);
    assert_ne!(refresh, refresh2);
    let resp = send(
        &app,
        Method::POST,
        "/api/auth/refresh",
        Some(json!({"refresh_token": refresh})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_REFRESH_TOKEN");
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&token)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_SESSION");
    let (status, me, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&token2)).await;
    assert_eq!(status, StatusCode::OK, "body: {me}");

    // 再登录两个会话；登出其它设备保留当前
    let (_, second, _) = login_body(&app, "admin@example.com", "password123", json!({})).await;
    let token3 = second["token"].as_str().unwrap().to_string();
    let (status, revoked, _) = send(
        &app,
        Method::POST,
        "/api/auth/logout/others",
        None,
        Some(&token3),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {revoked}");
    assert!(revoked["revoked"].as_u64().unwrap() >= 1);
    let resp = send(&app, Method::GET, "/api/auth/me", None, Some(&token2)).await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    let (status, _, _) = send(&app, Method::GET, "/api/auth/me", None, Some(&token3)).await;
    assert_eq!(status, StatusCode::OK);

    // 管理员批量撤销某用户全部会话
    let (_, extra, _) = login_body(&app, "admin@example.com", "password123", json!({})).await;
    let token4 = extra["token"].as_str().unwrap().to_string();
    let (status, all, _) = send(
        &app,
        Method::POST,
        &format!("/api/auth/users/{admin_id}/sessions/revoke-all"),
        None,
        Some(&token3),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {all}");
    assert!(all["revoked"].as_u64().unwrap() >= 2);
    for revoked_token in [&token3, &token4] {
        let resp = send(&app, Method::GET, "/api/auth/me", None, Some(revoked_token)).await;
        assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    }

    // CSRF：Cookie 会话做状态变更必须带 X-Requested-With: onto-api
    let fresh = login_token(&app, "admin@example.com", "password123").await;
    let cookie = format!("onto_session={fresh}");
    let (status, body, _) = request(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(&json!({"current_password": "password123", "new_password": "newpass123"}).to_string()),
        &[("cookie", cookie.as_str())],
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {body}");
    assert_eq!(body["error"]["code"], "CSRF_REQUIRED");
    let (status, _, _) = request(
        &app,
        Method::POST,
        "/api/auth/me/password",
        Some(&json!({"current_password": "password123", "new_password": "newpass123"}).to_string()),
        &[
            ("cookie", cookie.as_str()),
            ("x-requested-with", "onto-api"),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let _ = login_token(&app, "admin@example.com", "newpass123").await;
}

// ---------- 4. 审计校验/归档/导出/搜索、读审计与 check 上下文 ----------

#[tokio::test]
async fn audit_chain_export_read_audit_and_context_check_over_http() {
    let app = app(false);
    let (status, admin, _) =
        create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(status, StatusCode::CREATED, "body: {admin}");
    let admin_token = login_token(&app, "admin@example.com", "password123").await;

    // 条件角色 + deny 角色
    let (_, org, _) = create_org(&app, json!({"id": "org-ctx", "name": "Ctx"}), None).await;
    assert_eq!(org["id"], "org-ctx");
    let (_, ctx_role, _) = create_role(
        &app,
        "org-ctx",
        json!({
            "name": "ctx-role",
            "conditions": [{
                "permission": "order:update",
                "object_types": ["order"],
                "departments": ["sales"],
                "resources": ["order:*"],
                "fields": ["status"]
            }]
        }),
        None,
    )
    .await;
    let ctx_role_id = ctx_role["id"].as_str().unwrap().to_string();
    let (_, deny_role, _) = create_role(
        &app,
        "org-ctx",
        json!({
            "name": "deny-role",
            "permissions": ["order:*"],
            "deny": ["order:delete"]
        }),
        None,
    )
    .await;
    let deny_role_id = deny_role["id"].as_str().unwrap().to_string();
    send(
        &app,
        Method::PUT,
        "/api/auth/organizations/org-ctx/members/dave",
        Some(json!({"roles": [ctx_role_id]})),
        None,
    )
    .await;
    send(
        &app,
        Method::PUT,
        "/api/auth/organizations/org-ctx/members/erin",
        Some(json!({"roles": [deny_role_id]})),
        None,
    )
    .await;

    // check：条件满足 allowed；缺部门 denied；显式拒绝 denied_by
    let (status, ok, _) = send(
        &app,
        Method::POST,
        "/api/auth/check",
        Some(json!({
            "actor": "dave", "permission": "order:update", "organization_id": "org-ctx",
            "object_type": "order", "department": "sales", "resource": "order:1001",
            "fields": ["status"]
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {ok}");
    assert_eq!(ok["allowed"], true);
    assert_eq!(ok["matched_roles"], json!([ctx_role_id]));
    let (status, denied, _) = send(
        &app,
        Method::POST,
        "/api/auth/check",
        Some(json!({
            "actor": "dave", "permission": "order:update", "organization_id": "org-ctx",
            "context": {"object_type": "order", "resource": "order:1001", "fields": ["status"]}
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {denied}");
    assert_eq!(denied["allowed"], false);
    let (_, forbidden, _) = send(
        &app,
        Method::POST,
        "/api/auth/check",
        Some(json!({
            "actor": "erin", "permission": "order:delete", "organization_id": "org-ctx"
        })),
        None,
    )
    .await;
    assert_eq!(forbidden["allowed"], false);
    assert_eq!(forbidden["denied_by"], json!([deny_role_id]));

    // 读操作审计
    let (status, _, _) = send(
        &app,
        Method::GET,
        "/api/ontologies",
        None,
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, audit, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?q=auth.check&limit=100",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {audit}");
    let rows = audit["audit"].as_array().unwrap();
    assert!(rows.iter().any(|e| e["outcome"] == "allowed"), "{audit}");
    assert!(rows.iter().any(|e| e["outcome"] == "denied"), "{audit}");
    let (_, reads, _) = send(&app, Method::GET, "/api/auth/audit?q=data.read", None, None).await;
    assert!(reads["total"].as_u64().unwrap() >= 1, "{reads}");

    // 哈希链校验、导出 JSON/CSV、分页、归档
    let (status, verified, _) = send(&app, Method::GET, "/api/auth/audit/verify", None, None).await;
    assert_eq!(status, StatusCode::OK, "body: {verified}");
    assert_eq!(verified["valid"], true);
    assert!(verified["checked"].as_u64().unwrap() >= 1);

    let (status, content_type, csv) =
        raw_request(&app, Method::GET, "/api/auth/audit/export?format=csv", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/csv"), "{content_type}");
    assert!(
        csv.starts_with("id,at,actor,action,resource,outcome,detail,prev_hash,hash"),
        "{csv}"
    );
    let (status, content_type, json_text) =
        raw_request(&app, Method::GET, "/api/auth/audit/export", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let exported: Value = serde_json::from_str(&json_text).unwrap();
    assert!(exported.as_array().unwrap().len() >= 3);
    let resp = send(
        &app,
        Method::GET,
        "/api/auth/audit/export?format=xml",
        None,
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_FORMAT");

    let (status, archived, _) = send(
        &app,
        Method::POST,
        "/api/auth/audit/archive",
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {archived}");
    assert!(archived["archived"].as_u64().unwrap() >= 3);
    let (_, verified, _) = send(&app, Method::GET, "/api/auth/audit/verify", None, None).await;
    assert_eq!(verified["valid"], true, "{verified}");
    let (_, _, exported_after) =
        raw_request(&app, Method::GET, "/api/auth/audit/export", None).await;
    let exported_after: Value = serde_json::from_str(&exported_after).unwrap();
    assert!(exported_after.as_array().unwrap().len() >= 4);
    // 归档后再产生两条 check 审计，验证当前表分页
    for _ in 0..2 {
        let (status, _, _) = send(
            &app,
            Method::POST,
            "/api/auth/check",
            Some(json!({"actor": "nobody", "permission": "foo:read"})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, page, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?limit=2&offset=1",
        None,
        None,
    )
    .await;
    assert_eq!(page["count"], 2);
    assert_eq!(page["limit"], 2);
    assert_eq!(page["offset"], 1);
    assert!(page["total"].as_u64().unwrap() >= 3);
    // 分页再往后应还有记录（齐次 total > offset+count 或 offset 定位有效）
    let (_, page2, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?limit=50&offset=0",
        None,
        None,
    )
    .await;
    assert!(page2["count"].as_u64().unwrap() >= 3);
}

// ---------- 5. 动作权限点与按角色动态解析审批人 ----------

fn p4_ontology() -> Value {
    json!({
        "id": "onto_p4",
        "name": "四期动作",
        "version": "1.0.0",
        "object_types": [{
            "id": "order",
            "name": "Order",
            "properties": [
                {"name": "name", "data_type": "string", "required": true, "unique": true},
                {"name": "promised_date", "data_type": "date"}
            ]
        }],
        "actions": [
            {
                "id": "change_date",
                "name": "changeDate",
                "object_type": "order",
                "permission": "order:change",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "params.new_date"}]
            },
            {
                "id": "change_request",
                "name": "changeRequest",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "params.new_date"}],
                "approval": {
                    "when": "true",
                    "stages": [{"name": "财务审批", "approver_roles": ["finance-role"]}]
                }
            }
        ]
    })
}

#[tokio::test]
async fn action_permission_and_dynamic_approver_roles_over_http() {
    let app = app(true);
    let (_, admin, _) = create_user(&app, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(admin["is_admin"], true);
    let admin_token = login_token(&app, "admin@example.com", "password123").await;

    // 组织与角色：operator 有 order:change；finance-role 仅作为审批角色；plain 无权限
    let (_, org, _) = create_org(
        &app,
        json!({"id": "org-ops", "name": "Ops"}),
        Some(&admin_token),
    )
    .await;
    assert_eq!(org["id"], "org-ops");
    let (_, operator, _) = create_role(
        &app,
        "org-ops",
        json!({"name": "operator", "permissions": ["order:change"]}),
        Some(&admin_token),
    )
    .await;
    let operator_id = operator["id"].as_str().unwrap().to_string();
    let (_, finance, _) = create_role(
        &app,
        "org-ops",
        json!({"name": "finance-role"}),
        Some(&admin_token),
    )
    .await;
    let finance_id = finance["id"].as_str().unwrap().to_string();
    let (_, plain, _) = create_role(
        &app,
        "org-ops",
        json!({"name": "plain"}),
        Some(&admin_token),
    )
    .await;
    let plain_id = plain["id"].as_str().unwrap().to_string();

    let (_, alice, _) = create_user(
        &app,
        "alice@example.com",
        "alice",
        "password123",
        Some(&admin_token),
    )
    .await;
    let (_, bob, _) = create_user(
        &app,
        "bob@example.com",
        "bob",
        "password123",
        Some(&admin_token),
    )
    .await;
    let (_, carol, _) = create_user(
        &app,
        "carol@example.com",
        "carol",
        "password123",
        Some(&admin_token),
    )
    .await;
    assert_eq!(alice["actor"], "alice");
    assert_eq!(bob["actor"], "bob");
    assert_eq!(carol["actor"], "carol");
    for (actor, role) in [
        ("alice", operator_id.as_str()),
        ("bob", finance_id.as_str()),
        ("carol", plain_id.as_str()),
    ] {
        let (status, _, _) = send(
            &app,
            Method::POST,
            &format!("/api/auth/organizations/org-ops/members/{actor}/roles/{role}"),
            None,
            Some(&admin_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let alice_token = login_token(&app, "alice@example.com", "password123").await;
    let bob_token = login_token(&app, "bob@example.com", "password123").await;
    let carol_token = login_token(&app, "carol@example.com", "password123").await;

    // 保存本体与记录
    let (status, saved, _) = send(
        &app,
        Method::PUT,
        "/api/ontologies/onto_p4",
        Some(p4_ontology()),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {saved}");
    let (status, rec, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_p4/records",
        Some(json!({"object_type": "order", "data": {"name": "SO-1", "promised_date": "2027-01-10"}})),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");
    let rec_id = rec["id"].as_str().unwrap().to_string();

    // 有权限点：alice 执行成功；无权限：carol 403 PERMISSION_DENIED；执行前应写 auth.check 审计
    let (status, out, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_p4/actions/change_date/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-02-01"},
            "request_key": "P1",
            "actor": ""
        })),
        Some(&alice_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {out}");
    assert_eq!(out["receipt"]["actor"], "alice");

    let (status, denied, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_p4/actions/change_date/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-02-02"},
            "request_key": "P2",
            "actor": ""
        })),
        Some(&carol_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {denied}");
    assert_eq!(denied["error"]["code"], "PERMISSION_DENIED");
    let (_, audit, _) = send(
        &app,
        Method::GET,
        "/api/auth/audit?action=auth.check&limit=100",
        None,
        Some(&admin_token),
    )
    .await;
    let check_rows = audit["audit"].as_array().unwrap();
    assert!(
        check_rows.iter().any(|e| e["outcome"] == "allowed")
            && check_rows.iter().any(|e| e["outcome"] == "denied"),
        "{audit}"
    );

    // 发起需按角色审批的动作（carol 无审批角色，仅作为发起人）
    let (status, out, _) = send(
        &app,
        Method::POST,
        "/api/ontologies/onto_p4/actions/change_request/execute",
        Some(json!({
            "record_id": rec_id,
            "params": {"new_date": "2027-03-01"},
            "request_key": "AP1",
            "actor": ""
        })),
        Some(&carol_token),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {out}");
    assert_eq!(out["outcome"], "awaiting_approval");
    assert_eq!(
        out["approval"]["stages"][0]["approver_roles"],
        json!(["finance-role"])
    );
    let approval_id = out["approval"]["id"].as_str().unwrap().to_string();
    let approve_uri = format!("/api/ontologies/onto_p4/approvals/{approval_id}/approve");

    // 非角色成员不能审批；持有 finance-role 的 bob 可以审批并写回记录
    let (status, denied, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": ""})),
        Some(&alice_token),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "body: {denied}");
    assert_eq!(denied["error"]["code"], "NOT_AN_APPROVER");
    let (status, approved, _) = send(
        &app,
        Method::POST,
        &approve_uri,
        Some(json!({"approver": "", "note": "同意"})),
        Some(&bob_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {approved}");
    assert_eq!(approved["pending"], false);
    assert_eq!(approved["approval"]["status"], "approved");
    assert_eq!(approved["receipt"]["approved_by"], "bob");
    let (_, record, _) = send(
        &app,
        Method::GET,
        &format!("/api/ontologies/onto_p4/records/{rec_id}"),
        None,
        Some(&admin_token),
    )
    .await;
    assert_eq!(record["data"]["promised_date"], "2027-03-01");
}

// ---------- 6. OIDC/SSO 登录与强制改密拦截 ----------

#[tokio::test]
async fn sso_login_and_must_change_password_over_http() {
    let oidc = OidcConfig {
        issuer: "https://idp.example".into(),
        audience: "onto".into(),
        secret: "s3cret".into(),
        auto_provision: true,
    };
    let api_options = ApiOptions {
        oidc: oidc.clone(),
        expose_reset_code: true,
        ..ApiOptions::default()
    };
    let sso_app = app_with(false, AuthOptions::default(), api_options);
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 600;
    let sign = |claims: Value| sign_jwt_hs256(&claims, &oidc.secret).unwrap();
    let token = sign(json!({
        "sub": "sso-1",
        "email": "Sso@Example.com",
        "name": "SSO 用户",
        "iss": "https://idp.example",
        "aud": "onto",
        "exp": exp
    }));
    let (status, result, cookie) = send(
        &sso_app,
        Method::POST,
        "/api/auth/sso/login",
        Some(json!({"id_token": token, "remember_me": true})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {result}");
    assert_eq!(result["user"]["email"], "sso@example.com");
    assert!(result["refresh_token"].is_string());
    assert!(cookie.is_some());
    let sso_token = result["token"].as_str().unwrap().to_string();
    let (status, me, _) = send(
        &sso_app,
        Method::GET,
        "/api/auth/me",
        None,
        Some(&sso_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {me}");
    assert_eq!(me["user"]["email"], "sso@example.com");

    // 错签名 401；过期 401；未配置 400；未绑定且不自动建号 403 通过 options 关闭自动建号
    let bad = sign(json!({
        "sub": "sso-2", "email": "x@example.com", "iss": "https://idp.example",
        "aud": "onto", "exp": exp
    }));
    let bad_sig = format!("{bad}x");
    let resp = send(
        &sso_app,
        Method::POST,
        "/api/auth/sso/login",
        Some(json!({"id_token": bad_sig})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "INVALID_SSO_TOKEN");
    let expired = sign(json!({"sub": "sso-3", "email": "e@example.com", "exp": exp - 1000}));
    let resp = send(
        &sso_app,
        Method::POST,
        "/api/auth/sso/login",
        Some(json!({"id_token": expired})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SSO_TOKEN_EXPIRED");

    let unconfigured = app(false);
    let resp = send(
        &unconfigured,
        Method::POST,
        "/api/auth/sso/login",
        Some(json!({"id_token": token})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "OIDC_NOT_CONFIGURED");

    // 强制改密：管理员建号要求首次改密；未改密前业务写与被管接口 403 PASSWORD_CHANGE_REQUIRED
    let app_auth = app(true);
    let (_, admin, _) =
        create_user(&app_auth, "admin@example.com", "admin", "password123", None).await;
    assert_eq!(admin["is_admin"], true);
    let admin_token = login_token(&app_auth, "admin@example.com", "password123").await;
    let (status, evan, _) = send(
        &app_auth,
        Method::POST,
        "/api/auth/users",
        Some(json!({
            "email": "evan@example.com", "actor": "evan",
            "password": "Evan1234", "must_change_password": true
        })),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {evan}");
    assert_eq!(evan["must_change_password"], true);
    let evan_id = evan["id"].as_str().unwrap().to_string();
    let evan_token = login_token(&app_auth, "evan@example.com", "Evan1234").await;
    // /me 仍可访问（自助）
    let (status, me, _) = send(
        &app_auth,
        Method::GET,
        "/api/auth/me",
        None,
        Some(&evan_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {me}");
    assert_eq!(me["user"]["must_change_password"], true);

    // 准备一个本体供业务写
    let (status, _, _) = send(
        &app_auth,
        Method::PUT,
        "/api/ontologies/onto_p4",
        Some(p4_ontology()),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let record_uri = "/api/ontologies/onto_p4/records";
    let rec_body =
        json!({"object_type": "order", "data": {"name": "SO-M", "promised_date": "2027-01-10"}});
    let resp = send(
        &app_auth,
        Method::POST,
        record_uri,
        Some(rec_body.clone()),
        Some(&evan_token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "PASSWORD_CHANGE_REQUIRED");
    // 管理接口同样拦截
    let resp = send(
        &app_auth,
        Method::GET,
        "/api/auth/users",
        None,
        Some(&evan_token),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "PASSWORD_CHANGE_REQUIRED");

    // 自助改密（保留当前会话）后业务恢复
    let resp = send(
        &app_auth,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "wrong", "new_password": "Evan5678"})),
        Some(&evan_token),
    )
    .await;
    assert_error(&resp, StatusCode::BAD_REQUEST, "INVALID_CURRENT_PASSWORD");
    let (status, _, _) = send(
        &app_auth,
        Method::POST,
        "/api/auth/me/password",
        Some(json!({"current_password": "Evan1234", "new_password": "Evan5678"})),
        Some(&evan_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, rec, _) = send(
        &app_auth,
        Method::POST,
        record_uri,
        Some(rec_body),
        Some(&evan_token),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "body: {rec}");

    // 管理员重置口令 → 重新要求强制改密；旧会话已撤销
    let (status, _, _) = send(
        &app_auth,
        Method::POST,
        &format!("/api/auth/users/{evan_id}/password"),
        Some(json!({"new_password": "Evan9012"})),
        Some(&admin_token),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let resp = send(
        &app_auth,
        Method::GET,
        "/api/auth/me",
        None,
        Some(&evan_token),
    )
    .await;
    assert_error(&resp, StatusCode::UNAUTHORIZED, "SESSION_REVOKED");
    let (status, login_evan, _) =
        login_body(&app_auth, "evan@example.com", "Evan9012", json!({})).await;
    assert_eq!(status, StatusCode::OK, "body: {login_evan}");
    assert_eq!(login_evan["user"]["must_change_password"], true);
    let evan_token2 = login_evan["token"].as_str().unwrap().to_string();
    let resp = send(
        &app_auth,
        Method::POST,
        record_uri,
        Some(json!({"object_type": "order", "data": {"name": "SO-N", "promised_date": "2027-01-10"}})),
        Some(&evan_token2),
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "PASSWORD_CHANGE_REQUIRED");

    // 未绑定 + 关闭自动建号 → 403 SSO_USER_NOT_FOUND
    let no_provision = app_with(
        false,
        AuthOptions::default(),
        ApiOptions {
            oidc: OidcConfig {
                auto_provision: false,
                ..oidc.clone()
            },
            ..ApiOptions::default()
        },
    );
    let fresh = sign(json!({
        "sub": "sso-new", "email": "new@example.com", "iss": "https://idp.example",
        "aud": "onto", "exp": exp
    }));
    let resp = send(
        &no_provision,
        Method::POST,
        "/api/auth/sso/login",
        Some(json!({"id_token": fresh})),
        None,
    )
    .await;
    assert_error(&resp, StatusCode::FORBIDDEN, "SSO_USER_NOT_FOUND");
}
