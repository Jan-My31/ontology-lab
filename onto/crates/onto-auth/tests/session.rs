//! onto-auth 二期测试：用户、登录会话、审计日志与持久化。

use onto_auth::{
    AuditEntry, AuthError, AuthStore, DEFAULT_SESSION_TTL_SECONDS, LoginResult, NewUser, Session,
    User,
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

fn raw_user(email: &str, name: &str, actor: &str, password: &str) -> NewUser {
    NewUser {
        email: email.to_string(),
        name: name.to_string(),
        actor: actor.to_string(),
        password: password.to_string(),
        ..Default::default()
    }
}

fn seed_user(store: &mut AuthStore, email: &str, actor: &str, password: &str) -> User {
    store
        .create_user(raw_user(email, "", actor, password))
        .expect("创建用户失败")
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

fn is_lower_hex(text: &str) -> bool {
    text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn temp_db_path(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("onto-auth-{tag}-{}-{nanos}.db", std::process::id()))
}

/// 把 `YYYY-MM-DDTHH:MM:SSZ` 解析为 Unix 秒（仅测试用；调用前应已确认格式）。
fn iso_to_secs(text: &str) -> i64 {
    let year: i64 = text[0..4].parse().expect("年");
    let month: u32 = text[5..7].parse().expect("月");
    let day: u32 = text[8..10].parse().expect("日");
    let hour: i64 = text[11..13].parse().expect("时");
    let minute: i64 = text[14..16].parse().expect("分");
    let second: i64 = text[17..19].parse().expect("秒");
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
}

/// Howard Hinnant 的 civil→days 算法（`civil_from_days` 的逆运算）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (if month > 2 { month - 3 } else { month + 9 }) as i64;
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn session_ttl(session: &Session) -> i64 {
    assert!(
        is_iso(&session.created_at),
        "created_at 应为 ISO：{}",
        session.created_at
    );
    assert!(
        is_iso(&session.expires_at),
        "expires_at 应为 ISO：{}",
        session.expires_at
    );
    iso_to_secs(&session.expires_at) - iso_to_secs(&session.created_at)
}

// ---------- 1. 用户创建 ----------

#[test]
fn create_user_normalizes_email_and_defaults_name() {
    let mut store = mem();
    let user = store
        .create_user(raw_user(
            "  Alice@Example.COM ",
            "   ",
            "alice",
            "secret-pass-1",
        ))
        .expect("创建用户失败");
    assert!(user.id.starts_with("usr_"), "id 前缀不符：{}", user.id);
    assert!(user.id.len() > 4);
    assert_eq!(user.email, "alice@example.com");
    assert_eq!(user.name, "alice", "空名称应回退为 actor");
    assert_eq!(user.actor, "alice");
    assert!(
        is_iso(&user.created_at),
        "created_at 应为 ISO：{}",
        user.created_at
    );
    assert_eq!(user.created_at, user.updated_at);

    let named = store
        .create_user(raw_user(
            "bob@example.com",
            "  鲍勃  ",
            "bob",
            "secret-pass-2",
        ))
        .expect("创建用户失败");
    assert_eq!(named.name, "鲍勃", "名称应去掉首尾空白");

    // 名称最多 64 字符（按 Unicode 字符计，含边界）
    let boundary = "名".repeat(64);
    let at_limit = store
        .create_user(raw_user(
            "max@example.com",
            &boundary,
            "maxname",
            "secret-pass-3",
        ))
        .expect("64 字符名称应允许");
    assert_eq!(at_limit.name, boundary);

    // 密码长度边界：8 与 128 均允许
    let min_pw = store
        .create_user(raw_user("min@example.com", "最小密码", "minpw", "a2345678"))
        .expect("8 字符密码应允许");
    let max_pw_text = format!("{}1", "p".repeat(127));
    let max_pw = store
        .create_user(raw_user(
            "maxpw@example.com",
            "最大密码",
            "maxpw",
            &max_pw_text,
        ))
        .expect("128 字符密码应允许");
    assert_eq!(min_pw.actor, "minpw");
    assert_eq!(max_pw.actor, "maxpw");

    // get_user / list_users
    let fetched = store.get_user(&user.id).expect("get_user 失败");
    assert_eq!(fetched, user);
    let users = store.list_users().expect("list_users 失败");
    assert_eq!(users.len(), 5);
    for expected in [&user, &named, &at_limit, &min_pw, &max_pw] {
        assert!(users.contains(expected), "list_users 缺少 {}", expected.id);
    }
    // 按 created_at, id 升序
    let mut sorted = users.clone();
    sorted.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
    assert_eq!(users, sorted);

    // 不存在的用户
    let err = assert_err(store.get_user("usr_missing"), 404, "USER_NOT_FOUND");
    assert_eq!(err.message, "用户 usr_missing 不存在");
}

#[test]
fn create_user_rejects_duplicate_email_and_actor() {
    let mut store = mem();
    let user = seed_user(&mut store, "Alice@Example.com", "alice", "secret-pass-1");

    // 邮箱大小写/首尾空白归一后仍视为重复
    let err = assert_err(
        store.create_user(raw_user(
            "  ALICE@example.com ",
            "",
            "alice-2",
            "secret-pass-2",
        )),
        409,
        "EMAIL_EXISTS",
    );
    assert_eq!(err.message, "邮箱已被注册：alice@example.com");

    // actor 唯一（邮箱不同也冲突）
    let err = assert_err(
        store.create_user(raw_user("other@example.com", "", "alice", "secret-pass-3")),
        409,
        "ACTOR_TAKEN",
    );
    assert_eq!(err.message, "actor 已被占用：alice");

    // 邮箱与 actor 同时冲突时先报邮箱
    assert_err(
        store.create_user(raw_user("alice@example.com", "", "alice", "secret-pass-4")),
        409,
        "EMAIL_EXISTS",
    );

    // 各类冲突均未落库
    assert_eq!(store.list_users().expect("list_users 失败"), vec![user]);
}

#[test]
fn create_user_validates_email_actor_password_and_name() {
    let mut store = mem();

    // 邮箱非法
    let local_250 = "a".repeat(250);
    let long_email = format!("{local_250}@example.com");
    for raw in [
        "",
        "   ",
        "alice",
        "alice@",
        "@example.com",
        "alice@example",
        "a b@example.com",
        " alice@exa mple.com ",
        "alice@@example.com",
        "alice@exam@ple.com",
        long_email.as_str(),
    ] {
        let err = assert_err(
            store.create_user(raw_user(raw, "张三", "actor-ok", "secret-pass-1")),
            400,
            "INVALID_EMAIL",
        );
        assert_eq!(err.message, format!("邮箱格式不合法：{raw}"));
    }

    // 邮箱长度边界：254 允许，255 拒绝
    let local_242 = "b".repeat(242);
    let max_email = format!("{local_242}@example.com");
    assert_eq!(max_email.chars().count(), 254);
    let max_user = store
        .create_user(raw_user(&max_email, "边界", "boundary", "secret-pass-1"))
        .expect("254 字符邮箱应允许");
    assert_eq!(max_user.email, max_email);
    let local_243 = "c".repeat(243);
    let over_email = format!("{local_243}@example.com");
    assert_eq!(over_email.chars().count(), 255);
    assert_err(
        store.create_user(raw_user(&over_email, "越界", "boundary2", "secret-pass-1")),
        400,
        "INVALID_EMAIL",
    );

    // actor 非法（沿用权限模块的校验原因）
    let long_actor = "a".repeat(129);
    for bad_actor in [
        "",
        "bad actor",
        "bad!actor",
        "bad/actor",
        long_actor.as_str(),
    ] {
        let err = assert_err(
            store.create_user(raw_user(
                "actor-bad@example.com",
                "张三",
                bad_actor,
                "secret-pass-1",
            )),
            400,
            "INVALID_ACTOR",
        );
        assert!(!err.message.is_empty(), "应沿用 validate_actor 的原因");
    }
    let empty_actor = assert_err(
        store.create_user(raw_user(
            "actor-bad@example.com",
            "张三",
            "",
            "secret-pass-1",
        )),
        400,
        "INVALID_ACTOR",
    );
    assert_eq!(empty_actor.message, "actor 不能为空");

    // 密码长度 8..=128（按字符数）
    let long_pw = "p".repeat(129);
    for bad_pw in ["", "1234567", "短密码", long_pw.as_str()] {
        let err = assert_err(
            store.create_user(raw_user("pw-bad@example.com", "张三", "pw-actor", bad_pw)),
            400,
            "INVALID_PASSWORD",
        );
        assert_eq!(err.message, "密码长度需为 8~128 个字符");
    }

    // 名称超长
    let long_name = "名".repeat(65);
    let err = assert_err(
        store.create_user(raw_user(
            "name-bad@example.com",
            &long_name,
            "name-actor",
            "secret-pass-1",
        )),
        400,
        "INVALID_USER_NAME",
    );
    assert_eq!(err.message, "用户名称最长 64 个字符");

    // 字段格式校验先于唯一性：即使 actor 已被占用，非法字段仍报 400
    assert_err(
        store.create_user(raw_user("bad-email", "", "boundary", "short")),
        400,
        "INVALID_EMAIL",
    );
    assert_err(
        store.create_user(raw_user("bad-actor@example.com", "", "bad actor", "short")),
        400,
        "INVALID_ACTOR",
    );
    assert_err(
        store.create_user(raw_user("short-pw@example.com", "", "boundary", "short")),
        400,
        "INVALID_PASSWORD",
    );
    assert_err(
        store.create_user(raw_user(
            "boundary@example.com",
            &long_name,
            "boundary",
            "secret-pass-1",
        )),
        400,
        "INVALID_USER_NAME",
    );

    // 所有失败均未落库
    assert_eq!(store.list_users().expect("list_users 失败"), vec![max_user]);
}

// ---------- 2. 登录成功 ----------

#[test]
fn login_issues_token_and_resolve_returns_user_and_session() {
    let mut store = mem();
    let user = seed_user(&mut store, "alice@example.com", "alice", "secret-pass-1");

    let login = store
        .login("  ALICE@Example.COM  ", "secret-pass-1", 3600)
        .expect("登录失败");
    let token = login.token.clone();
    assert_eq!(token.len(), 64, "令牌应为 64 位 hex：{token}");
    assert!(is_lower_hex(&token), "令牌应为小写 hex：{token}");
    assert_eq!(login.user, user);
    assert!(
        login.session.id.starts_with("ses_"),
        "会话 id 前缀不符：{}",
        login.session.id
    );
    assert_eq!(login.session.user_id, user.id);
    assert_eq!(login.session.actor, user.actor);
    assert_eq!(login.session.revoked_at, None);
    assert!(login.session.expires_at > login.session.created_at);
    assert_eq!(session_ttl(&login.session), 3600);

    // 令牌解析：返回同一会话与用户（容忍首尾空白）
    let (session, resolved) = store.resolve_session(&token).expect("解析会话失败");
    assert_eq!(session, login.session);
    assert_eq!(resolved, user);
    let padded = format!("  {token}  ");
    let (trimmed_session, trimmed_user) =
        store.resolve_session(&padded).expect("带空白令牌应可解析");
    assert_eq!(trimmed_session, login.session);
    assert_eq!(trimmed_user, user);

    // 再次登录生成独立会话与令牌，互不影响
    let second = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .expect("二次登录失败");
    assert_ne!(second.token, token);
    assert_ne!(second.session.id, login.session.id);
    assert_eq!(second.user, user);
    assert_eq!(
        store
            .resolve_session(&second.token)
            .expect("解析二次会话失败")
            .0,
        second.session
    );
    assert_eq!(
        store.resolve_session(&token).expect("原会话不应受影响").0,
        login.session
    );

    // 登录成功审计
    let audits = store
        .list_audit(0, Some("auth.login"))
        .expect("查询审计失败");
    let ok_entry = audits
        .iter()
        .find(|entry| entry.resource == format!("session:{}", login.session.id))
        .expect("缺少登录成功审计");
    assert!(ok_entry.id.starts_with("aud_"));
    assert!(is_iso(&ok_entry.at));
    assert_eq!(ok_entry.actor, "alice");
    assert_eq!(ok_entry.action, "auth.login");
    assert_eq!(ok_entry.outcome, "ok");
    assert_eq!(ok_entry.detail, "email=alice@example.com");
    assert_eq!(
        audits.iter().filter(|e| e.outcome == "ok").count(),
        2,
        "两次成功登录应各有审计"
    );
}

// ---------- 3. 登录失败 ----------

#[test]
fn login_failures_are_uniform_and_audited() {
    let mut store = mem();
    seed_user(&mut store, "alice@example.com", "alice", "secret-pass-1");

    let wrong_pw = assert_err(
        store.login(" Alice@Example.com ", "wrong-password", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    let unknown = assert_err(
        store.login("ghost@example.com", "secret-pass-1", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    let blank = assert_err(
        store.login("   ", "secret-pass-1", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    assert_eq!(wrong_pw, unknown, "错密码与未知邮箱的错误应完全一致");
    assert_eq!(unknown, blank);
    assert_eq!(wrong_pw.message, "邮箱或密码不正确");

    // 失败不产生会话（库中只有三份 failed 审计）
    let audits = store
        .list_audit(0, Some("auth.login"))
        .expect("查询审计失败");
    assert_eq!(audits.len(), 3, "失败登录不应记 ok 审计：{audits:?}");
    for entry in &audits {
        assert!(entry.id.starts_with("aud_"));
        assert!(is_iso(&entry.at));
        assert_eq!(entry.action, "auth.login");
        assert_eq!(entry.resource, "session");
        assert_eq!(entry.outcome, "failed");
        assert_eq!(entry.detail, "邮箱或密码不正确");
    }
    let actors: Vec<&str> = audits.iter().map(|e| e.actor.as_str()).collect();
    assert!(
        actors.contains(&"alice@example.com"),
        "失败审计应记录归一后的邮箱：{actors:?}"
    );
    assert!(
        actors.contains(&"ghost@example.com"),
        "未知邮箱也应留痕：{actors:?}"
    );
    assert!(
        actors.contains(&"anonymous"),
        "空邮箱应记 anonymous：{actors:?}"
    );

    // 其他 action 查不到登录失败记录
    assert!(store.list_audit(0, Some("auth.logout")).unwrap().is_empty());

    // 失败后正确凭据仍可登录
    let login = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .expect("正确凭据应可登录");
    assert_eq!(login.user.actor, "alice");
    let (resolved, _) = store.resolve_session(&login.token).expect("解析会话失败");
    assert_eq!(resolved.id, login.session.id);
    let after = store.list_audit(0, Some("auth.login")).unwrap();
    assert_eq!(after.len(), 4);
    assert_eq!(after.iter().filter(|e| e.outcome == "ok").count(), 1);
    assert_eq!(after.iter().filter(|e| e.outcome == "failed").count(), 3);
}

// ---------- 4. 会话过期 ----------

#[test]
fn sessions_expire_immediately_with_zero_ttl_and_use_default_ttl() {
    let mut store = mem();
    seed_user(&mut store, "alice@example.com", "alice", "secret-pass-1");

    // ttl = 0：立即过期（expires_at == created_at）
    let immediate = store
        .login("alice@example.com", "secret-pass-1", 0)
        .expect("登录失败");
    assert_eq!(immediate.session.expires_at, immediate.session.created_at);
    let err = assert_err(
        store.resolve_session(&immediate.token),
        401,
        "SESSION_EXPIRED",
    );
    assert_eq!(err.message, "会话已过期，请重新登录");

    // ttl < 0：回退默认 12 小时
    assert_eq!(DEFAULT_SESSION_TTL_SECONDS, 43_200);
    let fallback = store
        .login("alice@example.com", "secret-pass-1", -1)
        .expect("登录失败");
    assert!(fallback.session.expires_at > fallback.session.created_at);
    assert_eq!(session_ttl(&fallback.session), DEFAULT_SESSION_TTL_SECONDS);
    let (resolved, _) = store
        .resolve_session(&fallback.token)
        .expect("默认有效期会话应可解析");
    assert_eq!(resolved.id, fallback.session.id);

    let fallback_neg = store
        .login("alice@example.com", "secret-pass-1", -3600)
        .expect("登录失败");
    assert_eq!(
        session_ttl(&fallback_neg.session),
        DEFAULT_SESSION_TTL_SECONDS,
        "任意负 ttl 都应回退默认值"
    );

    // 正数 ttl 精确生效
    let short = store
        .login("alice@example.com", "secret-pass-1", 90)
        .expect("登录失败");
    assert_eq!(session_ttl(&short.session), 90);
    assert!(store.resolve_session(&short.token).is_ok());

    // 立即过期会话不会被 logout 误判为有效，但仍可被撤销
    let revoked = store
        .logout(&immediate.token)
        .expect("登出失败")
        .expect("未撤销的过期会话仍可撤销");
    assert_eq!(revoked.id, immediate.session.id);
    assert!(revoked.revoked_at.is_some());
    // 已撤销且过期的会话优先报 SESSION_REVOKED
    assert_err(
        store.resolve_session(&immediate.token),
        401,
        "SESSION_REVOKED",
    );
}

// ---------- 5. 登出 ----------

#[test]
fn logout_revokes_session_and_is_idempotent() {
    let mut store = mem();
    let user = seed_user(&mut store, "alice@example.com", "alice", "secret-pass-1");
    let login = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .expect("登录失败");

    // 空令牌与未知令牌幂等返回 None（不写审计）
    assert_eq!(store.logout("").expect("空令牌登出失败"), None);
    assert_eq!(store.logout("   ").expect("空白令牌登出失败"), None);
    assert_eq!(
        store.logout("not-a-real-token").expect("未知令牌登出失败"),
        None
    );
    assert!(store.list_audit(0, Some("auth.logout")).unwrap().is_empty());

    // 首次登出：撤销并返回会话
    let revoked = store
        .logout(&login.token)
        .expect("登出失败")
        .expect("应返回被撤销会话");
    assert_eq!(revoked.id, login.session.id);
    assert_eq!(revoked.user_id, user.id);
    assert_eq!(revoked.actor, user.actor);
    assert_eq!(revoked.created_at, login.session.created_at);
    assert_eq!(revoked.expires_at, login.session.expires_at);
    let revoked_at = revoked.revoked_at.clone().expect("revoked_at 应已写入");
    assert!(is_iso(&revoked_at), "revoked_at 应为 ISO：{revoked_at}");

    // 撤销后解析 → SESSION_REVOKED
    let err = assert_err(store.resolve_session(&login.token), 401, "SESSION_REVOKED");
    assert_eq!(err.message, "会话已退出或撤销");

    // 再次登出 → None（幂等），不再追加审计
    assert_eq!(store.logout(&login.token).expect("重复登出失败"), None);
    let padded = format!("  {}  ", login.token);
    assert_err(store.resolve_session(&padded), 401, "SESSION_REVOKED");

    let audits = store
        .list_audit(0, Some("auth.logout"))
        .expect("查询审计失败");
    assert_eq!(audits.len(), 1, "登出审计应只记一次");
    let entry = &audits[0];
    assert!(entry.id.starts_with("aud_"));
    assert_eq!(entry.actor, "alice");
    assert_eq!(entry.action, "auth.logout");
    assert_eq!(entry.resource, format!("session:{}", login.session.id));
    assert_eq!(entry.outcome, "ok");
    assert_eq!(entry.detail, "");

    // 重新登录得到全新会话；旧令牌仍保持撤销
    let fresh = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .expect("重新登录失败");
    assert_ne!(fresh.session.id, login.session.id);
    assert_eq!(
        store.resolve_session(&fresh.token).unwrap().0.id,
        fresh.session.id
    );
    assert_err(store.resolve_session(&login.token), 401, "SESSION_REVOKED");
}

// ---------- 6. 会话隔离 ----------

#[test]
fn sessions_are_isolated_per_user() {
    let mut store = mem();
    let alice = seed_user(&mut store, "alice@example.com", "alice", "secret-pass-1");
    let bob = seed_user(&mut store, "bob@example.com", "bob", "secret-pass-bob");

    let alice_login = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .unwrap();
    let bob_login = store
        .login("bob@example.com", "secret-pass-bob", 3600)
        .unwrap();
    assert_ne!(alice_login.token, bob_login.token);
    assert_ne!(alice_login.session.id, bob_login.session.id);

    let (alice_session, alice_user) = store.resolve_session(&alice_login.token).unwrap();
    assert_eq!(alice_session, alice_login.session);
    assert_eq!(alice_user, alice);
    assert_eq!(alice_session.actor, "alice");

    let (bob_session, bob_user) = store.resolve_session(&bob_login.token).unwrap();
    assert_eq!(bob_session, bob_login.session);
    assert_eq!(bob_user, bob);
    assert_eq!(bob_session.actor, "bob");

    // 密码不能跨账号复用
    assert_err(
        store.login("bob@example.com", "secret-pass-1", 3600),
        401,
        "INVALID_CREDENTIALS",
    );
    assert_err(
        store.login("alice@example.com", "secret-pass-bob", 3600),
        401,
        "INVALID_CREDENTIALS",
    );

    // 撤销 alice 不影响 bob
    assert!(store.logout(&alice_login.token).unwrap().is_some());
    assert_err(
        store.resolve_session(&alice_login.token),
        401,
        "SESSION_REVOKED",
    );
    let (still_bob, _) = store
        .resolve_session(&bob_login.token)
        .expect("bob 会话不应受影响");
    assert_eq!(still_bob.id, bob_login.session.id);

    // alice 重新登录不影响 bob，双方各自解析到自己的 actor
    let alice_again = store
        .login("alice@example.com", "secret-pass-1", 3600)
        .unwrap();
    assert_eq!(
        store.resolve_session(&alice_again.token).unwrap().0.actor,
        "alice"
    );
    assert_eq!(
        store.resolve_session(&bob_login.token).unwrap().0.actor,
        "bob"
    );

    // 篡改令牌 / 空令牌 / 未知令牌 → INVALID_SESSION
    let mut forged = alice_again.token.clone();
    let last = forged.pop().expect("令牌非空");
    forged.push(if last == '0' { '1' } else { '0' });
    assert_ne!(forged, alice_again.token);
    assert_err(store.resolve_session(&forged), 401, "INVALID_SESSION");
    assert_err(store.resolve_session("   "), 401, "INVALID_SESSION");
    assert_err(store.resolve_session(""), 401, "INVALID_SESSION");
    let err = assert_err(store.resolve_session("unknown"), 401, "INVALID_SESSION");
    assert_eq!(err.message, "缺少或无效的会话令牌");
}

// ---------- 7. 审计 ----------

#[test]
fn audit_recording_and_listing() {
    let store = mem();

    let first = store
        .record_audit("  ", " org.create ", " org:alpha ", " ok ", "  原样保留  ")
        .expect("写审计失败");
    assert!(
        first.id.starts_with("aud_"),
        "审计 id 前缀不符：{}",
        first.id
    );
    assert!(is_iso(&first.at), "审计时间应为 ISO：{}", first.at);
    assert_eq!(first.actor, "anonymous", "空白 actor 应记 anonymous");
    assert_eq!(first.action, "org.create");
    assert_eq!(first.resource, "org:alpha");
    assert_eq!(first.outcome, "ok");
    assert_eq!(first.detail, "  原样保留  ", "detail 应原样保留");

    let second = store
        .record_audit(" alice ", " org.update ", " org:alpha ", " ok ", "name")
        .expect("写审计失败");
    assert_eq!(second.actor, "alice");
    assert_eq!(second.action, "org.update");
    assert_eq!(second.resource, "org:alpha");
    assert_eq!(second.outcome, "ok");
    assert_eq!(second.detail, "name");

    let third = store
        .record_audit(
            "bob",
            "role.create",
            "role:editor",
            "denied",
            "no permission",
        )
        .expect("写审计失败");
    assert_eq!(third.action, "role.create");

    // 全部记录：ORDER BY at DESC, id DESC
    let all = store.list_audit(0, None).expect("查询审计失败");
    assert_eq!(all.len(), 3);
    let mut expected = vec![first.clone(), second.clone(), third.clone()];
    expected.sort_by(|a, b| (&b.at, &b.id).cmp(&(&a.at, &a.id)));
    assert_eq!(all, expected);
    for window in all.windows(2) {
        let (newer, older) = (&window[0], &window[1]);
        assert!(
            (&newer.at, &newer.id) >= (&older.at, &older.id),
            "排序应为 at DESC, id DESC：{newer:?} 应在 {older:?} 之前"
        );
    }

    // action 精确过滤（大小写敏感、不做前缀匹配）
    assert_eq!(
        store.list_audit(0, Some("org.create")).unwrap(),
        vec![first.clone()]
    );
    assert_eq!(
        store.list_audit(0, Some("org.update")).unwrap(),
        vec![second.clone()]
    );
    assert!(store.list_audit(0, Some("org")).unwrap().is_empty());
    assert!(store.list_audit(0, Some("ORG.CREATE")).unwrap().is_empty());
    assert!(store.list_audit(0, Some("role.delete")).unwrap().is_empty());

    // limit：0 按默认返回全部；具体值截断到最新 N 条
    assert_eq!(store.list_audit(0, None).unwrap(), all);
    assert_eq!(store.list_audit(2, None).unwrap(), all[..2].to_vec());
    assert_eq!(store.list_audit(1, None).unwrap(), vec![all[0].clone()]);
    assert_eq!(
        store.list_audit(1, Some("org.update")).unwrap(),
        vec![second.clone()]
    );
    // 大 limit 被 clamp，不 panic、不报错
    assert_eq!(store.list_audit(u32::MAX, None).unwrap(), all);
    assert_eq!(store.list_audit(500, None).unwrap(), all);
}

#[test]
fn public_types_serde_contract() {
    // NewUser：name 可省略（默认空串），Default 可用
    let parsed: NewUser = serde_json::from_str(
        r#"{"email":"alice@example.com","actor":"alice","password":"secret-pass-1"}"#,
    )
    .expect("NewUser 反序列化失败");
    assert_eq!(parsed.email, "alice@example.com");
    assert_eq!(parsed.name, "");
    assert_eq!(parsed.actor, "alice");
    assert_eq!(parsed.password, "secret-pass-1");

    let default = NewUser::default();
    assert_eq!(default.email, "");
    assert_eq!(default.name, "");
    assert_eq!(default.actor, "");
    assert_eq!(default.password, "");

    // Session：revoked_at 省略时反序列化为 None，序列化 None 时省略该字段
    let active: Session = serde_json::from_str(
        r#"{"id":"ses_1","user_id":"usr_1","actor":"alice","created_at":"2026-01-01T00:00:00Z","expires_at":"2026-01-01T12:00:00Z"}"#,
    )
    .expect("Session 反序列化失败");
    assert_eq!(active.revoked_at, None);
    let value = serde_json::to_value(&active).expect("Session 序列化失败");
    assert!(
        value.get("revoked_at").is_none(),
        "None 时不应输出 revoked_at"
    );

    let revoked: Session = serde_json::from_str(
        r#"{"id":"ses_1","user_id":"usr_1","actor":"alice","created_at":"2026-01-01T00:00:00Z","expires_at":"2026-01-01T12:00:00Z","revoked_at":"2026-01-01T01:00:00Z"}"#,
    )
    .expect("Session 反序列化失败");
    assert_eq!(revoked.revoked_at.as_deref(), Some("2026-01-01T01:00:00Z"));
    let value = serde_json::to_value(&revoked).expect("Session 序列化失败");
    assert_eq!(
        value.get("revoked_at").and_then(|v| v.as_str()),
        Some("2026-01-01T01:00:00Z")
    );

    // AuditEntry：detail 可省略（默认空串）
    let entry: AuditEntry = serde_json::from_str(
        r#"{"id":"aud_1","at":"2026-01-01T00:00:00Z","actor":"alice","action":"auth.login","resource":"session","outcome":"ok"}"#,
    )
    .expect("AuditEntry 反序列化失败");
    assert_eq!(entry.detail, "");
    let value = serde_json::to_value(&entry).expect("AuditEntry 序列化失败");
    assert_eq!(
        value.get("detail").and_then(|v| v.as_str()),
        Some(""),
        "detail 为空串时仍应输出"
    );

    // LoginResult / User：往返一致，且不包含密码材料
    let user = User {
        id: "usr_1".into(),
        email: "alice@example.com".into(),
        name: "Alice".into(),
        actor: "alice".into(),
        is_admin: false,
        disabled: false,
        must_change_password: false,
        password_changed_at: "2026-01-01T00:00:00Z".into(),
        password_expires_at: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        updated_at: "2026-01-01T00:00:00Z".into(),
    };
    let login = LoginResult {
        token: "t".repeat(64),
        refresh_token: None,
        session: active.clone(),
        user: user.clone(),
    };
    let text = serde_json::to_string(&login).expect("LoginResult 序列化失败");
    assert!(
        !text.contains("password_hash") && !text.contains("\"password\""),
        "登录响应不应包含密码材料：{text}"
    );
    let back: LoginResult = serde_json::from_str(&text).expect("LoginResult 反序列化失败");
    assert_eq!(back, login);

    let user_text = serde_json::to_string(&user).expect("User 序列化失败");
    assert!(
        !user_text.contains("password_hash") && !user_text.contains("\"password\""),
        "用户响应不应包含密码材料：{user_text}"
    );
    let user_back: User = serde_json::from_str(&user_text).expect("User 反序列化失败");
    assert_eq!(user_back, user);
}

// ---------- 8. 持久化 ----------

#[test]
fn users_sessions_and_audit_persist_across_reopen() {
    let path = temp_db_path("session");
    let path_str = path.to_str().expect("临时路径应为 UTF-8").to_string();

    let (user, active_token, active_session, revoked_token) = {
        let mut store = AuthStore::open(&path_str).expect("打开文件库");
        let user = seed_user(&mut store, "Alice@Example.com", "alice", "secret-pass-1");
        let active = store
            .login("alice@example.com", "secret-pass-1", 3600)
            .expect("登录失败");
        let to_revoke = store
            .login("alice@example.com", "secret-pass-1", 3600)
            .expect("登录失败");
        let revoked = store
            .logout(&to_revoke.token)
            .expect("登出失败")
            .expect("应返回被撤销会话");
        assert!(revoked.revoked_at.is_some());
        store
            .record_audit("alice", "org.create", "org:persist", "ok", "持久化审计")
            .expect("写审计失败");
        (user, active.token, active.session, to_revoke.token)
    };

    // 原始库中不应出现明文密码/明文令牌
    {
        let conn = rusqlite::Connection::open(&path).expect("直连库失败");
        let password_hash: String = conn
            .query_row(
                "SELECT password_hash FROM users WHERE id = ?1",
                [user.id.as_str()],
                |row| row.get(0),
            )
            .expect("查询 password_hash 失败");
        assert!(
            password_hash.starts_with("pbkdf2-sha256$10000$"),
            "密码哈希格式不符：{password_hash}"
        );
        assert!(
            !password_hash.contains("secret-pass-1"),
            "库中不应出现明文密码"
        );
        assert_eq!(password_hash.split('$').count(), 4);

        let token_hash: String = conn
            .query_row(
                "SELECT token_hash FROM sessions WHERE id = ?1",
                [active_session.id.as_str()],
                |row| row.get(0),
            )
            .expect("查询 token_hash 失败");
        assert_eq!(token_hash.len(), 64);
        assert!(is_lower_hex(&token_hash));
        assert_ne!(token_hash, active_token, "库中不应存明文令牌");

        let sessions: i64 = conn
            .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
            .expect("统计 sessions 失败");
        assert_eq!(sessions, 2, "两次登录应各有一条会话");
        let audits: i64 = conn
            .query_row("SELECT COUNT(*) FROM auth_audit", [], |row| row.get(0))
            .expect("统计 auth_audit 失败");
        assert_eq!(audits, 4, "2 次登录成功 + 1 次登出 + 1 次手工审计");
    }

    {
        let mut store = AuthStore::open(&path_str).expect("重新打开文件库");
        // 用户仍在
        let fetched = store.get_user(&user.id).expect("重开后读取用户失败");
        assert_eq!(fetched, user);
        assert_eq!(
            store.list_users().expect("list_users 失败"),
            vec![user.clone()]
        );

        // 活跃会话仍可解析
        let (session, resolved) = store
            .resolve_session(&active_token)
            .expect("重开后解析会话失败");
        assert_eq!(session, active_session);
        assert_eq!(resolved, user);

        // 已登出会话重开后仍为 SESSION_REVOKED
        assert_err(
            store.resolve_session(&revoked_token),
            401,
            "SESSION_REVOKED",
        );

        // 审计仍在
        let audits = store
            .list_audit(0, Some("org.create"))
            .expect("重开后查询审计失败");
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].actor, "alice");
        assert_eq!(audits[0].resource, "org:persist");
        assert_eq!(audits[0].outcome, "ok");
        assert_eq!(audits[0].detail, "持久化审计");
        let logins = store.list_audit(0, Some("auth.login")).unwrap();
        assert_eq!(logins.len(), 2);
        assert!(
            logins
                .iter()
                .all(|e| e.outcome == "ok" && e.detail == "email=alice@example.com")
        );
        assert_eq!(store.list_audit(0, Some("auth.logout")).unwrap().len(), 1);

        // 重开后仍能校验密码、登录与登出
        let fresh = store
            .login("ALICE@example.com", "secret-pass-1", -1)
            .expect("重开后登录失败");
        assert_eq!(fresh.user, user);
        assert_eq!(session_ttl(&fresh.session), DEFAULT_SESSION_TTL_SECONDS);
        let (fresh_session, _) = store
            .resolve_session(&fresh.token)
            .expect("重开后解析新会话失败");
        assert_eq!(fresh_session.id, fresh.session.id);
        assert!(store.logout(&fresh.token).unwrap().is_some());
        assert_err(store.resolve_session(&fresh.token), 401, "SESSION_REVOKED");
    }

    std::fs::remove_file(&path).expect("清理临时库失败");
}
