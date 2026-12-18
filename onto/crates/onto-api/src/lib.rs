//! onto-api：本体服务的 HTTP 接口。
//!
//! 把 [`onto_store::Backend`] 的四组能力暴露成 REST：本体定义（保存 / 读取 / 版本差异）、
//! 对象实例（增删改查与局部更新）、关系（添加 / 按 as-of 遍历）、来源血缘。
//! 校验与唯一性都在 `onto-core` / `onto-store`，这一层只做路由、参数解包与错误码映射，
//! 不复制任何业务规则。
//!
//! 组织/角色/成员与权限判定由 `onto-auth` 提供，接口在 `/api/auth/*`，独立 SQLite。
//!
//! 账号与会话（也在 `/api/auth/*`）：`POST /api/auth/users` 建账号（首个用户自动为平台管理员）、
//! `POST /api/auth/login` 签发会话令牌（响应体 `token` 只在登录时出现一次，同时写
//! `Set-Cookie: onto_session=...; HttpOnly; SameSite=Lax; Max-Age=<ttl>`），后续请求用
//! `Authorization: Bearer <token>` 或 `onto_session` Cookie 识别身份；`GET /api/auth/me` 查看当前会话、
//! `POST /api/auth/logout` 幂等撤销并清 Cookie、`GET /api/auth/audit` 查询审计（登录/登出/账号与组织写操作）。
//!
//! 三期账号治理：`GET/PATCH /api/auth/users/{uid}`、`POST /api/auth/users/{uid}/password`（管理员重置）、
//! `POST /api/auth/me/password`（自助改密，撤销其它会话）、`GET /api/auth/sessions` 与
//! `DELETE /api/auth/sessions/{sid}`（列出/撤销会话）；角色支持 `inherits` 权限继承（防环）。
//!
//! 是否强制鉴权由 [`ApiOptions::require_auth`] 控制（服务入口读 `ONTO_AUTH_REQUIRED`）：
//! 为真时，业务写接口（本体、实例、关系、执行、审批、补偿）要求有效会话，认证管理接口
//! （组织/角色/成员/用户/审计）要求**平台管理员**会话（403 `ADMIN_REQUIRED`）；执行/审批的
//! actor、approver 由会话推导（请求体留空取会话身份，填了别的身份返回 403 `ACTOR_MISMATCH`）；
//! 业务读接口与 `/api/auth/check` 保持开放；自助改密与会话管理要求任意有效会话。登录会话有效期由
//! [`ApiOptions::session_ttl_seconds`] 控制（`ONTO_SESSION_TTL`）。
//!
//! 多级会签：`POST .../approvals/{aid}/approve` 在某级通过后若还有后续审批级，返回 202 与
//! `{"approval": ..., "pending": true}`（无 `receipt`，记录仍锁定）；最终级通过返回 200 与
//! `{"approval": ..., "receipt": ..., "pending": false}` 并写回记录。
//!
//! 统一错误外壳：`{"error":{"code":"...","message":"...","issues":[...]}}`。

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use onto_auth::{AuthError, AuthStore};
use onto_core::{Diff, Issue, Ontology, Severity, diff};
use onto_exec::ledger::{ApprovalRequest, Receipt};
use onto_exec::{
    BatchItem, BatchRequest, BatchResult, Compensation, ExecError, ExecOutcome, ExecuteRequest,
    Executor,
};
use onto_store::{Backend, Direction, Neighbor, Provenance, Record, Relation, StoreError};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, MutexGuard};

/// 共享存储句柄。关系型驱动（如 SQLite）不是 `Sync`，用 `Mutex` 串行化写入路径；
/// 换 PostgreSQL / MySQL 后可以把锁收到事务里。
pub type Shared<B> = Arc<Mutex<B>>;

/// 共享执行器句柄（账本连接同样不是 `Sync`）。
pub type SharedExec = Arc<Mutex<Executor>>;

/// 共享认证存储句柄（独立 SQLite，与存储、执行器互不嵌套加锁）。
pub type SharedAuth = Arc<Mutex<AuthStore>>;

/// 路由级选项：是否强制鉴权与登录会话有效期。
#[derive(Debug, Clone, Copy)]
pub struct ApiOptions {
    /// 为真时：业务写接口与认证管理接口要求有效会话；actor/approver 由会话推导，不能冒名。
    pub require_auth: bool,
    /// 登录会话有效期（秒）。
    pub session_ttl_seconds: i64,
}

impl Default for ApiOptions {
    fn default() -> Self {
        Self {
            require_auth: false,
            session_ttl_seconds: onto_auth::DEFAULT_SESSION_TTL_SECONDS,
        }
    }
}

/// 路由状态：对象存储 + 动作执行器 + 认证存储 + 路由选项。加锁顺序固定为「先执行器、后存储」；
/// auth 独立成锁，不在持有它时再锁存储/执行器，反之亦然。
pub struct ApiState<B> {
    pub store: Shared<B>,
    pub exec: SharedExec,
    pub auth: SharedAuth,
    pub options: ApiOptions,
}

impl<B> Clone for ApiState<B> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            exec: self.exec.clone(),
            auth: self.auth.clone(),
            options: self.options,
        }
    }
}

/// 路由表（默认 [`ApiOptions`]：不强制鉴权）。`B` 是任意 [`Backend`] 实现。
pub fn router<B>(store: Shared<B>, exec: SharedExec, auth: SharedAuth) -> Router
where
    B: Backend + Send + 'static,
{
    router_with_options(store, exec, auth, ApiOptions::default())
}

/// 带选项的路由表：`B` 是任意 [`Backend`] 实现，测试用内存 SQLite，生产换驱动即可。
pub fn router_with_options<B>(
    store: Shared<B>,
    exec: SharedExec,
    auth: SharedAuth,
    options: ApiOptions,
) -> Router
where
    B: Backend + Send + 'static,
{
    let state = ApiState {
        store,
        exec,
        auth,
        options,
    };
    Router::new()
        .route("/health", get(health))
        .route("/api/ontologies", get(list_ontologies))
        .route("/api/ontologies/{id}", get(get_ontology).put(save_ontology))
        .route("/api/ontologies/{id}/diff", post(diff_ontology))
        .route(
            "/api/ontologies/{id}/records",
            get(list_records).post(insert_record),
        )
        .route(
            "/api/ontologies/{id}/records/{rid}",
            get(get_record).patch(update_record).delete(delete_record),
        )
        .route(
            "/api/ontologies/{id}/records/{rid}/provenance",
            get(get_provenance),
        )
        .route(
            "/api/ontologies/{id}/records/{rid}/neighbors",
            get(get_neighbors),
        )
        .route("/api/ontologies/{id}/relations", post(add_relation))
        .route(
            "/api/ontologies/{id}/actions/{aid}/execute",
            post(execute_action),
        )
        .route(
            "/api/ontologies/{id}/actions/{aid}/execute-batch",
            post(execute_batch),
        )
        .route("/api/ontologies/{id}/receipts", get(list_receipts))
        .route(
            "/api/ontologies/{id}/receipts/{key}/compensate",
            post(compensate_action),
        )
        .route("/api/ontologies/{id}/approvals", get(list_approvals))
        .route(
            "/api/ontologies/{id}/approvals/{aid}/approve",
            post(approve_action),
        )
        .route(
            "/api/ontologies/{id}/approvals/{aid}/reject",
            post(reject_action),
        )
        // 认证：组织 / 角色 / 成员 / 权限判定（独立 SQLite）
        .route(
            "/api/auth/organizations",
            get(auth_routes::list_orgs).post(auth_routes::create_org),
        )
        .route(
            "/api/auth/organizations/{oid}",
            get(auth_routes::get_org)
                .patch(auth_routes::update_org)
                .delete(auth_routes::delete_org),
        )
        .route(
            "/api/auth/organizations/{oid}/roles",
            get(auth_routes::list_roles).post(auth_routes::create_role),
        )
        .route(
            "/api/auth/organizations/{oid}/roles/{rid}",
            get(auth_routes::get_role)
                .patch(auth_routes::update_role)
                .delete(auth_routes::delete_role),
        )
        .route(
            "/api/auth/organizations/{oid}/members",
            get(auth_routes::list_members),
        )
        .route(
            "/api/auth/organizations/{oid}/members/{actor}",
            get(auth_routes::get_member)
                .put(auth_routes::set_member_roles)
                .delete(auth_routes::remove_member),
        )
        .route("/api/auth/check", post(auth_routes::check))
        // 账号、登录会话与审计（独立 SQLite）
        .route(
            "/api/auth/users",
            get(auth_routes::list_users).post(auth_routes::create_user),
        )
        .route(
            "/api/auth/users/{uid}",
            get(auth_routes::get_user).patch(auth_routes::update_user),
        )
        .route(
            "/api/auth/users/{uid}/password",
            post(auth_routes::reset_password),
        )
        .route("/api/auth/login", post(auth_routes::login))
        .route("/api/auth/me", get(auth_routes::me))
        .route("/api/auth/me/password", post(auth_routes::change_password))
        .route("/api/auth/logout", post(auth_routes::logout))
        .route("/api/auth/sessions", get(auth_routes::list_sessions))
        .route(
            "/api/auth/sessions/{sid}",
            delete(auth_routes::revoke_session),
        )
        .route("/api/auth/audit", get(auth_routes::list_audit))
        .fallback(route_not_found)
        .with_state(state)
}

mod auth_guard;
mod auth_routes;

use auth_guard::{require_actor, require_session_if_enforced};

// ---------- 请求体 ----------

#[derive(Debug, Deserialize)]
pub struct InsertRecordBody {
    pub object_type: String,
    #[serde(default)]
    pub data: Map<String, Value>,
    #[serde(default)]
    pub provenance: Vec<Provenance>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRecordBody {
    pub patch: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
pub struct AddRelationBody {
    pub relation_type: String,
    pub source_id: String,
    pub target_id: String,
    #[serde(default)]
    pub data: Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub object_type: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteBody {
    pub record_id: String,
    #[serde(default)]
    pub params: Map<String, Value>,
    pub request_key: String,
    pub actor: String,
    /// 智能体发起时置真，触发 AI 治理（暴露范围与人工确认）。
    #[serde(default)]
    pub as_agent: bool,
}

#[derive(Debug, Deserialize)]
pub struct BatchExecuteItem {
    pub record_id: String,
    #[serde(default)]
    pub params: Map<String, Value>,
    pub request_key: String,
}

#[derive(Debug, Deserialize)]
pub struct BatchExecuteBody {
    pub actor: String,
    /// 智能体发起时置真，触发 AI 治理（与单条执行一致）。
    #[serde(default)]
    pub as_agent: bool,
    #[serde(default)]
    pub items: Vec<BatchExecuteItem>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CompensateBody {
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Deserialize)]
pub struct DecideBody {
    pub approver: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct NeighborQuery {
    pub relation_type: Option<String>,
    pub direction: Option<String>,
    pub as_of: Option<String>,
}

// ---------- 错误 ----------

/// 统一的 HTTP 错误：状态码 + 稳定错误码 + 可读文案 + 可选校验问题清单。
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: String,
    message: String,
    issues: Vec<Issue>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            issues: Vec::new(),
        }
    }

    /// 执行层错误已经带 HTTP 语义（状态码 + 稳定错误码 + issues），直接透传。
    pub fn from_exec(err: ExecError) -> Self {
        Self {
            status: StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code: err.code,
            message: err.message,
            issues: err.issues,
        }
    }

    /// 把认证层错误透传成 HTTP 语义（状态码 + 稳定错误码 + 文案）。
    pub fn from_auth(err: AuthError) -> Self {
        Self {
            status: StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            code: err.code,
            message: err.message,
            issues: Vec::new(),
        }
    }

    /// 把存储层错误映射成 HTTP 语义：校验 422、非法输入 400、找不到 404、冲突 409、底层 500。
    pub fn from_store(err: StoreError) -> Self {
        match err {
            StoreError::Issues(issues) => {
                let text: Vec<String> = issues
                    .iter()
                    .filter(|i| i.severity == Severity::Error)
                    .map(|i| format!("{}: {}", i.path, i.message))
                    .collect();
                let message = if text.is_empty() {
                    "校验未通过".to_string()
                } else {
                    text.join("；")
                };
                Self {
                    status: StatusCode::UNPROCESSABLE_ENTITY,
                    code: "VALIDATION_FAILED".into(),
                    message,
                    issues,
                }
            }
            StoreError::Invalid(m) => Self::new(StatusCode::BAD_REQUEST, "INVALID", m),
            StoreError::NotFound(m) => Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", m),
            StoreError::Conflict { code, message } => {
                Self::new(StatusCode::CONFLICT, code.to_uppercase(), message)
            }
            StoreError::Backend(m) => {
                Self::new(StatusCode::INTERNAL_SERVER_ERROR, "BACKEND_ERROR", m)
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({"code": self.code, "message": self.message});
        if !self.issues.is_empty() {
            error["issues"] = json!(self.issues);
        }
        (self.status, Json(json!({"error": error}))).into_response()
    }
}

async fn route_not_found(uri: axum::http::Uri) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "ROUTE_NOT_FOUND",
        format!("没有这个接口：{uri}"),
    )
}

// ---------- 解包助手 ----------

pub(crate) fn body_json<T: DeserializeOwned>(
    body: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiError> {
    body.map(|Json(v)| v)
        .map_err(|rej| ApiError::new(StatusCode::BAD_REQUEST, "INVALID_JSON", rej.body_text()))
}

pub(crate) fn query_params<T: DeserializeOwned>(
    query: Result<Query<T>, QueryRejection>,
) -> Result<T, ApiError> {
    query
        .map(|Query(v)| v)
        .map_err(|rej| ApiError::new(StatusCode::BAD_REQUEST, "INVALID_QUERY", rej.body_text()))
}

pub(crate) fn lock<'a, B>(state: &'a Shared<B>) -> Result<MutexGuard<'a, B>, ApiError> {
    state.lock().map_err(|_| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "STORE_POISONED",
            "存储锁已损坏",
        )
    })
}

// ---------- 健康检查 ----------

async fn health() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

// ---------- 本体 ----------

async fn list_ontologies<B: Backend + Send>(
    State(state): State<ApiState<B>>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&state.store)?;
    let rows = store.list_ontologies().map_err(ApiError::from_store)?;
    Ok(Json(json!({"total": rows.len(), "ontologies": rows})))
}

async fn get_ontology<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
) -> Result<Json<Ontology>, ApiError> {
    let store = lock(&state.store)?;
    store
        .get_ontology(&id)
        .map(Json)
        .map_err(ApiError::from_store)
}

async fn save_ontology<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Ontology>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let mut onto = body_json(body)?;
    require_session_if_enforced(&state, &headers)?;
    if onto.id.is_empty() {
        onto.id.clone_from(&id);
    } else if onto.id != id {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "ONTOLOGY_ID_MISMATCH",
            format!("路径 id 是 {id}，请求体 id 是 {}", onto.id),
        ));
    }
    // 结构校验（onto-core）与表达式语法校验（onto-exec）合并，有 error 不落库
    let mut issues = onto_core::validate(&onto);
    issues.extend(Executor::validate_expressions(&onto));
    if issues.iter().any(|i| i.severity == Severity::Error) {
        return Err(ApiError::from_store(StoreError::Issues(issues)));
    }
    let store = lock(&state.store)?;
    let warnings: Vec<Issue> = store
        .save_ontology(&onto)
        .map_err(ApiError::from_store)?
        .into_iter()
        .filter(|i| i.severity == Severity::Warning)
        .collect();
    Ok(Json(json!({"ontology": onto, "warnings": warnings})))
}

async fn diff_ontology<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
    body: Result<Json<Ontology>, JsonRejection>,
) -> Result<Json<Diff>, ApiError> {
    let candidate = body_json(body)?;
    let store = lock(&state.store)?;
    let current = store.get_ontology(&id).map_err(ApiError::from_store)?;
    Ok(Json(diff(&current, &candidate)))
}

// ---------- 实例 ----------

async fn list_records<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    let store = lock(&state.store)?;
    // 本体不存在时给 404，而不是空列表
    store.get_ontology(&id).map_err(ApiError::from_store)?;
    let records = store
        .list_records(&id, q.object_type.as_deref(), limit, offset)
        .map_err(ApiError::from_store)?;
    Ok(Json(json!({
        "count": records.len(),
        "limit": limit,
        "offset": offset,
        "records": records,
    })))
}

async fn insert_record<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<InsertRecordBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Record>), ApiError> {
    let body = body_json(body)?;
    require_session_if_enforced(&state, &headers)?;
    let store = lock(&state.store)?;
    let record = store
        .insert_record(&id, &body.object_type, &body.data, &body.provenance)
        .map_err(ApiError::from_store)?;
    Ok((StatusCode::CREATED, Json(record)))
}

async fn get_record<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, rid)): Path<(String, String)>,
) -> Result<Json<Record>, ApiError> {
    let store = lock(&state.store)?;
    store
        .get_record(&id, &rid)
        .map(Json)
        .map_err(ApiError::from_store)
}

async fn update_record<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, rid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<UpdateRecordBody>, JsonRejection>,
) -> Result<Json<Record>, ApiError> {
    let body = body_json(body)?;
    require_session_if_enforced(&state, &headers)?;
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    exec.check_unlocked(&id, &rid)
        .map_err(ApiError::from_exec)?;
    store
        .update_record(&id, &rid, &body.patch)
        .map(Json)
        .map_err(ApiError::from_store)
}

async fn delete_record<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, rid)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    require_session_if_enforced(&state, &headers)?;
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    exec.check_unlocked(&id, &rid)
        .map_err(ApiError::from_exec)?;
    let deleted = store
        .delete_record(&id, &rid)
        .map_err(ApiError::from_store)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("record {rid}"),
        ))
    }
}

async fn get_provenance<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, rid)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let store = lock(&state.store)?;
    // 先确认记录存在，避免给已删除记录返回空数组
    store.get_record(&id, &rid).map_err(ApiError::from_store)?;
    let rows: Vec<Provenance> = store.provenance(&rid).map_err(ApiError::from_store)?;
    Ok(Json(
        json!({"record_id": rid, "count": rows.len(), "provenance": rows}),
    ))
}

// ---------- 关系 ----------

async fn add_relation<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<AddRelationBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Relation>), ApiError> {
    let body = body_json(body)?;
    require_session_if_enforced(&state, &headers)?;
    let store = lock(&state.store)?;
    let relation = store
        .add_relation(
            &id,
            &body.relation_type,
            &body.source_id,
            &body.target_id,
            &body.data,
        )
        .map_err(ApiError::from_store)?;
    Ok((StatusCode::CREATED, Json(relation)))
}

async fn get_neighbors<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, rid)): Path<(String, String)>,
    query: Result<Query<NeighborQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let q = query_params(query)?;
    let direction = match q.direction.as_deref().unwrap_or("both") {
        "out" => Direction::Out,
        "in" => Direction::In,
        "both" => Direction::Both,
        other => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "INVALID_DIRECTION",
                format!("direction 只能是 out / in / both，收到 {other}"),
            ));
        }
    };
    let store = lock(&state.store)?;
    store.get_record(&id, &rid).map_err(ApiError::from_store)?;
    let neighbors: Vec<Neighbor> = store
        .neighbors(
            &id,
            &rid,
            q.relation_type.as_deref(),
            direction,
            q.as_of.as_deref(),
        )
        .map_err(ApiError::from_store)?;
    Ok(Json(
        json!({"count": neighbors.len(), "neighbors": neighbors}),
    ))
}

// ---------- 动作执行、账本与审批 ----------

async fn execute_action<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, aid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<ExecuteBody>, JsonRejection>,
) -> Result<(StatusCode, Json<ExecOutcome>), ApiError> {
    let body = body_json(body)?;
    let actor = require_actor(&state, &headers, &body.actor)?;
    let onto = {
        let store = lock(&state.store)?;
        store.get_ontology(&id).map_err(ApiError::from_store)?
    };
    // 先执行器后存储，顺序与补偿/审批一致
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    let outcome = exec
        .execute(
            &*store,
            &onto,
            &ExecuteRequest {
                action_id: &aid,
                record_id: &body.record_id,
                params: &body.params,
                request_key: &body.request_key,
                actor: &actor,
                as_agent: body.as_agent,
            },
        )
        .map_err(ApiError::from_exec)?;
    let status = match &outcome {
        ExecOutcome::Done {
            idempotent: false, ..
        } => StatusCode::CREATED,
        ExecOutcome::Done {
            idempotent: true, ..
        } => StatusCode::OK,
        ExecOutcome::AwaitingApproval { .. } => StatusCode::ACCEPTED,
    };
    Ok((status, Json(outcome)))
}

async fn execute_batch<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, aid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<BatchExecuteBody>, JsonRejection>,
) -> Result<Json<BatchResult>, ApiError> {
    let body = body_json(body)?;
    let actor = require_actor(&state, &headers, &body.actor)?;
    let onto = {
        let store = lock(&state.store)?;
        store.get_ontology(&id).map_err(ApiError::from_store)?
    };
    let items: Vec<BatchItem> = body
        .items
        .iter()
        .map(|it| BatchItem {
            record_id: &it.record_id,
            params: &it.params,
            request_key: &it.request_key,
        })
        .collect();
    // 加锁顺序与单条执行、补偿一致：先执行器后存储
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    let result = exec
        .execute_batch(
            &*store,
            &onto,
            &BatchRequest {
                action_id: &aid,
                actor: &actor,
                as_agent: body.as_agent,
                items: &items,
            },
        )
        .map_err(ApiError::from_exec)?;
    Ok(Json(result))
}

async fn list_receipts<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let exec = lock(&state.exec)?;
    {
        let store = lock(&state.store)?;
        store.get_ontology(&id).map_err(ApiError::from_store)?;
    }
    let receipts: Vec<Receipt> = exec.list_receipts(&id).map_err(ApiError::from_exec)?;
    Ok(Json(json!({"count": receipts.len(), "receipts": receipts})))
}

async fn compensate_action<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, key)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<CompensateBody>, JsonRejection>,
) -> Result<Json<Compensation>, ApiError> {
    let body = body_json(body)?;
    require_session_if_enforced(&state, &headers)?;
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    store.get_ontology(&id).map_err(ApiError::from_store)?;
    let result = exec
        .compensate(&*store, &id, &key, &body.reason)
        .map_err(ApiError::from_exec)?;
    Ok(Json(result))
}

async fn list_approvals<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let exec = lock(&state.exec)?;
    {
        let store = lock(&state.store)?;
        store.get_ontology(&id).map_err(ApiError::from_store)?;
    }
    let approvals: Vec<ApprovalRequest> = exec.list_approvals(&id).map_err(ApiError::from_exec)?;
    Ok(Json(
        json!({"count": approvals.len(), "approvals": approvals}),
    ))
}

async fn approve_action<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, aid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<DecideBody>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = body_json(body)?;
    let approver = require_actor(&state, &headers, &body.approver)?;
    let exec = lock(&state.exec)?;
    let store = lock(&state.store)?;
    store.get_ontology(&id).map_err(ApiError::from_store)?;
    let result = exec
        .approve(&*store, &id, &aid, &approver, body.note.as_deref())
        .map_err(ApiError::from_exec)?;
    // 中间级通过：202，只返回审批单与 pending=true（无 receipt，记录仍锁定）；
    // 最终通过：200，带 receipt 与 pending=false。
    let status = if result.pending {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    let mut out = Map::new();
    out.insert("approval".into(), json!(result.approval));
    out.insert("pending".into(), json!(result.pending));
    if let Some(receipt) = result.receipt {
        out.insert("receipt".into(), json!(receipt));
    }
    Ok((status, Json(Value::Object(out))))
}

async fn reject_action<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((id, aid)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<DecideBody>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let body = body_json(body)?;
    let approver = require_actor(&state, &headers, &body.approver)?;
    let exec = lock(&state.exec)?;
    {
        let store = lock(&state.store)?;
        store.get_ontology(&id).map_err(ApiError::from_store)?;
    }
    let approval = exec
        .reject(&id, &aid, &approver, body.note.as_deref())
        .map_err(ApiError::from_exec)?;
    Ok(Json(json!({"approval": approval})))
}
