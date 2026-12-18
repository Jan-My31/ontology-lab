//! onto-auth 三期测试：角色继承、平台管理员、口令与会话管理、旧库迁移。

use onto_auth::{
    AuthError, AuthStore, NewOrganization, NewRole, NewUser, Role, UpdateRole, UpdateUser,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn mem() -> AuthStore {
    AuthStore::open(":memory:").expect("打开 :memory: 失败")
}

fn expect_err<T: std::fmt::Debug>(result: Result<T, AuthError>) -> AuthError {
    match result {
        Ok(value) => panic!("期望返回错误，实际成功：{value:?}"),
        Err(err) => err,
    }
}

fn assert_err<T: std::fmt::Debug>(
    result: Result<T, AuthError>,
    status: u16,
    code: &str,
) -> AuthError {
    let err = expect_err(result);
    assert_eq!(err.status, status, "状态码不符：{err:?}");
    assert_eq!(err.code, code, "错误码不符：{err:?}");
    err
}

fn temp_db_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("onto-auth-{tag}-{}-{nanos}.db", std::process::id()))
}

fn seed_org(store: &mut AuthStore, id: &str) {
    store
        .create_org(NewOrganization {
            id: Some(id.to_string()),
            name: format!("组织 {id}"),
            description: String::new(),
            ..Default::default()
        })
        .expect("创建组织失败");
}

fn seed_user(store: &mut AuthStore, email: &str, actor: &str, password: &str) -> onto_auth::User {
    store
        .create_user(NewUser {
            email: email.to_string(),
            name: String::new(),
            actor: actor.to_string(),
            password: password.to_string(),
            ..Default::default()
        })
        .expect("创建用户失败")
}

fn seed_role(
    store: &mut AuthStore,
    org_id: &str,
    name: &str,
    permissions: &[&str],
    inherits: &[&str],
) -> Role {
    store
        .create_role(
            org_id,
            NewRole {
                name: name.to_string(),
                label: String::new(),
                description: String::new(),
                permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
                inherits: inherits.iter().map(|p| (*p).to_string()).collect(),
                ..Default::default()
            },
        )
        .expect("创建角色失败")
}

// ---------- 1. 角色继承 ----------

#[test]
fn role_inheritance_grants_permissions_and_reports_source_roles() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    let base = seed_role(
        &mut store,
        "org-a",
        "base",
        &["shift:read", "report:*"],
        &[],
    );
    let dispatch = seed_role(
        &mut store,
        "org-a",
        "dispatch",
        &["shift:approve"],
        &[&base.id],
    );
    let lead = seed_role(&mut store, "org-a", "lead", &[], &[&dispatch.id]);

    assert_eq!(lead.inherits, vec![dispatch.id.clone()]);
    assert_eq!(base.inherits, Vec::<String>::new());

    store
        .set_member_roles("org-a", "alice", vec![lead.id.clone()])
        .unwrap();

    // 三层继承：lead → dispatch → base
    let read = store.check("alice", "shift:read", Some("org-a")).unwrap();
    assert!(read.allowed);
    assert_eq!(read.matched_roles, vec![base.id.clone()]);
    let approve = store
        .check("alice", "shift:approve", Some("org-a"))
        .unwrap();
    assert!(approve.allowed);
    assert_eq!(approve.matched_roles, vec![dispatch.id.clone()]);
    // `report:*` 以 `*` 结尾，覆盖三段资源级权限
    let report = store
        .check("alice", "report:export:pdf", Some("org-a"))
        .unwrap();
    assert!(report.allowed);
    assert_eq!(report.matched_roles, vec![base.id.clone()]);
    let denied = store.check("alice", "billing:read", Some("org-a")).unwrap();
    assert!(!denied.allowed);
    assert!(denied.matched_roles.is_empty());

    // 直接绑定多个角色时按成员角色顺序在前，再沿继承链展开；去重保序
    store
        .set_member_roles("org-a", "bob", vec![lead.id.clone(), base.id.clone()])
        .unwrap();
    let bob_read = store.check("bob", "shift:read", Some("org-a")).unwrap();
    assert_eq!(
        bob_read.matched_roles,
        vec![base.id.clone()],
        "直接绑定的 base 先命中，继承链上的 base 不再重复"
    );
    let bob_approve = store.check("bob", "shift:approve", Some("org-a")).unwrap();
    assert_eq!(bob_approve.matched_roles, vec![dispatch.id.clone()]);

    // 未指定组织时同样沿继承链命中
    let any_org = store.check("alice", "shift:read", None).unwrap();
    assert!(any_org.allowed);
    assert_eq!(any_org.organization_id.as_deref(), Some("org-a"));
}

#[test]
fn role_inheritance_validates_targets_cycles_and_cleans_up_on_delete() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    seed_org(&mut store, "org-b");
    let other = seed_role(&mut store, "org-b", "other", &["shift:read"], &[]);
    let a = seed_role(&mut store, "org-a", "a", &["shift:read"], &[]);
    let b = seed_role(&mut store, "org-a", "b", &[], &[&a.id]);

    // 继承目标不存在 / 属于其它组织
    assert_err(
        store.create_role(
            "org-a",
            NewRole {
                name: "bad".into(),
                inherits: vec!["role_nope".into()],
                ..Default::default()
            },
        ),
        400,
        "ROLE_NOT_IN_ORG",
    );
    // 四期：允许跨组织继承（目标角色在任何组织存在即可）
    let cross = store
        .create_role(
            "org-a",
            NewRole {
                name: "cross".into(),
                inherits: vec![other.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cross.inherits, vec![other.id.clone()]);
    store
        .set_member_roles("org-a", "carol", vec![cross.id.clone()])
        .unwrap();
    let cross_check = store.check("carol", "shift:read", Some("org-a")).unwrap();
    assert!(cross_check.allowed, "跨组织继承应生效：{:?}", cross_check);
    assert_eq!(cross_check.matched_roles, vec![other.id.clone()]);
    // 删除被跨组织继承的角色时，全库清理引用
    store.delete_role("org-b", &other.id).unwrap();
    assert!(
        store
            .get_role("org-a", &cross.id)
            .unwrap()
            .inherits
            .is_empty()
    );
    assert!(
        !store
            .check("carol", "shift:read", Some("org-a"))
            .unwrap()
            .allowed
    );

    // 继承列表去重保序
    let child = seed_role(&mut store, "org-a", "child", &[], &[&a.id, &a.id]);
    assert_eq!(child.inherits, vec![a.id.clone()]);

    // 自继承 → 成环
    assert_err(
        store.update_role(
            "org-a",
            &a.id,
            UpdateRole {
                inherits: Some(vec![a.id.clone()]),
                ..Default::default()
            },
        ),
        400,
        "ROLE_INHERITANCE_CYCLE",
    );
    // a → b 时 b 已继承 a，形成 a → b → a
    assert_err(
        store.update_role(
            "org-a",
            &a.id,
            UpdateRole {
                inherits: Some(vec![b.id.clone()]),
                ..Default::default()
            },
        ),
        400,
        "ROLE_INHERITANCE_CYCLE",
    );
    // 合法的更新与去重保序：a 改继承另一条无环分支 c
    let c = seed_role(&mut store, "org-a", "c", &["audit:view"], &[]);
    let updated_a = store
        .update_role(
            "org-a",
            &a.id,
            UpdateRole {
                inherits: Some(vec![c.id.clone(), c.id.clone()]),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(updated_a.inherits, vec![c.id.clone()]);
    // b 清空继承后，a 可以安全地改为继承 b
    let updated_b = store
        .update_role(
            "org-a",
            &b.id,
            UpdateRole {
                inherits: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(updated_b.inherits.is_empty());
    store
        .update_role(
            "org-a",
            &a.id,
            UpdateRole {
                inherits: Some(vec![b.id.clone()]),
                ..Default::default()
            },
        )
        .unwrap();
    // 此时再让 b 继承 a 即 b → a → b 成环
    assert_err(
        store.update_role(
            "org-a",
            &b.id,
            UpdateRole {
                inherits: Some(vec![a.id.clone()]),
                ..Default::default()
            },
        ),
        400,
        "ROLE_INHERITANCE_CYCLE",
    );

    // 删除父角色：成员的绑定与其它角色的 inherits 都同步清理，随后权限失效
    seed_role(&mut store, "org-a", "holder", &["audit:view"], &[]);
    let holder = seed_role(&mut store, "org-a", "auditor", &[], &[&child.id]);
    store
        .set_member_roles("org-a", "alice", vec![holder.id.clone(), child.id.clone()])
        .unwrap();
    let inherited = store.check("alice", "shift:read", Some("org-a")).unwrap();
    assert!(inherited.allowed);
    store.delete_role("org-a", &a.id).unwrap();
    let child_after = store.get_role("org-a", &child.id).unwrap();
    assert!(
        child_after.inherits.is_empty(),
        "父角色删除后应清理 inherits"
    );
    let holder_after = store.get_role("org-a", &holder.id).unwrap();
    assert_eq!(holder_after.inherits, vec![child.id.clone()]);
    let after = store.check("alice", "shift:read", Some("org-a")).unwrap();
    assert!(!after.allowed, "父角色删除后不再继承其权限");
    assert_eq!(
        store.get_member("org-a", "alice").unwrap().roles,
        vec![holder.id, child.id]
    );
}

// ---------- 2. 平台管理员 ----------

#[test]
fn first_user_is_admin_and_last_admin_is_protected() {
    let mut store = mem();
    let admin = seed_user(&mut store, "admin@example.com", "admin", "password123");
    assert!(admin.is_admin, "首个用户自动成为平台管理员");
    let bob = seed_user(&mut store, "bob@example.com", "bob", "password123");
    assert!(!bob.is_admin);

    // 更新名称与管理员标记
    let renamed = store
        .update_user(
            &bob.id,
            UpdateUser {
                name: Some("  Bob Li  ".into()),
                is_admin: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(renamed.name, "Bob Li");
    assert!(renamed.is_admin);
    assert_eq!(store.get_user(&bob.id).unwrap(), renamed);

    // 两个管理员时可以降级原来的 admin
    let demoted = store
        .update_user(
            &admin.id,
            UpdateUser {
                is_admin: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!demoted.is_admin);
    // 只剩 bob 一个管理员：不能再降级
    assert_err(
        store.update_user(
            &bob.id,
            UpdateUser {
                is_admin: Some(false),
                ..Default::default()
            },
        ),
        409,
        "LAST_ADMIN",
    );
    // 只改名字不动管理员标记不受影响
    let renamed_admin = store
        .update_user(
            &admin.id,
            UpdateUser {
                name: Some("管理员".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!renamed_admin.is_admin);
    assert_eq!(renamed_admin.name, "管理员");

    // 名称校验
    assert_err(
        store.update_user(
            &admin.id,
            UpdateUser {
                name: Some("   ".into()),
                ..Default::default()
            },
        ),
        400,
        "INVALID_USER_NAME",
    );
    assert_err(
        store.update_user(
            &admin.id,
            UpdateUser {
                name: Some("x".repeat(65)),
                ..Default::default()
            },
        ),
        400,
        "INVALID_USER_NAME",
    );
    assert_err(
        store.update_user("usr_nope", UpdateUser::default()),
        404,
        "USER_NOT_FOUND",
    );

    // 列表按创建顺序，标记正确
    let users = store.list_users().unwrap();
    assert_eq!(users.len(), 2);
    assert!(!users[0].is_admin);
    assert!(users[1].is_admin);
}

// ---------- 3. 口令管理 ----------

#[test]
fn password_change_and_admin_reset_revoke_sessions() {
    let mut store = mem();
    let admin = seed_user(&mut store, "admin@example.com", "admin", "password123");
    let bob = seed_user(&mut store, "bob@example.com", "bob", "password123");

    let s1 = store
        .login("admin@example.com", "password123", 3600)
        .unwrap();
    let s2 = store
        .login("admin@example.com", "password123", 3600)
        .unwrap();
    let bob_login = store.login("bob@example.com", "password123", 3600).unwrap();

    // 自助改密：新口令太短；当前口令错误
    assert_err(
        store.change_password(&admin.id, "password123", "short", &s1.session.id),
        400,
        "INVALID_PASSWORD",
    );
    assert_err(
        store.change_password(&admin.id, "wrong-password", "newpassword1", &s1.session.id),
        400,
        "INVALID_CURRENT_PASSWORD",
    );
    // 成功：保留当前会话，其它会话撤销
    store
        .change_password(&admin.id, "password123", "newpassword1", &s1.session.id)
        .unwrap();
    assert!(store.resolve_session(&s1.token).is_ok());
    assert_err(store.resolve_session(&s2.token), 401, "SESSION_REVOKED");
    assert_err(
        store.login("admin@example.com", "password123", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    assert!(
        store
            .login("admin@example.com", "newpassword1", 3600)
            .is_ok()
    );
    // 一个用户的改密不影响另一个用户
    assert!(store.resolve_session(&bob_login.token).is_ok());

    // 管理员重置 bob 的口令：bob 全部会话被撤销
    store.set_password(&bob.id, "bobpass456").unwrap();
    assert_err(
        store.resolve_session(&bob_login.token),
        401,
        "SESSION_REVOKED",
    );
    assert_err(
        store.login("bob@example.com", "password123", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    assert!(store.login("bob@example.com", "bobpass456", 3600).is_ok());
    assert_err(
        store.set_password(&bob.id, "short"),
        400,
        "INVALID_PASSWORD",
    );
    assert_err(
        store.set_password("usr_nope", "validpass123"),
        404,
        "USER_NOT_FOUND",
    );

    // 审计包含自助改密
    let audit = store.list_audit(100, Some("auth.password.change")).unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].actor, "admin");
    assert_eq!(audit[0].resource, format!("user:{}", admin.id));
}

// ---------- 4. 会话列表与撤销 ----------

#[test]
fn session_listing_and_revocation_respect_ownership_and_admin() {
    let mut store = mem();
    let admin = seed_user(&mut store, "admin@example.com", "admin", "password123");
    let bob = seed_user(&mut store, "bob@example.com", "bob", "password123");

    let a1 = store
        .login("admin@example.com", "password123", 3600)
        .unwrap();
    let a2 = store
        .login("admin@example.com", "password123", 3600)
        .unwrap();
    let b1 = store.login("bob@example.com", "password123", 3600).unwrap();

    let admin_sessions = store.list_sessions(&admin.id).unwrap();
    assert_eq!(admin_sessions.len(), 2);
    assert!(admin_sessions.iter().any(|s| s.id == a1.session.id));
    assert!(admin_sessions.iter().any(|s| s.id == a2.session.id));
    assert_err(store.list_sessions("usr_nope"), 404, "USER_NOT_FOUND");

    // 非管理员撤销他人会话 → 403 ADMIN_REQUIRED
    assert_err(
        store.revoke_session(&a1.session.id, &bob.id, false),
        403,
        "ADMIN_REQUIRED",
    );
    // 撤销自己的会话；重复撤销幂等
    let revoked = store
        .revoke_session(&b1.session.id, &bob.id, false)
        .unwrap();
    assert!(revoked.revoked_at.is_some());
    assert_err(store.resolve_session(&b1.token), 401, "SESSION_REVOKED");
    assert!(store.revoke_session(&b1.session.id, &bob.id, false).is_ok());

    // 管理员撤销他人会话
    let revoked_admin = store
        .revoke_session(&a1.session.id, &admin.id, true)
        .unwrap();
    assert!(revoked_admin.revoked_at.is_some());
    assert_err(store.resolve_session(&a1.token), 401, "SESSION_REVOKED");
    // 另一个会话仍然有效
    assert!(store.resolve_session(&a2.token).is_ok());
    // 列表包含已撤销会话
    let sessions = store.list_sessions(&admin.id).unwrap();
    let revoked_count = sessions.iter().filter(|s| s.revoked_at.is_some()).count();
    assert_eq!(revoked_count, 1);

    assert_err(
        store.revoke_session("ses_nope", &admin.id, true),
        404,
        "SESSION_NOT_FOUND",
    );
    let audit = store.list_audit(100, Some("auth.session.revoke")).unwrap();
    assert_eq!(audit.len(), 3, "两次 bob 撤销（含幂等）+ 一次管理员撤销");
}

// ---------- 5. 旧库迁移与持久化 ----------

#[test]
fn legacy_database_adds_columns_and_promotes_earliest_user() {
    let path = temp_db_path("legacy");
    {
        // 模拟二期库：roles 无 inherits、users 无 is_admin
        let conn = rusqlite::Connection::open(&path).expect("打开旧库失败");
        conn.execute_batch(
            "CREATE TABLE organizations (id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
             CREATE TABLE roles (id TEXT PRIMARY KEY, organization_id TEXT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE, name TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', description TEXT NOT NULL DEFAULT '', permissions TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(organization_id, name));
             CREATE TABLE users (id TEXT PRIMARY KEY, email TEXT NOT NULL UNIQUE, name TEXT NOT NULL, actor TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
             INSERT INTO organizations VALUES ('org-old', '旧组织', '', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO roles VALUES ('role-old', 'org-old', 'old', '', '', '[\"shift:read\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO users VALUES ('usr_old1', 'first@example.com', 'First', 'first', 'broken-legacy-hash', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO users VALUES ('usr_old2', 'second@example.com', 'Second', 'second', 'broken-legacy-hash', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z');",
        )
        .expect("写入旧表失败");
    }

    let mut store = AuthStore::open(path.to_str().unwrap()).expect("迁移打开失败");
    let old_role = store.get_role("org-old", "role-old").unwrap();
    assert_eq!(old_role.permissions, vec!["shift:read".to_string()]);
    assert!(old_role.inherits.is_empty());

    let users = store.list_users().unwrap();
    assert_eq!(users.len(), 2);
    assert!(users[0].is_admin, "旧库无管理员时最早用户被提升为管理员");
    assert!(!users[1].is_admin);

    // 迁移后可正常使用继承与管理员
    let parent = seed_role(&mut store, "org-old", "parent", &["audit:view"], &[]);
    let child = seed_role(&mut store, "org-old", "child", &[], &[&parent.id]);
    assert_eq!(child.inherits, vec![parent.id.clone()]);
    let promoted = store
        .update_user(
            &users[1].id,
            UpdateUser {
                is_admin: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(promoted.is_admin);

    // 重新打开：标记与继承关系都已持久化（不会重复提升或重复补列）
    let reopened = AuthStore::open(path.to_str().unwrap()).unwrap();
    let users2 = reopened.list_users().unwrap();
    assert!(users2[0].is_admin && users2[1].is_admin);
    assert_eq!(
        reopened.get_role("org-old", &child.id).unwrap().inherits,
        vec![parent.id]
    );
    std::fs::remove_file(&path).expect("清理临时库失败");
}
