//! 认证接口：组织、角色、成员、权限判定、用户、登录会话与审计。
//!
//! 只做参数解包、会话守卫与审计记账，业务规则（id 生成、去重、校验、匹配、密码哈希）全在
//! `onto-auth`。认证库独立成锁：这些 handler 只锁 `state.auth`，不触碰存储/执行器。
//!
//! 开启 [`crate::ApiOptions::require_auth`] 时，管理接口（组织/角色/成员/用户/审计）要求
//! **平台管理员**会话（首个无用户时创建的用户自动为管理员）；`check`、`login`、`refresh`、
//! `logout`、`me`、自助改密、会话列表/撤销、忘记密码与验证码保持对任意已登录用户或匿名开放
//! （自助接口始终要求有效会话）。
//!
//! 四期新增：成员单角色增删、用户删除/停用/启用、令牌刷新、登出其它设备、忘记密码验证码
//! 流程、算术验证码、OIDC/SSO 登录、审计哈希链校验/归档/导出、列表分页与模糊搜索。

use crate::auth_guard::{
    audit_actor, require_admin_from_headers, resolve_from_headers, token_from_headers,
};
use crate::{ApiError, ApiState, body_json, lock, query_params};
use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use onto_auth::{
    AuditVerification, AuthContext, AuthStore, CaptchaChallenge, CheckResult, LoginResult,
    Membership, NewOrganization, NewRole, NewUser, Organization, Role, UpdateOrganization,
    UpdateRole, UpdateUser, User,
};
use onto_store::Backend;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// 分页/模糊搜索查询参数（所有列表接口共用；`action` 仅审计使用）。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ListQuery {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub q: Option<String>,
    pub action: Option<String>,
}

fn query_needle(q: &ListQuery) -> Option<String> {
    q.q.as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
}

fn contains_needle(haystack: &str, needle: Option<&str>) -> bool {
    match needle {
        Some(n) => haystack.to_lowercase().contains(n),
        None => true,
    }
}

/// 内存过滤 + 分页：`total` 为过滤后总数，`count` 为本页条数；未给 `limit` 时返回全部。
fn list_page<T: Serialize>(
    rows: Vec<T>,
    query: &ListQuery,
    key: &str,
    keep: impl Fn(&T) -> bool,
) -> Value {
    let filtered: Vec<T> = rows.into_iter().filter(|r| keep(r)).collect();
    let total = filtered.len();
    let offset = query.offset.unwrap_or(0) as usize;
    let mut items: Vec<T> = filtered.into_iter().skip(offset).collect();
    let mut applied_limit = 0u32;
    if let Some(limit) = query.limit {
        applied_limit = limit.clamp(1, 500);
        items.truncate(applied_limit as usize);
    }
    let mut map = Map::new();
    map.insert("count".into(), json!(items.len()));
    map.insert("total".into(), json!(total));
    map.insert("offset".into(), json!(offset));
    if query.limit.is_some() {
        map.insert("limit".into(), json!(applied_limit));
    }
    map.insert(key.into(), json!(items));
    Value::Object(map)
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

/// 生成带 `onto_session` Cookie 的响应头（登录 / SSO / 刷新共用）。
fn session_cookie_headers(token: &str, ttl: i64) -> Result<HeaderMap, ApiError> {
    let cookie = format!(
        "onto_session={}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        token,
        ttl.max(0)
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
    Ok(headers)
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
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_orgs().map_err(ApiError::from_auth)?;
    let needle = query_needle(&q);
    let out = list_page(rows, &q, "organizations", |o| {
        contains_needle(
            &format!(
                "{} {} {} {}",
                o.id,
                o.name,
                o.description,
                o.parent_id.as_deref().unwrap_or("")
            ),
            needle.as_deref(),
        )
    });
    Ok(Json(out))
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
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_roles(&oid).map_err(ApiError::from_auth)?;
    let needle = query_needle(&q);
    let out = list_page(rows, &q, "roles", |r| {
        contains_needle(
            &format!(
                "{} {} {} {} {}",
                r.id,
                r.name,
                r.label,
                r.description,
                r.permissions.join(" ")
            ),
            needle.as_deref(),
        )
    });
    Ok(Json(out))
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
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_members(&oid).map_err(ApiError::from_auth)?;
    let needle = query_needle(&q);
    let out = list_page(rows, &q, "members", |m| {
        contains_needle(
            &format!("{} {}", m.actor, m.roles.join(" ")),
            needle.as_deref(),
        )
    });
    Ok(Json(out))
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

/// 给成员追加单个角色（成员不存在时创建，受成员配额限制）。
pub(crate) async fn add_member_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor, rid)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Json<Membership>, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let membership = auth
        .add_member_role(&oid, &actor, &rid)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.member.add_role",
        &format!("member:{oid}/{actor}"),
        &format!("role={rid}"),
    );
    Ok(Json(membership))
}

/// 从成员移除单个角色（未绑定 → 404 `ROLE_NOT_ASSIGNED`）。
pub(crate) async fn remove_member_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor, rid)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Json<Membership>, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let membership = auth
        .remove_member_role(&oid, &actor, &rid)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.member.remove_role",
        &format!("member:{oid}/{actor}"),
        &format!("role={rid}"),
    );
    Ok(Json(membership))
}

// ---------- 权限判定 ----------

#[derive(Debug, Deserialize)]
pub(crate) struct CheckBody {
    pub actor: String,
    pub permission: String,
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub object_type: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
    /// 也可用嵌套 `context` 传入；顶层同名字段优先。
    #[serde(default)]
    pub context: Option<AuthContext>,
}

/// 权限判定保持开放（不强求登录），供网关/调用方按 actor 校验；支持上下文与拒绝规则。
/// 每次判定写一条 `auth.check` 审计（`allowed`/`denied`）。
pub(crate) async fn check<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    body: Result<Json<CheckBody>, JsonRejection>,
) -> Result<Json<CheckResult>, ApiError> {
    let body = body_json(body)?;
    let base = body.context.unwrap_or_default();
    let ctx = AuthContext {
        object_type: body.object_type.or(base.object_type),
        department: body.department.or(base.department),
        resource: body.resource.or(base.resource),
        fields: if body.fields.is_empty() {
            base.fields
        } else {
            body.fields
        },
    };
    let auth = lock(&state.auth)?;
    let result = auth
        .check_with_context(
            &body.actor,
            &body.permission,
            body.organization_id.as_deref(),
            &ctx,
        )
        .map_err(ApiError::from_auth)?;
    let auditor = audit_actor(&auth, &headers);
    let _ = auth.record_check_audit(&auditor, &result, body.organization_id.as_deref());
    Ok(Json(result))
}

// ---------- 用户 ----------

/// 列表响应：`{"count": n, "users": [...]}`，不含密码材料；支持分页与模糊搜索（邮箱/名称/actor）。
pub(crate) async fn list_users<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let rows = auth.list_users().map_err(ApiError::from_auth)?;
    let needle = query_needle(&q);
    let out = list_page(rows, &q, "users", |u| {
        contains_needle(
            &format!("{} {} {}", u.email, u.name, u.actor),
            needle.as_deref(),
        )
    });
    Ok(Json(out))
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

/// 局部更新用户：`name`、`is_admin`、`disabled`、`must_change_password`；
/// 不能降级或停用最后一个可用管理员（409 `LAST_ADMIN`）。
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
        &format!(
            "name={} is_admin={} disabled={} must_change_password={}",
            user.name, user.is_admin, user.disabled, user.must_change_password
        ),
    );
    Ok(Json(user))
}

/// 停用用户（等价于 PATCH `disabled: true`）：立即撤销其全部会话与刷新令牌。
pub(crate) async fn disable_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<User>, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let user = auth
        .update_user(
            &uid,
            UpdateUser {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.disable",
        &format!("user:{}", user.id),
        "",
    );
    Ok(Json(user))
}

/// 启用用户（等价于 PATCH `disabled: false`）。
pub(crate) async fn enable_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<User>, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let user = auth
        .update_user(
            &uid,
            UpdateUser {
                disabled: Some(false),
                ..Default::default()
            },
        )
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.enable",
        &format!("user:{}", user.id),
        "",
    );
    Ok(Json(user))
}

/// 删除用户：不能删当前登录用户（400 `CANNOT_DELETE_SELF`）或最后一个可用管理员（409 `LAST_ADMIN`）。
pub(crate) async fn delete_user<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let requester_id = match resolve_from_headers(&auth, &headers) {
        Ok((_session, requester)) => requester.id,
        Err(err) => {
            if state.options.require_auth {
                return Err(err);
            }
            String::new()
        }
    };
    auth.delete_user(&uid, &requester_id)
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.user.delete",
        &format!("user:{uid}"),
        "",
    );
    Ok(StatusCode::NO_CONTENT)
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

// ---------- 忘记密码 ----------

#[derive(Debug, Deserialize)]
pub(crate) struct ForgotPasswordBody {
    pub email: String,
}

/// 忘记密码：为邮箱对应用户生成一次性 6 位验证码（15 分钟、最多 5 次尝试）。
/// 未知邮箱不泄露，统一返回 `{"sent": true}`；开发/联调模式（`expose_reset_code`）在响应里回显 `code`。
pub(crate) async fn forgot_password<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<ForgotPasswordBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let issued = auth
        .create_password_reset(&body.email)
        .map_err(ApiError::from_auth)?;
    let mut out = json!({"sent": true, "expires_in": 900});
    if state.options.expose_reset_code
        && let Some((code, user_id)) = issued
    {
        out["code"] = json!(code);
        out["user_id"] = json!(user_id);
    }
    Ok(Json(out))
}

#[derive(Debug, Deserialize)]
pub(crate) struct ResetWithCodeBody {
    pub email: String,
    pub code: String,
    pub new_password: String,
}

/// 用邮箱 + 验证码重置口令：成功后撤销该用户全部会话并写 `auth.password.reset` 审计；204。
pub(crate) async fn reset_password_with_code<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<ResetWithCodeBody>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    auth.reset_password_with_code(&body.email, &body.code, &body.new_password)
        .map_err(ApiError::from_auth)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 会话 ----------

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SessionsQuery {
    pub user_id: Option<String>,
}

/// 会话列表：默认列当前用户自己的会话（含已撤销，`created_at DESC`）；管理员可带 `user_id` 查他人。
pub(crate) async fn list_sessions<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<SessionsQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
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
    let mut map = Map::new();
    map.insert("count".into(), json!(rows.len()));
    map.insert("sessions".into(), json!(rows));
    map.insert("current_session_id".into(), json!(session.id));
    Ok(Json(Value::Object(map)))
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

/// 登出其它设备：撤销当前用户除当前会话外的全部会话与刷新令牌。
pub(crate) async fn logout_others<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let mut auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, &headers)?;
    let revoked = auth
        .revoke_all_sessions(&user.id, &user.id, user.is_admin, Some(&session.id))
        .map_err(ApiError::from_auth)?;
    Ok(Json(json!({"revoked": revoked})))
}

/// 批量撤销某用户全部会话（管理员可指定他人；非管理员只能操作自己）。
pub(crate) async fn revoke_user_sessions<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(uid): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let mut auth = lock(&state.auth)?;
    let (_session, user) = resolve_from_headers(&auth, &headers)?;
    let revoked = auth
        .revoke_all_sessions(&uid, &user.id, user.is_admin, None)
        .map_err(ApiError::from_auth)?;
    Ok(Json(json!({"revoked": revoked})))
}

// ---------- 登录会话 ----------

#[derive(Debug, Deserialize)]
pub(crate) struct LoginBody {
    pub email: String,
    pub password: String,
    /// 记住我：刷新令牌有效期延长至 30 天。
    #[serde(default)]
    pub remember_me: bool,
    #[serde(default)]
    pub captcha_id: Option<String>,
    #[serde(default)]
    pub captcha_answer: Option<String>,
}

pub(crate) async fn login<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<LoginBody>, JsonRejection>,
) -> Result<(HeaderMap, Json<LoginResult>), ApiError> {
    let body = body_json(body)?;
    let captcha = match (body.captcha_id.as_deref(), body.captcha_answer.as_deref()) {
        (Some(id), Some(answer)) => Some((id, answer)),
        _ => None,
    };
    let mut auth = lock(&state.auth)?;
    let result = auth
        .login_with_captcha(
            &body.email,
            &body.password,
            state.options.session_ttl_seconds,
            body.remember_me,
            captcha,
        )
        .map_err(ApiError::from_auth)?;
    let headers = session_cookie_headers(&result.token, result.session.ttl_seconds)?;
    Ok((headers, Json(result)))
}

#[derive(Debug, Deserialize)]
pub(crate) struct RefreshBody {
    pub refresh_token: String,
}

/// 用刷新令牌换取新的访问令牌与刷新令牌（旋转旧刷新令牌），并下发新 Cookie。
pub(crate) async fn refresh_session<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<RefreshBody>, JsonRejection>,
) -> Result<(HeaderMap, Json<LoginResult>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let result = auth
        .refresh_session(&body.refresh_token, state.options.session_ttl_seconds)
        .map_err(ApiError::from_auth)?;
    let headers = session_cookie_headers(&result.token, result.session.ttl_seconds)?;
    Ok((headers, Json(result)))
}

/// 算术验证码挑战（连续登录失败达到阈值后要求）。
pub(crate) async fn captcha<B: Backend + Send>(
    State(state): State<ApiState<B>>,
) -> Result<Json<CaptchaChallenge>, ApiError> {
    let mut auth = lock(&state.auth)?;
    auth.create_captcha().map(Json).map_err(ApiError::from_auth)
}

#[derive(Debug, Deserialize)]
pub(crate) struct SsoLoginBody {
    pub id_token: String,
    #[serde(default)]
    pub remember_me: bool,
    #[serde(default)]
    pub provider: Option<String>,
}

/// OIDC/SSO 登录：校验 HS256 ID Token，按 `provider + sub` 绑定或按邮箱找到/自动创建本地账号，签发会话。
pub(crate) async fn sso_login<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<SsoLoginBody>, JsonRejection>,
) -> Result<(HeaderMap, Json<LoginResult>), ApiError> {
    let body = body_json(body)?;
    let claims = onto_auth::verify_jwt_hs256(&body.id_token, &state.options.oidc)
        .map_err(ApiError::from_auth)?;
    let provider = body
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or("oidc")
        .to_string();
    let mut auth = lock(&state.auth)?;
    let result = auth
        .login_with_sso(
            &provider,
            &claims,
            state.options.oidc.auto_provision,
            state.options.session_ttl_seconds,
            body.remember_me,
        )
        .map_err(ApiError::from_auth)?;
    let headers = session_cookie_headers(&result.token, result.session.ttl_seconds)?;
    Ok((headers, Json(result)))
}

pub(crate) async fn me<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, &headers)?;
    Ok(Json(json!({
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

/// 查询审计（分页 + action 精确过滤 + q 模糊搜索 actor/action/resource/detail/outcome）。
pub(crate) async fn list_audit<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let limit = q.limit.unwrap_or(100);
    let offset = q.offset.unwrap_or(0);
    let (rows, total) = auth
        .list_audit_page(limit, offset, q.action.as_deref(), q.q.as_deref())
        .map_err(ApiError::from_auth)?;
    let mut map = Map::new();
    map.insert("count".into(), json!(rows.len()));
    map.insert("total".into(), json!(total));
    map.insert("limit".into(), json!(limit));
    map.insert("offset".into(), json!(offset));
    map.insert("audit".into(), json!(rows));
    Ok(Json(Value::Object(map)))
}

/// 校验归档 + 当前审计的完整哈希链。
pub(crate) async fn verify_audit<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
) -> Result<Json<AuditVerification>, ApiError> {
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    auth.verify_audit_chain()
        .map(Json)
        .map_err(ApiError::from_auth)
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ArchiveAuditBody {
    /// 归档早于该时间（ISO）的审计；省略或 `null` 表示全部归档。
    #[serde(default)]
    pub before: Option<String>,
}

/// 归档审计：把 `before` 之前的当前审计搬到归档表，返回归档条数。
pub(crate) async fn archive_audit<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    body: Result<Json<ArchiveAuditBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let archived = auth
        .archive_audit(body.before.as_deref())
        .map_err(ApiError::from_auth)?;
    record(
        &auth,
        &headers,
        "auth.audit.archive",
        "audit:all",
        &format!(
            "archived={archived} before={}",
            body.before.as_deref().unwrap_or("-")
        ),
    );
    Ok(Json(json!({"archived": archived})))
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ExportQuery {
    pub format: Option<String>,
}

/// 导出完整审计（含归档），`format=json`（默认）或 `csv`；带附件下载头。
pub(crate) async fn export_audit<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    headers: HeaderMap,
    query: Result<Query<ExportQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let q = query_params(query)?;
    let format = q.format.unwrap_or_else(|| "json".into());
    let auth = lock(&state.auth)?;
    ensure_admin_when_enforced(&state, &auth, &headers)?;
    let (body, content_type, extension) = match format.trim().to_ascii_lowercase().as_str() {
        "json" => (
            auth.export_audit_json().map_err(ApiError::from_auth)?,
            "application/json; charset=utf-8",
            "json",
        ),
        "csv" => (
            auth.export_audit_csv().map_err(ApiError::from_auth)?,
            "text/csv; charset=utf-8",
            "csv",
        ),
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "INVALID_FORMAT",
                format!("format 只能是 json 或 csv，收到 {other}"),
            ));
        }
    };
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    let disposition = format!("attachment; filename=\"onto-audit.{extension}\"");
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}
