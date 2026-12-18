//! SQLite 存储与权限判定。

use crate::password;
use crate::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 登录会话默认有效期：12 小时（秒）。`login` 的 `ttl_seconds < 0` 时使用。
pub const DEFAULT_SESSION_TTL_SECONDS: i64 = 43_200;

/// 认证/授权存储：组织、角色、成员、用户、登录会话、审计日志与权限判定。
pub struct AuthStore {
    conn: Connection,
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

/// 读取某组织全部角色的继承关系（`role_id -> inherits`）。
fn load_inherits_map(
    conn: &Connection,
    org_id: &str,
) -> Result<BTreeMap<String, Vec<String>>, AuthError> {
    let mut stmt = conn
        .prepare("SELECT id, inherits FROM roles WHERE organization_id = ?1")
        .map_err(backend_err)?;
    let rows = stmt
        .query_map(params![org_id], |row| {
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
    // 0 未访问，1 访问中，2 已完成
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

/// 校验并归一继承角色 id 列表：去重保序；目标必须属于同组织；合并后的继承图不能成环。
fn normalize_inherits(
    conn: &Connection,
    org_id: &str,
    raw: Vec<String>,
    self_id: Option<&str>,
) -> Result<Vec<String>, AuthError> {
    let mut inherits: Vec<String> = Vec::new();
    for role_id in raw {
        let mut edges = load_inherits_map(conn, org_id)?;
        if !edges.contains_key(&role_id) {
            return Err(AuthError::new(
                400,
                "ROLE_NOT_IN_ORG",
                format!("继承的角色不存在或不属于该组织：{role_id}"),
            ));
        }
        if !inherits.contains(&role_id) {
            inherits.push(role_id.clone());
        }
        if let Some(self_id) = self_id {
            edges.insert(self_id.to_string(), inherits.clone());
        }
        if inherits_has_cycle(&edges) {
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
        "SELECT id, name, description, created_at, updated_at FROM organizations WHERE id = ?1",
        params![id],
        |row| {
            Ok(Organization {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(backend_err)?
    .ok_or_else(|| org_not_found(id))
}

struct RoleRow {
    id: String,
    organization_id: String,
    name: String,
    label: String,
    description: String,
    permissions: String,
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
            inherits: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
        })
    }

    fn decode(self) -> Result<Role, AuthError> {
        let permissions = decode_strings(&self.permissions)?;
        let inherits = decode_strings(&self.inherits)?;
        Ok(Role {
            id: self.id,
            organization_id: self.organization_id,
            name: self.name,
            label: self.label,
            description: self.description,
            permissions,
            inherits,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const ROLE_COLUMNS: &str =
    "id, organization_id, name, label, description, permissions, inherits, created_at, updated_at";

fn fetch_role(conn: &Connection, org_id: &str, role_id: &str) -> Result<Role, AuthError> {
    let sql = format!("SELECT {ROLE_COLUMNS} FROM roles WHERE id = ?1 AND organization_id = ?2");
    let raw = conn
        .query_row(&sql, params![role_id, org_id], RoleRow::from_row)
        .optional()
        .map_err(backend_err)?
        .ok_or_else(|| role_not_found(role_id))?;
    raw.decode()
}

fn fetch_role_opt(
    conn: &Connection,
    org_id: &str,
    role_id: &str,
) -> Result<Option<Role>, AuthError> {
    let sql = format!("SELECT {ROLE_COLUMNS} FROM roles WHERE id = ?1 AND organization_id = ?2");
    let raw = conn
        .query_row(&sql, params![role_id, org_id], RoleRow::from_row)
        .optional()
        .map_err(backend_err)?;
    raw.map(RoleRow::decode).transpose()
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

const USER_COLUMNS: &str = "id, email, name, actor, is_admin, created_at, updated_at";

fn user_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        actor: row.get(3)?,
        is_admin: row.get::<_, i64>(4)? != 0,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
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

fn validate_password(password: &str) -> Result<(), AuthError> {
    if (8..=128).contains(&password.chars().count()) {
        Ok(())
    } else {
        Err(AuthError::new(
            400,
            "INVALID_PASSWORD",
            "密码长度需为 8~128 个字符",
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

const SESSION_COLUMNS: &str = "id, user_id, actor, created_at, expires_at, revoked_at";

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
        Ok((user_from_row(row)?, row.get::<_, String>(7)?))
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
    })
}

fn audit_actor(actor: &str) -> String {
    let actor = actor.trim();
    if actor.is_empty() {
        "anonymous".to_string()
    } else {
        actor.to_string()
    }
}

/// 写入一条审计记录：`actor` 空白记 `anonymous`，`action/resource/outcome` 去首尾空白，`detail` 原样保留。
fn insert_audit(
    conn: &Connection,
    actor: &str,
    action: &str,
    resource: &str,
    outcome: &str,
    detail: &str,
) -> Result<AuditEntry, AuthError> {
    let entry = AuditEntry {
        id: new_id("aud"),
        at: now_iso(),
        actor: audit_actor(actor),
        action: action.trim().to_string(),
        resource: resource.trim().to_string(),
        outcome: outcome.trim().to_string(),
        detail: detail.to_string(),
    };
    conn.execute(
        "INSERT INTO auth_audit (id, at, actor, action, resource, outcome, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            &entry.id,
            &entry.at,
            &entry.actor,
            &entry.action,
            &entry.resource,
            &entry.outcome,
            &entry.detail
        ],
    )
    .map_err(backend_err)?;
    Ok(entry)
}

impl AuthStore {
    /// 打开 SQLite 文件或 `:memory:`，并初始化表结构。
    pub fn open(path: &str) -> Result<Self, AuthError> {
        let conn = Connection::open(path).map_err(backend_err)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS organizations (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 description TEXT NOT NULL DEFAULT '',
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
                 revoked_at TEXT
             );
             CREATE INDEX IF NOT EXISTS sessions_by_user ON sessions(user_id);
             CREATE TABLE IF NOT EXISTS auth_audit (
                 id TEXT PRIMARY KEY,
                 at TEXT NOT NULL,
                 actor TEXT NOT NULL,
                 action TEXT NOT NULL,
                 resource TEXT NOT NULL,
                 outcome TEXT NOT NULL,
                 detail TEXT NOT NULL DEFAULT ''
             );
             CREATE INDEX IF NOT EXISTS auth_audit_by_at ON auth_audit(at);",
        )
        .map_err(backend_err)?;
        // 三期列迁移：旧库补列后按默认值继续可用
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
        Ok(Self { conn })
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
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO organizations (id, name, description, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, name, input.description, now, now],
            )
            .map_err(backend_err)?;
        Ok(Organization {
            id,
            name,
            description: input.description,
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
                "SELECT id, name, description, created_at, updated_at FROM organizations ORDER BY created_at, id",
            )
            .map_err(backend_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Organization {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    created_at: row.get(3)?,
                    updated_at: row.get(4)?,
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
        let description = patch.description.unwrap_or(existing.description);
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE organizations SET name = ?1, description = ?2, updated_at = ?3 WHERE id = ?4",
                params![name, description, updated_at, id],
            )
            .map_err(backend_err)?;
        Ok(Organization {
            id: existing.id,
            name,
            description,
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
        if !org_exists(&self.conn, org_id)? {
            return Err(org_not_found(org_id));
        }
        let name = validate_role_name(&input.name)?;
        if role_name_taken(&self.conn, org_id, &name, None)? {
            return Err(AuthError::new(
                409,
                "ROLE_NAME_EXISTS",
                format!("角色名已存在：{name}"),
            ));
        }
        let permissions = normalize_permissions(input.permissions)?;
        let permissions_json = encode_strings(&permissions)?;
        let id = new_id("role");
        let inherits = normalize_inherits(&self.conn, org_id, input.inherits, None)?;
        let inherits_json = encode_strings(&inherits)?;
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO roles (id, organization_id, name, label, description, permissions, inherits, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    id,
                    org_id,
                    name,
                    input.label,
                    input.description,
                    permissions_json,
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
            inherits,
            created_at: now.clone(),
            updated_at: now,
        })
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
        let inherits = match patch.inherits {
            Some(raw) => normalize_inherits(&self.conn, org_id, raw, Some(role_id))?,
            None => existing.inherits,
        };
        let permissions_json = encode_strings(&permissions)?;
        let inherits_json = encode_strings(&inherits)?;
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE roles SET name = ?1, label = ?2, description = ?3, permissions = ?4, inherits = ?5, updated_at = ?6 WHERE id = ?7 AND organization_id = ?8",
                params![
                    name,
                    label,
                    description,
                    permissions_json,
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
        // 同步清理其它角色对已删角色的继承引用
        let inheritors: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, inherits FROM roles WHERE organization_id = ?1")
                .map_err(backend_err)?;
            stmt.query_map(params![org_id], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(backend_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(backend_err)?
        };
        for (other_id, inherits_json) in inheritors {
            let inherits = decode_strings(&inherits_json)?;
            if inherits.iter().any(|id| id == role_id) {
                let remaining: Vec<String> =
                    inherits.into_iter().filter(|id| id != role_id).collect();
                let remaining_json = encode_strings(&remaining)?;
                let updated_at = now_iso();
                tx.execute(
                    "UPDATE roles SET inherits = ?1, updated_at = ?2 WHERE id = ?3 AND organization_id = ?4",
                    params![remaining_json, updated_at, other_id, org_id],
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

    /// 判定 `actor` 是否拥有 `permission`；`organization_id` 为空时按组织 id 顺序取第一个命中组织。
    pub fn check(
        &self,
        actor: &str,
        permission: &str,
        organization_id: Option<&str>,
    ) -> Result<CheckResult, AuthError> {
        validate_actor(actor).map_err(|reason| invalid_actor(&reason))?;
        validate_permission(permission)
            .map_err(|reason| invalid_permission(permission, &reason))?;
        match organization_id {
            Some(org_id) => {
                if !org_exists(&self.conn, org_id)? {
                    return Err(org_not_found(org_id));
                }
                let matched_roles = self.matched_roles_in_org(org_id, actor, permission)?;
                Ok(CheckResult {
                    allowed: !matched_roles.is_empty(),
                    actor: actor.to_string(),
                    permission: permission.to_string(),
                    organization_id: Some(org_id.to_string()),
                    matched_roles,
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
                for org_id in org_ids {
                    let matched_roles = self.matched_roles_in_org(&org_id, actor, permission)?;
                    if !matched_roles.is_empty() {
                        return Ok(CheckResult {
                            allowed: true,
                            actor: actor.to_string(),
                            permission: permission.to_string(),
                            organization_id: Some(org_id),
                            matched_roles,
                        });
                    }
                }
                Ok(CheckResult {
                    allowed: false,
                    actor: actor.to_string(),
                    permission: permission.to_string(),
                    organization_id: None,
                    matched_roles: Vec::new(),
                })
            }
        }
    }

    /// 某组织内直接命中该权限的角色 id（沿成员角色的继承链广度优先展开，去重保序）。
    ///
    /// 顺序：成员绑定的角色按顺序在前，其后按继承链逐层展开；只有自身 `permissions`
    /// 里有模式匹配目标权限的角色才计入。
    fn matched_roles_in_org(
        &self,
        org_id: &str,
        actor: &str,
        permission: &str,
    ) -> Result<Vec<String>, AuthError> {
        let Some(membership) = fetch_membership(&self.conn, org_id, actor)? else {
            return Ok(Vec::new());
        };
        let mut queue: VecDeque<String> = membership.roles.iter().cloned().collect();
        let mut visited: Vec<String> = Vec::new();
        let mut matched: Vec<String> = Vec::new();
        while let Some(role_id) = queue.pop_front() {
            if visited.contains(&role_id) {
                continue;
            }
            visited.push(role_id.clone());
            let Some(role) = fetch_role_opt(&self.conn, org_id, &role_id)? else {
                continue;
            };
            if role
                .permissions
                .iter()
                .any(|pattern| matches(pattern, permission))
                && !matched.contains(&role_id)
            {
                matched.push(role_id.clone());
            }
            for parent in &role.inherits {
                if !visited.contains(parent) {
                    queue.push_back(parent.clone());
                }
            }
        }
        Ok(matched)
    }

    // ---------- 二期：用户 ----------

    /// 创建用户：邮箱归一为 trim + 小写并唯一；`actor` 唯一；密码加盐哈希入库；`name` 缺省回退 `actor`。
    ///
    /// 库中尚无任何用户时，创建的第一个用户自动成为平台管理员（`is_admin=true`）。
    pub fn create_user(&mut self, input: NewUser) -> Result<User, AuthError> {
        let email = normalize_email(&input.email);
        validate_email(&email, &input.email)?;
        validate_actor(&input.actor).map_err(|reason| invalid_actor(&reason))?;
        validate_password(&input.password)?;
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
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO users (id, email, name, actor, password_hash, is_admin, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    email,
                    name,
                    input.actor,
                    password_hash,
                    i64::from(is_admin),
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
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE users SET name = ?1, is_admin = ?2, updated_at = ?3 WHERE id = ?4",
                params![name, i64::from(is_admin), updated_at, id],
            )
            .map_err(backend_err)?;
        Ok(User {
            id: existing.id,
            email: existing.email,
            name,
            actor: existing.actor,
            is_admin,
            created_at: existing.created_at,
            updated_at,
        })
    }

    /// 管理员重置口令：校验新口令格式后重算哈希，并撤销该用户全部会话（含当前会话）。
    pub fn set_password(&mut self, user_id: &str, new_password: &str) -> Result<(), AuthError> {
        fetch_user(&self.conn, user_id)?;
        validate_password(new_password)?;
        let password_hash = password::hash_password(new_password)?;
        let now = now_iso();
        self.conn
            .execute(
                "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE id = ?3",
                params![password_hash, now, user_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
                params![now, user_id],
            )
            .map_err(backend_err)?;
        Ok(())
    }

    /// 自助改密：校验新口令与当前口令，更新哈希并撤销**除 `keep_session_id` 外**的其它会话；写 `auth.password.change` 审计。
    pub fn change_password(
        &mut self,
        user_id: &str,
        current_password: &str,
        new_password: &str,
        keep_session_id: &str,
    ) -> Result<(), AuthError> {
        let user = fetch_user(&self.conn, user_id)?;
        validate_password(new_password)?;
        let current_hash = fetch_password_hash(&self.conn, user_id)?;
        if !password::verify_password(current_password, &current_hash) {
            return Err(AuthError::new(
                400,
                "INVALID_CURRENT_PASSWORD",
                "当前密码不正确",
            ));
        }
        let new_hash = password::hash_password(new_password)?;
        let now = now_iso();
        self.conn
            .execute(
                "UPDATE users SET password_hash = ?1, updated_at = ?2 WHERE id = ?3",
                params![new_hash, now, user_id],
            )
            .map_err(backend_err)?;
        self.conn
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE user_id = ?2 AND id != ?3 AND revoked_at IS NULL",
                params![now, user_id, keep_session_id],
            )
            .map_err(backend_err)?;
        let resource = format!("user:{user_id}");
        let _ = self.record_audit(&user.actor, "auth.password.change", &resource, "ok", "");
        Ok(())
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

    // ---------- 二期：登录会话 ----------

    /// 登录：校验邮箱与密码，签发会话令牌（明文只在返回值中出现，库中存 SHA-256 摘要）。
    ///
    /// `ttl_seconds < 0` 使用 [`DEFAULT_SESSION_TTL_SECONDS`]；`0` 表示立即过期（`expires_at == created_at`）。
    /// 失败统一返回 401 `INVALID_CREDENTIALS` 并尽力写入失败审计，不区分“邮箱不存在”与“密码错误”。
    pub fn login(
        &mut self,
        email: &str,
        password: &str,
        ttl_seconds: i64,
    ) -> Result<LoginResult, AuthError> {
        let email = normalize_email(email);
        let invalid = || AuthError::new(401, "INVALID_CREDENTIALS", "邮箱或密码不正确");
        let credentials = fetch_user_credentials(&self.conn, &email)?;
        let user = match credentials {
            Some((user, password_hash)) if password::verify_password(password, &password_hash) => {
                user
            }
            _ => {
                let actor = if email.is_empty() {
                    "anonymous"
                } else {
                    email.as_str()
                };
                let _ =
                    self.record_audit(actor, "auth.login", "session", "failed", "邮箱或密码不正确");
                return Err(invalid());
            }
        };
        let ttl = if ttl_seconds < 0 {
            DEFAULT_SESSION_TTL_SECONDS
        } else {
            ttl_seconds
        };
        let token = password::generate_token()?;
        let token_hash = password::hash_token(&token);
        let now_secs = now_unix_secs();
        let created_at = iso_from_secs(now_secs);
        let expires_at = if ttl == 0 {
            created_at.clone()
        } else {
            iso_from_secs(now_secs.saturating_add(ttl))
        };
        let session = Session {
            id: new_id("ses"),
            user_id: user.id.clone(),
            actor: user.actor.clone(),
            created_at,
            expires_at,
            revoked_at: None,
        };
        self.conn
            .execute(
                "INSERT INTO sessions (id, token_hash, user_id, actor, created_at, expires_at, revoked_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                params![
                    session.id,
                    token_hash,
                    session.user_id,
                    session.actor,
                    session.created_at,
                    session.expires_at
                ],
            )
            .map_err(backend_err)?;
        let resource = format!("session:{}", session.id);
        let detail = format!("email={email}");
        let _ = self.record_audit(&session.actor, "auth.login", &resource, "ok", &detail);
        Ok(LoginResult {
            token,
            session,
            user,
        })
    }

    /// 解析会话令牌：依次校验令牌是否存在、是否撤销、是否过期。
    pub fn resolve_session(&self, token: &str) -> Result<(Session, User), AuthError> {
        let token = token.trim();
        if token.is_empty() {
            return Err(invalid_session());
        }
        let token_hash = password::hash_token(token);
        let found = self
            .conn
            .query_row(
                "SELECT s.id, s.user_id, s.actor, s.created_at, s.expires_at, s.revoked_at, \
                 u.id, u.email, u.name, u.actor, u.is_admin, u.created_at, u.updated_at \
                 FROM sessions s JOIN users u ON u.id = s.user_id WHERE s.token_hash = ?1",
                params![token_hash],
                |row| {
                    Ok((
                        session_from_row(row)?,
                        User {
                            id: row.get(6)?,
                            email: row.get(7)?,
                            name: row.get(8)?,
                            actor: row.get(9)?,
                            is_admin: row.get::<_, i64>(10)? != 0,
                            created_at: row.get(11)?,
                            updated_at: row.get(12)?,
                        },
                    ))
                },
            )
            .optional()
            .map_err(backend_err)?
            .ok_or_else(invalid_session)?;
        let (session, user) = found;
        if session.revoked_at.is_some() {
            return Err(AuthError::new(401, "SESSION_REVOKED", "会话已退出或撤销"));
        }
        if session.expires_at <= now_iso() {
            return Err(AuthError::new(
                401,
                "SESSION_EXPIRED",
                "会话已过期，请重新登录",
            ));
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
                "SELECT id, user_id, actor, created_at, expires_at, revoked_at FROM sessions WHERE token_hash = ?1 AND revoked_at IS NULL",
                params![token_hash],
                session_from_row,
            )
            .optional()
            .map_err(backend_err)?;
        let Some(mut session) = found else {
            return Ok(None);
        };
        let revoked_at = now_iso();
        self.conn
            .execute(
                "UPDATE sessions SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                params![revoked_at, session.id],
            )
            .map_err(backend_err)?;
        session.revoked_at = Some(revoked_at);
        let resource = format!("session:{}", session.id);
        let _ = self.record_audit(&session.actor, "auth.logout", &resource, "ok", "");
        Ok(Some(session))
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

    /// 查询审计日志：`limit == 0` 按 100，clamp 到 `1..=500`；`action` 为 `Some` 时精确过滤；
    /// 按 `at DESC, id DESC` 排序。
    pub fn list_audit(
        &self,
        limit: u32,
        action: Option<&str>,
    ) -> Result<Vec<AuditEntry>, AuthError> {
        let limit = if limit == 0 { 100 } else { limit };
        let limit = i64::from(limit.clamp(1, 500));
        let rows = match action {
            Some(action) => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, at, actor, action, resource, outcome, detail FROM auth_audit \
                         WHERE action = ?1 ORDER BY at DESC, id DESC LIMIT ?2",
                    )
                    .map_err(backend_err)?;
                let mapped = stmt
                    .query_map(params![action, limit], audit_from_row)
                    .map_err(backend_err)?;
                mapped
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(backend_err)?
            }
            None => {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, at, actor, action, resource, outcome, detail FROM auth_audit \
                         ORDER BY at DESC, id DESC LIMIT ?1",
                    )
                    .map_err(backend_err)?;
                let mapped = stmt
                    .query_map(params![limit], audit_from_row)
                    .map_err(backend_err)?;
                mapped
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(backend_err)?
            }
        };
        Ok(rows)
    }
}
