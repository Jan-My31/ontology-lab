//! 结构校验：模型自身是否自洽，以及一条实例记录是否满足对象类型的字段约束。
//!
//! 对应 qOntology 的「结构验证和目标覆盖检查」与「质量校验（必填、唯一性、类型及关系完整性）」。

use crate::model::{ConstraintKind, DataType, Ontology};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub severity: Severity,
    /// 稳定的错误码，便于调用方分支处理。
    pub code: String,
    /// 出问题的位置，如 `object_type:order.property:promised_date`。
    pub path: String,
    pub message: String,
}

impl Issue {
    fn error(code: &str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code: code.to_string(),
            path: path.into(),
            message: message.into(),
        }
    }

    fn warning(code: &str, path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            code: code.to_string(),
            path: path.into(),
            message: message.into(),
        }
    }
}

/// 校验整份本体定义。返回全部问题，不在第一条就停。
pub fn validate(onto: &Ontology) -> Vec<Issue> {
    let mut issues = Vec::new();
    let type_ids: HashSet<&str> = onto.object_types.iter().map(|o| o.id.as_str()).collect();
    let enum_ids: HashSet<&str> = onto.enums.iter().map(|e| e.id.as_str()).collect();

    // 枚举
    let mut seen_enum = HashSet::new();
    for e in &onto.enums {
        let path = format!("enum:{}", e.id);
        if !seen_enum.insert(e.id.as_str()) {
            issues.push(Issue::error("duplicate_enum_id", &path, "枚举 id 重复"));
        }
        if e.values.is_empty() {
            issues.push(Issue::error("enum_without_values", &path, "枚举没有取值"));
        }
        let mut seen_value = HashSet::new();
        for v in &e.values {
            if !seen_value.insert(v.value.as_str()) {
                issues.push(Issue::error(
                    "duplicate_enum_value",
                    format!("{path}.value:{}", v.value),
                    "枚举取值重复",
                ));
            }
        }
    }

    // 对象类型
    let mut seen_type = HashSet::new();
    let mut seen_type_name = HashSet::new();
    for ot in &onto.object_types {
        let path = format!("object_type:{}", ot.id);
        if !seen_type.insert(ot.id.as_str()) {
            issues.push(Issue::error(
                "duplicate_object_type_id",
                &path,
                "对象类型 id 重复",
            ));
        }
        if !seen_type_name.insert(ot.name.as_str()) {
            issues.push(Issue::error(
                "duplicate_object_type_name",
                &path,
                format!("对象类型名称 {} 重复", ot.name),
            ));
        }
        if let Some(parent) = ot.extends.as_deref() {
            if !type_ids.contains(parent) {
                issues.push(Issue::error(
                    "unknown_parent",
                    format!("{path}.extends"),
                    format!("继承的父类型 {parent} 不存在"),
                ));
            } else if inherits_from(onto, parent, &ot.id) {
                issues.push(Issue::error(
                    "inheritance_cycle",
                    format!("{path}.extends"),
                    "继承关系成环",
                ));
            }
        }
        for iface in &ot.interfaces {
            if !type_ids.contains(iface.as_str()) {
                issues.push(Issue::error(
                    "unknown_interface",
                    format!("{path}.interfaces"),
                    format!("接口契约 {iface} 不存在"),
                ));
            } else if !onto.object_type(iface).is_some_and(|i| i.is_interface) {
                issues.push(Issue::error(
                    "not_an_interface",
                    format!("{path}.interfaces"),
                    format!("{iface} 没有标记为接口契约"),
                ));
            }
        }

        let mut seen_prop = HashSet::new();
        for p in &ot.properties {
            let ppath = format!("{path}.property:{}", p.name);
            if !seen_prop.insert(p.name.as_str()) {
                issues.push(Issue::error("duplicate_property", &ppath, "属性名重复"));
            }
            if p.data_type == DataType::Enum {
                match p.enum_ref.as_deref() {
                    None => issues.push(Issue::error(
                        "enum_ref_missing",
                        &ppath,
                        "枚举属性没有指定枚举",
                    )),
                    Some(r) if !enum_ids.contains(r) => issues.push(Issue::error(
                        "unknown_enum",
                        &ppath,
                        format!("引用的枚举 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
            if p.data_type == DataType::Reference {
                match p.reference.as_deref() {
                    None => issues.push(Issue::error(
                        "reference_missing",
                        &ppath,
                        "引用属性没有指定对象类型",
                    )),
                    Some(r) if !type_ids.contains(r) => issues.push(Issue::error(
                        "unknown_reference",
                        &ppath,
                        format!("引用的对象类型 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
        }

        for c in &ot.constraints {
            let cpath = format!("{path}.constraint:{}", c.name);
            if c.message.trim().is_empty() {
                issues.push(Issue::warning(
                    "constraint_without_message",
                    &cpath,
                    "约束没有写违反时的提示文案",
                ));
            }
            if let Some(prop) = c.property.as_deref()
                && !seen_prop.contains(prop)
                && !onto
                    .effective_properties(&ot.id)
                    .iter()
                    .any(|p| p.name == prop)
            {
                issues.push(Issue::error(
                    "constraint_on_unknown_property",
                    &cpath,
                    format!("约束指向的属性 {prop} 不存在"),
                ));
            }
            if matches!(c.kind, ConstraintKind::Range | ConstraintKind::Script)
                && c.expression.trim().is_empty()
            {
                issues.push(Issue::error(
                    "constraint_without_expression",
                    &cpath,
                    "区间/脚本约束没有表达式",
                ));
            }
        }
    }

    // 关系
    let mut seen_rel = HashSet::new();
    for r in &onto.relation_types {
        let path = format!("relation_type:{}", r.id);
        if !seen_rel.insert(r.id.as_str()) {
            issues.push(Issue::error(
                "duplicate_relation_id",
                &path,
                "关系类型 id 重复",
            ));
        }
        if !type_ids.contains(r.source.as_str()) {
            issues.push(Issue::error(
                "unknown_relation_source",
                format!("{path}.source"),
                format!("源对象类型 {} 不存在", r.source),
            ));
        }
        if !type_ids.contains(r.target.as_str()) {
            issues.push(Issue::error(
                "unknown_relation_target",
                format!("{path}.target"),
                format!("目标对象类型 {} 不存在", r.target),
            ));
        }
        let mut seen_prop = HashSet::new();
        for p in &r.properties {
            if !seen_prop.insert(p.name.as_str()) {
                issues.push(Issue::error(
                    "duplicate_property",
                    format!("{path}.property:{}", p.name),
                    "关系属性名重复",
                ));
            }
        }
    }

    // 业务动作
    let mut seen_action = HashSet::new();
    for a in &onto.actions {
        let path = format!("action:{}", a.id);
        if !seen_action.insert(a.id.as_str()) {
            issues.push(Issue::error("duplicate_action_id", &path, "动作 id 重复"));
        }
        let known_object = onto.object_type(&a.object_type).is_some();
        if !known_object {
            issues.push(Issue::error(
                "unknown_action_object_type",
                format!("{path}.object_type"),
                format!("动作挂在的对象类型 {} 不存在", a.object_type),
            ));
        }
        if a.condition.as_deref().is_some_and(|c| c.trim().is_empty()) {
            issues.push(Issue::error(
                "action_condition_blank",
                format!("{path}.condition"),
                "前置条件写了空串；始终可执行请省略 condition",
            ));
        }
        let mut seen_param = HashSet::new();
        for p in &a.params {
            let ppath = format!("{path}.param:{}", p.name);
            if !seen_param.insert(p.name.as_str()) {
                issues.push(Issue::error(
                    "duplicate_action_param",
                    &ppath,
                    "动作参数名重复",
                ));
            }
            if p.data_type == DataType::Enum {
                match p.enum_ref.as_deref() {
                    None => issues.push(Issue::error(
                        "enum_ref_missing",
                        &ppath,
                        "枚举参数没有指定枚举",
                    )),
                    Some(r) if !enum_ids.contains(r) => issues.push(Issue::error(
                        "unknown_enum",
                        &ppath,
                        format!("引用的枚举 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
            if p.data_type == DataType::Reference {
                match p.reference.as_deref() {
                    None => issues.push(Issue::error(
                        "reference_missing",
                        &ppath,
                        "引用参数没有指定对象类型",
                    )),
                    Some(r) if !type_ids.contains(r) => issues.push(Issue::error(
                        "unknown_reference",
                        &ppath,
                        format!("引用的对象类型 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
        }
        let object_props: HashSet<String> = if known_object {
            onto.effective_properties(&a.object_type)
                .into_iter()
                .map(|p| p.name)
                .collect()
        } else {
            HashSet::new()
        };
        let mut seen_assign = HashSet::new();
        for f in &a.assignments {
            let fpath = format!("{path}.assignment:{}", f.property);
            if !seen_assign.insert(f.property.as_str()) {
                issues.push(Issue::error(
                    "duplicate_assignment",
                    &fpath,
                    "同一属性被赋值多次",
                ));
            }
            if known_object && !object_props.contains(&f.property) {
                issues.push(Issue::error(
                    "unknown_assignment_property",
                    &fpath,
                    format!(
                        "赋值目标 {} 不是对象类型 {} 的属性",
                        f.property, a.object_type
                    ),
                ));
            }
            if f.expression.trim().is_empty() {
                issues.push(Issue::error(
                    "assignment_without_expression",
                    &fpath,
                    "赋值表达式为空",
                ));
            }
        }
        if let Some(ap) = &a.approval {
            if ap.when.trim().is_empty() {
                issues.push(Issue::error(
                    "approval_without_condition",
                    format!("{path}.approval.when"),
                    "审批策略没有写触发条件",
                ));
            }
            if ap.stages.is_empty() {
                if ap.approvers.is_empty() && ap.approver_roles.is_empty() {
                    issues.push(Issue::error(
                        "approval_without_approvers",
                        format!("{path}.approval.approvers"),
                        "审批策略没有指定审批主体",
                    ));
                }
            } else {
                for (i, stage) in ap.stages.iter().enumerate() {
                    let spath = format!("{path}.approval.stages[{i}]");
                    if stage.approvers.is_empty() && stage.approver_roles.is_empty() {
                        issues.push(Issue::error(
                            "approval_stage_without_approvers",
                            &spath,
                            format!("第 {} 级审批没有指定审批主体", i + 1),
                        ));
                    }
                    if stage.timeout_seconds == Some(0) {
                        issues.push(Issue::error(
                            "invalid_approval_timeout",
                            &spath,
                            "审批超时秒数必须大于 0",
                        ));
                    }
                    if stage.timeout_seconds.is_some() && stage.escalate_to.is_empty() {
                        issues.push(Issue::error(
                            "approval_escalation_empty",
                            &spath,
                            "配置超时升级时必须给出 escalate_to 审批人",
                        ));
                    }
                }
            }
        }
    }

    // 可复用函数
    let mut seen_function_id = HashSet::new();
    let mut seen_function_name = HashSet::new();
    for f in &onto.functions {
        let path = format!("function:{}", f.id);
        if f.id.trim().is_empty() {
            issues.push(Issue::error("function_id_blank", &path, "函数 id 不能为空"));
        }
        if !seen_function_id.insert(f.id.as_str()) {
            issues.push(Issue::error("duplicate_function_id", &path, "函数 id 重复"));
        }
        if !is_valid_function_name(&f.name) {
            issues.push(Issue::error(
                "invalid_function_name",
                format!("{path}.name"),
                format!(
                    "函数名 {} 必须是合法标识符（字母或下划线开头，只含字母数字下划线），且不能占用 record/params/today/true/false/null 与内置函数名",
                    f.name
                ),
            ));
        } else if !seen_function_name.insert(f.name.as_str()) {
            issues.push(Issue::error(
                "duplicate_function_name",
                format!("{path}.name"),
                format!("函数名 {} 重复", f.name),
            ));
        }
        if f.expression.trim().is_empty() {
            issues.push(Issue::error(
                "function_without_expression",
                &path,
                "函数体表达式为空",
            ));
        }
        let mut seen_param = HashSet::new();
        for p in &f.params {
            let ppath = format!("{path}.param:{}", p.name);
            if p.name.trim().is_empty() {
                issues.push(Issue::error(
                    "function_param_blank",
                    &ppath,
                    "函数参数名不能为空",
                ));
            } else if !seen_param.insert(p.name.as_str()) {
                issues.push(Issue::error(
                    "duplicate_function_param",
                    &ppath,
                    "函数参数名重复",
                ));
            }
            if p.data_type == DataType::Enum {
                match p.enum_ref.as_deref() {
                    None => issues.push(Issue::error(
                        "enum_ref_missing",
                        &ppath,
                        "枚举参数没有指定枚举",
                    )),
                    Some(r) if !enum_ids.contains(r) => issues.push(Issue::error(
                        "unknown_enum",
                        &ppath,
                        format!("引用的枚举 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
            if p.data_type == DataType::Reference {
                match p.reference.as_deref() {
                    None => issues.push(Issue::error(
                        "reference_missing",
                        &ppath,
                        "引用参数没有指定对象类型",
                    )),
                    Some(r) if !type_ids.contains(r) => issues.push(Issue::error(
                        "unknown_reference",
                        &ppath,
                        format!("引用的对象类型 {r} 不存在"),
                    )),
                    Some(_) => {}
                }
            }
        }
    }

    // 术语
    let mut seen_term = HashSet::new();
    for t in &onto.terms {
        let path = format!("term:{}", t.id);
        if !seen_term.insert(t.id.as_str()) {
            issues.push(Issue::error("duplicate_term_id", &path, "术语 id 重复"));
        }
        if let Some(reference) = t.element_ref.as_deref()
            && !element_exists(onto, reference)
        {
            issues.push(Issue::error(
                "term_points_to_nothing",
                format!("{path}.element_ref"),
                format!("术语指向的本体元素 {reference} 不存在"),
            ));
        }
        if t.definition.trim().is_empty() {
            issues.push(Issue::warning(
                "term_without_definition",
                &path,
                "术语没有定义",
            ));
        }
    }

    issues
}

/// 函数名是否可用作表达式里的调用名。
fn is_valid_function_name(name: &str) -> bool {
    const RESERVED: [&str; 9] = [
        "record",
        "params",
        "today",
        "daysBetween",
        "len",
        "coalesce",
        "true",
        "false",
        "null",
    ];
    if name.is_empty() || RESERVED.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 术语引用是否落在真实元素上：`object:<id>` / `property:<objectId>.<name>` / `relation:<id>`。
fn element_exists(onto: &Ontology, reference: &str) -> bool {
    if let Some(id) = reference.strip_prefix("object:") {
        return onto.object_type(id).is_some();
    }
    if let Some(id) = reference.strip_prefix("relation:") {
        return onto.relation_type(id).is_some();
    }
    if let Some(rest) = reference.strip_prefix("property:") {
        let Some((object_id, prop)) = rest.rsplit_once('.') else {
            return false;
        };
        return onto
            .effective_properties(object_id)
            .iter()
            .any(|p| p.name == prop);
    }
    false
}

fn inherits_from(onto: &Ontology, start: &str, needle: &str) -> bool {
    let mut cursor = Some(start);
    let mut guard = 0usize;
    while let Some(id) = cursor {
        if id == needle {
            return true;
        }
        cursor = onto.object_type(id).and_then(|o| o.extends.as_deref());
        guard += 1;
        if guard > onto.object_types.len() {
            return true;
        }
    }
    false
}

/// 一条实例记录对某个对象类型的字段级校验：必填、类型、枚举取值。
/// 唯一性跨记录，交给存储层；这里只看单条记录。
pub fn validate_record(
    onto: &Ontology,
    object_type_id: &str,
    record: &serde_json::Map<String, Value>,
) -> Vec<Issue> {
    let Some(ot) = onto.object_type(object_type_id) else {
        return vec![Issue::error(
            "unknown_object_type",
            format!("object_type:{object_type_id}"),
            "对象类型不存在",
        )];
    };
    let props = onto.effective_properties(object_type_id);
    let mut issues = check_properties(onto, &props, record, &format!("record:{object_type_id}"));

    for c in &ot.constraints {
        if c.kind == ConstraintKind::Required
            && let Some(prop) = c.property.as_deref()
            && record.get(prop).is_none_or(|v| v.is_null())
        {
            issues.push(Issue::error(
                "constraint_violated",
                format!("record:{object_type_id}.constraint:{}", c.name),
                c.message.clone(),
            ));
        }
    }
    issues
}

/// 一条关系记录对关系属性的字段级校验（关系没有约束与继承）。
pub fn validate_relation_record(
    onto: &Ontology,
    relation_type_id: &str,
    record: &serde_json::Map<String, Value>,
) -> Vec<Issue> {
    let Some(rt) = onto.relation_type(relation_type_id) else {
        return vec![Issue::error(
            "unknown_relation_type",
            format!("relation_type:{relation_type_id}"),
            "关系类型不存在",
        )];
    };
    check_properties(
        onto,
        &rt.properties,
        record,
        &format!("relation:{relation_type_id}"),
    )
}

/// 属性集合 × 一条记录：必填、类型、枚举取值，未定义字段给警告。
pub fn check_properties(
    onto: &Ontology,
    props: &[crate::model::Property],
    record: &serde_json::Map<String, Value>,
    prefix: &str,
) -> Vec<Issue> {
    let mut issues = Vec::new();
    let known: BTreeSet<&str> = props.iter().map(|p| p.name.as_str()).collect();

    for p in props {
        let path = format!("{prefix}.{}", p.name);
        let value = record.get(&p.name);
        let empty = value.is_none()
            || matches!(value, Some(Value::Null))
            || matches!(value, Some(Value::String(s)) if s.is_empty());
        if p.required && empty {
            issues.push(Issue::error(
                "required_missing",
                &path,
                format!("{} 不能为空", p.label_or_name()),
            ));
            continue;
        }
        if empty {
            continue;
        }
        if let Some(issue) = type_issue(
            onto,
            p.data_type,
            p.enum_ref.as_deref(),
            value.unwrap(),
            &path,
        ) {
            issues.push(issue);
        }
    }

    for key in record.keys() {
        if !known.contains(key.as_str()) {
            issues.push(Issue::warning(
                "unknown_property",
                format!("{prefix}.{key}"),
                format!("{key} 不在定义里"),
            ));
        }
    }
    issues
}

fn type_issue(
    onto: &Ontology,
    data_type: DataType,
    enum_ref: Option<&str>,
    value: &Value,
    path: &str,
) -> Option<Issue> {
    let ok = match data_type {
        DataType::String | DataType::Text => value.is_string(),
        DataType::Integer => value.is_i64() || value.is_u64(),
        DataType::Decimal => value.is_number(),
        DataType::Boolean => value.is_boolean(),
        DataType::Date | DataType::DateTime => value.as_str().is_some_and(is_date_like),
        DataType::Enum => match (enum_ref, value.as_str()) {
            (Some(r), Some(v)) => onto
                .enum_def(r)
                .is_some_and(|e| e.values.iter().any(|x| x.value == v)),
            _ => false,
        },
        DataType::Reference => value.is_string(),
    };
    if ok {
        return None;
    }
    Some(Issue::error(
        "type_mismatch",
        path,
        format!("值 {value} 不符合类型 {data_type:?}"),
    ))
}

/// `2026-12-17` 或 `2026-12-17T20:00:00Z` 这类形状。
fn is_date_like(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

impl crate::model::Property {
    fn label_or_name(&self) -> &str {
        if self.label.is_empty() {
            &self.name
        } else {
            &self.label
        }
    }
}
