//! 认证接口：组织、角色、成员、权限判定、用户、登录会话与审计。
//!
//! 只做参数解包、会话守卫与审计记账，业务规则（id 生成、去重、校验、匹配、密码哈希）全在
//! `onto-auth`。认证库独立成锁：这些 handler 只锁 `state.auth`，不触碰存储/执行器。
//!
//! 开启 [`crate::ApiOptions::require_auth`] 时，管理接口（组织/角色/成员/用户/审计）要求
//! **平台管理员**会话（首个无用户时创建的用户自动为管理员）；`check`、`login`、`logout`、
//! `me`、自助改密与会话列表/撤销保持对任意已登录用户开放（自助接口始终要求有效会话）。

use crate::auth_guard::{
    audit_actor, require_admin_from_headers, resolve_from_headers, token_from_headers,
};
use crate::{ApiError, ApiState, body_json, lock, query_params};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use onto_auth::{
    AuthStore, CheckResult, LoginResult, Membership, NewOrganization, NewRole, NewUser,
    Organization, Role, UpdateOrganization, UpdateRole, UpdateUser, User,
};
use onto_store::Backend;
use serde::{Deserialize, Serialize};

/// 列表响应：`{"count": n, "<key>": [...]}`，`count` 由实际条数计算。
fn count_of<T: Serialize>(key: &str, rows: Vec<T>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("count".into(), serde_json::json!(rows.len()));
    map.insert(key.into(), serde_json::json!(rows));
    serde_json::Value::Object(map)
}

/// 开启强制鉴权时要求平台管理员会话；关闭时放行（本地开发/演示模式）。
fn ensure_admin_when_enforced<B: Backend + Send>(
    state: &ApiState<B>,
    auth: &AuthStore,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    if state.options.require_auth {
        require_admin_from_headers(auth, headers)?;
    }
    Ok(())
}

/// 尽力写一条成功审计：actor 从会话推导，失败不影响响应。
fn record(auth: &AuthStore, headers: &HeaderMap, action: &str, resource: &str, detail: &str) {
    let actor = audit_actor(auth, headers);
    let _ = auth.record_audit(&actor, action, resource, "ok", detail);
}

// ---------- 组织 ----------

pub(crate) async fn create_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    body: Result<Json<NewOrganization>, JsonRejection>,
) -> Result<(StatusCode, Json<Organization>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let org = auth.create_org(body).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.org.create",
        &format!("organization:{}", org.id),
        &format!("name={}", org.name),
    );
    Ok((StatusCode::CREATED, Json(org)))
}

pub(crate) async fn list_orgs<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_orgs().map_err(ApiError::from_auth)?;
    Ok(Json(count_of("organizations", rows)))
}

pub(crate) async fn get_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Organization>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.get_org(&oid).map(Json).map_err(ApiError::from_auth)
}

pub(crate) async fn update_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
    body: Result<Json<UpdateOrganization>, JsonRejection>,
) -> Result<Json<Organization>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let org = auth.update_org(&oid, body).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.org.update",
        &format!("organization:{}", org.id),
        &format!("name={}", org.name),
    );
    Ok(Json(org))
}

pub(crate) async fn delete_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.delete_org(&oid).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.org.delete",
        &format!("organization:{oid}"),
        "",
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 角色 ----------

pub(crate) async fn create_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
    body: Result<Json<NewRole>, JsonRejection>,
) -> Result<(StatusCode, Json<Role>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let role = auth.create_role(&oid, body).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.role.create",
        &format!("role:{}", role.id),
        &format!("org={} name={}", role.organization_id, role.name),
    );
    Ok((StatusCode::CREATED, Json(role)))
}

pub(crate) async fn list_roles<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_roles(&oid).map_err(ApiError::from_auth)?;
    Ok(Json(count_of("roles", rows)))
}

pub(crate) async fn get_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Role>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.get_role(&oid, &rid)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn update_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<UpdateRole>, JsonRejection>,
) -> Result<Json<Role>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let role = auth
        .update_role(&oid, &rid, body)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.role.update",
        &format!("role:{rid}"),
        &format!("org={} name={}", role.organization_id, role.name),
    );
    Ok(Json(role))
}

pub(crate) async fn delete_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.delete_role(&oid, &rid).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.role.delete",
        &format!("role:{rid}"),
        &format!("org={oid}"),
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 成员 ----------

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SetMemberRolesBody {
    #[serde(default)]
    pub roles: Vec<String>,
}

pub(crate) async fn set_member_roles<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<SetMemberRolesBody>, JsonRejection>,
) -> Result<Json<Membership>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let membership = auth
        .set_member_roles(&oid, &actor, body.roles)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.member.set",
        &format!("member:{oid}/{actor}"),
        &format!("roles={}", membership.roles.len()),
    );
    Ok(Json(membership))
}

pub(crate) async fn list_members<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_members(&oid).map_err(ApiError::from_auth)?;
    Ok(Json(count_of("members", rows)))
}

pub(crate) async fn get_member<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Membership>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.get_member(&oid, &actor)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn remove_member<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.remove_member(&oid, &actor)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.member.remove",
        &format!("member:{oid}/{actor}"),
        "",
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 权限判定 ----------

#[derive(Debug, Deserialize)]
pub(crate) struct CheckBody {
    pub actor: String,
    pub permission: String,
    #[serde(default)]
    pub organization_id: Option<String>,
}

/// 权限判定保持开放（不强求登录），供网关/调用方按 actor 校验。
pub(crate) async fn check<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<CheckBody>, JsonRejection>,
) -> Result<Json<CheckResult>, ApiError> {
    let body = body_json(body)?;
    let auth = lock(&state.auth)?;
    auth.check(
        &body.actor,
        &body.permission,
        body.organization_id.as_deref(),
    )
    .map(Json)
    .map_err(ApiError::from_auth)
}

// ---------- 用户 ----------

/// 列表响应：`{"count": n, "users": [...]}`，不含密码材料。
pub(crate) async fn list_users<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_users().map_err(ApiError::from_auth)?;
    Ok(Json(count_of("users", rows)))
}

/// 建用户：强制鉴权时，库里还没有任何用户允许无令牌引导建首个账号（自动成为平台管理员），
/// 其余情况要求平台管理员会话。
pub(crate) async fn create_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    body: Result<Json<NewUser>, JsonRejection>,
) -> Result<(StatusCode, Json<User>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    if state.options.require_auth {
        let users_empty = auth.list_users().map_err(ApiError::from_auth)?.is_empty();
        if !users_empty {
            require_admin_from_headers(&auth, &headers)?;
        }
    }
    let user = auth.create_user(body).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.create",
        &format!("user:{}", user.id),
        &format!(
            "email={} actor={} is_admin={}",
            user.email, user.actor, user.is_admin
        ),
    );
    Ok((StatusCode::CREATED, Json(user)))
}

/// 读取单个用户（强制鉴权下仅管理员）。
pub(crate) async fn get_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<User>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.get_user(&uid).map(Json).map_err(ApiError::from_auth)
}

/// 局部更新用户：`name` 与 `is_admin`；不能降级最后一个管理员（409 `LAST_ADMIN`）。
pub(crate) async fn update_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
    body: Result<Json<UpdateUser>, JsonRejection>,
) -> Result<Json<User>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let user = auth.update_user(&uid, body).map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.update",
        &format!("user:{}", user.id),
        &format!("name={} is_admin={}", user.name, user.is_admin),
    );
    Ok(Json(user))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ResetPasswordBody {
    pub new_password: String,
}

/// 管理员重置指定用户口令：撤销该用户全部会话；204。
pub(crate) async fn reset_password<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ResetPasswordBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.set_password(&uid, &body.new_password)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.password.reset",
        &format!("user:{uid}"),
        "",
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChangePasswordBody {
    pub current_password: String,
    pub new_password: String,
}

/// 自助改密：始终要求有效会话；保留当前会话、撤销该用户其它会话；204。
pub(crate) async fn change_password<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    body: Result<Json<ChangePasswordBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, &headers)?;
    auth.change_password(
        &user.id,
        &body.current_password,
        &body.new_password,
        &session.id,
    )
    .map_err(ApiError::from_auth)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SessionsQuery {
    pub user_id: Option<String>,
}

/// 会话列表：默认列当前用户自己的会话（含已撤销，`created_at DESC`）；管理员可带 `user_id` 查他人。
pub(crate) async fn list_sessions<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<SessionsQuery>, QueryRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, &headers)?;
    let target = q.user_id.unwrap_or_else(|| user.id.clone());
    if target != user.id && !user.is_admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ADMIN_REQUIRED",
            "只能查看自己的会话",
        ));
    }
    let rows = auth.list_sessions(&target).map_err(ApiError::from_auth)?;
    let mut map = serde_json::Map::new();
    map.insert("count".into(), serde_json::json!(rows.len()));
    map.insert("sessions".into(), serde_json::json!(rows));
    map.insert("current_session_id".into(), serde_json::json!(session.id));
    Ok(Json(serde_json::Value::Object(map)))
}

/// 撤销指定会话：本人或平台管理员；204（幂等）。
pub(crate) async fn revoke_session<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(sid): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    let (_session, user) = resolve_from_headers(&auth, &headers)?;
    auth.revoke_session(&sid, &user.id, user.is_admin)
        .map_err(ApiError::from_auth)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 登录会话 ----------

#[derive(Debug, Deserialize)]
pub(crate) struct LoginBody {
    pub email: String,
    pub password: String,
}

pub(crate) async fn login<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<LoginBody>, JsonRejection>,
) -> Result<(HeaderMap, Json<LoginResult>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let result = auth
        .login(
            &body.email,
            &body.password,
            state.options.session_ttl_seconds,
        )
        .map_err(ApiError::from_auth)?;
    let ttl = state.options.session_ttl_seconds.max(0);
    let cookie = format!(
        "onto_session={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={ttl}",
        result.token
    );
    let value = HeaderValue::from_str(&cookie).map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INVALID_COOKIE",
            "生成会话 Cookie 失败",
        )
    })?;
    let mut headers = HeaderMap::new();
    headers.insert(header::SET_COOKIE, value);
    Ok((headers, Json(result)))
}

pub(crate) async fn me<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, &headers)?;
    Ok(Json(serde_json::json!({
        "user": user,
        "session": session,
    })))
}

/// 登出：有令牌则撤销（幂等），并下发清 Cookie 的 `Set-Cookie`，返回 204。
pub(crate) async fn logout<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    let mut auth = lock(&state.auth)?;
    if let Some(token) = token_from_headers(&headers) {
        let _ = auth.logout(&token);
    }
    let mut out = HeaderMap::new();
    out.insert(
        header::SET_COOKIE,
        HeaderValue::from_static("onto_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
    );
    Ok((StatusCode::NO_CONTENT, out))
}

// ---------- 审计 ----------

#[derive(Debug, Default, Deserialize)]
pub(crate) struct AuditQuery {
    pub limit: Option<u32>,
    pub action: Option<String>,
}

pub(crate) async fn list_audit<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<AuditQuery>, QueryRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth
        .list_audit(q.limit.unwrap_or(100), q.action.as_deref())
        .map_err(ApiError::from_auth)?;
    Ok(Json(count_of("audit", rows)))
}
