//! onto-auth 四期测试：条件权限与拒绝规则、跨组织继承、组织层级与配额、成员单角色、
//! 口令策略/生命周期、忘记密码与锁定、刷新令牌/滑动会话、审计哈希链/归档/导出、
//! OIDC/SSO 与按角色解析审批人。

use onto_auth::{
    AuthContext, AuthError, AuthOptions, AuthStore, NewOrganization, NewRole, NewUser, OidcConfig,
    PasswordPolicy, PermissionCondition, UpdateOrganization, UpdateRole, UpdateUser,
    sign_jwt_hs256, verify_jwt_hs256,
};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn mem() -> AuthStore {
    AuthStore::open(":memory:").expect("打开 :memory: 失败")
}

fn mem_with(options: AuthOptions) -> AuthStore {
    AuthStore::open_with_options(":memory:", options).expect("打开 :memory: 失败")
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
            ..Default::default()
        })
        .expect("创建组织失败");
}

fn seed_role(
    store: &mut AuthStore,
    org_id: &str,
    name: &str,
    permissions: &[&str],
) -> onto_auth::Role {
    store
        .create_role(
            org_id,
            NewRole {
                name: name.to_string(),
                permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
                ..Default::default()
            },
        )
        .expect("创建角色失败")
}

fn seed_user(store: &mut AuthStore, email: &str, actor: &str, password: &str) -> onto_auth::User {
    store
        .create_user(NewUser {
            email: email.to_string(),
            actor: actor.to_string(),
            password: password.to_string(),
            ..Default::default()
        })
        .expect("创建用户失败")
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- 1. 拒绝规则与条件权限 ----------

#[test]
fn deny_overrides_allow_and_conditions_check_context() {
    let mut store = mem();
    seed_org(&mut store, "org-a");

    // 管理员角色：通配允许但显式拒绝 order:delete
    let admin = store
        .create_role(
            "org-a",
            NewRole {
                name: "admin".into(),
                permissions: vec!["order:*".into()],
                deny: vec!["order:delete".into()],
                ..Default::default()
            },
        )
        .unwrap();
    // 条件角色：仅当对象类型/部门/字段/资源都满足条件时才允许 order:update
    let conditional = store
        .create_role(
            "org-a",
            NewRole {
                name: "conditional".into(),
                conditions: vec![PermissionCondition {
                    permission: "order:update".into(),
                    object_types: vec!["order".into()],
                    departments: vec!["sales".into()],
                    resources: vec!["order:*".into()],
                    fields: vec!["status".into(), "note".into()],
                }],
                ..Default::default()
            },
        )
        .unwrap();

    // alice：只有条件角色（不继承 admin）
    store
        .set_member_roles("org-a", "alice", vec![conditional.id.clone()])
        .unwrap();
    let ok_ctx = AuthContext {
        object_type: Some("order".into()),
        department: Some("sales".into()),
        resource: Some("order:1001".into()),
        fields: vec!["status".into(), "note".into()],
    };
    let allowed = store
        .check_with_context("alice", "order:update", Some("org-a"), &ok_ctx)
        .unwrap();
    assert!(allowed.allowed, "{allowed:?}");
    assert_eq!(allowed.matched_roles, vec![conditional.id.clone()]);

    // 缺少部门 / 字段越界 / 资源不匹配 → 拒绝
    let mut bad = ok_ctx.clone();
    bad.department = None;
    assert!(
        !store
            .check_with_context("alice", "order:update", Some("org-a"), &bad)
            .unwrap()
            .allowed
    );
    let mut bad = ok_ctx.clone();
    bad.fields.push("amount".into());
    assert!(
        !store
            .check_with_context("alice", "order:update", Some("org-a"), &bad)
            .unwrap()
            .allowed
    );
    let mut bad = ok_ctx.clone();
    bad.resource = Some("customer:1".into());
    assert!(
        !store
            .check_with_context("alice", "order:update", Some("org-a"), &bad)
            .unwrap()
            .allowed
    );

    // bob：管理员角色；通配允许 order:update，但显式 deny 优先于 allow
    store
        .set_member_roles("org-a", "bob", vec![admin.id.clone()])
        .unwrap();
    let update = store
        .check_with_context(
            "bob",
            "order:update",
            Some("org-a"),
            &AuthContext::default(),
        )
        .unwrap();
    assert!(update.allowed);
    assert_eq!(update.matched_roles, vec![admin.id.clone()]);
    let denied = store.check("bob", "order:delete", Some("org-a")).unwrap();
    assert!(!denied.allowed, "{denied:?}");
    assert_eq!(denied.denied_by, vec![admin.id.clone()]);
    assert!(denied.matched_roles.is_empty());

    // 未指定组织时：其它组织给 deny 不影响命中组织
    let other = store.check("bob", "order:read", None).unwrap();
    assert!(other.allowed);
    assert_eq!(other.organization_id.as_deref(), Some("org-a"));
    let none = store.check("nobody", "order:read", None).unwrap();
    assert!(!none.allowed);
    assert!(none.denied_by.is_empty());
}

// ---------- 2. 组织层级、配额与成员单角色 ----------

#[test]
fn org_hierarchy_quotas_and_single_role_membership() {
    let mut store = mem();
    let parent = store
        .create_org(NewOrganization {
            id: Some("org-root".into()),
            name: "总部".into(),
            role_quota: 2,
            member_quota: 1,
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_org(NewOrganization {
            id: Some("org-sub".into()),
            name: "分部".into(),
            parent_id: Some("org-root".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), Some("org-root"));
    assert_eq!(parent.role_quota, 2);
    assert_eq!(parent.member_quota, 1);

    // 父不存在 / 成环
    assert_err(
        store.create_org(NewOrganization {
            id: Some("org-x".into()),
            name: "孤儿".into(),
            parent_id: Some("org-missing".into()),
            ..Default::default()
        }),
        400,
        "ORG_PARENT_INVALID",
    );
    assert_err(
        store.update_org(
            "org-root",
            UpdateOrganization {
                parent_id: Some("org-sub".into()),
                ..Default::default()
            },
        ),
        400,
        "ORG_HIERARCHY_CYCLE",
    );

    // 父组织角色配额 2：第 3 个角色 409
    let root_role = seed_role(&mut store, "org-root", "root-reader", &["shift:read"]);
    seed_role(&mut store, "org-root", "root-extra", &["audit:view"]);
    assert_err(
        store.create_role(
            "org-root",
            NewRole {
                name: "third".into(),
                permissions: vec!["base:read".into()],
                ..Default::default()
            },
        ),
        409,
        "ORG_QUOTA_EXCEEDED",
    );

    // 子组织成员继承父组织成员角色（父组织配额 1 成员）
    let member = store
        .add_member_role("org-root", "alice", &root_role.id)
        .unwrap();
    assert_eq!(member.roles, vec![root_role.id.clone()]);
    // 重复追加幂等
    let again = store
        .add_member_role("org-root", "alice", &root_role.id)
        .unwrap();
    assert_eq!(again.roles, vec![root_role.id.clone()]);
    // 父组织再加一名成员超成员配额
    let child_role = seed_role(&mut store, "org-sub", "sub-role", &["audit:view"]);
    assert_err(
        store.add_member_role("org-root", "bob", &root_role.id),
        409,
        "ORG_QUOTA_EXCEEDED",
    );
    // 在子组织判定：alice 通过父组织成员角色获得权限
    let inherited = store.check("alice", "shift:read", Some("org-sub")).unwrap();
    assert!(inherited.allowed, "{inherited:?}");
    assert_eq!(inherited.matched_roles, vec![root_role.id.clone()]);

    // 子组织单独绑定角色；移除非绑定角色 404
    store
        .add_member_role("org-sub", "carol", &child_role.id)
        .unwrap();
    let removed = store
        .remove_member_role("org-sub", "carol", &child_role.id)
        .unwrap();
    assert!(removed.roles.is_empty());
    assert_err(
        store.remove_member_role("org-sub", "carol", &child_role.id),
        404,
        "ROLE_NOT_ASSIGNED",
    );

    // 清空父组织：成立
    let cleared = store
        .update_org(
            "org-sub",
            UpdateOrganization {
                parent_id: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(cleared.parent_id.is_none());
    assert!(
        !store
            .check("alice", "shift:read", Some("org-sub"))
            .unwrap()
            .allowed
    );
}

// ---------- 3. 口令策略、账号停用/删除与强制改密 ----------

#[test]
fn password_policy_lifecycle_and_last_admin_protection() {
    let options = AuthOptions {
        password_policy: PasswordPolicy {
            min_length: 8,
            max_length: 32,
            min_classes: 3,
            max_age_days: 30,
        },
        ..AuthOptions::default()
    };
    let mut store = mem_with(options);

    // 字符类别不足 / 超长拒绝
    assert_err(
        store.create_user(NewUser {
            email: "weak@example.com".into(),
            name: String::new(),
            actor: "weak".into(),
            password: "abc12345".into(),
            ..Default::default()
        }),
        400,
        "INVALID_PASSWORD",
    );
    let admin = seed_user(&mut store, "admin@example.com", "admin", "Admin123!");
    assert!(admin.password_expires_at.is_some());
    assert!(!admin.must_change_password);
    assert_eq!(
        store
            .create_user(NewUser {
                email: "long@example.com".into(),
                actor: "long".into(),
                password: format!("{}Aa1", "x".repeat(40)),
                ..Default::default()
            })
            .unwrap_err()
            .code,
        "INVALID_PASSWORD"
    );

    // 新建时要求首次改密
    let bob = store
        .create_user(NewUser {
            email: "bob@example.com".into(),
            name: String::new(),
            actor: "bob".into(),
            password: "Bob12345".into(),
            must_change_password: true,
        })
        .unwrap();
    assert!(bob.must_change_password);
    let bob_login = store.login("bob@example.com", "Bob12345", 3600).unwrap();
    assert!(bob_login.user.must_change_password);
    // 改密：旧密码错 → 400；新密码与当前相同 → 400；成功后清除强制改密并撤销其它会话
    let other = store.login("bob@example.com", "Bob12345", 3600).unwrap();
    assert_err(
        store.change_password(&bob.id, "wrong-pass", "Bob67890", &bob_login.session.id),
        400,
        "INVALID_CURRENT_PASSWORD",
    );
    assert_err(
        store.change_password(&bob.id, "Bob12345", "Bob12345", &bob_login.session.id),
        400,
        "INVALID_PASSWORD",
    );
    store
        .change_password(&bob.id, "Bob12345", "Bob67890!", &bob_login.session.id)
        .unwrap();
    assert!(!store.get_user(&bob.id).unwrap().must_change_password);
    assert!(
        store
            .resolve_session(&bob_login.token)
            .expect("当前会话保留")
            .0
            .id
            == bob_login.session.id
    );
    assert_eq!(
        store.resolve_session(&other.token).unwrap_err().code,
        "SESSION_REVOKED"
    );

    // 停用：立即撤销会话、禁止登录；启用后恢复
    let disabled = store
        .update_user(
            &bob.id,
            UpdateUser {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(disabled.disabled);
    assert_eq!(
        store.resolve_session(&bob_login.token).unwrap_err().code,
        "ACCOUNT_DISABLED"
    );
    assert_eq!(
        store
            .login("bob@example.com", "Bob67890!", 3600)
            .unwrap_err()
            .code,
        "ACCOUNT_DISABLED"
    );
    store
        .update_user(
            &bob.id,
            UpdateUser {
                disabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(store.login("bob@example.com", "Bob67890!", 3600).is_ok());

    // 最后一个可用管理员：不能停用、不能删除、不能降级
    assert_err(
        store.update_user(
            &admin.id,
            UpdateUser {
                disabled: Some(true),
                ..Default::default()
            },
        ),
        409,
        "LAST_ADMIN",
    );
    assert_err(
        store.delete_user(&admin.id, "someone-else"),
        409,
        "LAST_ADMIN",
    );
    assert_err(
        store.update_user(
            &admin.id,
            UpdateUser {
                is_admin: Some(false),
                ..Default::default()
            },
        ),
        409,
        "LAST_ADMIN",
    );
    // 不能删自己
    assert_err(
        store.delete_user(&bob.id, &bob.id),
        400,
        "CANNOT_DELETE_SELF",
    );
    // 删除他人：清理成员绑定
    seed_org(&mut store, "org-a");
    let role = seed_role(&mut store, "org-a", "member", &["shift:read"]);
    store
        .set_member_roles("org-a", "bob", vec![role.id.clone()])
        .unwrap();
    store.delete_user(&bob.id, &admin.id).unwrap();
    assert!(store.get_user(&bob.id).is_err());
    assert!(
        !store
            .check("bob", "shift:read", Some("org-a"))
            .unwrap()
            .allowed
    );
}

// ---------- 4. 忘记密码验证码流程、验证码与登录锁定 ----------

#[test]
fn password_reset_code_and_login_lockout() {
    let options = AuthOptions {
        max_failed_attempts: 4,
        lock_seconds: 600,
        captcha_threshold: 2,
        ..AuthOptions::default()
    };
    let mut store = mem_with(options);
    let user = seed_user(&mut store, "alice@example.com", "alice", "Alice123");
    store.login("alice@example.com", "Alice123", 3600).unwrap();

    // 未知邮箱不泄露
    assert!(
        store
            .create_password_reset("ghost@example.com")
            .unwrap()
            .is_none()
    );
    let (code, uid) = store
        .create_password_reset("Alice@Example.com")
        .unwrap()
        .expect("应生成验证码");
    assert_eq!(uid, user.id);
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_digit()));

    // 错码 → 400；正确码 → 改密并撤销全部会话；重复使用失效
    assert_err(
        store.reset_password_with_code("alice@example.com", "000000", "NewPass123"),
        400,
        "INVALID_RESET_CODE",
    );
    store
        .reset_password_with_code("alice@example.com", &code, "NewPass123")
        .unwrap();
    assert!(store.login("alice@example.com", "Alice123", 3600).is_err());
    let fresh = store
        .login("alice@example.com", "NewPass123", 3600)
        .unwrap();
    assert_eq!(fresh.user.id, user.id);
    assert_err(
        store.reset_password_with_code("alice@example.com", &code, "Another123"),
        400,
        "INVALID_RESET_CODE",
    );
    // 新密码不满足策略先被拒绝
    let (code2, _) = store
        .create_password_reset("alice@example.com")
        .unwrap()
        .unwrap();
    assert_err(
        store.reset_password_with_code("alice@example.com", &code2, "short"),
        400,
        "INVALID_PASSWORD",
    );

    // 连续失败 2 次后要求验证码
    let wrong = |store: &mut AuthStore| {
        store
            .login_with_captcha("alice@example.com", "WrongPass1", 3600, false, None)
            .unwrap_err()
    };
    assert_eq!(wrong(&mut store).code, "INVALID_CREDENTIALS");
    assert_eq!(wrong(&mut store).code, "INVALID_CREDENTIALS");
    let need = store
        .login_with_captcha("alice@example.com", "NewPass123", 3600, false, None)
        .unwrap_err();
    assert_eq!(need.status, 400);
    assert_eq!(need.code, "CAPTCHA_REQUIRED");

    let challenge = store.create_captcha().unwrap();
    assert!(challenge.question.starts_with("计算："));
    // 错答案 → CAPTCHA_INVALID
    let bad_cap = store
        .login_with_captcha(
            "alice@example.com",
            "NewPass123",
            3600,
            false,
            Some((&challenge.id, "999")),
        )
        .unwrap_err();
    assert_eq!(bad_cap.code, "CAPTCHA_INVALID");

    // 新验证码 + 正确答案，但密码错：计一次失败并耗尽验证码
    let challenge = store.create_captcha().unwrap();
    let answer = challenge
        .question
        .trim_start_matches("计算：")
        .trim_end_matches(" = ?")
        .split(" + ")
        .map(|n| n.parse::<u32>().unwrap())
        .sum::<u32>()
        .to_string();
    let third = store
        .login_with_captcha(
            "alice@example.com",
            "WrongPass2",
            3600,
            false,
            Some((&challenge.id, &answer)),
        )
        .unwrap_err();
    assert_eq!(third.code, "INVALID_CREDENTIALS");
    // 已用验证码不能复用（此时失败 3 次 < 上限 4，尚未锁定）
    let reuse = store
        .login_with_captcha(
            "alice@example.com",
            "NewPass123",
            3600,
            false,
            Some((&challenge.id, &answer)),
        )
        .unwrap_err();
    assert_eq!(reuse.code, "CAPTCHA_INVALID");
    // 第 4 次失败：达到上限立即锁定
    let challenge = store.create_captcha().unwrap();
    let answer = challenge
        .question
        .trim_start_matches("计算：")
        .trim_end_matches(" = ?")
        .split(" + ")
        .map(|n| n.parse::<u32>().unwrap())
        .sum::<u32>()
        .to_string();
    let last = store
        .login_with_captcha(
            "alice@example.com",
            "WrongPass3",
            3600,
            false,
            Some((&challenge.id, &answer)),
        )
        .unwrap_err();
    assert_eq!(last.code, "INVALID_CREDENTIALS");
    let locked = store
        .login_with_captcha("alice@example.com", "NewPass123", 3600, false, None)
        .unwrap_err();
    assert_eq!(locked.status, 429);
    assert_eq!(locked.code, "ACCOUNT_LOCKED");

    // 未知邮箱失败也计入节流，不泄露账号是否存在
    let ghost = store
        .login_with_captcha("ghost@example.com", "Whatever1", 3600, false, None)
        .unwrap_err();
    assert_eq!(ghost.code, "INVALID_CREDENTIALS");
}

// ---------- 5. 刷新令牌、记住我、滑动会话与批量撤销 ----------

#[test]
fn refresh_tokens_sliding_sessions_and_revoke_all() {
    let options = AuthOptions {
        sliding_sessions: true,
        ..AuthOptions::default()
    };
    let mut store = mem_with(options);
    let user = seed_user(&mut store, "alice@example.com", "alice", "Alice123");

    let login = store
        .login_with_captcha("alice@example.com", "Alice123", 2, true, None)
        .unwrap();
    let refresh = login.refresh_token.clone().expect("登录应返回刷新令牌");
    assert_eq!(login.session.ttl_seconds, 2);
    assert!(login.token.len() == 64 && refresh.len() == 64);
    let first_expires = login.session.expires_at.clone();

    // 滑动过期：等待跨秒后解析会话，expires_at 顺延
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let (session, _) = store.resolve_session(&login.token).unwrap();
    assert!(
        session.expires_at > first_expires,
        "滑动过期应顺延：{} <= {}",
        session.expires_at,
        first_expires
    );

    // 刷新：旋转刷新令牌与访问令牌
    let refreshed = store.refresh_session(&refresh, 3600).unwrap();
    assert_ne!(refreshed.token, login.token);
    let new_refresh = refreshed
        .refresh_token
        .clone()
        .expect("刷新应返回新刷新令牌");
    assert_ne!(new_refresh, refresh);
    assert_eq!(refreshed.session.id, login.session.id);
    // 旧刷新令牌已撤销
    assert_eq!(
        store.refresh_session(&refresh, 3600).unwrap_err().code,
        "INVALID_REFRESH_TOKEN"
    );
    // 旧访问令牌被新令牌替换
    assert!(store.resolve_session(&login.token).is_err());
    assert_eq!(
        store.resolve_session(&refreshed.token).unwrap().0.id,
        login.session.id
    );
    // 新刷新令牌可继续旋转
    assert!(store.refresh_session(&new_refresh, 3600).is_ok());
    // 空刷新令牌
    assert_eq!(
        store.refresh_session("", 3600).unwrap_err().code,
        "INVALID_REFRESH_TOKEN"
    );

    // 批量登出其它设备：保留当前会话
    let current = store
        .login_with_captcha("alice@example.com", "Alice123", 3600, false, None)
        .unwrap();
    let other = store
        .login_with_captcha("alice@example.com", "Alice123", 3600, false, None)
        .unwrap();
    let revoked = store
        .revoke_all_sessions(&user.id, &user.id, false, Some(&current.session.id))
        .unwrap();
    assert_eq!(revoked, 2, "除当前会话外的历史会话都应撤销");
    assert!(store.resolve_session(&current.token).is_ok());
    assert_eq!(
        store.resolve_session(&other.token).unwrap_err().code,
        "SESSION_REVOKED"
    );
    // 刷新令牌随之撤销
    if let Some(rt) = &other.refresh_token {
        assert_eq!(
            store.refresh_session(rt, 3600).unwrap_err().code,
            "INVALID_REFRESH_TOKEN"
        );
    }
    // 非管理员不能撤销他人全部会话
    let bob = seed_user(&mut store, "bob@example.com", "bob", "Bob12345");
    assert_err(
        store.revoke_all_sessions(&bob.id, &user.id, false, None),
        403,
        "ADMIN_REQUIRED",
    );
    let admin_result = store
        .revoke_all_sessions(&bob.id, &user.id, true, None)
        .unwrap();
    assert_eq!(admin_result, 0);
}

// ---------- 6. 审计哈希链、归档、导出与分页搜索 ----------

#[test]
fn audit_hash_chain_archive_export_and_search() {
    let path = temp_db_path("audit-chain");
    let path_str = path.to_str().unwrap().to_string();
    let mut store = AuthStore::open(&path_str).unwrap();
    seed_org(&mut store, "org-a");
    let admin = seed_user(&mut store, "admin@example.com", "admin", "Admin123");
    store.login("admin@example.com", "Admin123", 3600).unwrap();
    store.login("admin@example.com", "wrong", 3600).unwrap_err();
    store.delete_user(&admin.id, "x").unwrap_err();

    let verified = store.verify_audit_chain().unwrap();
    assert!(verified.valid, "{verified:?}");
    assert_eq!(verified.broken_at, None);
    let entries = store.all_audit_entries().unwrap();
    assert!(entries.len() >= 2);
    assert_eq!(verified.checked, entries.len());
    assert!(entries[0].prev_hash.is_empty());
    assert_eq!(entries[0].hash.len(), 64);
    for pair in entries.windows(2) {
        assert_eq!(pair[1].prev_hash, pair[0].hash, "哈希链应连续");
    }

    // 分页与模糊搜索
    let (page, total) = store.list_audit_page(2, 0, None, Some("ADMIN")).unwrap();
    assert!(total >= 2);
    assert_eq!(page.len(), 2);
    let (page2, total2) = store.list_audit_page(2, 1, None, Some("admin")).unwrap();
    assert_eq!(total2, total);
    assert_ne!(page[0].id, page2[0].id);
    let (filtered, n) = store
        .list_audit_page(100, 0, Some("auth.login"), None)
        .unwrap();
    assert_eq!(n, filtered.len());
    assert!(filtered.iter().all(|e| e.action == "auth.login"));

    // 归档后链仍连续、校验通过，导出包含归档与当前
    let all_before = entries.len();
    let archived = store.archive_audit(None).unwrap();
    assert_eq!(archived, all_before);
    assert_eq!(store.all_audit_entries().unwrap().len(), all_before);
    let after_archive = store.verify_audit_chain().unwrap();
    assert!(after_archive.valid, "{after_archive:?}");
    // 归档后新的审计接在归档链尾
    store
        .record_audit("admin", "auth.test.after_archive", "audit:test", "ok", "x")
        .unwrap();
    assert!(store.verify_audit_chain().unwrap().valid);
    assert_eq!(store.all_audit_entries().unwrap().len(), all_before + 1);

    let json = store.export_audit_json().unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), all_before + 1);
    let csv = store.export_audit_csv().unwrap();
    let mut lines = csv.lines();
    assert_eq!(
        lines.next().unwrap(),
        "id,at,actor,action,resource,outcome,detail,prev_hash,hash"
    );
    assert_eq!(lines.count(), all_before + 1);

    // 篡改当前审计条目后校验失败并定位首个异常 id（直接改库模拟）
    let conn = rusqlite::Connection::open(&path_str).unwrap();
    let affected = conn
        .execute(
            "UPDATE auth_audit SET detail = 'tampered' WHERE action = 'auth.test.after_archive'",
            [],
        )
        .unwrap();
    assert_eq!(affected, 1);
    drop(conn);
    let broken = store.verify_audit_chain().unwrap();
    assert!(!broken.valid, "{broken:?}");
    assert!(broken.broken_at.is_some());
}

// ---------- 7. 按角色解析审批人与 OIDC/SSO ----------

#[test]
fn actors_with_role_and_sso_identity_linking() {
    let mut store = mem();
    seed_org(&mut store, "org-fin");
    let target = seed_role(
        &mut store,
        "org-fin",
        "finance-approver",
        &["order:approve"],
    );
    let child = store
        .create_role(
            "org-fin",
            NewRole {
                name: "finance-lead".into(),
                inherits: vec![target.id.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    store
        .set_member_roles("org-fin", "alice", vec![target.id.clone()])
        .unwrap();
    store
        .set_member_roles("org-fin", "bob", vec![child.id.clone()])
        .unwrap();
    assert_eq!(
        store.actors_with_role("finance-approver").unwrap(),
        vec!["alice".to_string(), "bob".to_string()]
    );
    // 角色 id 引用同样生效；未知角色返回空
    assert_eq!(
        store.actors_with_role(&target.id).unwrap(),
        vec!["alice".to_string(), "bob".to_string()]
    );
    assert!(store.actors_with_role("no-such-role").unwrap().is_empty());

    // OIDC：配置并校验 HS256 ID Token
    let config = OidcConfig {
        issuer: "https://idp.example".into(),
        audience: "onto".into(),
        secret: "s3cret".into(),
        auto_provision: true,
    };
    let exp = now_secs() + 600;
    let token = sign_jwt_hs256(
        &serde_json::json!({
            "sub": "sso-1",
            "email": "Sso.User@Example.com",
            "name": "SSO 用户",
            "iss": "https://idp.example",
            "aud": "onto",
            "exp": exp,
        }),
        &config.secret,
    )
    .unwrap();
    let claims = verify_jwt_hs256(&token, &config).unwrap();
    assert_eq!(claims.sub, "sso-1");
    assert_eq!(claims.email, "sso.user@example.com");

    // 未配置密钥 → 400；过期 → 401 SSO_TOKEN_EXPIRED；错签名 → 401 INVALID_SSO_TOKEN
    let disabled = OidcConfig::default();
    assert_eq!(
        verify_jwt_hs256(&token, &disabled).unwrap_err().code,
        "OIDC_NOT_CONFIGURED"
    );
    let expired = sign_jwt_hs256(
        &serde_json::json!({"sub":"x","email":"x@example.com","exp": now_secs() - 10}),
        &config.secret,
    )
    .unwrap();
    assert_eq!(
        verify_jwt_hs256(&expired, &config).unwrap_err().code,
        "SSO_TOKEN_EXPIRED"
    );
    let mut wrong = config.clone();
    wrong.secret = "other".into();
    assert_eq!(
        verify_jwt_hs256(&token, &wrong).unwrap_err().code,
        "INVALID_SSO_TOKEN"
    );

    // 未绑定 + 禁止自动建号 → 403；允许自动建号 → 首次创建，再次登录复用同一账号
    let first = store
        .login_with_sso("oidc", &claims, false, 3600, false)
        .unwrap_err();
    assert_eq!(first.status, 403);
    assert_eq!(first.code, "SSO_USER_NOT_FOUND");
    let created = store
        .login_with_sso("oidc", &claims, true, 3600, true)
        .unwrap();
    assert_eq!(created.user.email, "sso.user@example.com");
    assert!(created.refresh_token.is_some());
    let again = store
        .login_with_sso("oidc", &claims, false, 3600, false)
        .unwrap();
    assert_eq!(again.user.id, created.user.id);
    let audit_actions: Vec<String> = store
        .list_audit_page(100, 0, None, None)
        .unwrap()
        .0
        .into_iter()
        .map(|e| e.action)
        .collect();
    assert!(audit_actions.iter().any(|a| a == "auth.sso.login"));

    // 已有同邮箱本地用户：直接绑定，不新建
    let local = seed_user(&mut store, "local@example.com", "local", "Local123");
    let token2 = sign_jwt_hs256(
        &serde_json::json!({
            "sub": "sso-2",
            "email": "local@example.com",
            "iss": "https://idp.example",
            "aud": "onto",
            "exp": exp,
        }),
        &config.secret,
    )
    .unwrap();
    let claims2 = verify_jwt_hs256(&token2, &config).unwrap();
    let linked = store
        .login_with_sso("oidc", &claims2, false, 3600, false)
        .unwrap();
    assert_eq!(linked.user.id, local.id);

    // 停用账号的 SSO 登录被拒绝
    store
        .update_user(
            &local.id,
            UpdateUser {
                disabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let blocked = store
        .login_with_sso("oidc", &claims2, false, 3600, false)
        .unwrap_err();
    assert_eq!(blocked.status, 403);
    assert_eq!(blocked.code, "ACCOUNT_DISABLED");

    // 删除角色清理跨组织 inheritance 已在 governance 测试覆盖；此处验证删除角色后 actors 解析不崩溃
    store.delete_role("org-fin", &target.id).unwrap();
    assert!(
        store
            .actors_with_role("finance-approver")
            .unwrap()
            .is_empty()
    );
    let _ = UpdateRole::default();
}
