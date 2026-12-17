//! 认证接口：组织、角色、成员与权限判定。
//!
//! 只做参数解包与路由，业务规则（id 生成、去重、校验、匹配）全在 `onto-auth`。
//! 认证库独立成锁：这些 handler 只锁 `state.auth`，不触碰存储/执行器。

use crate::{ApiError, ApiState, body_json, lock};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use onto_auth::{
    CheckResult, Membership, NewOrganization, NewRole, Organization, Role, UpdateOrganization,
    UpdateRole,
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

// ---------- 组织 ----------

pub(crate) async fn create_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    body: Result<Json<NewOrganization>, JsonRejection>,
) -> Result<(StatusCode, Json<Organization>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let org = auth.create_org(body).map_err(ApiError::from_auth)?;
    Ok((StatusCode::CREATED, Json(org)))
}

pub(crate) async fn list_orgs<B: Backend + Send>(
    State(state): State<ApiState<B>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    let rows = auth.list_orgs().map_err(ApiError::from_auth)?;
    Ok(Json(count_of("organizations", rows)))
}

pub(crate) async fn get_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
) -> Result<Json<Organization>, ApiError> {
    let auth = lock(&state.auth)?;
    auth.get_org(&oid).map(Json).map_err(ApiError::from_auth)
}

pub(crate) async fn update_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    body: Result<Json<UpdateOrganization>, JsonRejection>,
) -> Result<Json<Organization>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    auth.update_org(&oid, body)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn delete_org<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    auth.delete_org(&oid).map_err(ApiError::from_auth)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- 角色 ----------

pub(crate) async fn create_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
    body: Result<Json<NewRole>, JsonRejection>,
) -> Result<(StatusCode, Json<Role>), ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    let role = auth.create_role(&oid, body).map_err(ApiError::from_auth)?;
    Ok((StatusCode::CREATED, Json(role)))
}

pub(crate) async fn list_roles<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    let rows = auth.list_roles(&oid).map_err(ApiError::from_auth)?;
    Ok(Json(count_of("roles", rows)))
}

pub(crate) async fn get_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
) -> Result<Json<Role>, ApiError> {
    let auth = lock(&state.auth)?;
    auth.get_role(&oid, &rid)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn update_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
    body: Result<Json<UpdateRole>, JsonRejection>,
) -> Result<Json<Role>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    auth.update_role(&oid, &rid, body)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn delete_role<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, rid)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    auth.delete_role(&oid, &rid).map_err(ApiError::from_auth)?;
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
    body: Result<Json<SetMemberRolesBody>, JsonRejection>,
) -> Result<Json<Membership>, ApiError> {
    let body = body_json(body)?;
    let mut auth = lock(&state.auth)?;
    auth.set_member_roles(&oid, &actor, body.roles)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn list_members<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path(oid): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let auth = lock(&state.auth)?;
    let rows = auth.list_members(&oid).map_err(ApiError::from_auth)?;
    Ok(Json(count_of("members", rows)))
}

pub(crate) async fn get_member<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor)): Path<(String, String)>,
) -> Result<Json<Membership>, ApiError> {
    let auth = lock(&state.auth)?;
    auth.get_member(&oid, &actor)
        .map(Json)
        .map_err(ApiError::from_auth)
}

pub(crate) async fn remove_member<B: Backend + Send>(
    State(state): State<ApiState<B>>,
    Path((oid, actor)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let mut auth = lock(&state.auth)?;
    auth.remove_member(&oid, &actor)
        .map_err(ApiError::from_auth)?;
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
