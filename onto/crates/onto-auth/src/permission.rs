//! 权限模式与标识符校验（由存储层与外部调用共用）。
//!
//! 权限格式：`domain:action[:resource]`，2~3 段，段之间用 `:`；
//! 每段要么是通配符 `*`，要么是非空的小写字母/数字/`_`/`-` 串。
//! 授权模式匹配要求「模式段数不多于目标权限段数，且逐段相等或模式段为 `*`」；
//! 目标权限比模式更具体（段数更多）时，只有以 `*` 结尾的模式才能覆盖。

/// 合法权限的段数范围：`domain:action[:resource]`。
const MIN_SEGMENTS: usize = 2;
const MAX_SEGMENTS: usize = 3;

/// actor 最大字符数（按 Unicode 字符计）。
const MAX_ACTOR_CHARS: usize = 128;

/// 单段是否合法：`*`，或非空且只含小写字母、数字、`_`、`-`。
fn valid_permission_segment(segment: &str) -> bool {
    segment == "*"
        || (!segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
}

/// 校验权限模式（允许 `*` 段）。返回可读错误信息。
pub fn validate_permission(permission: &str) -> Result<(), String> {
    let segments: Vec<&str> = permission.split(':').collect();
    if !(MIN_SEGMENTS..=MAX_SEGMENTS).contains(&segments.len()) {
        return Err(format!(
            "权限格式应为 domain:action[:resource]：{permission}"
        ));
    }
    for segment in segments {
        if !valid_permission_segment(segment) {
            return Err(format!("权限段只能是小写字母、数字、_、- 或 *：{segment}"));
        }
    }
    Ok(())
}

/// 授权模式 `pattern` 是否覆盖具体权限 `required`。
/// 调用前应各自通过校验；匹配按段进行，模式段数不得多于目标段数。
/// 段数非法、含空段或非法字符的输入返回 `false`。
pub fn matches(pattern: &str, required: &str) -> bool {
    let pattern_segments: Vec<&str> = pattern.split(':').collect();
    let required_segments: Vec<&str> = required.split(':').collect();
    if !(MIN_SEGMENTS..=MAX_SEGMENTS).contains(&pattern_segments.len())
        || !(MIN_SEGMENTS..=MAX_SEGMENTS).contains(&required_segments.len())
        || pattern_segments.len() > required_segments.len()
    {
        return false;
    }
    if pattern_segments
        .iter()
        .any(|segment| !valid_permission_segment(segment))
        || required_segments
            .iter()
            .any(|segment| !valid_permission_segment(segment))
    {
        return false;
    }
    let prefix_matches = pattern_segments
        .iter()
        .zip(required_segments.iter())
        .all(|(p, r)| *p == "*" || p == r);
    if !prefix_matches {
        return false;
    }
    // 目标权限更具体（段数更多）时，仅以 `*` 结尾的模式可覆盖其余段：
    // `shift:*` 覆盖 `shift:read:assembly`，`shift:read` 不覆盖它。
    if pattern_segments.len() < required_segments.len() {
        return pattern_segments.last() == Some(&"*");
    }
    true
}

/// 校验 actor：1~128 个字符，仅 `[A-Za-z0-9_.@-]`。
pub fn validate_actor(actor: &str) -> Result<(), String> {
    if actor.is_empty() {
        return Err("actor 不能为空".to_string());
    }
    if actor.chars().count() > MAX_ACTOR_CHARS {
        return Err(format!("actor 最长 {MAX_ACTOR_CHARS} 个字符"));
    }
    if !actor
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@' | '-'))
    {
        return Err("actor 只能包含字母、数字、_、.、@、-".to_string());
    }
    Ok(())
}
