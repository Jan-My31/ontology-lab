//! 密码哈希与会话令牌：PBKDF2-HMAC-SHA256 加盐哈希、随机令牌与 SHA-256 令牌摘要。
//!
//! 编码格式：`pbkdf2-sha256$<迭代次数>$<盐 hex>$<摘要 hex>`（盐 16 字节、摘要 32 字节、迭代 10_000 次）。
//! 密码验证按固定时间比较摘要，格式非法一律返回 `false`，不 panic。

use crate::AuthError;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

/// 口令哈希的格式标识。
const HASH_SCHEME: &str = "pbkdf2-sha256";
/// PBKDF2 迭代次数（写入编码串，验证时以编码串为准）。
const PBKDF2_ITERATIONS: u32 = 10_000;
/// 随机盐字节数。
const SALT_BYTES: usize = 16;
/// 会话令牌随机字节数（hex 编码后 64 个字符）。
const TOKEN_BYTES: usize = 32;
/// HMAC-SHA256 输出字节数。
const DIGEST_BYTES: usize = 32;

fn rng_error() -> AuthError {
    AuthError::new(500, "AUTH_RNG_ERROR", "生成随机数失败")
}

/// 填充 `buf` 为密码学安全随机字节；系统随机源失败返回 500 `AUTH_RNG_ERROR`。
fn fill_random(buf: &mut [u8]) -> Result<(), AuthError> {
    getrandom::getrandom(buf).map_err(|_| rng_error())
}

/// 单次 HMAC-SHA256；`None` 仅表示 HMAC 初始化失败（任意长度密钥对本实现不会发生）。
fn hmac_sha256(key: &[u8], data: &[u8]) -> Option<[u8; DIGEST_BYTES]> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(data);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; DIGEST_BYTES];
    out.copy_from_slice(&tag);
    Some(out)
}

/// PBKDF2-HMAC-SHA256，输出单块 32 字节密钥。`iterations` 须 ≥ 1。
fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> Option<[u8; DIGEST_BYTES]> {
    if iterations == 0 {
        return None;
    }
    // U1 = HMAC(P, S || INT(1))
    let mut first_input = Vec::with_capacity(salt.len() + 4);
    first_input.extend_from_slice(salt);
    first_input.extend_from_slice(&1u32.to_be_bytes());
    let mut block = hmac_sha256(password, &first_input)?;
    let mut accumulated = block;
    for _ in 1..iterations {
        block = hmac_sha256(password, &block)?;
        for (acc, byte) in accumulated.iter_mut().zip(block.iter()) {
            *acc ^= *byte;
        }
    }
    Some(accumulated)
}

/// 固定时间字节比较（长度不同直接返回 `false`）。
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

/// 计算密码哈希：随机 16 字节盐 + PBKDF2-HMAC-SHA256（10_000 次迭代）。
pub(crate) fn hash_password(password: &str) -> Result<String, AuthError> {
    let mut salt = [0u8; SALT_BYTES];
    fill_random(&mut salt)?;
    let digest = pbkdf2_sha256(password.as_bytes(), &salt, PBKDF2_ITERATIONS)
        .ok_or_else(|| AuthError::new(500, "AUTH_HASH_ERROR", "密码哈希计算失败"))?;
    Ok(format!(
        "{HASH_SCHEME}${PBKDF2_ITERATIONS}${}${}",
        hex::encode(salt),
        hex::encode(digest)
    ))
}

/// 校验明文密码与编码串是否匹配；任何格式问题都返回 `false`。
pub(crate) fn verify_password(password: &str, encoded: &str) -> bool {
    let mut parts = encoded.split('$');
    let (Some(scheme), Some(iter_text), Some(salt_hex), Some(hash_hex), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    if scheme != HASH_SCHEME {
        return false;
    }
    let Ok(iterations) = iter_text.parse::<u32>() else {
        return false;
    };
    if iterations == 0 {
        return false;
    }
    let (Ok(salt), Ok(expected)) = (hex::decode(salt_hex), hex::decode(hash_hex)) else {
        return false;
    };
    if salt.is_empty() || expected.len() != DIGEST_BYTES {
        return false;
    }
    let Some(actual) = pbkdf2_sha256(password.as_bytes(), &salt, iterations) else {
        return false;
    };
    constant_time_eq(&actual, &expected)
}

/// 生成 32 字节随机令牌，返回 64 位小写 hex。
pub(crate) fn generate_token() -> Result<String, AuthError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    fill_random(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// 令牌摘要：SHA-256 hex（令牌本身高熵，直接哈希后入库）。
pub(crate) fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_lower_hex(text: &str) -> bool {
        text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    }

    #[test]
    fn hash_password_uses_pbkdf2_format_and_random_salt() {
        let first = hash_password("correct horse battery staple").expect("哈希失败");
        let second = hash_password("correct horse battery staple").expect("哈希失败");
        assert_ne!(first, second, "同一密码两次哈希应因随机盐而不同");

        for encoded in [&first, &second] {
            let parts: Vec<&str> = encoded.split('$').collect();
            assert_eq!(parts.len(), 4, "格式段数不符：{encoded}");
            assert_eq!(parts[0], "pbkdf2-sha256");
            assert_eq!(parts[1], "10000");
            assert_eq!(parts[2].len(), 32, "盐应为 16 字节 hex");
            assert_eq!(parts[3].len(), 64, "摘要应为 32 字节 hex");
            assert!(is_lower_hex(parts[2]), "盐应为小写 hex：{}", parts[2]);
            assert!(is_lower_hex(parts[3]), "摘要应为小写 hex：{}", parts[3]);
        }

        let first_parts: Vec<&str> = first.split('$').collect();
        let second_parts: Vec<&str> = second.split('$').collect();
        assert_ne!(first_parts[2], second_parts[2], "两次盐应不同");
        assert_ne!(first_parts[3], second_parts[3], "两次摘要应不同");
    }

    #[test]
    fn pbkdf2_matches_rfc_vectors() {
        // PBKDF2-HMAC-SHA256：P="password"，S="salt"，dkLen=32
        let one = pbkdf2_sha256(b"password", b"salt", 1).expect("计算失败");
        assert_eq!(
            hex::encode(one),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        let two = pbkdf2_sha256(b"password", b"salt", 2).expect("计算失败");
        assert_eq!(
            hex::encode(two),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        let many = pbkdf2_sha256(b"password", b"salt", 4096).expect("计算失败");
        assert_eq!(
            hex::encode(many),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
        assert!(pbkdf2_sha256(b"password", b"salt", 0).is_none());
    }

    #[test]
    fn verify_password_accepts_only_matching_password() {
        let encoded = hash_password("s3cret-pass").expect("哈希失败");
        assert!(verify_password("s3cret-pass", &encoded));
        assert!(!verify_password("s3cret-pas", &encoded));
        assert!(!verify_password("S3cret-pass", &encoded));
        assert!(!verify_password("", &encoded));
        assert!(!verify_password("s3cret-pass ", &encoded));

        let empty = hash_password("").expect("空密码哈希失败");
        assert!(verify_password("", &empty));
        assert!(!verify_password("x", &empty));

        // 含 Unicode 的密码按 UTF-8 字节参与哈希
        let unicode = hash_password("密码-päss-🔐").expect("哈希失败");
        assert!(verify_password("密码-päss-🔐", &unicode));
        assert!(!verify_password("密码-päss", &unicode));
    }

    #[test]
    fn verify_password_rejects_malformed_encodings_without_panicking() {
        let valid = hash_password("password-123").expect("哈希失败");
        let parts: Vec<&str> = valid.split('$').collect();
        let (salt, hash) = (parts[2], parts[3]);
        let cases = [
            String::new(),
            "pbkdf2-sha256".to_string(),
            "pbkdf2-sha256$10000".to_string(),
            "pbkdf2-sha256$10000$abcd".to_string(),
            format!("pbkdf2-sha256$10000${salt}"),  // 缺摘要
            format!("pbkdf2-sha256${salt}${hash}"), // 缺迭代
            format!("pbkdf2-sha256$abc${salt}${hash}"), // 迭代非数字
            format!("pbkdf2-sha256$-1${salt}${hash}"),
            format!("pbkdf2-sha256$0${salt}${hash}"), // 迭代为 0
            format!("pbkdf2-sha256$${salt}${hash}"),
            format!("bcrypt$10000${salt}${hash}"), // 未知算法
            format!("PBKDF2-SHA256$10000${salt}${hash}"),
            format!("pbkdf2-sha256$10000$abc${hash}"), // 盐奇数长度 hex
            format!("pbkdf2-sha256$10000$zz${hash}"),  // 盐非 hex
            format!("pbkdf2-sha256$10000$${hash}"),    // 空盐
            format!("pbkdf2-sha256$10000${salt}$abc"), // 摘要奇数长度 hex
            format!("pbkdf2-sha256$10000${salt}$ {hash}"), // 摘要带空白
            format!("pbkdf2-sha256$10000${salt}$00"),  // 摘要长度不符
            format!("pbkdf2-sha256$10000${salt}${hash}$extra"), // 多余段
            "$$$".to_string(),
        ];
        for case in &cases {
            assert!(
                !verify_password("password-123", case),
                "坏格式应验证失败：{case:?}"
            );
        }
        assert!(!verify_password("", ""));
        assert!(!verify_password("password-123", &valid[..valid.len() - 1]));
        // 有效编码的密码被替换后必须失败
        assert!(!verify_password("password-124", &valid));
    }

    #[test]
    fn tokens_are_lowercase_hex_and_distinct() {
        let first = generate_token().expect("生成令牌失败");
        let second = generate_token().expect("生成令牌失败");
        for token in [&first, &second] {
            assert_eq!(token.len(), 64, "令牌应为 64 位 hex：{token}");
            assert!(is_lower_hex(token), "令牌应为小写 hex：{token}");
        }
        assert_ne!(first, second, "两次生成的令牌不应相同");
    }

    #[test]
    fn token_hash_is_stable_sha256_hex() {
        let token = generate_token().expect("生成令牌失败");
        let first = hash_token(&token);
        let second = hash_token(&token);
        assert_eq!(first, second, "同一令牌的摘要应稳定");
        assert_eq!(first.len(), 64);
        assert!(is_lower_hex(&first));
        assert_ne!(first, token, "摘要不应等于令牌原文");
        assert_ne!(hash_token(&format!("{token}0")), first);
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
