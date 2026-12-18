//! 会话鉴权辅助：从请求头读取令牌、解析会话、推导操作者与审计身份。
//!
//! 所有函数都不嵌套加锁：需要锁时只短暂锁 `state.auth`，在函数返回前释放，
//! 调用方随后再按「先执行器后存储」顺序获取业务锁。

use crate::{ApiError, ApiState, lock};
use axum::http::{HeaderMap, StatusCode, header};
use onto_auth::{AuthStore, Session, User};
use onto_store::Backend;

/// 从请求头取会话令牌：优先 `Authorization: Bearer <token>`（前缀大小写不敏感），
/// 否则查 `Cookie` 里的 `onto_session`（可能分散在多个 Cookie 头）。
pub(crate) fn token_from_headers(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get(header::AUTHORIZATION)
        && let Ok(text) = value.to_str()
    {
        let text = text.trim();
        if text.len() >= 7 && text[..7].eq_ignore_ascii_case("bearer ") {
            let token = text[7..].trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }
    for value in headers.get_all(header::COOKIE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for part in text.split(';') {
            let Some((name, val)) = part.split_once('=') else {
                continue;
            };
            if name.trim() == "onto_session" {
                let token = val.trim();
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

/// 请求头里是否有 `Authorization: Bearer <token>`（有则说明是按请求头显式鉴权，不受 CSRF 影响）。
pub(crate) fn has_bearer_token(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|text| {
            let text = text.trim();
            text.len() >= 7
                && text[..7].eq_ignore_ascii_case("bearer ")
                && !text[7..].trim().is_empty()
        })
        .unwrap_or(false)
}

/// 请求头里是否带 `onto_session` Cookie（浏览器环境下的环境凭据，状态变更需防 CSRF）。
pub(crate) fn has_session_cookie(headers: &HeaderMap) -> bool {
    for value in headers.get_all(header::COOKIE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for part in text.split(';') {
            let Some((name, val)) = part.split_once('=') else {
                continue;
            };
            if name.trim() == "onto_session" && !val.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

/// 强制改密拦截：管理员重置口令或口令过期后，`must_change_password=true` 的用户
/// 只能访问 `/api/auth/me`、`/api/auth/me/password`、`/api/auth/logout` 等自助接口，
/// 其它业务与管理接口返回 403 `PASSWORD_CHANGE_REQUIRED`。
pub(crate) fn ensure_password_current(user: &User) -> Result<(), ApiError> {
    if user.must_change_password {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "PASSWORD_CHANGE_REQUIRED",
            "当前账号要求先修改口令，请调用 POST /api/auth/me/password 后再继续操作",
        ));
    }
    Ok(())
}

/// 解析请求头里的会话：缺令牌 → 401 `AUTH_REQUIRED`；令牌无效/撤销/过期保留认证层错误码。
pub(crate) fn resolve_from_headers(
    auth: &AuthStore,
    headers: &HeaderMap,
) -> Result<(Session, User), ApiError> {
    let Some(token) = token_from_headers(headers) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "AUTH_REQUIRED",
            "需要登录：缺少会话令牌（Authorization: Bearer 或 onto_session Cookie）",
        ));
    };
    auth.resolve_session(&token).map_err(ApiError::from_auth)
}

/// 解析请求头里的会话并要求平台管理员：缺令牌/会话无效沿用认证层错误；
/// 已登录但不是管理员 → 403 `ADMIN_REQUIRED`。
pub(crate) fn require_admin_from_headers(
    auth: &AuthStore,
    headers: &HeaderMap,
) -> Result<(Session, User), ApiError> {
    let (session, user) = resolve_from_headers(auth, headers)?;
    ensure_password_current(&user)?;
    if !user.is_admin {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ADMIN_REQUIRED",
            "需要平台管理员权限",
        ));
    }
    Ok((session, user))
}

/// 未开启强制鉴权时直接放行；开启时要求有效会话且口令处于可用状态（非强制改密）。
pub(crate) fn require_session_if_enforced<B: Backend + Send>(
    state: &ApiState<B>,
    headers: &HeaderMap,
) -> Result<Option<(Session, User)>, ApiError> {
    if !state.options.require_auth {
        return Ok(None);
    }
    let auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, headers)?;
    ensure_password_current(&user)?;
    Ok(Some((session, user)))
}

/// 推导请求体身份字段（actor / approver）的最终取值。
///
/// 未开启强制鉴权：沿用请求体（去首尾空白），保持旧行为；
/// 开启强制鉴权：必须带有效会话，请求体非空且与登录身份不一致时返回 403 `ACTOR_MISMATCH`，
/// 留空或一致时以会话身份为准，避免冒名。
pub(crate) fn require_actor<B: Backend + Send>(
    state: &ApiState<B>,
    headers: &HeaderMap,
    claimed: &str,
) -> Result<String, ApiError> {
    if !state.options.require_auth {
        return Ok(claimed.trim().to_string());
    }
    let auth = lock(&state.auth)?;
    let (session, user) = resolve_from_headers(&auth, headers)?;
    ensure_password_current(&user)?;
    let claimed = claimed.trim();
    if !claimed.is_empty() && claimed != session.actor {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ACTOR_MISMATCH",
            format!(
                "请求体 actor/approver 为 {claimed}，与登录身份 {} 不一致，不能冒名操作",
                session.actor
            ),
        ));
    }
    Ok(session.actor)
}

/// 审计用操作者：令牌有效取用户 `actor`，否则记 `anonymous`。
pub(crate) fn audit_actor(auth: &AuthStore, headers: &HeaderMap) -> String {
    let Some(token) = token_from_headers(headers) else {
        return "anonymous".to_string();
    };
    match auth.resolve_session(&token) {
        Ok((_session, user)) => user.actor,
        Err(_) => "anonymous".to_string(),
    }
}
