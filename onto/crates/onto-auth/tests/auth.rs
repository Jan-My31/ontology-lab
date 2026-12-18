//! onto-auth 公开 API 测试：权限校验与匹配、组织/角色/成员 CRUD、权限判定与持久化。

use onto_auth::{
    AuthError, AuthStore, CheckResult, NewOrganization, NewRole, Organization, Role,
    UpdateOrganization, UpdateRole, matches, validate_actor, validate_permission,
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

fn seed_org(store: &mut AuthStore, id: &str) -> Organization {
    store
        .create_org(NewOrganization {
            id: Some(id.to_string()),
            name: format!("组织 {id}"),
            description: String::new(),
            ..Default::default()
        })
        .expect("创建组织失败")
}

fn seed_role(store: &mut AuthStore, org_id: &str, name: &str, permissions: &[&str]) -> Role {
    store
        .create_role(
            org_id,
            NewRole {
                name: name.to_string(),
                label: format!("{name} 标签"),
                description: format!("{name} 描述"),
                permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
                inherits: Vec::new(),
                ..Default::default()
            },
        )
        .expect("创建角色失败")
}

fn is_iso(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.len() == 20
        && text.ends_with('Z')
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
}

fn temp_db_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("onto-auth-{tag}-{}-{nanos}.db", std::process::id()))
}

// ---------- 1. 权限校验与匹配 ----------

#[test]
fn permission_validation_accepts_valid_patterns() {
    for valid in [
        "shift:read",
        "shift:read:assembly",
        "report:export:pdf",
        "shift:*",
        "*:read",
        "*:read:*",
        "*:*",
        "*:*:*",
        "shif_t:re-ad:9",
        "a_b-c:d_1",
    ] {
        assert!(validate_permission(valid).is_ok(), "{valid} 应合法");
    }
}

#[test]
fn permission_validation_rejects_invalid_patterns() {
    for invalid in [
        "",
        "shift",
        "shift:",
        ":read",
        "shift::read",
        "shift:read:",
        "shift:read:x:y",
        "Shift:read",
        "shift:Read",
        "shift:read:Assembly",
        "shift:read/x",
        "shift:read ",
        " shift:read",
        "shift:*:",
        "shift:**",
    ] {
        let err = validate_permission(invalid).expect_err(invalid);
        assert!(!err.is_empty(), "缺少错误信息：{invalid:?}");
    }
    assert!(
        validate_permission("shift")
            .unwrap_err()
            .contains("domain:action")
    );
    assert!(
        validate_permission("Shift:read")
            .unwrap_err()
            .contains("Shift")
    );
    assert!(
        validate_permission("shift:Read")
            .unwrap_err()
            .contains("权限段")
    );
    assert!(
        validate_permission("shift:read:x:y")
            .unwrap_err()
            .contains("shift:read:x:y")
    );
}

#[test]
fn permission_matches_segments_and_wildcards() {
    assert!(matches("shift:read", "shift:read"));
    assert!(matches("shift:*", "shift:read"));
    assert!(matches("shift:*", "shift:read:x"));
    assert!(matches("*:read", "shift:read"));
    assert!(matches("*:*:*", "shift:read:assembly"));
    assert!(matches("shift:read:*", "shift:read:assembly"));
    assert!(matches("shift:read:assembly", "shift:read:assembly"));

    assert!(!matches("shift:write", "shift:read"));
    assert!(!matches("shift:read", "shift:read:assembly"));
    assert!(!matches("*:read:*", "shift:read"));
    assert!(!matches("report:export:*", "report:export"));
    assert!(!matches("shift:read:assembly", "shift:read"));
    assert!(!matches("shift:read:*", "report:read:assembly"));
    assert!(!matches("shift:read:assembly", "shift:read:other"));

    // 非法/残缺输入自然返回 false，不 panic
    assert!(!matches("*", "shift:read"));
    assert!(!matches("", "shift:read"));
    assert!(!matches("shift", "shift:read"));
    assert!(!matches("shift:read", ""));
    assert!(!matches("shift:read", "shift"));
    assert!(!matches("shift::read", "shift:read"));
    assert!(!matches("shift:read", "shift:read:"));
    assert!(!matches("shift:read:x:y", "shift:read:x:y"));
}

// ---------- 2. actor 校验 ----------

#[test]
fn actor_validation_enforces_charset_and_length() {
    for valid in [
        "alice",
        "Bob.Smith",
        "user@example.com",
        "svc_acct-01",
        "A0_.@-",
    ] {
        assert!(validate_actor(valid).is_ok(), "{valid} 应合法");
    }

    assert_eq!(validate_actor("").unwrap_err(), "actor 不能为空");

    let longest = "a".repeat(128);
    assert!(validate_actor(&longest).is_ok());
    let too_long = "a".repeat(129);
    assert_eq!(
        validate_actor(&too_long).unwrap_err(),
        "actor 最长 128 个字符"
    );
    let cjk_128 = "张".repeat(128);
    assert_eq!(
        validate_actor(&cjk_128).unwrap_err(),
        "actor 只能包含字母、数字、_、.、@、-"
    );
    let cjk_129 = "张".repeat(129);
    assert_eq!(
        validate_actor(&cjk_129).unwrap_err(),
        "actor 最长 128 个字符"
    );

    for invalid in [
        "has space",
        "张三",
        "bad/slash",
        "bad:colon",
        "line\nbreak",
        "emoji😀",
        " tab",
    ] {
        assert_eq!(
            validate_actor(invalid).unwrap_err(),
            "actor 只能包含字母、数字、_、.、@、-",
            "{invalid:?} 应被字符集拒绝"
        );
    }
}

// ---------- 3. 组织 CRUD ----------

#[test]
fn org_create_generates_or_accepts_ids() {
    let mut store = mem();

    let auto = store
        .create_org(NewOrganization {
            id: None,
            name: "  研发中心  ".into(),
            description: "核心研发".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(auto.id.starts_with("org_"), "自动 id：{}", auto.id);
    assert_eq!(auto.id.len(), 24);
    assert_eq!(auto.name, "研发中心");
    assert_eq!(auto.description, "核心研发");
    assert!(is_iso(&auto.created_at));
    assert!(is_iso(&auto.updated_at));
    assert_eq!(auto.created_at, auto.updated_at);
    assert_eq!(store.get_org(&auto.id).unwrap(), auto);

    // 组织名不唯一，自动 id 各自不同
    let auto2 = store
        .create_org(NewOrganization {
            id: None,
            name: "研发中心".into(),
            description: String::new(),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(auto2.id, auto.id);
    assert!(auto2.id.starts_with("org_"));
    assert_eq!(auto2.description, "");

    let custom = store
        .create_org(NewOrganization {
            id: Some("team-01".into()),
            name: "交付".into(),
            description: "一线".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(custom.id, "team-01");
    assert_eq!(store.get_org("team-01").unwrap().name, "交付");
    assert_eq!(store.list_orgs().unwrap().len(), 3);
}

#[test]
fn org_create_rejects_bad_input_and_duplicate_id() {
    let mut store = mem();

    let blank = assert_err(
        store.create_org(NewOrganization {
            id: None,
            name: "   ".into(),
            description: String::new(),
            ..Default::default()
        }),
        400,
        "INVALID_ORG_NAME",
    );
    assert!(blank.message.contains("组织名"));

    let too_long = "a".repeat(129);
    assert_err(
        store.create_org(NewOrganization {
            id: Some("too-long-name".into()),
            name: too_long,
            description: String::new(),
            ..Default::default()
        }),
        400,
        "INVALID_ORG_NAME",
    );

    // 128 字符与 64 字符 id 恰好在边界内
    let max_name = "a".repeat(128);
    let max_id = "b".repeat(64);
    let boundary = store
        .create_org(NewOrganization {
            id: Some(max_id.clone()),
            name: max_name,
            description: String::new(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(boundary.id, max_id);

    let dup = seed_org(&mut store, "dup");
    assert_eq!(dup.id, "dup");
    let exists = assert_err(
        store.create_org(NewOrganization {
            id: Some("dup".into()),
            name: "另一个".into(),
            description: String::new(),
            ..Default::default()
        }),
        409,
        "ORG_EXISTS",
    );
    assert!(exists.message.contains("dup"));

    let long_id = "c".repeat(65);
    for bad_id in ["", long_id.as_str(), "bad id", "bad/id", "bad:id", "组织"] {
        let err = assert_err(
            store.create_org(NewOrganization {
                id: Some(bad_id.to_string()),
                name: "合法名".into(),
                description: String::new(),
                ..Default::default()
            }),
            400,
            "INVALID_ORG_ID",
        );
        assert!(
            err.message.contains(bad_id),
            "错误信息应含非法 id：{}",
            err.message
        );
    }

    // 失败的创建不落库
    assert_eq!(store.list_orgs().unwrap().len(), 2);
}

#[test]
fn org_get_update_and_partial_patch() {
    let mut store = mem();

    let missing = assert_err(store.get_org("org_missing"), 404, "ORG_NOT_FOUND");
    assert!(missing.message.contains("org_missing"));

    let created = store
        .create_org(NewOrganization {
            id: Some("ops".into()),
            name: "运营".into(),
            description: "初版".into(),
            ..Default::default()
        })
        .unwrap();

    let renamed = store
        .update_org(
            "ops",
            UpdateOrganization {
                name: Some("  运营中心  ".into()),
                description: None,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(renamed.id, "ops");
    assert_eq!(renamed.name, "运营中心");
    assert_eq!(renamed.description, "初版");
    assert_eq!(renamed.created_at, created.created_at);
    assert!(is_iso(&renamed.updated_at));
    assert_eq!(store.get_org("ops").unwrap(), renamed);

    let redescribed = store
        .update_org(
            "ops",
            UpdateOrganization {
                name: None,
                description: Some("新描述".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(redescribed.name, "运营中心");
    assert_eq!(redescribed.description, "新描述");
    assert_eq!(redescribed.created_at, created.created_at);

    // 全 None 也返回当前值并刷新 updated_at
    let untouched = store
        .update_org("ops", UpdateOrganization::default())
        .unwrap();
    assert_eq!(untouched.name, "运营中心");
    assert_eq!(untouched.description, "新描述");
    assert_eq!(untouched.created_at, created.created_at);
    assert_eq!(store.get_org("ops").unwrap(), untouched);

    let bad = assert_err(
        store.update_org(
            "ops",
            UpdateOrganization {
                name: Some("  ".into()),
                description: None,
                ..Default::default()
            },
        ),
        400,
        "INVALID_ORG_NAME",
    );
    assert!(bad.message.contains("组织名"));
    let too_long = "b".repeat(129);
    assert_err(
        store.update_org(
            "ops",
            UpdateOrganization {
                name: Some(too_long),
                description: None,
                ..Default::default()
            },
        ),
        400,
        "INVALID_ORG_NAME",
    );
    // 校验失败不改原值
    assert_eq!(store.get_org("ops").unwrap().name, "运营中心");

    assert_err(
        store.update_org(
            "ghost",
            UpdateOrganization {
                name: Some("x".into()),
                description: None,
                ..Default::default()
            },
        ),
        404,
        "ORG_NOT_FOUND",
    );
}

#[test]
fn org_list_sorted_and_delete_cascades() {
    let mut store = mem();
    seed_org(&mut store, "org-c");
    seed_org(&mut store, "org-a");
    seed_org(&mut store, "org-b");

    let listed = store.list_orgs().unwrap();
    let keys: Vec<(String, String)> = listed
        .iter()
        .map(|o| (o.created_at.clone(), o.id.clone()))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "应按 (created_at, id) 排序");
    assert_eq!(listed.len(), 3);

    let role = seed_role(&mut store, "org-a", "reader", &["shift:read"]);
    store
        .set_member_roles("org-a", "alice", vec![role.id.clone()])
        .unwrap();

    store.delete_org("org-a").unwrap();
    assert_err(store.get_org("org-a"), 404, "ORG_NOT_FOUND");
    assert_err(store.list_roles("org-a"), 404, "ORG_NOT_FOUND");
    assert_err(store.list_members("org-a"), 404, "ORG_NOT_FOUND");
    assert_err(store.get_role("org-a", &role.id), 404, "ROLE_NOT_FOUND");
    assert_err(store.get_member("org-a", "alice"), 404, "MEMBER_NOT_FOUND");
    assert_err(store.delete_org("org-a"), 404, "ORG_NOT_FOUND");
    assert_eq!(store.list_orgs().unwrap().len(), 2);
}

// ---------- 4. 角色 CRUD ----------

#[test]
fn role_create_validates_and_dedupes_permissions() {
    let mut store = mem();
    assert_err(
        store.create_role(
            "nope",
            NewRole {
                name: "r".into(),
                ..Default::default()
            },
        ),
        404,
        "ORG_NOT_FOUND",
    );
    seed_org(&mut store, "org-a");

    let role = store
        .create_role(
            "org-a",
            NewRole {
                name: " night.shift-A_1 ".into(),
                label: "夜班".into(),
                description: "值班".into(),
                permissions: vec![
                    "shift:*".into(),
                    "shift:read".into(),
                    "shift:*".into(),
                    "report:export:pdf".into(),
                    "shift:read".into(),
                ],
                inherits: Vec::new(),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(role.id.starts_with("role_"));
    assert_eq!(role.id.len(), 25);
    assert_eq!(role.organization_id, "org-a");
    assert_eq!(role.name, "night.shift-A_1");
    assert_eq!(role.label, "夜班");
    assert_eq!(role.description, "值班");
    assert_eq!(
        role.permissions,
        vec!["shift:*", "shift:read", "report:export:pdf"],
        "权限应去重保序"
    );
    assert!(is_iso(&role.created_at));
    assert_eq!(role.created_at, role.updated_at);
    assert_eq!(store.get_role("org-a", &role.id).unwrap(), role);

    for bad in ["", "   ", "含空格 名字", "bad/name", "bad:name"] {
        assert_err(
            store.create_role(
                "org-a",
                NewRole {
                    name: bad.into(),
                    ..Default::default()
                },
            ),
            400,
            "INVALID_ROLE_NAME",
        );
    }
    let long = "r".repeat(129);
    assert_err(
        store.create_role(
            "org-a",
            NewRole {
                name: long,
                ..Default::default()
            },
        ),
        400,
        "INVALID_ROLE_NAME",
    );

    for bad_perm in ["shift", "Shift:read", "shift::read", "shift:read:x:y", ""] {
        let err = assert_err(
            store.create_role(
                "org-a",
                NewRole {
                    name: "bad-perm".into(),
                    permissions: vec!["shift:read".into(), bad_perm.into()],
                    ..Default::default()
                },
            ),
            400,
            "INVALID_PERMISSION",
        );
        assert!(
            err.message.contains(bad_perm),
            "错误信息应包含非法权限 {bad_perm:?}：{}",
            err.message
        );
    }
    // 失败不落库
    let names: Vec<String> = store
        .list_roles("org-a")
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, vec!["night.shift-A_1"]);
}

#[test]
fn role_names_unique_within_org_only() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    seed_org(&mut store, "org-b");
    let a_role = seed_role(&mut store, "org-a", "reader", &["shift:read"]);

    let dup = assert_err(
        store.create_role(
            "org-a",
            NewRole {
                name: "reader".into(),
                ..Default::default()
            },
        ),
        409,
        "ROLE_NAME_EXISTS",
    );
    assert!(dup.message.contains("reader"));
    // trim 后同名也算重复
    assert_err(
        store.create_role(
            "org-a",
            NewRole {
                name: " reader ".into(),
                ..Default::default()
            },
        ),
        409,
        "ROLE_NAME_EXISTS",
    );

    // 不同组织允许同名
    let b_role = seed_role(&mut store, "org-b", "reader", &["report:read"]);
    assert_eq!(b_role.organization_id, "org-b");
    assert_ne!(b_role.id, a_role.id);
    assert_eq!(store.list_roles("org-a").unwrap().len(), 1);
    assert_eq!(store.list_roles("org-b").unwrap().len(), 1);

    // 跨组织取角色视为不存在
    assert_err(store.get_role("org-b", &a_role.id), 404, "ROLE_NOT_FOUND");
    assert_err(store.get_role("org-a", &b_role.id), 404, "ROLE_NOT_FOUND");
}

#[test]
fn role_get_list_and_partial_update() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    assert_err(store.list_roles("missing"), 404, "ORG_NOT_FOUND");
    assert_err(
        store.get_role("org-a", "role_missing"),
        404,
        "ROLE_NOT_FOUND",
    );

    let r1 = seed_role(&mut store, "org-a", "reader", &["shift:read", "shift:read"]);
    assert_eq!(r1.permissions, vec!["shift:read"]);
    let r2 = seed_role(&mut store, "org-a", "writer", &["shift:*"]);

    let listed = store.list_roles("org-a").unwrap();
    let keys: Vec<(String, String)> = listed
        .iter()
        .map(|r| (r.created_at.clone(), r.id.clone()))
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted, "应按 (created_at, id) 排序");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|r| r.created_at == r.updated_at));

    let label_only = store
        .update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                label: Some("只读".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(label_only.name, "reader");
    assert_eq!(label_only.label, "只读");
    assert_eq!(label_only.description, r1.description);
    assert_eq!(label_only.permissions, vec!["shift:read"]);
    assert_eq!(label_only.created_at, r1.created_at);
    assert!(is_iso(&label_only.updated_at));

    let perms_only = store
        .update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                permissions: Some(vec![
                    "report:export:pdf".into(),
                    "report:export:pdf".into(),
                    "*:read".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(perms_only.label, "只读");
    assert_eq!(perms_only.description, r1.description);
    assert_eq!(perms_only.permissions, vec!["report:export:pdf", "*:read"]);
    assert_eq!(perms_only.created_at, r1.created_at);

    let renamed = store
        .update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                name: Some("  auditor ".into()),
                description: Some("审计".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(renamed.name, "auditor");
    assert_eq!(renamed.label, "只读");
    assert_eq!(renamed.description, "审计");
    assert_eq!(renamed.permissions, vec!["report:export:pdf", "*:read"]);

    // 改名为自身当前名字允许
    let same_name = store
        .update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                name: Some("auditor".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(same_name.name, "auditor");

    // 全 None 返回当前值
    let noop = store
        .update_role("org-a", &r2.id, UpdateRole::default())
        .unwrap();
    assert_eq!(noop.name, "writer");
    assert_eq!(noop.permissions, vec!["shift:*"]);
    assert_eq!(noop.created_at, r2.created_at);
    assert_eq!(store.get_role("org-a", &r1.id).unwrap().name, "auditor");
    assert_eq!(store.get_role("org-a", &r2.id).unwrap(), noop);
}

#[test]
fn role_update_errors_and_delete_removes_from_memberships() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    seed_org(&mut store, "org-b");
    let r1 = seed_role(&mut store, "org-a", "r1", &["shift:read"]);
    let r2 = seed_role(&mut store, "org-a", "r2", &["shift:*"]);
    let foreign = seed_role(&mut store, "org-b", "foreign", &["report:read"]);

    assert_err(
        store.update_role("org-a", "role_missing", UpdateRole::default()),
        404,
        "ROLE_NOT_FOUND",
    );
    assert_err(
        store.update_role(
            "org-a",
            &foreign.id,
            UpdateRole {
                label: Some("x".into()),
                ..Default::default()
            },
        ),
        404,
        "ROLE_NOT_FOUND",
    );
    assert_err(
        store.update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                name: Some("bad name".into()),
                ..Default::default()
            },
        ),
        400,
        "INVALID_ROLE_NAME",
    );
    let dup = assert_err(
        store.update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                name: Some("r2".into()),
                ..Default::default()
            },
        ),
        409,
        "ROLE_NAME_EXISTS",
    );
    assert!(dup.message.contains("r2"));
    let bad_perm = assert_err(
        store.update_role(
            "org-a",
            &r1.id,
            UpdateRole {
                permissions: Some(vec!["shift:read".into(), "Bad".into()]),
                ..Default::default()
            },
        ),
        400,
        "INVALID_PERMISSION",
    );
    assert!(bad_perm.message.contains("Bad"));
    // 失败后原角色不变
    let unchanged = store.get_role("org-a", &r1.id).unwrap();
    assert_eq!(unchanged.name, "r1");
    assert_eq!(unchanged.permissions, vec!["shift:read"]);

    store
        .set_member_roles("org-a", "alice", vec![r1.id.clone(), r2.id.clone()])
        .unwrap();
    store
        .set_member_roles("org-a", "bob", vec![r2.id.clone()])
        .unwrap();
    store
        .set_member_roles("org-a", "carol", vec![r1.id.clone()])
        .unwrap();

    assert_err(
        store.delete_role("org-a", "role_missing"),
        404,
        "ROLE_NOT_FOUND",
    );
    assert_err(
        store.delete_role("org-a", &foreign.id),
        404,
        "ROLE_NOT_FOUND",
    );

    store.delete_role("org-a", &r2.id).unwrap();
    assert_err(store.get_role("org-a", &r2.id), 404, "ROLE_NOT_FOUND");
    let alice = store.get_member("org-a", "alice").unwrap();
    assert_eq!(alice.roles, vec![r1.id.clone()]);
    let bob = store.get_member("org-a", "bob").unwrap();
    assert!(bob.roles.is_empty(), "移除全部角色后成员保留且 roles 为空");
    assert!(
        !store
            .list_roles("org-a")
            .unwrap()
            .iter()
            .any(|r| r.id == r2.id)
    );

    // 删掉最后一个角色后成员仍在，只是无角色
    store.delete_role("org-a", &r1.id).unwrap();
    assert!(store.get_member("org-a", "alice").unwrap().roles.is_empty());
    assert!(store.get_member("org-a", "carol").unwrap().roles.is_empty());
    assert!(store.list_roles("org-a").unwrap().is_empty());
    assert!(
        !store
            .check("alice", "shift:read", Some("org-a"))
            .unwrap()
            .allowed
    );
    assert_eq!(store.list_members("org-a").unwrap().len(), 3);

    // 其他组织不受影响
    assert_eq!(
        store.get_role("org-b", &foreign.id).unwrap().name,
        "foreign"
    );
}

// ---------- 5. 成员 ----------

#[test]
fn member_set_get_list_and_remove() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    let r1 = seed_role(&mut store, "org-a", "r1", &["shift:read"]);

    assert_err(store.list_members("missing"), 404, "ORG_NOT_FOUND");
    assert_err(store.get_member("org-a", "alice"), 404, "MEMBER_NOT_FOUND");

    let m = store
        .set_member_roles("org-a", "alice", vec![r1.id.clone()])
        .unwrap();
    assert_eq!(m.organization_id, "org-a");
    assert_eq!(m.actor, "alice");
    assert_eq!(m.roles, vec![r1.id.clone()]);
    assert!(is_iso(&m.created_at));
    assert_eq!(m.created_at, m.updated_at);
    assert_eq!(store.get_member("org-a", "alice").unwrap(), m);

    store
        .set_member_roles("org-a", "zoe", vec![r1.id.clone()])
        .unwrap();
    store
        .set_member_roles("org-a", "Amy", vec![r1.id.clone()])
        .unwrap();
    let listed = store.list_members("org-a").unwrap();
    let actors: Vec<&str> = listed.iter().map(|x| x.actor.as_str()).collect();
    assert_eq!(actors, vec!["Amy", "alice", "zoe"], "成员应按 actor 排序");

    store.remove_member("org-a", "alice").unwrap();
    assert_err(store.get_member("org-a", "alice"), 404, "MEMBER_NOT_FOUND");
    assert_eq!(store.list_members("org-a").unwrap().len(), 2);
    assert_err(
        store.remove_member("org-a", "alice"),
        404,
        "MEMBER_NOT_FOUND",
    );
    assert_err(
        store.remove_member("org-a", "nobody"),
        404,
        "MEMBER_NOT_FOUND",
    );
    assert!(
        !store
            .check("alice", "shift:read", Some("org-a"))
            .unwrap()
            .allowed
    );
}

#[test]
fn member_validation_dedupe_and_reset_preserves_created_at() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    seed_org(&mut store, "org-b");
    let r1 = seed_role(&mut store, "org-a", "r1", &["shift:read"]);
    let r2 = seed_role(&mut store, "org-a", "r2", &["shift:*"]);
    let foreign = seed_role(&mut store, "org-b", "foreign", &["report:read"]);

    assert_err(
        store.set_member_roles("missing", "alice", vec![]),
        404,
        "ORG_NOT_FOUND",
    );
    let bad_actor = assert_err(
        store.set_member_roles("org-a", "bad actor", vec![]),
        400,
        "INVALID_ACTOR",
    );
    assert!(bad_actor.message.contains("actor"));
    assert_err(
        store.set_member_roles("org-a", "", vec![]),
        400,
        "INVALID_ACTOR",
    );

    let unknown = assert_err(
        store.set_member_roles("org-a", "alice", vec![r1.id.clone(), "role_missing".into()]),
        400,
        "ROLE_NOT_IN_ORG",
    );
    assert!(unknown.message.contains("role_missing"));
    let cross = assert_err(
        store.set_member_roles("org-a", "alice", vec![foreign.id.clone()]),
        400,
        "ROLE_NOT_IN_ORG",
    );
    assert!(cross.message.contains(&foreign.id));
    assert_err(store.get_member("org-a", "alice"), 404, "MEMBER_NOT_FOUND");

    let first = store
        .set_member_roles(
            "org-a",
            "alice",
            vec![r2.id.clone(), r1.id.clone(), r2.id.clone(), r1.id.clone()],
        )
        .unwrap();
    assert_eq!(
        first.roles,
        vec![r2.id.clone(), r1.id.clone()],
        "角色应去重保序"
    );

    let reset = store
        .set_member_roles("org-a", "alice", vec![r1.id.clone()])
        .unwrap();
    assert_eq!(reset.roles, vec![r1.id.clone()]);
    assert_eq!(
        reset.created_at, first.created_at,
        "覆盖角色应保留 created_at"
    );
    assert_eq!(
        store.get_member("org-a", "alice").unwrap().roles,
        vec![r1.id.clone()]
    );

    // 空角色数组允许：成员保留、无角色
    let empty = store.set_member_roles("org-a", "alice", vec![]).unwrap();
    assert!(empty.roles.is_empty());
    assert_eq!(empty.created_at, first.created_at);
    assert_eq!(store.get_member("org-a", "alice").unwrap(), empty);
    let denied = store.check("alice", "shift:read", Some("org-a")).unwrap();
    assert!(!denied.allowed);

    // 同名 actor 在另一组织独立绑定，互不影响
    let other = store
        .set_member_roles("org-b", "alice", vec![foreign.id.clone()])
        .unwrap();
    assert_eq!(other.roles, vec![foreign.id.clone()]);
    assert!(store.get_member("org-a", "alice").unwrap().roles.is_empty());
}

// ---------- 6. 权限判定 ----------

#[test]
fn check_direct_permissions_and_wildcards() {
    fn check(store: &AuthStore, actor: &str, permission: &str) -> CheckResult {
        store.check(actor, permission, Some("org-a")).unwrap()
    }

    let mut store = mem();
    seed_org(&mut store, "org-a");
    let reader = seed_role(&mut store, "org-a", "reader", &["shift:read"]);
    let assembly = seed_role(&mut store, "org-a", "assembly", &["shift:read:assembly"]);
    let ops = seed_role(&mut store, "org-a", "ops", &["shift:*"]);
    let wild = seed_role(&mut store, "org-a", "wild", &["*:read"]);
    let reporter = seed_role(&mut store, "org-a", "reporter", &["report:export"]);
    let report_star = seed_role(&mut store, "org-a", "report-star", &["report:export:*"]);
    let report_pdf = seed_role(&mut store, "org-a", "report-pdf", &["report:export:pdf"]);

    for (actor, role) in [
        ("bob", &reader),
        ("carol", &assembly),
        ("dave", &ops),
        ("erin", &wild),
        ("frank", &reporter),
        ("grace", &report_star),
        ("heidi", &report_pdf),
    ] {
        store
            .set_member_roles("org-a", actor, vec![role.id.clone()])
            .unwrap();
    }

    // 直接权限
    let res = check(&store, "bob", "shift:read");
    assert!(res.allowed);
    assert_eq!(res.actor, "bob");
    assert_eq!(res.permission, "shift:read");
    assert_eq!(res.organization_id.as_deref(), Some("org-a"));
    assert_eq!(res.matched_roles, vec![reader.id.clone()]);
    assert!(!check(&store, "bob", "shift:read:assembly").allowed);
    assert!(!check(&store, "bob", "shift:write").allowed);
    let denied = check(&store, "bob", "shift:write");
    assert_eq!(denied.organization_id.as_deref(), Some("org-a"));
    assert!(denied.matched_roles.is_empty());

    // 三段精确权限：shift:read:assembly 不覆盖 shift:read
    let carol = check(&store, "carol", "shift:read:assembly");
    assert!(carol.allowed);
    assert_eq!(carol.matched_roles, vec![assembly.id.clone()]);
    assert!(!check(&store, "carol", "shift:read").allowed);

    // shift:* 覆盖两段与三段
    for perm in [
        "shift:read",
        "shift:read:assembly",
        "shift:read:x",
        "shift:write",
    ] {
        let r = check(&store, "dave", perm);
        assert!(r.allowed, "shift:* 应覆盖 {perm}");
        assert_eq!(r.matched_roles, vec![ops.id.clone()]);
    }
    assert!(!check(&store, "dave", "report:read").allowed);

    // *:read 覆盖任意 domain 的 read
    for perm in ["shift:read", "report:read"] {
        let r = check(&store, "erin", perm);
        assert!(r.allowed, "*:read 应覆盖 {perm}");
        assert_eq!(r.matched_roles, vec![wild.id.clone()]);
    }
    assert!(!check(&store, "erin", "shift:write").allowed);
    assert!(
        !check(&store, "erin", "shift:read:assembly").allowed,
        "两段 *:read 不覆盖三段目标"
    );

    // report:export、report:export:*、report:export:pdf 的边界
    assert!(check(&store, "frank", "report:export").allowed);
    assert!(!check(&store, "frank", "report:export:pdf").allowed);

    assert!(check(&store, "grace", "report:export:pdf").allowed);
    assert!(check(&store, "grace", "report:export:xml").allowed);
    assert!(!check(&store, "grace", "report:export").allowed);

    assert!(check(&store, "heidi", "report:export:pdf").allowed);
    assert!(!check(&store, "heidi", "report:export:xml").allowed);
    assert!(!check(&store, "heidi", "report:export").allowed);
}

#[test]
fn check_union_roles_and_matched_roles_order() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    let dup = seed_role(&mut store, "org-a", "dup", &["smart:read", "smart:*"]);
    let reader = seed_role(&mut store, "org-a", "reader", &["smart:read"]);
    let writer = seed_role(&mut store, "org-a", "writer", &["smart:write"]);
    let other = seed_role(&mut store, "org-a", "other", &["other:read"]);

    let m = store
        .set_member_roles(
            "org-a",
            "alice",
            vec![
                dup.id.clone(),
                writer.id.clone(),
                reader.id.clone(),
                dup.id.clone(),
            ],
        )
        .unwrap();
    assert_eq!(
        m.roles,
        vec![dup.id.clone(), writer.id.clone(), reader.id.clone()]
    );

    let res = store.check("alice", "smart:read", Some("org-a")).unwrap();
    assert!(res.allowed);
    assert_eq!(
        res.matched_roles,
        vec![dup.id.clone(), reader.id.clone()],
        "按成员角色顺序、去重保序"
    );
    assert_eq!(res.organization_id.as_deref(), Some("org-a"));

    let write = store.check("alice", "smart:write", Some("org-a")).unwrap();
    assert!(write.allowed);
    assert_eq!(
        write.matched_roles,
        vec![dup.id.clone(), writer.id.clone()],
        "dup 的 smart:* 也命中 write"
    );

    let miss = store.check("alice", "other:read", Some("org-a")).unwrap();
    assert!(!miss.allowed, "未绑定 other 角色");
    assert!(miss.matched_roles.is_empty());
    assert_eq!(miss.organization_id.as_deref(), Some("org-a"));

    // 单角色内多条权限同时命中只计一次
    store
        .set_member_roles("org-a", "single", vec![dup.id.clone()])
        .unwrap();
    let single = store.check("single", "smart:read", Some("org-a")).unwrap();
    assert_eq!(single.matched_roles, vec![dup.id.clone()]);

    // 未授予该权限的角色不进入 matched_roles
    store
        .set_member_roles("org-a", "bob", vec![other.id.clone(), reader.id.clone()])
        .unwrap();
    let bob = store.check("bob", "smart:read", Some("org-a")).unwrap();
    assert!(bob.allowed);
    assert_eq!(bob.matched_roles, vec![reader.id.clone()]);
}

#[test]
fn check_org_isolation_and_org_selection() {
    let mut store = mem();
    seed_org(&mut store, "team-b");
    seed_org(&mut store, "team-a");
    let read_a = seed_role(
        &mut store,
        "team-a",
        "read-a",
        &["alpha:read", "shared:read"],
    );
    let write_a = seed_role(&mut store, "team-a", "write-a", &["alpha:write"]);
    let read_b = seed_role(
        &mut store,
        "team-b",
        "read-b",
        &["beta:read", "shared:read"],
    );

    store
        .set_member_roles("team-a", "dual", vec![read_a.id.clone()])
        .unwrap();
    store
        .set_member_roles("team-b", "dual", vec![read_b.id.clone()])
        .unwrap();

    // 组织隔离：team-a 的权限在 team-b 不生效，反之亦然
    let isolated = store.check("dual", "alpha:read", Some("team-b")).unwrap();
    assert!(!isolated.allowed);
    assert_eq!(isolated.organization_id.as_deref(), Some("team-b"));
    assert!(isolated.matched_roles.is_empty());
    let isolated_rev = store.check("dual", "beta:read", Some("team-a")).unwrap();
    assert!(!isolated_rev.allowed);
    assert_eq!(isolated_rev.organization_id.as_deref(), Some("team-a"));

    // 指定组织命中
    let hit_a = store.check("dual", "alpha:read", Some("team-a")).unwrap();
    assert!(hit_a.allowed);
    assert_eq!(hit_a.organization_id.as_deref(), Some("team-a"));
    assert_eq!(hit_a.matched_roles, vec![read_a.id.clone()]);

    // 未指定组织：按组织 id 顺序取第一个命中；shared:read 两个组织都有，应命中 team-a
    let first = store.check("dual", "shared:read", None).unwrap();
    assert!(first.allowed);
    assert_eq!(first.organization_id.as_deref(), Some("team-a"));
    assert_eq!(first.matched_roles, vec![read_a.id.clone()]);

    // team-a 没有 beta:read，未指定组织时命中 team-b
    let fallback = store.check("dual", "beta:read", None).unwrap();
    assert!(fallback.allowed);
    assert_eq!(fallback.organization_id.as_deref(), Some("team-b"));
    assert_eq!(fallback.matched_roles, vec![read_b.id.clone()]);

    // 仅在 team-a 绑定的成员不会在 team-b 命中
    store
        .set_member_roles("team-a", "solo", vec![write_a.id.clone()])
        .unwrap();
    let leaked = store.check("solo", "beta:read", Some("team-b")).unwrap();
    assert!(!leaked.allowed);
    assert_eq!(leaked.organization_id.as_deref(), Some("team-b"));
    let any = store.check("solo", "beta:read", None).unwrap();
    assert!(!any.allowed);
    assert_eq!(any.organization_id, None);
    assert!(any.matched_roles.is_empty());

    let write = store.check("solo", "alpha:write", None).unwrap();
    assert!(write.allowed);
    assert_eq!(write.organization_id.as_deref(), Some("team-a"));
    assert_eq!(write.matched_roles, vec![write_a.id.clone()]);
}

#[test]
fn check_validation_errors_and_no_membership() {
    let mut store = mem();
    seed_org(&mut store, "org-a");
    let role = seed_role(&mut store, "org-a", "reader", &["shift:read"]);

    assert_err(
        store.check("bad actor", "shift:read", None),
        400,
        "INVALID_ACTOR",
    );
    assert_err(
        store.check("", "shift:read", Some("org-a")),
        400,
        "INVALID_ACTOR",
    );
    let bad_perm = assert_err(
        store.check("alice", "Shift:read", Some("org-a")),
        400,
        "INVALID_PERMISSION",
    );
    assert!(bad_perm.message.contains("Shift:read"));
    assert_err(
        store.check("alice", "shift", None),
        400,
        "INVALID_PERMISSION",
    );
    assert_err(
        store.check("alice", "shift:read:x:y", None),
        400,
        "INVALID_PERMISSION",
    );
    let missing = assert_err(
        store.check("alice", "shift:read", Some("org_missing")),
        404,
        "ORG_NOT_FOUND",
    );
    assert!(missing.message.contains("org_missing"));

    // 没有成员记录不算错误
    let none = store.check("nobody", "shift:read", Some("org-a")).unwrap();
    assert!(!none.allowed);
    assert_eq!(none.actor, "nobody");
    assert_eq!(none.permission, "shift:read");
    assert_eq!(none.organization_id.as_deref(), Some("org-a"));
    assert!(none.matched_roles.is_empty());

    let none_any = store.check("nobody", "shift:read", None).unwrap();
    assert!(!none_any.allowed);
    assert_eq!(none_any.organization_id, None);
    assert!(none_any.matched_roles.is_empty());

    // 有成员但无角色
    store.set_member_roles("org-a", "alice", vec![]).unwrap();
    let empty = store.check("alice", "shift:read", Some("org-a")).unwrap();
    assert!(!empty.allowed);
    assert!(empty.matched_roles.is_empty());

    // 有角色但无该权限
    store
        .set_member_roles("org-a", "alice", vec![role.id.clone()])
        .unwrap();
    assert!(
        store
            .check("alice", "shift:read", Some("org-a"))
            .unwrap()
            .allowed
    );
    let denied = store.check("alice", "shift:write", None).unwrap();
    assert!(!denied.allowed);
    assert_eq!(denied.organization_id, None);
    assert!(denied.matched_roles.is_empty());
}

// ---------- 7. 持久化 ----------

#[test]
fn persistence_file_and_memory_databases() {
    let path = temp_db_path("persist");
    let path_str = path.to_str().expect("临时路径应为 UTF-8").to_string();

    let (org_id, role_id, member) = {
        let mut store = AuthStore::open(&path_str).expect("打开文件库");
        let org = store
            .create_org(NewOrganization {
                id: Some("persist-org".into()),
                name: "持久化组织".into(),
                description: "跨连接".into(),
                ..Default::default()
            })
            .unwrap();
        let role = seed_role(
            &mut store,
            "persist-org",
            "reader",
            &["shift:read", "shift:*"],
        );
        let member = store
            .set_member_roles("persist-org", "alice", vec![role.id.clone()])
            .unwrap();
        (org.id, role.id, member)
    };

    {
        let store = AuthStore::open(&path_str).expect("重新打开文件库");
        let org = store.get_org(&org_id).unwrap();
        assert_eq!(org.name, "持久化组织");
        assert_eq!(org.description, "跨连接");
        let role = store.get_role(&org_id, &role_id).unwrap();
        assert_eq!(role.permissions, vec!["shift:read", "shift:*"]);
        assert_eq!(store.list_orgs().unwrap().len(), 1);
        assert_eq!(store.list_roles(&org_id).unwrap(), vec![role.clone()]);
        assert_eq!(store.list_members(&org_id).unwrap(), vec![member.clone()]);
        assert_eq!(store.get_member(&org_id, "alice").unwrap(), member);
        let res = store.check("alice", "shift:read", None).unwrap();
        assert!(res.allowed);
        assert_eq!(res.organization_id.as_deref(), Some("persist-org"));
        assert_eq!(res.matched_roles, vec![role_id.clone()]);
    }

    // 直接查底层表确认数据已落盘
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for (table, expected) in [("organizations", 1), ("roles", 1), ("memberships", 1)] {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(n, expected, "{table} 行数不符");
        }
    }

    // 删除组织后外键级联清掉角色与成员（验证连接确实开启了 foreign_keys）
    {
        let mut store = AuthStore::open(&path_str).unwrap();
        store.delete_org(&org_id).unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for table in ["organizations", "roles", "memberships"] {
            let n: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(n, 0, "{table} 应被级联清空");
        }
    }
    {
        let store = AuthStore::open(&path_str).unwrap();
        assert!(store.list_orgs().unwrap().is_empty());
    }
    std::fs::remove_file(&path).unwrap();

    // :memory: 各自独立，同一连接内可用
    let mut mem_a = AuthStore::open(":memory:").unwrap();
    let mem_b = AuthStore::open(":memory:").unwrap();
    let org = seed_org(&mut mem_a, "mem-org");
    assert_eq!(mem_a.get_org(&org.id).unwrap().id, "mem-org");
    assert!(mem_b.list_orgs().unwrap().is_empty());
    let role = seed_role(&mut mem_a, "mem-org", "reader", &["shift:read"]);
    mem_a
        .set_member_roles("mem-org", "alice", vec![role.id.clone()])
        .unwrap();
    assert!(
        mem_a
            .check("alice", "shift:read", Some("mem-org"))
            .unwrap()
            .allowed
    );
    assert!(mem_b.list_orgs().unwrap().is_empty());
}
