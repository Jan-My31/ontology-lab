//! OIDC/SSO：HS256 签名 JWT（ID Token）校验。
//!
//! 本地实现 OIDC 风格的 ID Token 验证：`header.payload.signature`，
//! 头部 `{"alg":"HS256","typ":"JWT"}`，签名 `HMAC-SHA256(secret, "header.payload")`，
//! 校验 `exp`（必须未过期）、`iss` 与 `aud`（配置了才校验）。生产接真实 OIDC 提供方时
//! 把签名校验替换为 RS256/JWKS 即可，其余身份绑定逻辑不变。

use crate::AuthError;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// OIDC/SSO 配置（来自环境变量，由服务入口装配）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OidcConfig {
    /// 期望的签发者 `iss`；空表示不校验。
    #[serde(default)]
    pub issuer: String,
    /// 期望的受众 `aud`；空表示不校验。
    #[serde(default)]
    pub audience: String,
    /// HS256 共享密钥；非空即启用 SSO 登录。
    #[serde(default)]
    pub secret: String,
    /// 首次 SSO 登录时按邮箱自动建号（否则要求本地已有同邮箱用户）。
    #[serde(default)]
    pub auto_provision: bool,
}

impl OidcConfig {
    pub fn enabled(&self) -> bool {
        !self.secret.is_empty()
    }

    pub fn from_env() -> Self {
        let on = |name: &str| {
            std::env::var(name)
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false)
        };
        Self {
            issuer: std::env::var("ONTO_OIDC_ISSUER").unwrap_or_default(),
            audience: std::env::var("ONTO_OIDC_AUDIENCE").unwrap_or_default(),
            secret: std::env::var("ONTO_OIDC_HS256_SECRET").unwrap_or_default(),
            auto_provision: on("ONTO_OIDC_AUTO_PROVISION"),
        }
    }
}

/// 已校验的 ID Token 声明。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SsoClaims {
    pub sub: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub preferred_username: String,
    #[serde(default)]
    pub iss: String,
    #[serde(default)]
    pub aud: Vec<String>,
    #[serde(default)]
    pub exp: i64,
    #[serde(default)]
    pub iat: i64,
}

#[derive(Debug, Deserialize)]
struct RawClaims {
    sub: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    preferred_username: String,
    #[serde(default)]
    iss: String,
    #[serde(default)]
    aud: serde_json::Value,
    #[serde(default)]
    exp: i64,
    #[serde(default)]
    iat: i64,
}

fn invalid_token(message: &str) -> AuthError {
    AuthError::new(401, "INVALID_SSO_TOKEN", message)
}

fn base64url_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        }
    }
    out
}

fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for c in text.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '-' => 62,
            '_' => 63,
            '=' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Option<[u8; 32]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(data);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag);
    Some(out)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 签发 HS256 JWT（供测试/本地模拟 IdP 使用）；`claims` 为 JSON 对象。
pub fn sign_jwt_hs256(claims: &serde_json::Value, secret: &str) -> Result<String, AuthError> {
    if secret.is_empty() {
        return Err(AuthError::new(
            400,
            "OIDC_NOT_CONFIGURED",
            "未配置 OIDC 密钥",
        ));
    }
    let header = serde_json::json!({"alg":"HS256","typ":"JWT"});
    let h = base64url_encode(
        serde_json::to_string(&header)
            .unwrap_or_default()
            .as_bytes(),
    );
    let p = base64url_encode(serde_json::to_string(claims).unwrap_or_default().as_bytes());
    let signing_input = format!("{h}.{p}");
    let sig = hmac_sha256(secret.as_bytes(), signing_input.as_bytes())
        .ok_or_else(|| AuthError::new(500, "AUTH_HASH_ERROR", "JWT 签名失败"))?;
    Ok(format!("{signing_input}.{}", base64url_encode(&sig)))
}

/// 校验 HS256 ID Token 并返回声明；失败返回 401 `INVALID_SSO_TOKEN` / `SSO_TOKEN_EXPIRED`。
pub fn verify_jwt_hs256(token: &str, config: &OidcConfig) -> Result<SsoClaims, AuthError> {
    if !config.enabled() {
        return Err(AuthError::new(
            400,
            "OIDC_NOT_CONFIGURED",
            "未启用 OIDC/SSO：未配置 ONTO_OIDC_HS256_SECRET",
        ));
    }
    let parts: Vec<&str> = token.trim().split('.').collect();
    if parts.len() != 3 {
        return Err(invalid_token("ID Token 格式应为 header.payload.signature"));
    }
    let header_bytes = base64url_decode(parts[0])
        .ok_or_else(|| invalid_token("ID Token 头部不是合法 base64url"))?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| invalid_token("ID Token 头部不是合法 JSON"))?;
    if header.get("alg").and_then(|v| v.as_str()) != Some("HS256") {
        return Err(invalid_token("仅支持 alg=HS256 的 ID Token"));
    }
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let expected = hmac_sha256(config.secret.as_bytes(), signing_input.as_bytes())
        .ok_or_else(|| invalid_token("签名计算失败"))?;
    let actual = base64url_decode(parts[2])
        .ok_or_else(|| invalid_token("ID Token 签名不是合法 base64url"))?;
    if !constant_time_eq(&expected, &actual) {
        return Err(invalid_token("ID Token 签名校验失败"));
    }
    let payload_bytes = base64url_decode(parts[1])
        .ok_or_else(|| invalid_token("ID Token 载荷不是合法 base64url"))?;
    let raw: RawClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| invalid_token("ID Token 载荷缺少必要字段"))?;
    let now = unix_now();
    if raw.exp <= 0 || raw.exp <= now {
        return Err(AuthError::new(401, "SSO_TOKEN_EXPIRED", "ID Token 已过期"));
    }
    if !config.issuer.is_empty() && raw.iss != config.issuer {
        return Err(invalid_token("ID Token 签发者 iss 不匹配"));
    }
    let aud = match raw.aud {
        serde_json::Value::String(s) => vec![s],
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    };
    if !config.audience.is_empty() && !aud.contains(&config.audience) {
        return Err(invalid_token("ID Token 受众 aud 不匹配"));
    }
    if raw.sub.trim().is_empty() {
        return Err(invalid_token("ID Token 缺少 sub"));
    }
    let email = raw.email.trim().to_lowercase();
    if email.is_empty() {
        return Err(invalid_token("ID Token 缺少 email，无法绑定账号"));
    }
    Ok(SsoClaims {
        sub: raw.sub,
        email,
        name: raw.name,
        preferred_username: raw.preferred_username,
        iss: raw.iss,
        aud,
        exp: raw.exp,
        iat: raw.iat,
    })
}

/// 供测试/内部使用：恒等 SHA-256 hex。
pub(crate) fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_sign_and_verify() {
        let config = OidcConfig {
            issuer: "https://idp.example".into(),
            audience: "onto".into(),
            secret: "s3cret".into(),
            auto_provision: true,
        };
        let token = sign_jwt_hs256(
            &serde_json::json!({
                "sub": "u-1", "email": "Alice@Example.com", "name": "Alice",
                "iss": "https://idp.example", "aud": "onto", "exp": unix_now() + 600
            }),
            &config.secret,
        )
        .expect("签发失败");
        let claims = verify_jwt_hs256(&token, &config).expect("校验失败");
        assert_eq!(claims.sub, "u-1");
        assert_eq!(claims.email, "alice@example.com");
        assert_eq!(claims.aud, vec!["onto".to_string()]);

        let mut bad = config.clone();
        bad.secret = "other".into();
        assert_eq!(
            verify_jwt_hs256(&token, &bad).unwrap_err().code,
            "INVALID_SSO_TOKEN"
        );
        let expired = sign_jwt_hs256(
            &serde_json::json!({"sub":"u","email":"a@b.c","exp": unix_now() - 1}),
            &config.secret,
        )
        .unwrap();
        assert_eq!(
            verify_jwt_hs256(&expired, &config).unwrap_err().code,
            "SSO_TOKEN_EXPIRED"
        );
    }
}
