//! The Rust port of `integrations/nebula-sync/graph-lib.mjs`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

#![forbid(unsafe_code)]

use serde_json::Value;

const SENTINEL_DATE: &str = "9999-12-31";
const DEFAULT_SPACE: &str = "ontology_demo";

/* ---------------------------- 值语义：尽量贴近 JS ---------------------------- */

fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn number_to_js_string(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let f = n.as_f64().unwrap_or(f64::NAN);
    if f == 0.0 {
        return "0".into();
    }
    let abs = f.abs();
    if !(1e-6..1e21).contains(&abs) {
        // JS 在 1e21 及以上、1e-7 及以下用指数写法：1e+21 / 1e-7
        let s = format!("{f:e}");
        let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
        let exp_num: i32 = exp.parse().unwrap_or(0);
        let sign = if exp_num < 0 { '-' } else { '+' };
        return format!("{mant}e{sign}{}", exp_num.abs());
    }
    format!("{f}")
}

/// `String(value)`，None 对应 JS 的 `undefined`。
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_to_js_string(n),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_string(Some(other)),
            })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS 真值判断：`if (value)`。
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

fn prop<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => map.get(key),
        _ => None,
    }
}

/* --------------------------------- 纯函数移植 -------------------------------- */

/// Nebula 字符串字面量转义：反斜杠、引号、换行。
fn escape_nql(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    let mut in_newlines = false;
    for c in raw.chars() {
        match c {
            '\\' => {
                in_newlines = false;
                out.push_str("\\\\");
            }
            '"' => {
                in_newlines = false;
                out.push_str("\\\"");
            }
            '\r' | '\n' => {
                if !in_newlines {
                    out.push(' ');
                    in_newlines = true;
                }
            }
            other => {
                in_newlines = false;
                out.push(other);
            }
        }
    }
    format!("\"{out}\"")
}

fn nql_string(value: Option<&Value>) -> String {
    if value.is_none() || matches!(value, Some(Value::Null)) {
        return "\"\"".into();
    }
    escape_nql(&js_string(value))
}

/// 日期字段：空值按语义处理。valid_to 空 = 至今，用哨兵日期；其它可空日期用 NULL。
fn nql_date(value: Option<&Value>, open_ended: bool) -> String {
    if truthy(value) {
        return format!(
            "date(\"{}\")",
            js_string(Some(value.unwrap_or(&Value::Null)))
        );
    }
    if open_ended {
        return format!("date(\"{SENTINEL_DATE}\")");
    }
    "NULL".into()
}

fn person_vid(id: Option<&Value>) -> String {
    format!("p:{}", js_string(id))
}

fn org_vid(id: Option<&Value>) -> String {
    format!("o:{}", js_string(id))
}

/// 任职记录 id 的 FNV-1a 哈希：`Math.imul(h, prime) >>> 0`，最后压到 int32 正区间。
fn edge_rank(appointment_id: Option<&Value>) -> u32 {
    let id = js_string(appointment_id);
    let mut h: u32 = 0x811c_9dc5;
    for ch in id.chars() {
        let cp = ch as u32;
        let mixed = (h ^ cp) as i32;
        h = mixed.wrapping_mul(0x0100_0193) as u32;
    }
    h % 2_147_483_647
}

/// console -f 逐行执行，一条语句必须在同一行。
fn one_line(statement: &str) -> String {
    let mut out = String::with_capacity(statement.len());
    let mut pending_space = false;
    for c in statement.chars() {
        if is_js_whitespace(c) {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

fn list_of<'a>(obj: Option<&'a Value>, key: &str) -> Result<&'a [Value], String> {
    match obj.and_then(|o| prop(o, key)) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items.as_slice()),
        Some(_) => Err(format!("TypeError: {key} is not iterable")),
    }
}

fn require_object<'a>(item: &'a Value, what: &str) -> Result<&'a Value, String> {
    if matches!(item, Value::Null) {
        return Err(format!(
            "TypeError: Cannot read properties of null (reading '{what}')"
        ));
    }
    Ok(item)
}

/// Port of `buildNgl` (`integrations/nebula-sync/graph-lib.mjs:49`).
pub fn build_ngl(arg0: serde_json::Value) -> Result<serde_json::Value, String> {
    if matches!(arg0, Value::Null) {
        return Err("TypeError: Cannot read properties of null (reading 'persons')".into());
    }
    // 顶层不是对象（数组、原始值）时解构出来的字段都是 undefined，走默认值。
    let opts = if matches!(arg0, Value::Object(_)) {
        Some(&arg0)
    } else {
        None
    };

    let space = match opts.and_then(|o| prop(o, "space")) {
        None => DEFAULT_SPACE.to_string(),
        Some(v) => js_string(Some(v)),
    };
    let persons = list_of(opts, "persons")?;
    let orgs = list_of(opts, "orgs")?;
    let appointments = list_of(opts, "appointments")?;
    let stale_edges = list_of(opts, "staleEdges")?;

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("USE {space};"));

    for p in persons {
        let p = require_object(p, "id")?;
        let vid = escape_nql(&person_vid(prop(p, "id")));
        let name = nql_string(prop(p, "name"));
        lines.push(one_line(&format!(
            "INSERT VERTEX person(name) VALUES {vid}:({name});"
        )));
    }

    for o in orgs {
        let o = require_object(o, "id")?;
        let vid = escape_nql(&org_vid(prop(o, "id")));
        let name = nql_string(prop(o, "name"));
        lines.push(one_line(&format!(
            "INSERT VERTEX org(name) VALUES {vid}:({name});"
        )));
    }

    for a in appointments {
        let a = require_object(a, "person")?;
        let person = prop(a, "person");
        let org = prop(a, "org");
        if !truthy(person) || !truthy(org) {
            continue; // 引用不完整的行不进图，调用方应在报告里计数
        }
        let rank = edge_rank(prop(a, "id"));
        let duty = if truthy(prop(a, "duty")) {
            nql_string(prop(a, "duty"))
        } else {
            nql_string(None)
        };
        let source_doc = if truthy(prop(a, "source_doc")) {
            nql_string(prop(a, "source_doc"))
        } else {
            nql_string(None)
        };
        let values = [
            duty,
            nql_date(prop(a, "valid_from"), false),
            nql_date(prop(a, "valid_to"), true),
            source_doc,
            nql_date(prop(a, "doc_date"), false),
        ]
        .join(",");
        let src = escape_nql(&person_vid(person));
        let dst = escape_nql(&org_vid(org));
        lines.push(one_line(&format!(
            "INSERT EDGE serves(duty, valid_from, valid_to, source_doc, doc_date) VALUES {src}->{dst}@{rank}:({values});"
        )));
    }

    // 平台里已删除/消失的任职，按上次水位里的 src/dst/rank 删边。
    for e in stale_edges {
        let e = require_object(e, "src")?;
        let src = nql_string(prop(e, "src"));
        let dst = nql_string(prop(e, "dst"));
        let rank = js_string(prop(e, "rank"));
        lines.push(one_line(&format!(
            "DELETE EDGE serves {src}->{dst}@{rank};"
        )));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    Ok(Value::String(out))
}
