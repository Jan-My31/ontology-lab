//! SQLite 存储与权限判定。

use crate::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 认证/授权存储：组织、角色、成员与权限判定。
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

/// UTC 时间，形如 `2026-12-17T12:00:00Z`。不引时间库，按公历换算。
fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_from_unix(secs)
}

fn iso_from_unix(secs: i64) -> String {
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
            created_at: row.get(6)?,
            updated_at: row.get(7)?,
        })
    }

    fn decode(self) -> Result<Role, AuthError> {
        let permissions = decode_strings(&self.permissions)?;
        Ok(Role {
            id: self.id,
            organization_id: self.organization_id,
            name: self.name,
            label: self.label,
            description: self.description,
            permissions,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

const ROLE_COLUMNS: &str =
    "id, organization_id, name, label, description, permissions, created_at, updated_at";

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
             );",
        )
        .map_err(backend_err)?;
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
        let now = now_iso();
        self.conn
            .execute(
                "INSERT INTO roles (id, organization_id, name, label, description, permissions, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    org_id,
                    name,
                    input.label,
                    input.description,
                    permissions_json,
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
        let permissions_json = encode_strings(&permissions)?;
        let updated_at = now_iso();
        self.conn
            .execute(
                "UPDATE roles SET name = ?1, label = ?2, description = ?3, permissions = ?4, updated_at = ?5 WHERE id = ?6 AND organization_id = ?7",
                params![
                    name,
                    label,
                    description,
                    permissions_json,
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

    /// 某组织内授予该权限的角色 id（按成员角色顺序，去重保序）。
    fn matched_roles_in_org(
        &self,
        org_id: &str,
        actor: &str,
        permission: &str,
    ) -> Result<Vec<String>, AuthError> {
        let Some(membership) = fetch_membership(&self.conn, org_id, actor)? else {
            return Ok(Vec::new());
        };
        let mut matched: Vec<String> = Vec::new();
        for role_id in &membership.roles {
            if matched.contains(role_id) {
                continue;
            }
            let Some(role) = fetch_role_opt(&self.conn, org_id, role_id)? else {
                continue;
            };
            if role
                .permissions
                .iter()
                .any(|pattern| matches(pattern, permission))
            {
                matched.push(role_id.clone());
            }
        }
        Ok(matched)
    }
}
