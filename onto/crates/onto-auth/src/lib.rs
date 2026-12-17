//! onto-auth：组织、角色与权限（RBAC）。
//!
//! 一期覆盖：
//! - 组织（[`Organization`]）：隔离角色与成员；
//! - 角色（[`Role`]）：权限模式列表，权限格式 `domain:action[:resource]`，段可用 `*`；
//! - 成员（[`Membership`]）：`actor` 在某组织内绑定若干角色；
//! - 权限判定（[`AuthStore::check`]）：按成员角色的权限并集做模式匹配。
//!
//! 存储独立于本体库与执行账本：默认 SQLite 文件 `onto-auth.db`（`ONTO_AUTH_DB`），
//! 也支持 `:memory:`。一期只做组织/角色/权限与判定，不做登录会话与执行接口强制鉴权。

pub mod permission;
mod store;

pub use permission::{matches, validate_actor, validate_permission};
pub use store::AuthStore;

use serde::{Deserialize, Serialize};
use std::fmt;

/// 组织：角色与成员的隔离边界。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub created_at: String,
    pub updated_at: String,
}

/// 新建组织入参。`id` 省略时由服务生成 `org_...`；提供时须为合法 id。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewOrganization {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

/// 局部更新组织；`None` 字段保持不变。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateOrganization {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// 角色：某组织内的一组权限模式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub id: String,
    pub organization_id: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 新建角色入参；角色 id 由服务生成 `role_...`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewRole {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// 局部更新角色；`None` 字段保持不变。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateRole {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub permissions: Option<Vec<String>>,
}

/// 成员：`actor` 在某组织内绑定的角色 id 列表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub organization_id: String,
    pub actor: String,
    #[serde(default)]
    pub roles: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 权限判定结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub allowed: bool,
    pub actor: String,
    pub permission: String,
    /// 命中的组织（指定了 `organization_id` 时为该组织；未指定时为第一个命中的组织；未命中为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<String>,
    /// 授予该权限的角色 id 列表。
    #[serde(default)]
    pub matched_roles: Vec<String>,
}

/// 认证/授权错误：带 HTTP 语义状态码与稳定错误码。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl AuthError {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.code, self.message)
    }
}

impl std::error::Error for AuthError {}
