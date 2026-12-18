//! onto-auth：组织、角色、权限（RBAC）、用户、登录会话与审计日志。
//!
//! 一期：组织、角色（权限模式 `domain:action[:resource]`）、成员绑定与权限判定。
//! 二期：用户与 PBKDF2-HMAC-SHA256 口令、登录会话令牌（库中只存摘要）、审计日志。
//! 三期：角色继承（`inherits`）、平台管理员（`is_admin`，首用户自动管理员、末位保护）、
//! 会话列表/撤销、自助改密与管理员重置口令。
//! 四期：
//! - 授权增强：角色 `deny` 拒绝规则、`conditions` 条件权限（对象类型/部门/字段/资源前缀）、
//!   跨组织继承（全局防环、删角色全库清理）、`check_with_context` 资源级判定；
//! - 账号生命周期：口令复杂度策略、口令过期与强制改密（`must_change_password`）、
//!   用户停用/删除、忘记密码验证码（一次性、带尝试次数与过期）；
//! - 会话增强：刷新令牌、滑动过期、记住我、批量撤销全部会话、登录失败锁定与算术验证码；
//! - 审计增强：哈希链防篡改与链校验、归档、JSON/CSV 导出、`/api/auth/check` 与读操作审计；
//! - 组织层级（`parent_id`，子组织继承父组织成员角色）与角色/成员配额；
//! - OIDC/SSO：HS256 签名 ID Token 校验与外部身份绑定（`user_identities`）。
//!
//! 存储独立于本体库与执行账本：默认 SQLite 文件 `onto-auth.db`（`ONTO_AUTH_DB`）。

mod password;
pub mod permission;
mod sso;
mod store;

pub use permission::{matches, validate_actor, validate_permission};
pub use sso::{OidcConfig, SsoClaims, sign_jwt_hs256, verify_jwt_hs256};
pub use store::{AuthStore, DEFAULT_SESSION_TTL_SECONDS};

use serde::{Deserialize, Serialize};
use std::fmt;

/// 组织：角色与成员的隔离边界；可挂在父组织下形成层级（子组织继承父组织成员角色）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// 父组织 id（无则为根组织）；层级成环会被拒绝。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// 角色数量配额，0 表示不限制。
    #[serde(default)]
    pub role_quota: u32,
    /// 成员数量配额，0 表示不限制。
    #[serde(default)]
    pub member_quota: u32,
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
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub role_quota: u32,
    #[serde(default)]
    pub member_quota: u32,
}

/// 局部更新组织；`None` 字段保持不变；`parent_id: Some("")` 表示清空父组织。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateOrganization {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub role_quota: Option<u32>,
    #[serde(default)]
    pub member_quota: Option<u32>,
}

/// 条件权限：仅在请求上下文满足约束时该权限模式才生效。
/// 空列表表示不限制该维度；`resources` 支持 `*` 通配前缀（`order:*`）或全匹配 `*`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PermissionCondition {
    /// 权限模式（`domain:action[:resource]`，段可为 `*`）。
    pub permission: String,
    /// 允许的对象类型；为空表示任意。
    #[serde(default)]
    pub object_types: Vec<String>,
    /// 允许操作的字段（请求 `fields` 必须全部落在其中）；为空表示任意。
    #[serde(default)]
    pub fields: Vec<String>,
    /// 允许的部门/组织单元；为空表示任意。
    #[serde(default)]
    pub departments: Vec<String>,
    /// 允许的资源 id（前缀通配或以 `*` 结尾）；为空表示任意。
    #[serde(default)]
    pub resources: Vec<String>,
}

/// 权限判定上下文（资源级/条件权限用）；所有字段可省略。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuthContext {
    #[serde(default)]
    pub object_type: Option<String>,
    #[serde(default)]
    pub department: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub fields: Vec<String>,
}

/// 角色：某组织内的一组权限模式，可继承角色（可跨组织）。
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
    /// 显式拒绝的权限模式：任一命中则拒绝（deny 优先于 allow）。
    #[serde(default)]
    pub deny: Vec<String>,
    /// 条件允许规则：仅在上下文满足时生效。
    #[serde(default)]
    pub conditions: Vec<PermissionCondition>,
    /// 继承的父角色 id（有序去重，可跨组织）；判定时沿继承链合并权限。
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
    pub deny: Vec<String>,
    #[serde(default)]
    pub conditions: Vec<PermissionCondition>,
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
    pub deny: Option<Vec<String>>,
    #[serde(default)]
    pub conditions: Option<Vec<PermissionCondition>>,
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
    /// 授予该权限的角色 id 列表（直接匹配或条件匹配）。
    #[serde(default)]
    pub matched_roles: Vec<String>,
    /// 拒绝该权限的角色 id 列表（deny 命中时非空，此时 `allowed=false`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_by: Vec<String>,
}

/// 口令策略：长度、字符类别数与有效天数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PasswordPolicy {
    pub min_length: usize,
    pub max_length: usize,
    /// 至少包含的字符类别数（小写/大写/数字/符号，0~4；默认 2）。
    pub min_classes: u8,
    /// 口令有效天数；0 表示永不过期。
    pub max_age_days: u32,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            min_length: 8,
            max_length: 128,
            min_classes: 2,
            max_age_days: 90,
        }
    }
}

/// 认证存储选项（四期）：滑动会话、口令策略、锁定与验证码、审计读操作开关。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthOptions {
    /// 访问会话滑动过期：每次解析成功把 `expires_at` 顺延 `ttl_seconds`。
    pub sliding_sessions: bool,
    pub password_policy: PasswordPolicy,
    /// 连续登录失败多少次后锁定。
    pub max_failed_attempts: u32,
    /// 锁定时长（秒）。
    pub lock_seconds: u64,
    /// 连续失败达到多少次后要求验证码。
    pub captcha_threshold: u32,
    /// 验证码有效期（秒）。
    pub captcha_ttl_seconds: u64,
}

impl Default for AuthOptions {
    fn default() -> Self {
        Self {
            sliding_sessions: false,
            password_policy: PasswordPolicy::default(),
            max_failed_attempts: 5,
            lock_seconds: 900,
            captcha_threshold: 3,
            captcha_ttl_seconds: 300,
        }
    }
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
    /// 停用后不能登录，已有会话立即失效。
    #[serde(default)]
    pub disabled: bool,
    /// 必须修改口令后才能执行业务/管理操作（管理员重置或口令过期时置真）。
    #[serde(default)]
    pub must_change_password: bool,
    /// 最近一次设置口令的时间（UTC ISO）。
    #[serde(default)]
    pub password_changed_at: String,
    /// 口令过期时间；`None` 表示策略不设过期。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_expires_at: Option<String>,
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
    #[serde(default)]
    pub disabled: Option<bool>,
    #[serde(default)]
    pub must_change_password: Option<bool>,
}

/// 新建用户入参。`name` 省略或为空白时回退为 `actor`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NewUser {
    pub email: String,
    #[serde(default)]
    pub name: String,
    pub actor: String,
    pub password: String,
    /// 新建后要求首次登录改密（默认关闭，管理员可显式置真）。
    #[serde(default)]
    pub must_change_password: bool,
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
    /// 该会话每次签发的有效期秒数（滑动过期按它顺延）。
    #[serde(default)]
    pub ttl_seconds: i64,
}

/// 登录成功结果：明文令牌（仅此一次）、刷新令牌（仅此一次）、会话与用户。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginResult {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub session: Session,
    pub user: User,
}

/// 算术验证码挑战（登录连续失败后要求提供）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptchaChallenge {
    pub id: String,
    pub question: String,
    pub expires_at: String,
}

/// 审计日志条目（带哈希链字段）。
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
    /// 前一条审计的哈希（首条为空串）。
    #[serde(default)]
    pub prev_hash: String,
    /// `sha256(prev_hash|id|at|actor|action|resource|outcome|detail)`。
    #[serde(default)]
    pub hash: String,
}

/// 审计哈希链校验结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditVerification {
    pub valid: bool,
    pub checked: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broken_at: Option<String>,
}

/// 分页列表结果（通用）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Paged<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
}

/// 组织 x 权限判定辅助（未用结构保留给调用方）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CheckOptions {
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub context: AuthContext,
}
