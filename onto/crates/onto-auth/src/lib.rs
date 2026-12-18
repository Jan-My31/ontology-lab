//! onto-auth：组织、角色、权限（RBAC）、用户、登录会话与审计日志。
//!
//! 一期覆盖：
//! - 组织（[`Organization`]）：隔离角色与成员；
//! - 角色（[`Role`]）：权限模式列表，权限格式 `domain:action[:resource]`，段可用 `*`；
//! - 成员（[`Membership`]）：`actor` 在某组织内绑定若干角色；
//! - 权限判定（[`AuthStore::check`]）：按成员角色的权限并集做模式匹配。
//!
//! 二期覆盖：
//! - 用户（[`User`]）：邮箱唯一（trim + 小写归一）、`actor` 唯一；密码以 PBKDF2-HMAC-SHA256
//!   加盐哈希存储（`pbkdf2-sha256$10000$<盐 hex>$<摘要 hex>`），任何接口都不回传密码材料；
//! - 登录会话（[`Session`]）：[`AuthStore::login`] 签发 32 字节随机令牌（[`LoginResult::token`]
//!   只在登录响应出现一次，库中只存 SHA-256 摘要），[`AuthStore::resolve_session`] 校验撤销与过期，
//!   [`AuthStore::logout`] 幂等撤销；默认有效期 [`DEFAULT_SESSION_TTL_SECONDS`]（12 小时）；
//! - 审计日志（[`AuditEntry`]）：登录/登出由存储自动记账（失败尽力而为），组织、角色、成员等操作由
//!   调用方经 [`AuthStore::record_audit`] 写入，[`AuthStore::list_audit`] 按时间倒序分页查询。
//!
//! 三期覆盖：
//! - 角色继承：`Role.inherits` 指向同组织的父角色（有序去重、防环），权限判定沿继承链展开，
//!   `matched_roles` 返回继承闭包里直接命中权限模式（含 `*`）的角色；
//! - 平台管理员：`User.is_admin`，首个创建的用户自动为管理员；[`AuthStore::update_user`] 禁止
//!   降级最后一个管理员（409 `LAST_ADMIN`）；
//! - 账号安全：管理员重置口令（[`AuthStore::set_password`]，撤销该用户全部会话）、自助改密
//!   （[`AuthStore::change_password`]，撤销其它会话）、会话列表与撤销
//!   （[`AuthStore::list_sessions`] / [`AuthStore::revoke_session`]）。
//!
//! 存储独立于本体库与执行账本：默认 SQLite 文件 `onto-auth.db`（`ONTO_AUTH_DB`），
//! 也支持 `:memory:`；用户、会话、审计与一期组织/角色/成员同库，旧库自动补列迁移。

mod password;
pub mod permission;
mod store;

pub use permission::{matches, validate_actor, validate_permission};
pub use store::{AuthStore, DEFAULT_SESSION_TTL_SECONDS};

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

/// 角色：某组织内的一组权限模式，可继承同组织的其它角色。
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
    /// 继承的同组织父角色 id（有序去重）；判定时沿继承链合并权限。
    #[serde(default)]
    pub inherits: Vec<String>,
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
    #[serde(default)]
    pub inherits: Vec<String>,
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
    #[serde(default)]
    pub inherits: Option<Vec<String>>,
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

/// 用户：可登录账号，绑定唯一 `actor`（用于组织成员与权限判定）。
/// 响应中不包含密码哈希等敏感材料。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub email: String,
    pub name: String,
    pub actor: String,
    /// 平台管理员：强制鉴权时管理组织/角色/成员/用户/审计；首个创建的用户自动为管理员。
    #[serde(default)]
    pub is_admin: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// 局部更新用户；`None` 字段保持不变。`name` 须非空且不超过 64 个字符。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateUser {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_admin: Option<bool>,
}

/// 新建用户入参。`name` 省略或为空白时回退为 `actor`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NewUser {
    pub email: String,
    #[serde(default)]
    pub name: String,
    pub actor: String,
    pub password: String,
}

/// 登录会话：`token` 只在登录响应出现一次，库中只存令牌摘要。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub user_id: String,
    pub actor: String,
    pub created_at: String,
    pub expires_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
}

/// 登录成功结果：明文令牌（仅此一次）、会话与用户。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginResult {
    pub token: String,
    pub session: Session,
    pub user: User,
}

/// 审计日志条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub at: String,
    pub actor: String,
    pub action: String,
    pub resource: String,
    pub outcome: String,
    #[serde(default)]
    pub detail: String,
}
