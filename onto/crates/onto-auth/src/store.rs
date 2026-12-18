//! SQLite 存储与权限判定。

use crate::password;
use crate::sso::sha256_hex;
use crate::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 登录会话默认有效期：12 小时（秒）。`login` 的 `ttl_seconds < 0` 时使用。
pub const DEFAULT_SESSION_TTL_SECONDS: i64 = 43_200;
/// 「记住我」会话默认有效期：30 天（秒）。
pub const REMEMBER_SESSION_TTL_SECONDS: i64 = 2_592_000;
/// 忘记密码验证码有效期（秒）。
pub const RESET_CODE_TTL_SECONDS: i64 = 900;

/// 认证/授权存储：组织、角色、成员、用户、登录会话、审计日志与权限判定。
pub struct AuthStore {
    conn: Connection,
    options: AuthOptions,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn new_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{nanos:016x}{n:04x}")
}

/// 当前 Unix 时间戳（秒）。
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// UTC 时间，形如 `2026-12-17T12:00:00Z`。不引时间库，按公历换算。
fn now_iso() -> String {
    iso_from_secs(now_unix_secs())
}

/// Unix 秒 → 固定格式 UTC 时间串 `YYYY-MM-DDTHH:MM:SSZ`（秒精度）。
fn iso_from_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant 的 days→civil 算法。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn backend_err(err: rusqlite::Error) -> AuthError {
    AuthError::new(
        500,
        "AUTH_BACKEND_ERROR",
        format!("认证存储后端错误：{err}"),
    )
}

fn json_err(err: serde_json::Error) -> AuthError {
    AuthError::new(
        500,
        "AUTH_BACKEND_ERROR",
        format!("认证库 JSON 字段解析失败：{err}"),
    )
}

fn org_not_found(id: &str) -> AuthError {
    AuthError::new(404, "ORG_NOT_FOUND", format!("组织不存在：{id}"))
}

fn role_not_found(id: &str) -> AuthError {
    AuthError::new(404, "ROLE_NOT_FOUND", format!("角色不存在：{id}"))
}

fn member_not_found(org_id: &str, actor: &str) -> AuthError {
    AuthError::new(
        404,
        "MEMBER_NOT_FOUND",
        format!("成员不存在：{actor}（组织 {org_id}）"),
    )
}

fn invalid_permission(permission: &str, reason: &str) -> AuthError {
    AuthError::new(
        400,
        "INVALID_PERMISSION",
        format!("权限不合法：{permission}（{reason}）"),
    )
}

fn invalid_actor(reason: &str) -> AuthError {
    AuthError::new(400, "INVALID_ACTOR", reason)
}

fn validate_org_name(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AuthError::new(400, "INVALID_ORG_NAME", "组织名不能为空"));
    }
    if name.chars().count() > 128 {
        return Err(AuthError::new(
            400,
            "INVALID_ORG_NAME",
            "组织名最长 128 个字符",
        ));
    }
    Ok(name.to_string())
}

fn validate_org_id(id: &str) -> Result<(), AuthError> {
    let valid = !id.is_empty()
        && id.chars().count() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    if !valid {
        return Err(AuthError::new(
            400,
            "INVALID_ORG_ID",
            format!("组织 id 不合法：{id}（须非空、最长 64 个字符，且只包含字母、数字、_、-）"),
        ));
    }
    Ok(())
}

fn validate_role_name(raw: &str) -> Result<String, AuthError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AuthError::new(400, "INVALID_ROLE_NAME", "角色名不能为空"));
    }
    if name.chars().count() > 128 {
        return Err(AuthError::new(
            400,
            "INVALID_ROLE_NAME",
            "角色名最长 128 个字符",
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err(AuthError::new(
            400,
            "INVALID_ROLE_NAME",
            "角色名只能包含字母、数字、_、.、-",
        ));
    }
    Ok(name.to_string())
}

/// 校验权限列表并去重保序。
fn normalize_permissions(raw: Vec<String>) -> Result<Vec<String>, AuthError> {
    let mut permissions: Vec<String> = Vec::new();
    for permission in raw {
        validate_permission(&permission)
            .map_err(|reason| invalid_permission(&permission, &reason))?;
        if !permissions.contains(&permission) {
            permissions.push(permission);
        }
    }
    Ok(permissions)
}

/// 校验拒绝模式列表并去重保序。
fn normalize_deny(raw: Vec<String>) -> Result<Vec<String>, AuthError> {
    normalize_permissions(raw)
}

/// 校验条件权限规则：权限模式合法，各条件列表去空白、去重保序。
fn normalize_conditions(
    raw: Vec<PermissionCondition>,
) -> Result<Vec<PermissionCondition>, AuthError> {
    let mut out = Vec::new();
    for cond in raw {
        validate_permission(cond.permission.trim())
            .map_err(|reason| invalid_permission(&cond.permission, &reason))?;
        let clean = |values: Vec<String>| -> Result<Vec<String>, AuthError> {
            let mut cleaned: Vec<String> = Vec::new();
            for value in values {
                let value = value.trim().to_string();
                if value.is_empty() || value.chars().any(char::is_whitespace) {
                    return Err(AuthError::new(
                        400,
                        "INVALID_CONDITION",
                        format!("条件权限的约束值不能为空或含空白：{value:?}"),
                    ));
                }
                if !cleaned.contains(&value) {
                    cleaned.push(value);
                }
            }
            Ok(cleaned)
        };
        let normalized = PermissionCondition {
            permission: cond.permission.trim().to_string(),
            object_types: clean(cond.object_types)?,
            fields: clean(cond.fields)?,
            departments: clean(cond.departments)?,
            resources: clean(cond.resources)?,
        };
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
    Ok(out)
}

fn encode_strings(values: &[String]) -> Result<String, AuthError> {
    serde_json::to_string(values).map_err(json_err)
}

fn decode_strings(text: &str) -> Result<Vec<String>, AuthError> {
    serde_json::from_str(text).map_err(json_err)
}

/// 旧库自动补列：`PRAGMA table_info` 查不到该列时执行 `ALTER TABLE ... ADD COLUMN`。
/// 返回是否真的新增了列（用于迁移后置数据修正）。
fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    ddl_type: &str,
) -> Result<bool, AuthError> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql).map_err(backend_err)?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(backend_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(backend_err)?;
    if columns.iter().any(|name| name == column) {
        return Ok(false);
    }
    let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {ddl_type}");
    conn.execute(&sql, []).map_err(backend_err)?;
    Ok(true)
}

/// 读取全库角色的继承关系（`role_id -> inherits`，跨组织）。
fn load_inherits_map_all(conn: &Connection) -> Result<BTreeMap<String, Vec<String>>, AuthError> {
    let mut stmt = conn
        .prepare("SELECT id, inherits FROM roles")
        .map_err(backend_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(backend_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(backend_err)?;
    let mut map = BTreeMap::new();
    for (id, raw) in rows {
        map.insert(id, decode_strings(&raw)?);
    }
    Ok(map)
}

/// 继承图里是否存在环（三色 DFS）。
fn inherits_has_cycle(edges: &BTreeMap<String, Vec<String>>) -> bool {
    fn visit(
        node: &str,
        edges: &BTreeMap<String, Vec<String>>,
        state: &mut BTreeMap<String, u8>,
    ) -> bool {
        match state.get(node).copied().unwrap_or(0) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        state.insert(node.to_string(), 1);
        if let Some(parents) = edges.get(node) {
            for parent in parents {
                if visit(parent, edges, state) {
                    return true;
                }
            }
        }
        state.insert(node.to_string(), 2);
        false
    }
    let mut state = BTreeMap::new();
    let keys: Vec<String> = edges.keys().cloned().collect();
    keys.iter().any(|node| visit(node, edges, &mut state))
}

/// 校验并归一继承角色 id 列表：去重保序；目标角色须存在（可跨组织）；合并后的全库继承图不能成环。
fn normalize_inherits(
    conn: &Connection,
    _org_id: &str,
    raw: Vec<String>,
    self_id: Option<&str>,
) -> Result<Vec<String>, AuthError> {
    let mut inherits: Vec<String> = Vec::new();
    for role_id in raw {
        let edges = load_inherits_map_all(conn)?;
        if !edges.contains_key(&role_id) {
            return Err(AuthError::new(
                400,
                "ROLE_NOT_IN_ORG",
                format!("继承的角色不存在：{role_id}"),
            ));
        }
        if !inherits.contains(&role_id) {
            inherits.push(role_id.clone());
        }
        let mut check_edges = edges;
        if let Some(self_id) = self_id {
            check_edges.insert(self_id.to_string(), inherits.clone());
        }
        if inherits_has_cycle(&check_edges) {
            return Err(AuthError::new(
                400,
                "ROLE_INHERITANCE_CYCLE",
                format!("角色继承关系不能成环：{role_id}"),
            ));
        }
    }
    Ok(inherits)
}

fn org_exists(conn: &Connection, id: &str) -> Result<bool, AuthError> {
    let found = conn
        .query_row(
            "SELECT 1 FROM organizations WHERE id = ?1",
            params![id],
            |_| Ok(()),
        )
        .optional()
        .map_err(backend_err)?;
    Ok(found.is_some())
}

fn fetch_org(conn: &Connection, id: &str) -> Result<Organization, AuthError> {
    conn.query_row(
        "SELECT id, name, description, parent_id, role_quota, member_quota, created_at, updated_at FROM organizations WHERE id = ?1",
        params![id],
        |row| {
            Ok(Organization {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                parent_id: row.get(3)?,
                role_quota: row.get::<_, i64>(4)? as u32,
                member_quota: row.get::<_, i64>(5)? as u32,
                created_at: row.get(6)?,
                updated_at: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(backend_err)?
    .ok_or_else(|| org_not_found(id))
}

/// 组织祖先链（含自身），用于子组织继承父组织成员角色；带环保护。
fn org_ancestor_ids(conn: &Connection, org_id: &str) -> Result<Vec<String>, AuthError> {
    let mut chain = Vec::new();
    let mut cursor = Some(org_id.to_string());
    let mut guard = 0usize;
    while let Some(current) = cursor.take() {
        if chain.contains(&current) || guard > 64 {
            break;
        }
        guard += 1;
        chain.push(current.clone());
        let parent: Option<Option<String>> = conn
            .query_row(
                "SELECT parent_id FROM organizations WHERE id = ?1",
                params![current],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend_err)?;
        cursor = parent.flatten();
    }
    Ok(chain)
}

/// 校验父组织：存在且不会与被更新组织形成环。
fn validate_parent_org(
    conn: &Connection,
    parent_id: &str,
    self_id: Option<&str>,
) -> Result<Option<String>, AuthError> {
    let parent_id = parent_id.trim();
    if parent_id.is_empty() {
        return Ok(None);
    }
    if !org_exists(conn, parent_id)? {
        return Err(AuthError::new(
            400,
            "ORG_PARENT_INVALID",
            format!("父组织不存在：{parent_id}"),
        ));
    }
    if let Some(self_id) = self_id
        && (parent_id == self_id
            || org_ancestor_ids(conn, parent_id)?.contains(&self_id.to_string()))
    {
        return Err(AuthError::new(
            400,
            "ORG_HIERARCHY_CYCLE",
            "组织层级不能成环",
        ));
    }
    Ok(Some(parent_id.to_string()))
}

struct RoleRow {
    id: String,
    organization_id: String,
    name: String,
    label: String,
    description: String,
    permissions: String,
    deny: String,
    conditions: String,
    inherits: String,
    created_at: String,
    updated_at: String,
}

impl RoleRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            organization_id: row.get(1)?,
            name: row.get(2)?,
            label: row.get(3)?,
            description: row.get(4)?,
            permissions: row.get(5)?,
            deny: row.get(6)?,
            conditions: row.get(7)?,
            inherits: row.get(8)?,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
        })
    }

    fn decode(self) -> Result<Role, AuthError> {
        let permissions = decode_strings(&self.permissions)?;
        let deny = decode_strings(&self.deny)?;
        let conditions: Vec<PermissionCondition> =
            serde_json::from_str(&self.conditions).map_err(json_err)?;
        let inherits = decode_strings(&self.inherits)?;
        Ok(Role {
            id: self.id,
            organization_id: self.organization_id,
            name: self.name,
            label: self.label,
            description: self.description,
            permissions,
            deny,
            conditions,
            inherits,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const ROLE_COLUMNS: &str = "id, organization_id, name, label, description, permissions, deny, conditions, inherits, created_at, updated_at";

fn fetch_role(conn: &Connection, org_id: &str, role_id: &str) -> Result<Role, AuthError> {
    let sql = format!("SELECT {ROLE_COLUMNS} FROM roles WHERE id = ?1 AND organization_id = ?2");
    let raw = conn
        .query_row(&sql, params![role_id, org_id], RoleRow::from_row)
        .optional()
        .map_err(backend_err)?
        .ok_or_else(|| role_not_found(role_id))?;
    raw.decode()
}

/// 按 id 取角色（不限组织，供跨组织继承/角色解析使用）。
fn fetch_role_any(conn: &Connection, role_id: &str) -> Result<Option<Role>, AuthError> {
    let sql = format!("SELECT {ROLE_COLUMNS} FROM roles WHERE id = ?1");
    let raw = conn
        .query_row(&sql, params![role_id], RoleRow::from_row)
        .optional()
        .map_err(backend_err)?;
    raw.map(RoleRow::decode).transpose()
}

/// 资源/字段前缀通配：`*` 全匹配，以 `*` 结尾按前缀匹配，其余精确匹配。
fn glob_match(pattern: &str, value: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    match pattern.strip_suffix('*') {
        Some(prefix) => value.starts_with(prefix),
        None => pattern == value,
    }
}

/// 条件是否满足：列表为空的维度不限制；`fields` 非空时请求必须列出字段且全部被允许。
fn condition_satisfied(cond: &PermissionCondition, ctx: &AuthContext) -> bool {
    if !cond.object_types.is_empty() {
        match &ctx.object_type {
            Some(value) if cond.object_types.iter().any(|t| glob_match(t, value)) => {}
            _ => return false,
        }
    }
    if !cond.departments.is_empty() {
        match &ctx.department {
            Some(value) if cond.departments.iter().any(|d| glob_match(d, value)) => {}
            _ => return false,
        }
    }
    if !cond.resources.is_empty() {
        match &ctx.resource {
            Some(value) if cond.resources.iter().any(|r| glob_match(r, value)) => {}
            _ => return false,
        }
    }
    if !cond.fields.is_empty() {
        if ctx.fields.is_empty() {
            return false;
        }
        if !ctx
            .fields
            .iter()
            .all(|f| cond.fields.iter().any(|allowed| glob_match(allowed, f)))
        {
            return false;
        }
    }
    true
}

fn role_name_taken(
    conn: &Connection,
    org_id: &str,
    name: &str,
    exclude_id: Option<&str>,
) -> Result<bool, AuthError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM roles WHERE organization_id = ?1 AND name = ?2",
            params![org_id, name],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend_err)?;
    Ok(found.is_some_and(|id| exclude_id.is_none_or(|excluded| excluded != id)))
}

struct MembershipRow {
    organization_id: String,
    actor: String,
    roles: String,
    created_at: String,
    updated_at: String,
}

impl MembershipRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            organization_id: row.get(0)?,
            actor: row.get(1)?,
            roles: row.get(2)?,
            created_at: row.get(3)?,
            updated_at: row.get(4)?,
        })
    }

    fn decode(self) -> Result<Membership, AuthError> {
        let roles = decode_strings(&self.roles)?;
        Ok(Membership {
            organization_id: self.organization_id,
            actor: self.actor,
            roles,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const MEMBERSHIP_COLUMNS: &str = "organization_id, actor, roles, created_at, updated_at";

fn fetch_membership(
    conn: &Connection,
    org_id: &str,
    actor: &str,
) -> Result<Option<Membership>, AuthError> {
    let sql = format!(
        "SELECT {MEMBERSHIP_COLUMNS} FROM memberships WHERE organization_id = ?1 AND actor = ?2"
    );
    let raw = conn
        .query_row(&sql, params![org_id, actor], MembershipRow::from_row)
        .optional()
        .map_err(backend_err)?;
    raw.map(MembershipRow::decode).transpose()
}

// ---------- 用户 / 会话 / 审计辅助 ----------

const USER_COLUMNS: &str = "id, email, name, actor, is_admin, disabled, must_change_password, password_changed_at, password_expires_at, created_at, updated_at";

fn user_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        actor: row.get(3)?,
        is_admin: row.get::<_, i64>(4)? != 0,
        disabled: row.get::<_, i64>(5)? != 0,
        must_change_password: row.get::<_, i64>(6)? != 0,
        password_changed_at: row.get(7)?,
        password_expires_at: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

fn invalid_email(raw: &str) -> AuthError {
    AuthError::new(400, "INVALID_EMAIL", format!("邮箱格式不合法：{raw}"))
}

fn normalize_email(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// 校验已归一的邮箱：非空、≤254 字符、恰含一个 `@`、本地部分与域名非空、域名含 `.`、不含空白。
fn validate_email(normalized: &str, raw: &str) -> Result<(), AuthError> {
    let mut parts = normalized.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    let valid = !normalized.is_empty()
        && normalized.chars().count() <= 254
        && !normalized.chars().any(|c| c.is_whitespace())
        && !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && parts.next().is_none();
    if !valid {
        return Err(invalid_email(raw));
    }
    Ok(())
}

fn validate_password_with(password: &str, policy: &PasswordPolicy) -> Result<(), AuthError> {
    let len = password.chars().count();
    if len < policy.min_length || len > policy.max_length {
        return Err(AuthError::new(
            400,
            "INVALID_PASSWORD",
            format!(
                "密码长度需为 {}~{} 个字符",
                policy.min_length, policy.max_length
            ),
        ));
    }
    let has_lower = password.chars().any(|c| c.is_ascii_lowercase());
    let has_upper = password.chars().any(|c| c.is_ascii_uppercase());
    let has_digit = password.chars().any(|c| c.is_ascii_digit());
    let has_symbol = password
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !c.is_whitespace());
    let classes =
        u8::from(has_lower) + u8::from(has_upper) + u8::from(has_digit) + u8::from(has_symbol);
    if classes < policy.min_classes {
        return Err(AuthError::new(
            400,
            "INVALID_PASSWORD",
            format!(
                "密码至少需包含小写字母、大写字母、数字、符号中的 {} 类",
                policy.min_classes
            ),
        ));
    }
    Ok(())
}

/// 计算口令过期时间（UTC ISO）；策略不设过期时返回 `None`。
fn password_expiry_from(now_secs: i64, policy: &PasswordPolicy) -> Option<String> {
    if policy.max_age_days == 0 {
        None
    } else {
        Some(iso_from_secs(
            now_secs.saturating_add(i64::from(policy.max_age_days) * 86_400),
        ))
    }
}

fn normalize_user_name(raw: &str, actor: &str) -> Result<String, AuthError> {
    let name = raw.trim();
    if name.is_empty() {
        return Ok(actor.to_string());
    }
    if name.chars().count() > 64 {
        return Err(AuthError::new(
            400,
            "INVALID_USER_NAME",
            "用户名称最长 64 个字符",
        ));
    }
    Ok(name.to_string())
}

fn email_exists(conn: &Connection, email: &str) -> Result<bool, AuthError> {
    let found = conn
        .query_row(
            "SELECT 1 FROM users WHERE email = ?1",
            params![email],
            |_| Ok(()),
        )
        .optional()
        .map_err(backend_err)?;
    Ok(found.is_some())
}

fn actor_taken(conn: &Connection, actor: &str) -> Result<bool, AuthError> {
    let found = conn
        .query_row(
            "SELECT 1 FROM users WHERE actor = ?1",
            params![actor],
            |_| Ok(()),
        )
        .optional()
        .map_err(backend_err)?;
    Ok(found.is_some())
}

fn user_count(conn: &Connection) -> Result<i64, AuthError> {
    conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))
        .map_err(backend_err)
}

fn admin_count(conn: &Connection) -> Result<i64, AuthError> {
    conn.query_row(
        "SELECT COUNT(*) FROM users WHERE is_admin != 0",
        [],
        |row| row.get(0),
    )
    .map_err(backend_err)
}

fn active_admin_count(conn: &Connection) -> Result<i64, AuthError> {
    conn.query_row(
        "SELECT COUNT(*) FROM users WHERE is_admin != 0 AND disabled = 0",
        [],
        |row| row.get(0),
    )
    .map_err(backend_err)
}

fn fetch_password_hash(conn: &Connection, user_id: &str) -> Result<String, AuthError> {
    conn.query_row(
        "SELECT password_hash FROM users WHERE id = ?1",
        params![user_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(backend_err)?
    .ok_or_else(|| AuthError::new(404, "USER_NOT_FOUND", format!("用户 {user_id} 不存在")))
}

const SESSION_COLUMNS: &str = "id, user_id, actor, created_at, expires_at, revoked_at, ttl_seconds";

fn fetch_session(conn: &Connection, session_id: &str) -> Result<Option<Session>, AuthError> {
    let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1");
    conn.query_row(&sql, params![session_id], session_from_row)
        .optional()
        .map_err(backend_err)
}

fn fetch_user(conn: &Connection, id: &str) -> Result<User, AuthError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1");
    conn.query_row(&sql, params![id], user_from_row)
        .optional()
        .map_err(backend_err)?
        .ok_or_else(|| AuthError::new(404, "USER_NOT_FOUND", format!("用户 {id} 不存在")))
}

fn fetch_user_credentials(
    conn: &Connection,
    email: &str,
) -> Result<Option<(User, String)>, AuthError> {
    let sql = format!("SELECT {USER_COLUMNS}, password_hash FROM users WHERE email = ?1");
    conn.query_row(&sql, params![email], |row| {
        Ok((user_from_row(row)?, row.get::<_, String>(11)?))
    })
    .optional()
    .map_err(backend_err)
}

fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: row.get(0)?,
        user_id: row.get(1)?,
        actor: row.get(2)?,
        created_at: row.get(3)?,
        expires_at: row.get(4)?,
        revoked_at: row.get(5)?,
        ttl_seconds: row
            .get::<_, Option<i64>>(6)?
            .unwrap_or(DEFAULT_SESSION_TTL_SECONDS),
    })
}

fn invalid_session() -> AuthError {
    AuthError::new(401, "INVALID_SESSION", "缺少或无效的会话令牌")
}

fn audit_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditEntry> {
    Ok(AuditEntry {
        id: row.get(0)?,
        at: row.get(1)?,
        actor: row.get(2)?,
        action: row.get(3)?,
        resource: row.get(4)?,
        outcome: row.get(5)?,
        detail: row.get(6)?,
        prev_hash: row.get(7)?,
        hash: row.get(8)?,
    })
}

const AUDIT_COLUMNS: &str = "id, at, actor, action, resource, outcome, detail, prev_hash, hash";

fn audit_actor(actor: &str) -> String {
    let actor = actor.trim();
    if actor.is_empty() {
        "anonymous".to_string()
    } else {
        actor.to_string()
    }
}

/// 计算审计链哈希：`sha256(prev_hash|id|at|actor|action|resource|outcome|detail)`。
fn audit_hash(entry: &AuditEntry) -> String {
    sha256_hex(&format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        entry.prev_hash,
        entry.id,
        entry.at,
        entry.actor,
        entry.action,
        entry.resource,
        entry.outcome,
        entry.detail
    ))
}

/// 链尾哈希：优先当前审计表最后一行，其次归档表最后一行，空库为空串。
fn latest_audit_hash(conn: &Connection) -> Result<String, AuthError> {
    let active: Option<String> = conn
        .query_row(
            "SELECT hash FROM auth_audit ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend_err)?;
    if let Some(hash) = active {
        return Ok(hash);
    }
    let archived: Option<String> = conn
        .query_row(
            "SELECT hash FROM auth_audit_archive ORDER BY rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(backend_err)?;
    Ok(archived.unwrap_or_default())
}

/// 写入一条审计记录：`actor` 空白记 `anonymous`，`action/resource/outcome` 去首尾空白，`detail` 原样保留；
/// 以哈希链串联（`prev_hash`/`hash`）。
fn insert_audit(
    conn: &Connection,
    actor: &str,
    action: &str,
    resource: &str,
    outcome: &str,
    detail: &str,
) -> Result<AuditEntry, AuthError> {
    let prev_hash = latest_audit_hash(conn)?;
    let mut entry = AuditEntry {
        id: new_id("aud"),
        at: now_iso(),
        actor: audit_actor(actor),
        action: action.trim().to_string(),
        resource: resource.trim().to_string(),
        outcome: outcome.trim().to_string(),
        detail: detail.to_string(),
        prev_hash,
        hash: String::new(),
    };
    entry.hash = audit_hash(&entry);
    conn.execute(
        &format!(
            "INSERT INTO auth_audit ({AUDIT_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
        ),
        params![
            &entry.id,
            &entry.at,
            &entry.actor,
            &entry.action,
            &entry.resource,
            &entry.outcome,
            &entry.detail,
            &entry.prev_hash,
            &entry.hash
        ],
    )
    .map_err(backend_err)?;
    Ok(entry)
}

/// 审计归档搬运时的整行元组。
type AuditRowTuple = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
);

fn audit_row_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditRowTuple> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

impl AuthStore {
    /// 打开 SQLite 文件或 `:memory:`，并初始化表结构（默认选项）。
    pub fn open(path: &str) -> Result<Self, AuthError> {
        Self::open_with_options(path, AuthOptions::default())
    }

    /// 以指定选项打开（口令策略、滑动会话、锁定阈值等）。
    pub fn open_with_options(path: &str, options: AuthOptions) -> Result<Self, AuthError> {
        let conn = Connection::open(path).map_err(backend_err)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS organizations (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
                 parent_id TEXT,
                 role_quota INTEGER NOT NULL DEFAULT 0,
                 member_quota INTEGER NOT NULL DEFAULT 0,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS roles (
                 id TEXT PRIMARY KEY,
                 organization_id TEXT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
                 name TEXT NOT NULL,
                 label TEXT NOT NULL DEFAULT '',
                 description TEXT NOT NULL DEFAULT '',
                 permissions TEXT NOT NULL,
                 deny TEXT NOT NULL DEFAULT '[]',
                 conditions TEXT NOT NULL DEFAULT '[]',
                 inherits TEXT NOT NULL DEFAULT '[]',
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 UNIQUE(organization_id, name)
             );
             CREATE TABLE IF NOT EXISTS memberships (
                 organization_id TEXT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
                 actor TEXT NOT NULL,
                 roles TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY(organization_id, actor)
             );
             CREATE TABLE IF NOT EXISTS users (
                 id TEXT PRIMARY KEY,
                 email TEXT NOT NULL UNIQUE,
                 name TEXT NOT NULL,
                 actor TEXT NOT NULL UNIQUE,
                 password_hash TEXT NOT NULL,
                 is_admin INTEGER NOT NULL DEFAULT 0,
                 disabled INTEGER NOT NULL DEFAULT 0,
                 must_change_password INTEGER NOT NULL DEFAULT 0,
                 password_changed_at TEXT NOT NULL DEFAULT '',
                 password_expires_at TEXT,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sessions (
                 id TEXT PRIMARY KEY,
                 token_hash TEXT NOT NULL UNIQUE,
                 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 actor TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 revoked_at TEXT,
                 ttl_seconds INTEGER NOT NULL DEFAULT 43200
             );
             CREATE INDEX IF NOT EXISTS sessions_by_user ON sessions(user_id);
             CREATE TABLE IF NOT EXISTS refresh_tokens (
                 id TEXT PRIMARY KEY,
                 token_hash TEXT NOT NULL UNIQUE,
                 session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 created_at TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 revoked_at TEXT
             );
             CREATE INDEX IF NOT EXISTS refresh_tokens_by_user ON refresh_tokens(user_id);
             CREATE TABLE IF NOT EXISTS auth_audit (
                 id TEXT PRIMARY KEY,
                 at TEXT NOT NULL,
                 actor TEXT NOT NULL,
                 action TEXT NOT NULL,
                 resource TEXT NOT NULL,
                 outcome TEXT NOT NULL,
                 detail TEXT NOT NULL DEFAULT '',
                 prev_hash TEXT NOT NULL DEFAULT '',
                 hash TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS auth_audit_by_at ON auth_audit(at);
             CREATE TABLE IF NOT EXISTS auth_audit_archive (
                 id TEXT PRIMARY KEY,
                 at TEXT NOT NULL,
                 actor TEXT NOT NULL,
                 action TEXT NOT NULL,
                 resource TEXT NOT NULL,
                 outcome TEXT NOT NULL,
                 detail TEXT NOT NULL DEFAULT '',
                 prev_hash TEXT NOT NULL DEFAULT '',
                 hash TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS auth_captchas (
                 id TEXT PRIMARY KEY,
                 answer_hash TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 used_at TEXT,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS login_throttle (
                 key TEXT PRIMARY KEY,
                 failures INTEGER NOT NULL DEFAULT 0,
                 locked_until TEXT,
                 updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS password_resets (
                 id TEXT PRIMARY KEY,
                 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 code_hash TEXT NOT NULL,
                 expires_at TEXT NOT NULL,
                 used_at TEXT,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS user_identities (
                 provider TEXT NOT NULL,
                 subject TEXT NOT NULL,
                 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                 created_at TEXT NOT NULL,
                 PRIMARY KEY(provider, subject)
             );",
        )
        .map_err(backend_err)?;
        // 旧库补列（三期 / 四期）
        ensure_column(&conn, "roles", "inherits", "TEXT NOT NULL DEFAULT '[]'")?;
        let added_admin_column =
            ensure_column(&conn, "users", "is_admin", "INTEGER NOT NULL DEFAULT 0")?;
        if added_admin_column {
            // 旧库已有用户但无管理员：把最早创建的用户提升为管理员，避免强制鉴权下无人可管理
            conn.execute(
                "UPDATE users SET is_admin = 1 WHERE id = (SELECT id FROM users ORDER BY created_at, id LIMIT 1)",
                [],
            )
            .map_err(backend_err)?;
        }
        ensure_column(&conn, "roles", "deny", "TEXT NOT NULL DEFAULT '[]'")?;
        ensure_column(&conn, "roles", "conditions", "TEXT NOT NULL DEFAULT '[]'")?;
        ensure_column(&conn, "organizations", "parent_id", "TEXT")?;
        ensure_column(
            &conn,
            "organizations",
            "role_quota",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "organizations",
            "member_quota",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(&conn, "users", "disabled", "INTEGER NOT NULL DEFAULT 0")?;
        ensure_column(
            &conn,
            "users",
            "must_change_password",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        ensure_column(
            &conn,
            "users",
            "password_changed_at",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column(&conn, "users", "password_expires_at", "TEXT")?;
        ensure_column(
            &conn,
            "sessions",
            "ttl_seconds",
            "INTEGER NOT NULL DEFAULT 43200",
        )?;
        ensure_column(&conn, "auth_audit", "prev_hash", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(&conn, "auth_audit", "hash", "TEXT NOT NULL DEFAULT ''")?;
        ensure_column(
            &conn,
            "auth_audit_archive",
            "prev_hash",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        ensure_column(
            &conn,
            "auth_audit_archive",
            "hash",
            "TEXT NOT NULL DEFAULT ''",
        )?;
        Ok(Self { conn, options })
    }

    pub fn options(&self) -> &AuthOptions {
        &self.options
    }

    pub fn create_org(&mut self, input: NewOrganization) -> Result<Organization, AuthError> {
        let name = validate_org_name(&input.name)?;
        let id = match input.id {
            Some(id) => {
                validate_org_id(&id)?;
                if org_exists(&self.conn, &id)? {
                    return Err(AuthError::new(
                        409,
                        "ORG_EXISTS",
                        format!("组织已存在：{id}"),
                    ));
                }
                id
            }
            None => new_id("org"),
        };
        let parent_id = match input.parent_id {
            Some(raw) => validate_parent_org(&self.conn, &raw, None)?,
            None => None,
        };
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO organizations (id, name, description, parent_id, role_quota, member_quota, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    name,
                    input.description,
                    parent_id,
                    i64::from(input.role_quota),
                    i64::from(input.member_quota),
                    now,
                    now
                ],
            )
            .map_err(backend_err)?;
        Ok(Organization {
            id,
            name,
            description: input.description,
            parent_id,
            role_quota: input.role_quota,
            member_quota: input.member_quota,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn get_org(&self, id: &str) -> Result<Organization, AuthError> {
        fetch_org(&self.conn, id)
    }

    pub fn list_orgs(&self) -> Result<Vec<Organization>, AuthError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, description, parent_id, role_quota, member_quota, created_at, updated_at FROM organizations ORDER BY created_at, id",
            )
            .map_err(backend_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Organization {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    parent_id: row.get(3)?,
                    role_quota: row.get::<_, i64>(4)? as u32,
                    member_quota: row.get::<_, i64>(5)? as u32,
                    created_at: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        Ok(rows)
    }

    pub fn update_org(
        &mut self,
        id: &str,
        patch: UpdateOrganization,
    ) -> Result<Organization, AuthError> {
        let existing = fetch_org(&self.conn, id)?;
        let name = match patch.name {
            Some(name) => validate_org_name(&name)?,
            None => existing.name,
        };
        let description = patch.description.unwrap_or(existing.description.clone());
        let parent_id = match patch.parent_id {
            Some(raw) => validate_parent_org(&self.conn, &raw, Some(id))?,
            None => existing.parent_id.clone(),
        };
        let role_quota = patch.role_quota.unwrap_or(existing.role_quota);
        let member_quota = patch.member_quota.unwrap_or(existing.member_quota);
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE organizations SET name = ?1, description = ?2, parent_id = ?3, role_quota = ?4, member_quota = ?5, updated_at = ?6 WHERE id = ?7",
                params![
                    name,
                    description,
                    parent_id,
                    i64::from(role_quota),
                    i64::from(member_quota),
                    updated_at,
                    id
                ],
            )
            .map_err(backend_err)?;
        Ok(Organization {
            id: existing.id,
            name,
            description,
            parent_id,
            role_quota,
            member_quota,
            created_at: existing.created_at,
            updated_at,
        })
    }

    pub fn delete_org(&mut self, id: &str) -> Result<(), AuthError> {
        let affected = self
            .conn
            .execute("DELETE FROM organizations WHERE id = ?1", params![id])
            .map_err(backend_err)?;
        if affected == 0 {
            return Err(org_not_found(id));
        }
        Ok(())
    }

    pub fn create_role(&mut self, org_id: &str, input: NewRole) -> Result<Role, AuthError> {
        let org = fetch_org(&self.conn, org_id)?;
        let name = validate_role_name(&input.name)?;
        if role_name_taken(&self.conn, org_id, &name, None)? {
            return Err(AuthError::new(
                409,
                "ROLE_NAME_EXISTS",
                format!("角色名已存在：{name}"),
            ));
        }
        if org.role_quota > 0 {
            let count = self.role_count(org_id)?;
            if count >= i64::from(org.role_quota) {
                return Err(AuthError::new(
                    409,
                    "ORG_QUOTA_EXCEEDED",
                    format!("组织角色数量已达配额上限 {}", org.role_quota),
                ));
            }
        }
        let permissions = normalize_permissions(input.permissions)?;
        let deny = normalize_deny(input.deny)?;
        let conditions = normalize_conditions(input.conditions)?;
        let permissions_json = encode_strings(&permissions)?;
        let deny_json = encode_strings(&deny)?;
        let conditions_json = serde_json::to_string(&conditions).map_err(json_err)?;
        let id = new_id("role");
        let inherits = normalize_inherits(&self.conn, org_id, input.inherits, None)?;
        let inherits_json = encode_strings(&inherits)?;
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO roles (id, organization_id, name, label, description, permissions, deny, conditions, inherits, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    org_id,
                    name,
                    input.label,
                    input.description,
                    permissions_json,
                    deny_json,
                    conditions_json,
                    inherits_json,
                    now,
                    now
                ],
            )
            .map_err(backend_err)?;
        Ok(Role {
            id,
            organization_id: org_id.to_string(),
            name,
            label: input.label,
            description: input.description,
            permissions,
            deny,
            conditions,
            inherits,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    fn role_count(&self, org_id: &str) -> Result<i64, AuthError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM roles WHERE organization_id = ?1",
                params![org_id],
                |row| row.get(0),
            )
            .map_err(backend_err)
    }

    pub fn get_role(&self, org_id: &str, role_id: &str) -> Result<Role, AuthError> {
        fetch_role(&self.conn, org_id, role_id)
    }

    pub fn list_roles(&self, org_id: &str) -> Result<Vec<Role>, AuthError> {
        if !org_exists(&self.conn, org_id)? {
            return Err(org_not_found(org_id));
        }
        let sql = format!(
            "SELECT {ROLE_COLUMNS} FROM roles WHERE organization_id = ?1 ORDER BY created_at, id"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
        let rows = stmt
            .query_map(params![org_id], RoleRow::from_row)
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        rows.into_iter().map(RoleRow::decode).collect()
    }

    pub fn update_role(
        &mut self,
        org_id: &str,
        role_id: &str,
        patch: UpdateRole,
    ) -> Result<Role, AuthError> {
        let existing = fetch_role(&self.conn, org_id, role_id)?;
        let name = match patch.name {
            Some(raw) => {
                let name = validate_role_name(&raw)?;
                if name != existing.name
                    && role_name_taken(&self.conn, org_id, &name, Some(role_id))?
                {
                    return Err(AuthError::new(
                        409,
                        "ROLE_NAME_EXISTS",
                        format!("角色名已存在：{name}"),
                    ));
                }
                name
            }
            None => existing.name,
        };
        let label = patch.label.unwrap_or(existing.label);
        let description = patch.description.unwrap_or(existing.description);
        let permissions = match patch.permissions {
            Some(raw) => normalize_permissions(raw)?,
            None => existing.permissions,
        };
        let deny = match patch.deny {
            Some(raw) => normalize_deny(raw)?,
            None => existing.deny,
        };
        let conditions = match patch.conditions {
            Some(raw) => normalize_conditions(raw)?,
            None => existing.conditions,
        };
        let inherits = match patch.inherits {
            Some(raw) => normalize_inherits(&self.conn, org_id, raw, Some(role_id))?,
            None => existing.inherits,
        };
        let permissions_json = encode_strings(&permissions)?;
        let deny_json = encode_strings(&deny)?;
        let conditions_json = serde_json::to_string(&conditions).map_err(json_err)?;
        let inherits_json = encode_strings(&inherits)?;
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE roles SET name = ?1, label = ?2, description = ?3, permissions = ?4, deny = ?5, conditions = ?6, inherits = ?7, updated_at = ?8 WHERE id = ?9 AND organization_id = ?10",
                params![
                    name,
                    label,
                    description,
                    permissions_json,
                    deny_json,
                    conditions_json,
                    inherits_json,
                    updated_at,
                    role_id,
                    org_id
                ],
            )
            .map_err(backend_err)?;
        Ok(Role {
            id: role_id.to_string(),
            organization_id: org_id.to_string(),
            name,
            label,
            description,
            permissions,
            deny,
            conditions,
            inherits,
            created_at: existing.created_at,
            updated_at,
        })
    }

    pub fn delete_role(&mut self, org_id: &str, role_id: &str) -> Result<(), AuthError> {
        let tx = self.conn.transaction().map_err(backend_err)?;
        let exists = tx
            .query_row(
                "SELECT 1 FROM roles WHERE id = ?1 AND organization_id = ?2",
                params![role_id, org_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(backend_err)?
            .is_some();
        if !exists {
            return Err(role_not_found(role_id));
        }
        tx.execute(
            "DELETE FROM roles WHERE id = ?1 AND organization_id = ?2",
            params![role_id, org_id],
        )
        .map_err(backend_err)?;
        let memberships: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT actor, roles FROM memberships WHERE organization_id = ?1")
                .map_err(backend_err)?;
            stmt.query_map(params![org_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?
        };
        for (actor, roles_json) in memberships {
            let roles = decode_strings(&roles_json)?;
            if roles.iter().any(|id| id == role_id) {
                let remaining: Vec<String> = roles.into_iter().filter(|id| id != role_id).collect();
                let remaining_json = encode_strings(&remaining)?;
                let updated_at = now_iso();
                tx.execute(
                    "UPDATE memberships SET roles = ?1, updated_at = ?2 WHERE organization_id = ?3 AND actor = ?4",
                    params![remaining_json, updated_at, org_id, actor],
                )
                .map_err(backend_err)?;
            }
        }
        // 同步清理全库其它角色（含跨组织）对已删角色的继承引用
        let mut inheritors: Vec<(String, String, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, organization_id, inherits FROM roles")
                .map_err(backend_err)?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?
        };
        for (other_id, other_org, inherits_json) in inheritors.drain(..) {
            let inherits = decode_strings(&inherits_json)?;
            if inherits.iter().any(|id| id == role_id) {
                let remaining: Vec<String> =
                    inherits.into_iter().filter(|id| id != role_id).collect();
                let remaining_json = encode_strings(&remaining)?;
                let updated_at = now_iso();
                tx.execute(
                    "UPDATE roles SET inherits = ?1, updated_at = ?2 WHERE id = ?3 AND organization_id = ?4",
                    params![remaining_json, updated_at, other_id, other_org],
                )
                .map_err(backend_err)?;
            }
        }
        tx.commit().map_err(backend_err)?;
        Ok(())
    }

    pub fn set_member_roles(
        &mut self,
        org_id: &str,
        actor: &str,
        role_ids: Vec<String>,
    ) -> Result<Membership, AuthError> {
        if !org_exists(&self.conn, org_id)? {
            return Err(org_not_found(org_id));
        }
        validate_actor(actor).map_err(|reason| invalid_actor(&reason))?;
        let mut roles: Vec<String> = Vec::new();
        for role_id in role_ids {
            if !roles.contains(&role_id) {
                roles.push(role_id);
            }
        }
        for role_id in &roles {
            let belongs = self
                .conn
                .query_row(
                    "SELECT 1 FROM roles WHERE id = ?1 AND organization_id = ?2",
                    params![role_id, org_id],
                    |_| Ok(()),
                )
                .optional()
                .map_err(backend_err)?
                .is_some();
            if !belongs {
                return Err(AuthError::new(
                    400,
                    "ROLE_NOT_IN_ORG",
                    format!("角色不存在或不属于该组织：{role_id}"),
                ));
            }
        }
        let roles_json = encode_strings(&roles)?;
        let now = now_iso();
        match fetch_membership(&self.conn, org_id, actor)? {
            Some(existing) => {
                self.conn
                    .execute(
                        "UPDATE memberships SET roles = ?1, updated_at = ?2 WHERE organization_id = ?3 AND actor = ?4",
                        params![roles_json, now, org_id, actor],
                    )
                    .map_err(backend_err)?;
                Ok(Membership {
                    organization_id: org_id.to_string(),
                    actor: actor.to_string(),
                    roles,
                    created_at: existing.created_at,
                    updated_at: now,
                })
            }
            None => {
                let org = fetch_org(&self.conn, org_id)?;
                if org.member_quota > 0 {
                    let count: i64 = self
                        .conn
                        .query_row(
                            "SELECT COUNT(*) FROM memberships WHERE organization_id = ?1",
                            params![org_id],
                            |row| row.get(0),
                        )
                        .map_err(backend_err)?;
                    if count >= i64::from(org.member_quota) {
                        return Err(AuthError::new(
                            409,
                            "ORG_QUOTA_EXCEEDED",
                            format!("组织成员数量已达配额上限 {}", org.member_quota),
                        ));
                    }
                }
                self.conn
                    .execute(
                        "INSERT INTO memberships (organization_id, actor, roles, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![org_id, actor, roles_json, now, now],
                    )
                    .map_err(backend_err)?;
                Ok(Membership {
                    organization_id: org_id.to_string(),
                    actor: actor.to_string(),
                    roles,
                    created_at: now.clone(),
                    updated_at: now,
                })
            }
        }
    }

    pub fn get_member(&self, org_id: &str, actor: &str) -> Result<Membership, AuthError> {
        fetch_membership(&self.conn, org_id, actor)?.ok_or_else(|| member_not_found(org_id, actor))
    }

    pub fn list_members(&self, org_id: &str) -> Result<Vec<Membership>, AuthError> {
        if !org_exists(&self.conn, org_id)? {
            return Err(org_not_found(org_id));
        }
        let sql = format!(
            "SELECT {MEMBERSHIP_COLUMNS} FROM memberships WHERE organization_id = ?1 ORDER BY actor"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
        let rows = stmt
            .query_map(params![org_id], MembershipRow::from_row)
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        rows.into_iter().map(MembershipRow::decode).collect()
    }

    pub fn remove_member(&mut self, org_id: &str, actor: &str) -> Result<(), AuthError> {
        let affected = self
            .conn
            .execute(
                "DELETE FROM memberships WHERE organization_id = ?1 AND actor = ?2",
                params![org_id, actor],
            )
            .map_err(backend_err)?;
        if affected == 0 {
            return Err(member_not_found(org_id, actor));
        }
        Ok(())
    }

    /// 追加一个角色到成员绑定（成员不存在时创建，受成员配额限制）。
    pub fn add_member_role(
        &mut self,
        org_id: &str,
        actor: &str,
        role_id: &str,
    ) -> Result<Membership, AuthError> {
        let existing = match fetch_membership(&self.conn, org_id, actor)? {
            Some(m) => m,
            None => {
                if !org_exists(&self.conn, org_id)? {
                    return Err(org_not_found(org_id));
                }
                validate_actor(actor).map_err(|reason| invalid_actor(&reason))?;
                self.set_member_roles(org_id, actor, Vec::new())?
            }
        };
        let mut roles = existing.roles;
        if !roles.iter().any(|r| r == role_id) {
            roles.push(role_id.to_string());
        }
        self.set_member_roles(org_id, actor, roles)
    }

    /// 从成员绑定移除一个角色（成员或角色不匹配时返回 404/400）。
    pub fn remove_member_role(
        &mut self,
        org_id: &str,
        actor: &str,
        role_id: &str,
    ) -> Result<Membership, AuthError> {
        let existing = fetch_membership(&self.conn, org_id, actor)?
            .ok_or_else(|| member_not_found(org_id, actor))?;
        let mut roles = existing.roles;
        let before = roles.len();
        roles.retain(|r| r != role_id);
        if roles.len() == before {
            return Err(AuthError::new(
                404,
                "ROLE_NOT_ASSIGNED",
                format!("成员 {actor} 未绑定角色 {role_id}"),
            ));
        }
        self.set_member_roles(org_id, actor, roles)
    }

    /// 判定 `actor` 是否拥有 `permission`（无上下文；兼容旧调用）。
    pub fn check(
        &self,
        actor: &str,
        permission: &str,
        organization_id: Option<&str>,
    ) -> Result<CheckResult, AuthError> {
        self.check_with_context(actor, permission, organization_id, &AuthContext::default())
    }

    /// 按上下文判定（资源级/条件权限/组织层级）；`deny` 命中优先于任何 allow。
    pub fn check_with_context(
        &self,
        actor: &str,
        permission: &str,
        organization_id: Option<&str>,
        context: &AuthContext,
    ) -> Result<CheckResult, AuthError> {
        validate_actor(actor).map_err(|reason| invalid_actor(&reason))?;
        validate_permission(permission)
            .map_err(|reason| invalid_permission(permission, &reason))?;
        match organization_id {
            Some(org_id) => {
                if !org_exists(&self.conn, org_id)? {
                    return Err(org_not_found(org_id));
                }
                let (matched, denied) = self.evaluate_org(org_id, actor, permission, context)?;
                let allowed = denied.is_empty() && !matched.is_empty();
                Ok(CheckResult {
                    allowed,
                    actor: actor.to_string(),
                    permission: permission.to_string(),
                    organization_id: Some(org_id.to_string()),
                    matched_roles: if allowed { matched } else { Vec::new() },
                    denied_by: denied,
                })
            }
            None => {
                let org_ids: Vec<String> = {
                    let mut stmt = self
                        .conn
                        .prepare("SELECT id FROM organizations ORDER BY id")
                        .map_err(backend_err)?;
                    stmt.query_map([], |row| row.get(0))
                        .map_err(backend_err)?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(backend_err)?
                };
                let mut all_denied: Vec<String> = Vec::new();
                for org_id in org_ids {
                    let (matched, denied) =
                        self.evaluate_org(&org_id, actor, permission, context)?;
                    if denied.is_empty() && !matched.is_empty() {
                        return Ok(CheckResult {
                            allowed: true,
                            actor: actor.to_string(),
                            permission: permission.to_string(),
                            organization_id: Some(org_id),
                            matched_roles: matched,
                            denied_by: Vec::new(),
                        });
                    }
                    for id in denied {
                        if !all_denied.contains(&id) {
                            all_denied.push(id);
                        }
                    }
                }
                Ok(CheckResult {
                    allowed: false,
                    actor: actor.to_string(),
                    permission: permission.to_string(),
                    organization_id: None,
                    matched_roles: Vec::new(),
                    denied_by: all_denied,
                })
            }
        }
    }

    /// 某组织（含祖先层级成员）内对目标权限的 allow/deny 角色判定。
    fn evaluate_org(
        &self,
        org_id: &str,
        actor: &str,
        permission: &str,
        context: &AuthContext,
    ) -> Result<(Vec<String>, Vec<String>), AuthError> {
        let mut member_roles: Vec<String> = Vec::new();
        for ancestor in org_ancestor_ids(&self.conn, org_id)? {
            if let Some(membership) = fetch_membership(&self.conn, &ancestor, actor)? {
                for role_id in membership.roles {
                    if !member_roles.contains(&role_id) {
                        member_roles.push(role_id);
                    }
                }
            }
        }
        if member_roles.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut queue: VecDeque<String> = member_roles.into_iter().collect();
        let mut visited: Vec<String> = Vec::new();
        let mut matched: Vec<String> = Vec::new();
        let mut denied: Vec<String> = Vec::new();
        while let Some(role_id) = queue.pop_front() {
            if visited.contains(&role_id) {
                continue;
            }
            visited.push(role_id.clone());
            let Some(role) = fetch_role_any(&self.conn, &role_id)? else {
                continue;
            };
            if role.deny.iter().any(|pattern| matches(pattern, permission))
                && !denied.contains(&role_id)
            {
                denied.push(role_id.clone());
            }
            let direct = role
                .permissions
                .iter()
                .any(|pattern| matches(pattern, permission));
            let conditional = role.conditions.iter().any(|cond| {
                matches(&cond.permission, permission) && condition_satisfied(cond, context)
            });
            if (direct || conditional) && !matched.contains(&role_id) {
                matched.push(role_id.clone());
            }
            for parent in &role.inherits {
                if !visited.contains(parent) {
                    queue.push_back(parent.clone());
                }
            }
        }
        Ok((matched, denied))
    }

    // ---------- 二期：用户 ----------

    /// 创建用户：邮箱归一为 trim + 小写并唯一；`actor` 唯一；密码加盐哈希入库；`name` 缺省回退 `actor`。
    ///
    /// 库中尚无任何用户时，创建的第一个用户自动成为平台管理员（`is_admin=true`）。
    pub fn create_user(&mut self, input: NewUser) -> Result<User, AuthError> {
        let email = normalize_email(&input.email);
        validate_email(&email, &input.email)?;
        validate_actor(&input.actor).map_err(|reason| invalid_actor(&reason))?;
        validate_password_with(&input.password, &self.options.password_policy)?;
        let name = normalize_user_name(&input.name, &input.actor)?;
        if email_exists(&self.conn, &email)? {
            return Err(AuthError::new(
                409,
                "EMAIL_EXISTS",
                format!("邮箱已被注册：{email}"),
            ));
        }
        if actor_taken(&self.conn, &input.actor)? {
            return Err(AuthError::new(
                409,
                "ACTOR_TAKEN",
                format!("actor 已被占用：{}", input.actor),
            ));
        }
        let password_hash = password::hash_password(&input.password)?;
        let is_admin = user_count(&self.conn)? == 0;
        let id = new_id("usr");
        let now_secs = now_unix_secs();
        let now = iso_from_secs(now_secs);
        let password_expires_at = password_expiry_from(now_secs, &self.options.password_policy);
        self.conn
            .execute(
                "INSERT INTO users (id, email, name, actor, password_hash, is_admin, disabled, must_change_password, password_changed_at, password_expires_at, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9, ?10, ?11)",
                params![
                    id,
                    email,
                    name,
                    input.actor,
                    password_hash,
                    i64::from(is_admin),
                    i64::from(input.must_change_password),
                    now,
                    password_expires_at,
                    now,
                    now
                ],
            )
            .map_err(backend_err)?;
        Ok(User {
            id,
            email,
            name,
            actor: input.actor,
            is_admin,
            disabled: false,
            must_change_password: input.must_change_password,
            password_changed_at: now.clone(),
            password_expires_at,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    /// 按 id 取用户；不存在返回 404 `USER_NOT_FOUND`。
    pub fn get_user(&self, id: &str) -> Result<User, AuthError> {
        fetch_user(&self.conn, id)
    }

    /// 列出全部用户（`ORDER BY created_at, id`）。
    pub fn list_users(&self) -> Result<Vec<User>, AuthError> {
        let sql = format!("SELECT {USER_COLUMNS} FROM users ORDER BY created_at, id");
        let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
        let rows = stmt
            .query_map([], user_from_row)
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        Ok(rows)
    }

    // ---------- 三期：用户管理、口令与会话管理 ----------

    /// 局部更新用户：`name` 非空且不超过 64 字符；`is_admin` 不允许把最后一个管理员降级（409 `LAST_ADMIN`）。
    pub fn update_user(&mut self, id: &str, patch: UpdateUser) -> Result<User, AuthError> {
        let existing = fetch_user(&self.conn, id)?;
        let name = match patch.name {
            Some(raw) => {
                let name = raw.trim();
                if name.is_empty() {
                    return Err(AuthError::new(400, "INVALID_USER_NAME", "用户名称不能为空"));
                }
                if name.chars().count() > 64 {
                    return Err(AuthError::new(
                        400,
                        "INVALID_USER_NAME",
                        "用户名称最长 64 个字符",
                    ));
                }
                name.to_string()
            }
            None => existing.name.clone(),
        };
        let is_admin = match patch.is_admin {
            Some(false) if existing.is_admin && admin_count(&self.conn)? <= 1 => {
                return Err(AuthError::new(
                    409,
                    "LAST_ADMIN",
                    "至少保留一个平台管理员，不能降级最后一个管理员",
                ));
            }
            Some(flag) => flag,
            None => existing.is_admin,
        };
        let disabled = match patch.disabled {
            Some(true)
                if existing.is_admin
                    && !existing.disabled
                    && active_admin_count(&self.conn)? <= 1 =>
            {
                return Err(AuthError::new(
                    409,
                    "LAST_ADMIN",
                    "至少保留一个可用的平台管理员，不能停用最后一个管理员",
                ));
            }
            Some(flag) => flag,
            None => existing.disabled,
        };
        let must_change_password = patch
            .must_change_password
            .unwrap_or(existing.must_change_password);
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE users SET name = ?1, is_admin = ?2, disabled = ?3, must_change_password = ?4, updated_at = ?5 WHERE id = ?6",
                params![
                    name,
                    i64::from(is_admin),
                    i64::from(disabled),
                    i64::from(must_change_password),
                    updated_at,
                    id
                ],
            )
            .map_err(backend_err)?;
        if disabled && !existing.disabled {
            self.conn
                .execute(
                    "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                    params![updated_at, id],
                )
                .map_err(backend_err)?;
            self.conn
                .execute(
                    "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                    params![updated_at, id],
                )
                .map_err(backend_err)?;
        }
        Ok(User {
            id: existing.id,
            email: existing.email,
            name,
            actor: existing.actor,
            is_admin,
            disabled,
            must_change_password,
            password_changed_at: existing.password_changed_at,
            password_expires_at: existing.password_expires_at,
            created_at: existing.created_at,
            updated_at,
        })
    }

    /// 删除用户：不能删自己、不能删最后一个可用管理员；同时清理成员绑定与会话；写审计由调用方负责。
    pub fn delete_user(&mut self, user_id: &str, requester_user_id: &str) -> Result<(), AuthError> {
        let user = fetch_user(&self.conn, user_id)?;
        if user.id == requester_user_id {
            return Err(AuthError::new(
                400,
                "CANNOT_DELETE_SELF",
                "不能删除当前登录用户",
            ));
        }
        if user.is_admin && !user.disabled && active_admin_count(&self.conn)? <= 1 {
            return Err(AuthError::new(
                409,
                "LAST_ADMIN",
                "至少保留一个可用的平台管理员，不能删除最后一个管理员",
            ));
        }
        let tx = self.conn.transaction().map_err(backend_err)?;
        tx.execute(
            "DELETE FROM memberships WHERE actor = ?1",
            params![user.actor],
        )
        .map_err(backend_err)?;
        tx.execute("DELETE FROM users WHERE id = ?1", params![user_id])
            .map_err(backend_err)?;
        tx.commit().map_err(backend_err)?;
        Ok(())
    }

    /// 管理员重置口令：校验新口令策略后重算哈希，要求首次登录改密，并撤销全部会话与刷新令牌。
    pub fn set_password(&mut self, user_id: &str, new_password: &str) -> Result<(), AuthError> {
        fetch_user(&self.conn, user_id)?;
        validate_password_with(new_password, &self.options.password_policy)?;
        let password_hash = password::hash_password(new_password)?;
        let now_secs = now_unix_secs();
        let now = iso_from_secs(now_secs);
        let expires = password_expiry_from(now_secs, &self.options.password_policy);
        self.conn
            .execute(
                "UPDATE users SET password_hash = ?1, must_change_password = 1, password_changed_at = ?2, password_expires_at = ?3, updated_at = ?4 WHERE id = ?5",
                params![password_hash, now, expires, now, user_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                params![now, user_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                params![now, user_id],
            )
            .map_err(backend_err)?;
        Ok(())
    }

    /// 自助改密：校验新口令与当前口令，更新哈希（清除强制改密）并撤销**除 `keep_session_id` 外**的其它会话。
    pub fn change_password(
        &mut self,
        user_id: &str,
        current_password: &str,
        new_password: &str,
        keep_session_id: &str,
    ) -> Result<(), AuthError> {
        let user = fetch_user(&self.conn, user_id)?;
        validate_password_with(new_password, &self.options.password_policy)?;
        let current_hash = fetch_password_hash(&self.conn, user_id)?;
        if !password::verify_password(current_password, &current_hash) {
            return Err(AuthError::new(
                400,
                "INVALID_CURRENT_PASSWORD",
                "当前密码不正确",
            ));
        }
        if password::verify_password(new_password, &current_hash) {
            return Err(AuthError::new(
                400,
                "INVALID_PASSWORD",
                "新密码不能与当前密码相同",
            ));
        }
        let new_hash = password::hash_password(new_password)?;
        let now_secs = now_unix_secs();
        let now = iso_from_secs(now_secs);
        let expires = password_expiry_from(now_secs, &self.options.password_policy);
        self.conn
            .execute(
                "UPDATE users SET password_hash = ?1, must_change_password = 0, password_changed_at = ?2, password_expires_at = ?3, updated_at = ?4 WHERE id = ?5",
                params![new_hash, now, expires, now, user_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND id != ?3 AND revoked_at IS NULL",
                params![now, user_id, keep_session_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND session_id != ?3 AND revoked_at IS NULL",
                params![now, user_id, keep_session_id],
            )
            .map_err(backend_err)?;
        let resource = format!("user:{user_id}");
        let _ = self.record_audit(&user.actor, "auth.password.change", &resource, "ok", "");
        Ok(())
    }

    /// 忘记密码：为邮箱对应用户生成一次性 6 位验证码（仅返回给调用方决定是否下发）；
    /// 未知邮箱不泄露（返回 `None`）。验证码 15 分钟有效，最多尝试 5 次。
    pub fn create_password_reset(
        &mut self,
        email: &str,
    ) -> Result<Option<(String, String)>, AuthError> {
        let email = normalize_email(email);
        let Some((user, _)) = fetch_user_credentials(&self.conn, &email)? else {
            return Ok(None);
        };
        let mut bytes = [0u8; 4];
        getrandom::getrandom(&mut bytes)
            .map_err(|_| AuthError::new(500, "AUTH_RNG_ERROR", "生成随机数失败"))?;
        let code = format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000);
        let now_secs = now_unix_secs();
        let now = iso_from_secs(now_secs);
        let expires_at = iso_from_secs(now_secs.saturating_add(RESET_CODE_TTL_SECONDS));
        let code_hash = sha256_hex(&code);
        let id = new_id("pwr");
        self.conn
            .execute(
                "INSERT INTO password_resets (id, user_id, code_hash, expires_at, used_at, attempts, created_at) VALUES (?1, ?2, ?3, ?4, NULL, 0, ?5)",
                params![id, user.id, code_hash, expires_at, now],
            )
            .map_err(backend_err)?;
        Ok(Some((code, user.id)))
    }

    /// 用邮箱 + 验证码重置口令：一次性、过期失效、最多 5 次尝试；成功后撤销全部会话并要求重新登录。
    pub fn reset_password_with_code(
        &mut self,
        email: &str,
        code: &str,
        new_password: &str,
    ) -> Result<(), AuthError> {
        validate_password_with(new_password, &self.options.password_policy)?;
        let email = normalize_email(email);
        let invalid = || AuthError::new(400, "INVALID_RESET_CODE", "验证码无效或已过期");
        let Some((user, _)) = fetch_user_credentials(&self.conn, &email)? else {
            return Err(invalid());
        };
        let now = now_iso();
        let row: Option<(String, String, i64)> = self
            .conn
            .query_row(
                "SELECT id, code_hash, attempts FROM password_resets WHERE user_id = ?1 AND used_at IS NULL AND expires_at > ?2 ORDER BY created_at DESC, id DESC LIMIT 1",
                params![user.id, now],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(backend_err)?;
        let Some((reset_id, stored_hash, attempts)) = row else {
            return Err(invalid());
        };
        if attempts >= 5 {
            return Err(invalid());
        }
        let matched = sha256_hex(code.trim()) == stored_hash;
        if !matched {
            self.conn
                .execute(
                    "UPDATE password_resets SET attempts = attempts + 1 WHERE id = ?1",
                    params![reset_id],
                )
                .map_err(backend_err)?;
            return Err(invalid());
        }
        let password_hash = password::hash_password(new_password)?;
        let now_secs = now_unix_secs();
        let expires = password_expiry_from(now_secs, &self.options.password_policy);
        let tx = self.conn.transaction().map_err(backend_err)?;
        tx.execute(
            "UPDATE users SET password_hash = ?1, must_change_password = 0, password_changed_at = ?2, password_expires_at = ?3, updated_at = ?4 WHERE id = ?5",
            params![password_hash, now, expires, now, user.id],
        )
        .map_err(backend_err)?;
        tx.execute(
            "UPDATE password_resets SET used_at = ?1 WHERE id = ?2",
            params![now, reset_id],
        )
        .map_err(backend_err)?;
        tx.execute(
            "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
            params![now, user.id],
        )
        .map_err(backend_err)?;
        tx.execute(
            "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
            params![now, user.id],
        )
        .map_err(backend_err)?;
        tx.commit().map_err(backend_err)?;
        let _ = self.record_audit(
            &user.actor,
            "auth.password.reset",
            &format!("user:{}", user.id),
            "ok",
            "by=reset_code",
        );
        Ok(())
    }

    /// 解析某角色引用（角色 id 或角色名）当前被哪些成员 actor 持有（沿继承闭包，跨组织）。
    /// 供审批人按角色动态解析使用。
    pub fn actors_with_role(&self, role_ref: &str) -> Result<Vec<String>, AuthError> {
        let role_ref = role_ref.trim();
        if role_ref.is_empty() {
            return Ok(Vec::new());
        }
        let roles: Vec<Role> = {
            let mut stmt = self
                .conn
                .prepare(&format!("SELECT {ROLE_COLUMNS} FROM roles"))
                .map_err(backend_err)?;
            let rows = stmt
                .query_map([], RoleRow::from_row)
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?;
            rows.into_iter()
                .map(RoleRow::decode)
                .collect::<Result<Vec<_>, _>>()?
        };
        let mut target_ids: Vec<String> = Vec::new();
        for role in &roles {
            if role.id == role_ref || role.name == role_ref {
                target_ids.push(role.id.clone());
            }
        }
        if target_ids.is_empty() {
            return Ok(Vec::new());
        }
        // 反向展开：任何继承（直接或间接）目标角色的角色都算命中
        let mut changed = true;
        while changed {
            changed = false;
            for role in &roles {
                if !target_ids.contains(&role.id)
                    && role.inherits.iter().any(|p| target_ids.contains(p))
                {
                    target_ids.push(role.id.clone());
                    changed = true;
                }
            }
        }
        let mut actors: Vec<String> = Vec::new();
        let mut stmt = self
            .conn
            .prepare("SELECT actor, roles FROM memberships")
            .map_err(backend_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        for (actor, roles_json) in rows {
            let member_roles = decode_strings(&roles_json)?;
            if member_roles.iter().any(|id| target_ids.contains(id)) && !actors.contains(&actor) {
                actors.push(actor);
            }
        }
        actors.sort();
        Ok(actors)
    }

    /// 列出某用户的全部会话（含已撤销，按 `created_at DESC, id DESC`）；用户不存在 404 `USER_NOT_FOUND`。
    pub fn list_sessions(&self, user_id: &str) -> Result<Vec<Session>, AuthError> {
        fetch_user(&self.conn, user_id)?;
        let sql = format!(
            "SELECT {SESSION_COLUMNS} FROM sessions WHERE user_id = ?1 ORDER BY created_at DESC, id DESC"
        );
        let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
        let rows = stmt
            .query_map(params![user_id], session_from_row)
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        Ok(rows)
    }

    /// 撤销指定会话：本人或平台管理员可操作；已撤销幂等返回；未知会话 404 `SESSION_NOT_FOUND`；
    /// 非管理员撤销他人会话 403 `ADMIN_REQUIRED`。写 `auth.session.revoke` 审计。
    pub fn revoke_session(
        &mut self,
        session_id: &str,
        requester_user_id: &str,
        requester_is_admin: bool,
    ) -> Result<Session, AuthError> {
        let requester = fetch_user(&self.conn, requester_user_id)?;
        let Some(mut session) = fetch_session(&self.conn, session_id)? else {
            return Err(AuthError::new(
                404,
                "SESSION_NOT_FOUND",
                format!("会话不存在：{session_id}"),
            ));
        };
        if session.user_id != requester_user_id && !requester_is_admin {
            return Err(AuthError::new(
                403,
                "ADMIN_REQUIRED",
                "只能查看或撤销自己的会话",
            ));
        }
        if session.revoked_at.is_none() {
            let revoked_at = now_iso();
            self.conn
                .execute(
                    "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                    params![revoked_at, session_id],
                )
                .map_err(backend_err)?;
            session.revoked_at = Some(revoked_at);
        }
        let resource = format!("session:{session_id}");
        let detail = format!("user={}", session.user_id);
        let _ = self.record_audit(
            &requester.actor,
            "auth.session.revoke",
            &resource,
            "ok",
            &detail,
        );
        Ok(session)
    }

    /// 生成算术验证码挑战（`a + b = ?`），有效期按选项；答案只存哈希。
    pub fn create_captcha(&mut self) -> Result<CaptchaChallenge, AuthError> {
        let mut bytes = [0u8; 2];
        getrandom::getrandom(&mut bytes)
            .map_err(|_| AuthError::new(500, "AUTH_RNG_ERROR", "生成随机数失败"))?;
        let a = u32::from(bytes[0]) % 9 + 1;
        let b = u32::from(bytes[1]) % 9 + 1;
        let answer = a + b;
        let now_secs = now_unix_secs();
        let now = iso_from_secs(now_secs);
        let expires_at =
            iso_from_secs(now_secs.saturating_add(self.options.captcha_ttl_seconds as i64));
        let id = new_id("cap");
        self.conn
            .execute(
                "INSERT INTO auth_captchas (id, answer_hash, expires_at, used_at, created_at) VALUES (?1, ?2, ?3, NULL, ?4)",
                params![id, sha256_hex(&answer.to_string()), expires_at, now],
            )
            .map_err(backend_err)?;
        Ok(CaptchaChallenge {
            id,
            question: format!("计算：{a} + {b} = ?"),
            expires_at,
        })
    }

    /// 撤销某用户全部（或除 `keep_session_id` 外）会话与刷新令牌；非管理员只能操作自己。
    pub fn revoke_all_sessions(
        &mut self,
        user_id: &str,
        requester_user_id: &str,
        requester_is_admin: bool,
        keep_session_id: Option<&str>,
    ) -> Result<usize, AuthError> {
        let requester = fetch_user(&self.conn, requester_user_id)?;
        fetch_user(&self.conn, user_id)?;
        if user_id != requester_user_id && !requester_is_admin {
            return Err(AuthError::new(403, "ADMIN_REQUIRED", "只能撤销自己的会话"));
        }
        let now = now_iso();
        let tx = self.conn.transaction().map_err(backend_err)?;
        let affected = match keep_session_id {
            Some(keep) => tx
                .execute(
                    "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL AND id != ?3",
                    params![now, user_id, keep],
                )
                .map_err(backend_err)?,
            None => tx
                .execute(
                    "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                    params![now, user_id],
                )
                .map_err(backend_err)?,
        };
        match keep_session_id {
            Some(keep) => tx
                .execute(
                    "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL AND session_id != ?3",
                    params![now, user_id, keep],
                )
                .map_err(backend_err)?,
            None => tx
                .execute(
                    "UPDATE refresh_tokens SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                    params![now, user_id],
                )
                .map_err(backend_err)?,
        };
        tx.commit().map_err(backend_err)?;
        let _ = self.record_audit(
            &requester.actor,
            "auth.session.revoke_all",
            &format!("user:{user_id}"),
            "ok",
            &format!("revoked={affected}"),
        );
        Ok(affected)
    }

    // ---------- 二期：登录会话 ----------

    /// 登录：校验邮箱与密码，签发会话令牌（明文只在返回值中出现，库中存 SHA-256 摘要）。
    ///
    /// 兼容入口：不启用验证码、不记住我。`ttl_seconds < 0` 使用默认 12h；`0` 立即过期。
    pub fn login(
        &mut self,
        email: &str,
        password: &str,
        ttl_seconds: i64,
    ) -> Result<LoginResult, AuthError> {
        self.login_with_captcha(email, password, ttl_seconds, false, None)
    }

    /// 带锁定/验证码/记住我的登录。
    pub fn login_with_captcha(
        &mut self,
        email: &str,
        password: &str,
        ttl_seconds: i64,
        remember_me: bool,
        captcha: Option<(&str, &str)>,
    ) -> Result<LoginResult, AuthError> {
        let email = normalize_email(email);
        let invalid = || AuthError::new(401, "INVALID_CREDENTIALS", "邮箱或密码不正确");
        // 锁定与验证码门槛
        let (failures, locked_until): (i64, Option<String>) = self
            .conn
            .query_row(
                "SELECT failures, locked_until FROM login_throttle WHERE key = ?1",
                params![email],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(backend_err)?
            .unwrap_or((0, None));
        let now_iso_now = now_iso();
        if let Some(locked) = locked_until
            && locked > now_iso_now
        {
            return Err(AuthError::new(
                429,
                "ACCOUNT_LOCKED",
                "登录失败次数过多，账号已临时锁定，请稍后重试",
            ));
        }
        if self.options.captcha_threshold > 0
            && failures >= i64::from(self.options.captcha_threshold)
        {
            let Some((cid, answer)) = captcha else {
                return Err(AuthError::new(
                    400,
                    "CAPTCHA_REQUIRED",
                    "连续登录失败次数较多，请先完成验证码",
                ));
            };
            let row: Option<(String, String, Option<String>)> = self
                .conn
                .query_row(
                    "SELECT answer_hash, expires_at, used_at FROM auth_captchas WHERE id = ?1",
                    params![cid.trim()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(backend_err)?;
            let valid = match row {
                Some((_, _, Some(_))) | None => false,
                Some((answer_hash, expires_at, None)) => {
                    expires_at > now_iso_now && sha256_hex(answer.trim()) == answer_hash
                }
            };
            if !valid {
                return Err(AuthError::new(400, "CAPTCHA_INVALID", "验证码错误或已过期"));
            }
            self.consume_captcha(cid)?;
        }
        let credentials = fetch_user_credentials(&self.conn, &email)?;
        let user = match credentials {
            Some((user, password_hash))
                if !user.disabled && password::verify_password(password, &password_hash) =>
            {
                user
            }
            other => {
                if let Some((user, _)) = &other
                    && user.disabled
                {
                    let _ = self.record_audit(
                        &user.actor,
                        "auth.login",
                        "session",
                        "failed",
                        "账号已停用",
                    );
                    return Err(AuthError::new(
                        403,
                        "ACCOUNT_DISABLED",
                        "账号已停用，请联系管理员",
                    ));
                }
                let actor = if email.is_empty() {
                    "anonymous"
                } else {
                    email.as_str()
                };
                let _ =
                    self.record_audit(actor, "auth.login", "session", "failed", "邮箱或密码不正确");
                let next = failures + 1;
                let locked = if next >= i64::from(self.options.max_failed_attempts) {
                    Some(iso_from_secs(
                        now_unix_secs().saturating_add(self.options.lock_seconds as i64),
                    ))
                } else {
                    None
                };
                self.conn
                    .execute(
                        "INSERT INTO login_throttle (key, failures, locked_until, updated_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(key) DO UPDATE SET failures = excluded.failures, locked_until = excluded.locked_until, updated_at = excluded.updated_at",
                        params![email, next, locked, now_iso_now],
                    )
                    .map_err(backend_err)?;
                return Err(invalid());
            }
        };
        // 登录成功：清除失败计数
        self.conn
            .execute("DELETE FROM login_throttle WHERE key = ?1", params![email])
            .map_err(backend_err)?;
        // 口令过期：置强制改密标记（仍签发会话，允许调用改密/me/logout）
        let mut user = user;
        if let Some(expires) = &user.password_expires_at
            && !expires.is_empty()
            && expires.as_str() <= now_iso_now.as_str()
            && !user.must_change_password
        {
            self.conn
                .execute(
                    "UPDATE users SET must_change_password = 1, updated_at = ?1 WHERE id = ?2",
                    params![now_iso_now, user.id],
                )
                .map_err(backend_err)?;
            user.must_change_password = true;
        }
        let ttl = if ttl_seconds < 0 {
            DEFAULT_SESSION_TTL_SECONDS
        } else {
            ttl_seconds
        };
        let detail = format!("email={email}");
        self.issue_session(&user, ttl, remember_me, "auth.login", &detail)
    }

    fn consume_captcha(&self, cid: &str) -> Result<(), AuthError> {
        self.conn
            .execute(
                "UPDATE auth_captchas SET used_at = ?1 WHERE id = ?2 AND used_at IS NULL",
                params![now_iso(), cid.trim()],
            )
            .map_err(backend_err)?;
        Ok(())
    }

    /// 签发访问令牌 + 刷新令牌 + 会话（内部共用）。
    fn issue_session(
        &mut self,
        user: &User,
        ttl_seconds: i64,
        remember_me: bool,
        audit_action: &str,
        audit_detail: &str,
    ) -> Result<LoginResult, AuthError> {
        let token = password::generate_token()?;
        let token_hash = password::hash_token(&token);
        let refresh_token = password::generate_token()?;
        let refresh_hash = password::hash_token(&refresh_token);
        let now_secs = now_unix_secs();
        let created_at = iso_from_secs(now_secs);
        let expires_at = if ttl_seconds == 0 {
            created_at.clone()
        } else {
            iso_from_secs(now_secs.saturating_add(ttl_seconds))
        };
        let session = Session {
            id: new_id("ses"),
            user_id: user.id.clone(),
            actor: user.actor.clone(),
            created_at: created_at.clone(),
            expires_at,
            revoked_at: None,
            ttl_seconds,
        };
        self.conn
            .execute(
                "INSERT INTO sessions (id, token_hash, user_id, actor, created_at, expires_at, revoked_at, ttl_seconds) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)",
                params![
                    session.id,
                    token_hash,
                    session.user_id,
                    session.actor,
                    session.created_at,
                    session.expires_at,
                    session.ttl_seconds
                ],
            )
            .map_err(backend_err)?;
        let refresh_ttl = if remember_me {
            REMEMBER_SESSION_TTL_SECONDS
        } else {
            ttl_seconds.saturating_mul(7).max(86_400)
        };
        let refresh_expires = iso_from_secs(now_secs.saturating_add(refresh_ttl));
        self.conn
            .execute(
                "INSERT INTO refresh_tokens (id, token_hash, session_id, user_id, created_at, expires_at, revoked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                params![
                    new_id("rt"),
                    refresh_hash,
                    session.id,
                    user.id,
                    created_at,
                    refresh_expires
                ],
            )
            .map_err(backend_err)?;
        let resource = format!("session:{}", session.id);
        let _ = self.record_audit(&session.actor, audit_action, &resource, "ok", audit_detail);
        Ok(LoginResult {
            token,
            refresh_token: Some(refresh_token),
            session,
            user: user.clone(),
        })
    }

    /// 刷新访问令牌：校验刷新令牌（未撤销/未过期），旋转刷新令牌并顺延会话。
    pub fn refresh_session(
        &mut self,
        refresh_token: &str,
        ttl_seconds: i64,
    ) -> Result<LoginResult, AuthError> {
        let refresh_token = refresh_token.trim();
        if refresh_token.is_empty() {
            return Err(AuthError::new(401, "INVALID_REFRESH_TOKEN", "刷新令牌无效"));
        }
        let hash = password::hash_token(refresh_token);
        let row = self
            .conn
            .query_row(
                "SELECT id, session_id, user_id, expires_at, revoked_at FROM refresh_tokens WHERE token_hash = ?1",
                params![hash],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(backend_err)?;
        let Some((rt_id, session_id, _user_id, expires_at, revoked_at)) = row else {
            return Err(AuthError::new(401, "INVALID_REFRESH_TOKEN", "刷新令牌无效"));
        };
        if revoked_at.is_some() {
            return Err(AuthError::new(
                401,
                "INVALID_REFRESH_TOKEN",
                "刷新令牌已撤销",
            ));
        }
        let now = now_iso();
        if expires_at <= now {
            return Err(AuthError::new(
                401,
                "REFRESH_TOKEN_EXPIRED",
                "刷新令牌已过期，请重新登录",
            ));
        }
        let Some(mut session) = fetch_session(&self.conn, &session_id)? else {
            return Err(AuthError::new(401, "INVALID_REFRESH_TOKEN", "刷新令牌无效"));
        };
        if session.revoked_at.is_some() {
            return Err(AuthError::new(401, "INVALID_REFRESH_TOKEN", "会话已撤销"));
        }
        let user = fetch_user(&self.conn, &session.user_id)?;
        if user.disabled {
            return Err(AuthError::new(403, "ACCOUNT_DISABLED", "账号已停用"));
        }
        let ttl = if ttl_seconds < 0 {
            if session.ttl_seconds > 0 {
                session.ttl_seconds
            } else {
                DEFAULT_SESSION_TTL_SECONDS
            }
        } else {
            ttl_seconds
        };
        let new_token = password::generate_token()?;
        let new_token_hash = password::hash_token(&new_token);
        let new_refresh = password::generate_token()?;
        let new_refresh_hash = password::hash_token(&new_refresh);
        let now_secs = now_unix_secs();
        let new_expires = iso_from_secs(now_secs.saturating_add(ttl));
        let tx = self.conn.transaction().map_err(backend_err)?;
        tx.execute(
            "UPDATE sessions SET token_hash = ?1, expires_at = ?2, ttl_seconds = ?3 WHERE id = ?4",
            params![new_token_hash, new_expires, ttl, session_id],
        )
        .map_err(backend_err)?;
        tx.execute(
            "UPDATE refresh_tokens SET revoked_at = ?1 WHERE id = ?2",
            params![now, rt_id],
        )
        .map_err(backend_err)?;
        let new_rt_id = new_id("rt");
        let refresh_expires = iso_from_secs(
            now_secs.saturating_add(REMEMBER_SESSION_TTL_SECONDS.max(ttl.saturating_mul(7))),
        );
        tx.execute(
            "INSERT INTO refresh_tokens (id, token_hash, session_id, user_id, created_at, expires_at, revoked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
            params![new_rt_id, new_refresh_hash, session_id, user.id, now, refresh_expires],
        )
        .map_err(backend_err)?;
        tx.commit().map_err(backend_err)?;
        session.expires_at = new_expires;
        session.ttl_seconds = ttl;
        let _ = self.record_audit(
            &user.actor,
            "auth.session.refresh",
            &format!("session:{}", session.id),
            "ok",
            "",
        );
        Ok(LoginResult {
            token: new_token,
            refresh_token: Some(new_refresh),
            session,
            user,
        })
    }

    /// 解析会话令牌：依次校验令牌是否存在、是否撤销、是否过期、用户是否停用；滑动过期时顺延。
    pub fn resolve_session(&self, token: &str) -> Result<(Session, User), AuthError> {
        let token = token.trim();
        if token.is_empty() {
            return Err(invalid_session());
        }
        let token_hash = password::hash_token(token);
        let found = self
            .conn
            .query_row(
                "SELECT s.id, s.user_id, s.actor, s.created_at, s.expires_at, s.revoked_at, s.ttl_seconds, \
                 u.id, u.email, u.name, u.actor, u.is_admin, u.disabled, u.must_change_password, \
                 u.password_changed_at, u.password_expires_at, u.created_at, u.updated_at \
                 FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
                params![token_hash],
                |row| {
                    Ok((
                        session_from_row(row)?,
                        User {
                            id: row.get(7)?,
                            email: row.get(8)?,
                            name: row.get(9)?,
                            actor: row.get(10)?,
                            is_admin: row.get::<_, i64>(11)? != 0,
                            disabled: row.get::<_, i64>(12)? != 0,
                            must_change_password: row.get::<_, i64>(13)? != 0,
                            password_changed_at: row.get(14)?,
                            password_expires_at: row.get(15)?,
                            created_at: row.get(16)?,
                            updated_at: row.get(17)?,
                        },
                    ))
                },
            )
            .optional()
            .map_err(backend_err)?
            .ok_or_else(invalid_session)?;
        let (mut session, user) = found;
        if user.disabled {
            return Err(AuthError::new(403, "ACCOUNT_DISABLED", "账号已停用"));
        }
        if session.revoked_at.is_some() {
            return Err(AuthError::new(401, "SESSION_REVOKED", "会话已退出或撤销"));
        }
        let now = now_iso();
        if session.expires_at <= now {
            return Err(AuthError::new(
                401,
                "SESSION_EXPIRED",
                "会话已过期，请重新登录",
            ));
        }
        if self.options.sliding_sessions && session.ttl_seconds > 0 {
            let new_expires = iso_from_secs(now_unix_secs().saturating_add(session.ttl_seconds));
            self.conn
                .execute(
                    "UPDATE sessions SET expires_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                    params![new_expires, session.id],
                )
                .map_err(backend_err)?;
            session.expires_at = new_expires;
        }
        Ok((session, user))
    }

    /// 登出：撤销令牌对应的未撤销会话并记审计；空令牌、未知令牌或已撤销会话幂等返回 `Ok(None)`。
    pub fn logout(&mut self, token: &str) -> Result<Option<Session>, AuthError> {
        let token = token.trim();
        if token.is_empty() {
            return Ok(None);
        }
        let token_hash = password::hash_token(token);
        let found = self
            .conn
            .query_row(
                "SELECT id, user_id, actor, created_at, expires_at, revoked_at, ttl_seconds FROM sessions WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![token_hash],
                session_from_row,
            )
            .optional()
            .map_err(backend_err)?;
        let Some(mut session) = found else {
            return Ok(None);
        };
        let revoked_at = now_iso();
        let tx = self.conn.transaction().map_err(backend_err)?;
        tx.execute(
            "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
            params![revoked_at, session.id],
        )
        .map_err(backend_err)?;
        tx.execute(
            "UPDATE refresh_tokens SET revoked_at = ?1 WHERE session_id = ?2 AND revoked_at IS NULL",
            params![revoked_at, session.id],
        )
        .map_err(backend_err)?;
        tx.commit().map_err(backend_err)?;
        session.revoked_at = Some(revoked_at);
        let resource = format!("session:{}", session.id);
        let _ = self.record_audit(&session.actor, "auth.logout", &resource, "ok", "");
        Ok(Some(session))
    }

    /// 外部身份（OIDC/SSO）登录：按 provider + subject 查找或按邮箱绑定/自动建号，
    /// 签发会话并写 `auth.sso.login` 审计。
    pub fn login_with_sso(
        &mut self,
        provider: &str,
        claims: &SsoClaims,
        auto_provision: bool,
        ttl_seconds: i64,
        remember_me: bool,
    ) -> Result<LoginResult, AuthError> {
        let linked: Option<String> = self
            .conn
            .query_row(
                "SELECT user_id FROM user_identities WHERE provider = ?1 AND subject = ?2",
                params![provider, claims.sub],
                |row| row.get(0),
            )
            .optional()
            .map_err(backend_err)?;
        let user = if let Some(user_id) = linked {
            fetch_user(&self.conn, &user_id)?
        } else {
            let existing = fetch_user_credentials(&self.conn, &claims.email)?.map(|(user, _)| user);
            let user = match existing {
                Some(user) => user,
                None if auto_provision => {
                    // 自动建号：随机口令（不可用于本地登录），actor 从用户名/邮箱前缀派生并保证唯一
                    let token = password::generate_token()?;
                    let password = format!("Sso1-{}", &token[..16]);
                    let base_actor = if !claims.preferred_username.is_empty()
                        && validate_actor(&claims.preferred_username).is_ok()
                    {
                        claims.preferred_username.clone()
                    } else {
                        let local = claims.email.split('@').next().unwrap_or("user");
                        let cleaned: String = local
                            .chars()
                            .filter(|c| {
                                c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@')
                            })
                            .collect();
                        if cleaned.is_empty() {
                            format!("sso_{}", &sha256_hex(&claims.sub)[..8])
                        } else {
                            cleaned
                        }
                    };
                    let mut actor = base_actor.chars().take(64).collect::<String>();
                    let mut suffix = 1;
                    while actor_taken(&self.conn, &actor)? {
                        actor = format!("{}_{}", &base_actor[..base_actor.len().min(56)], suffix);
                        suffix += 1;
                    }
                    let name = if claims.name.trim().is_empty() {
                        actor.clone()
                    } else {
                        claims.name.trim().chars().take(64).collect()
                    };
                    self.create_user(NewUser {
                        email: claims.email.clone(),
                        name,
                        actor,
                        password,
                        must_change_password: false,
                    })?
                }
                None => {
                    return Err(AuthError::new(
                        403,
                        "SSO_USER_NOT_FOUND",
                        "SSO 身份未绑定本地账号，且未启用自动建号",
                    ));
                }
            };
            self.conn
                .execute(
                    "INSERT INTO user_identities (provider, subject, user_id, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![provider, claims.sub, user.id, now_iso()],
                )
                .map_err(backend_err)?;
            user
        };
        if user.disabled {
            return Err(AuthError::new(403, "ACCOUNT_DISABLED", "账号已停用"));
        }
        let ttl = if ttl_seconds < 0 {
            DEFAULT_SESSION_TTL_SECONDS
        } else {
            ttl_seconds
        };
        let detail = format!("provider={provider} sub={}", claims.sub);
        self.issue_session(&user, ttl, remember_me, "auth.sso.login", &detail)
    }

    // ---------- 二期：审计日志 ----------

    /// 写入一条审计记录（`actor` 空白记 `anonymous`；`action/resource/outcome` 去首尾空白；`detail` 原样）。
    pub fn record_audit(
        &self,
        actor: &str,
        action: &str,
        resource: &str,
        outcome: &str,
        detail: &str,
    ) -> Result<AuditEntry, AuthError> {
        insert_audit(&self.conn, actor, action, resource, outcome, detail)
    }

    /// 查询当前审计日志：`limit == 0` 按 100，clamp 到 `1..=500`；`action` 精确过滤；
    /// 按 `at DESC, id DESC` 排序。
    pub fn list_audit(
        &self,
        limit: u32,
        action: Option<&str>,
    ) -> Result<Vec<AuditEntry>, AuthError> {
        let mut rows = self.list_audit_filtered(action, None)?;
        let limit = if limit == 0 { 100 } else { limit };
        rows.truncate(limit.clamp(1, 500) as usize);
        Ok(rows)
    }

    /// 查询当前审计日志（分页 + 可选文本模糊搜索 `q`：actor/action/resource/detail），返回 (rows, total)。
    pub fn list_audit_page(
        &self,
        limit: u32,
        offset: u32,
        action: Option<&str>,
        q: Option<&str>,
    ) -> Result<(Vec<AuditEntry>, usize), AuthError> {
        let rows = self.list_audit_filtered(action, q)?;
        let total = rows.len();
        let limit = if limit == 0 { 100 } else { limit };
        let limit = limit.clamp(1, 500) as usize;
        let offset = offset as usize;
        let items = rows.into_iter().skip(offset).take(limit).collect();
        Ok((items, total))
    }

    fn list_audit_filtered(
        &self,
        action: Option<&str>,
        q: Option<&str>,
    ) -> Result<Vec<AuditEntry>, AuthError> {
        let sql = format!("SELECT {AUDIT_COLUMNS} FROM auth_audit ORDER BY at DESC, id DESC");
        let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
        let rows = stmt
            .query_map([], audit_from_row)
            .map_err(backend_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(backend_err)?;
        let needle = q.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        Ok(rows
            .into_iter()
            .filter(|entry| action.is_none_or(|a| entry.action == a))
            .filter(|entry| match &needle {
                None => true,
                Some(needle) => {
                    entry.actor.to_lowercase().contains(needle)
                        || entry.action.to_lowercase().contains(needle)
                        || entry.resource.to_lowercase().contains(needle)
                        || entry.detail.to_lowercase().contains(needle)
                        || entry.outcome.to_lowercase().contains(needle)
                }
            })
            .collect())
    }

    /// 校验归档表 + 当前表的完整哈希链；发现被篡改/断链时 `valid=false` 并给出首个异常条目 id。
    pub fn verify_audit_chain(&self) -> Result<AuditVerification, AuthError> {
        let mut expected_prev = String::new();
        let mut checked = 0usize;
        for table in ["auth_audit_archive", "auth_audit"] {
            let sql = format!("SELECT {AUDIT_COLUMNS} FROM {table} ORDER BY rowid");
            let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
            let rows = stmt
                .query_map([], audit_from_row)
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?;
            for entry in rows {
                checked += 1;
                if entry.prev_hash != expected_prev || entry.hash != audit_hash(&entry) {
                    return Ok(AuditVerification {
                        valid: false,
                        checked,
                        broken_at: Some(entry.id),
                    });
                }
                expected_prev = entry.hash;
            }
        }
        Ok(AuditVerification {
            valid: true,
            checked,
            broken_at: None,
        })
    }

    /// 归档审计：把 `before` 之前（ISO 时间早于；`None` 表示全部）的当前审计搬到归档表，返回条数。
    /// 归档保留原哈希链，校验跨两张表连续。
    pub fn archive_audit(&mut self, before: Option<&str>) -> Result<usize, AuthError> {
        let tx = self.conn.transaction().map_err(backend_err)?;
        let rows: Vec<AuditRowTuple> = {
            let mut stmt = match before {
                Some(_) => tx
                    .prepare(&format!(
                        "SELECT {AUDIT_COLUMNS} FROM auth_audit WHERE at < ?1 ORDER BY rowid"
                    ))
                    .map_err(backend_err)?,
                None => tx
                    .prepare(&format!(
                        "SELECT {AUDIT_COLUMNS} FROM auth_audit ORDER BY rowid"
                    ))
                    .map_err(backend_err)?,
            };
            let mapped = match before {
                Some(cut) => stmt
                    .query_map(params![cut], audit_row_tuple)
                    .map_err(backend_err)?,
                None => stmt.query_map([], audit_row_tuple).map_err(backend_err)?,
            };
            mapped
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?
        };
        let count = rows.len();
        for entry in &rows {
            tx.execute(
                &format!(
                    "INSERT INTO auth_audit_archive ({AUDIT_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
                ),
                params![
                    entry.0, entry.1, entry.2, entry.3, entry.4, entry.5, entry.6, entry.7, entry.8
                ],
            )
            .map_err(backend_err)?;
            tx.execute("DELETE FROM auth_audit WHERE id = ?1", params![entry.0])
                .map_err(backend_err)?;
        }
        tx.commit().map_err(backend_err)?;
        Ok(count)
    }

    /// 全部审计（归档按原顺序在前，当前表在后），供导出使用。
    pub fn all_audit_entries(&self) -> Result<Vec<AuditEntry>, AuthError> {
        let mut out = Vec::new();
        for table in ["auth_audit_archive", "auth_audit"] {
            let sql = format!("SELECT {AUDIT_COLUMNS} FROM {table} ORDER BY rowid");
            let mut stmt = self.conn.prepare(&sql).map_err(backend_err)?;
            let rows = stmt
                .query_map([], audit_from_row)
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?;
            out.extend(rows);
        }
        Ok(out)
    }

    /// 导出审计为 CSV（含表头，字段按 RFC4180 转义）。
    pub fn export_audit_csv(&self) -> Result<String, AuthError> {
        fn esc(value: &str) -> String {
            if value.contains(',')
                || value.contains('"')
                || value.contains('\n')
                || value.contains('\r')
            {
                format!("\"{}\"", value.replace('"', "\"\""))
            } else {
                value.to_string()
            }
        }
        let mut out = String::from("id,at,actor,action,resource,outcome,detail,prev_hash,hash\n");
        for e in self.all_audit_entries()? {
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{}\n",
                esc(&e.id),
                esc(&e.at),
                esc(&e.actor),
                esc(&e.action),
                esc(&e.resource),
                esc(&e.outcome),
                esc(&e.detail),
                esc(&e.prev_hash),
                esc(&e.hash)
            ));
        }
        Ok(out)
    }

    /// 导出审计为 JSON 数组。
    pub fn export_audit_json(&self) -> Result<String, AuthError> {
        let entries = self.all_audit_entries()?;
        serde_json::to_string_pretty(&entries).map_err(json_err)
    }

    /// 记录一条权限判定审计（`/api/auth/check` 等调用方使用）。
    pub fn record_check_audit(
        &self,
        actor: &str,
        result: &CheckResult,
        organization_id: Option<&str>,
    ) -> Result<AuditEntry, AuthError> {
        let detail = format!(
            "actor={} permission={} org={} context_org={}",
            result.actor,
            result.permission,
            result.organization_id.as_deref().unwrap_or("-"),
            organization_id.unwrap_or("-")
        );
        self.record_audit(
            actor,
            "auth.check",
            &format!("permission:{}", result.permission),
            if result.allowed { "allowed" } else { "denied" },
            &detail,
        )
    }
}
