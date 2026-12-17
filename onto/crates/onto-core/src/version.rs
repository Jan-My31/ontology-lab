//! 版本差异与影响面：两份本体之间改了什么、是否破坏兼容、哪些对象类型会被波及。
//!
//! 对应 qOntology 的「版本与变更影响：对比修改内容，检查依赖与兼容性，定位可能受影响的服务和应用」。

use crate::model::{ActionDef, DataType, FunctionDef, Ontology};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
    /// 破坏兼容：已存在的实例或调用方可能因此失败。
    pub breaking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
    pub from_version: String,
    pub to_version: String,
    pub changes: Vec<Change>,
    pub breaking: bool,
    /// 被波及的对象类型 id（继承、引用、关系任一端指向了发生破坏性变化的元素）。
    pub impacted: Vec<String>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }
}

fn added(path: impl Into<String>, after: impl Into<String>, breaking: bool) -> Change {
    Change {
        path: path.into(),
        kind: ChangeKind::Added,
        breaking,
        before: None,
        after: Some(after.into()),
    }
}

fn removed(path: impl Into<String>, before: impl Into<String>, breaking: bool) -> Change {
    Change {
        path: path.into(),
        kind: ChangeKind::Removed,
        breaking,
        before: Some(before.into()),
        after: None,
    }
}

fn changed(
    path: impl Into<String>,
    before: impl Into<String>,
    after: impl Into<String>,
    breaking: bool,
) -> Change {
    Change {
        path: path.into(),
        kind: ChangeKind::Changed,
        breaking,
        before: Some(before.into()),
        after: Some(after.into()),
    }
}

fn type_key(data_type: DataType, enum_ref: &Option<String>, reference: &Option<String>) -> String {
    match data_type {
        DataType::Enum => format!("enum:{}", enum_ref.clone().unwrap_or_default()),
        DataType::Reference => format!("reference:{}", reference.clone().unwrap_or_default()),
        other => format!("{other:?}"),
    }
}

/// 比较两份本体。`a` 是旧版，`b` 是新版。
pub fn diff(a: &Ontology, b: &Ontology) -> Diff {
    let mut changes = Vec::new();
    let mut touched: BTreeSet<String> = BTreeSet::new();

    diff_object_types(a, b, &mut changes, &mut touched);
    diff_relations(a, b, &mut changes, &mut touched);
    diff_enums(a, b, &mut changes, &mut touched);
    diff_actions(a, b, &mut changes, &mut touched);
    diff_functions(a, b, &mut changes, &mut touched);

    let breaking = changes.iter().any(|c| c.breaking);
    let impacted = if breaking {
        impacted_object_types(b, &touched)
    } else {
        Vec::new()
    };

    Diff {
        from_version: a.version.clone(),
        to_version: b.version.clone(),
        changes,
        breaking,
        impacted,
    }
}

fn diff_object_types(
    a: &Ontology,
    b: &Ontology,
    changes: &mut Vec<Change>,
    touched: &mut BTreeSet<String>,
) {
    let old: BTreeMap<&str, _> = a.object_types.iter().map(|o| (o.id.as_str(), o)).collect();
    let new: BTreeMap<&str, _> = b.object_types.iter().map(|o| (o.id.as_str(), o)).collect();

    for (id, ot) in &new {
        if !old.contains_key(id) {
            changes.push(added(format!("object_type:{id}"), ot.name.clone(), false));
        }
    }
    for (id, ot) in &old {
        if !new.contains_key(id) {
            changes.push(removed(format!("object_type:{id}"), ot.name.clone(), true));
            touched.insert((*id).to_string());
        }
    }

    for (id, new_ot) in &new {
        let Some(old_ot) = old.get(id) else { continue };
        let path = format!("object_type:{id}");

        if old_ot.name != new_ot.name {
            changes.push(changed(
                format!("{path}.name"),
                old_ot.name.clone(),
                new_ot.name.clone(),
                false,
            ));
        }
        if old_ot.extends != new_ot.extends {
            changes.push(changed(
                format!("{path}.extends"),
                old_ot.extends.clone().unwrap_or_default(),
                new_ot.extends.clone().unwrap_or_default(),
                true,
            ));
            touched.insert((*id).to_string());
        }
        if old_ot.interfaces != new_ot.interfaces {
            changes.push(changed(
                format!("{path}.interfaces"),
                old_ot.interfaces.join(","),
                new_ot.interfaces.join(","),
                true,
            ));
            touched.insert((*id).to_string());
        }
        if old_ot.is_interface != new_ot.is_interface {
            changes.push(changed(
                format!("{path}.is_interface"),
                old_ot.is_interface.to_string(),
                new_ot.is_interface.to_string(),
                true,
            ));
            touched.insert((*id).to_string());
        }

        let old_props: BTreeMap<&str, _> = old_ot
            .properties
            .iter()
            .map(|p| (p.name.as_str(), p))
            .collect();
        let new_props: BTreeMap<&str, _> = new_ot
            .properties
            .iter()
            .map(|p| (p.name.as_str(), p))
            .collect();

        for (name, p) in &new_props {
            let ppath = format!("{path}.property:{name}");
            match old_props.get(name) {
                None => {
                    changes.push(added(
                        ppath,
                        type_key(p.data_type, &p.enum_ref, &p.reference),
                        p.required,
                    ));
                    if p.required {
                        touched.insert((*id).to_string());
                    }
                }
                Some(op) => {
                    let (ot_key, nt_key) = (
                        type_key(op.data_type, &op.enum_ref, &op.reference),
                        type_key(p.data_type, &p.enum_ref, &p.reference),
                    );
                    if ot_key != nt_key {
                        changes.push(changed(ppath.clone(), ot_key, nt_key, true));
                        touched.insert((*id).to_string());
                    }
                    if op.required != p.required {
                        changes.push(changed(
                            format!("{ppath}.required"),
                            op.required.to_string(),
                            p.required.to_string(),
                            p.required,
                        ));
                        if p.required {
                            touched.insert((*id).to_string());
                        }
                    }
                    if op.unique != p.unique {
                        changes.push(changed(
                            format!("{ppath}.unique"),
                            op.unique.to_string(),
                            p.unique.to_string(),
                            p.unique,
                        ));
                        if p.unique {
                            touched.insert((*id).to_string());
                        }
                    }
                }
            }
        }
        for (name, op) in &old_props {
            if !new_props.contains_key(name) {
                changes.push(removed(
                    format!("{path}.property:{name}"),
                    type_key(op.data_type, &op.enum_ref, &op.reference),
                    true,
                ));
                touched.insert((*id).to_string());
            }
        }

        let old_cons: BTreeMap<&str, _> = old_ot
            .constraints
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        let new_cons: BTreeMap<&str, _> = new_ot
            .constraints
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();
        for (name, c) in &new_cons {
            let cpath = format!("{path}.constraint:{name}");
            match old_cons.get(name) {
                None => changes.push(added(cpath, format!("{:?}", c.kind), false)),
                Some(oc) => {
                    if oc.kind != c.kind
                        || oc.expression != c.expression
                        || oc.property != c.property
                    {
                        changes.push(changed(
                            cpath,
                            format!("{:?}:{}", oc.kind, oc.expression),
                            format!("{:?}:{}", c.kind, c.expression),
                            true,
                        ));
                        touched.insert((*id).to_string());
                    }
                }
            }
        }
        for (name, oc) in &old_cons {
            if !new_cons.contains_key(name) {
                changes.push(removed(
                    format!("{path}.constraint:{name}"),
                    format!("{:?}", oc.kind),
                    true,
                ));
                touched.insert((*id).to_string());
            }
        }
    }
}

fn diff_relations(
    a: &Ontology,
    b: &Ontology,
    changes: &mut Vec<Change>,
    touched: &mut BTreeSet<String>,
) {
    let old: BTreeMap<&str, _> = a
        .relation_types
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect();
    let new: BTreeMap<&str, _> = b
        .relation_types
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect();

    for (id, r) in &new {
        if !old.contains_key(id) {
            changes.push(added(
                format!("relation_type:{id}"),
                format!("{}->{}", r.source, r.target),
                false,
            ));
        }
    }
    for (id, r) in &old {
        if !new.contains_key(id) {
            changes.push(removed(
                format!("relation_type:{id}"),
                format!("{}->{}", r.source, r.target),
                true,
            ));
            touched.insert(r.source.clone());
            touched.insert(r.target.clone());
        }
    }
    for (id, r) in &new {
        let Some(or) = old.get(id) else { continue };
        let path = format!("relation_type:{id}");
        if or.source != r.source || or.target != r.target || or.cardinality != r.cardinality {
            changes.push(changed(
                format!("{path}.shape"),
                format!("{}->{} {:?}", or.source, or.target, or.cardinality),
                format!("{}->{} {:?}", r.source, r.target, r.cardinality),
                true,
            ));
            touched.insert(r.source.clone());
            touched.insert(r.target.clone());
        }
        let old_props: BTreeSet<&str> = or.properties.iter().map(|p| p.name.as_str()).collect();
        let new_props: BTreeSet<&str> = r.properties.iter().map(|p| p.name.as_str()).collect();
        for name in new_props.difference(&old_props) {
            changes.push(added(
                format!("{path}.property:{name}"),
                String::new(),
                false,
            ));
        }
        for name in old_props.difference(&new_props) {
            changes.push(removed(
                format!("{path}.property:{name}"),
                String::new(),
                true,
            ));
            touched.insert(r.source.clone());
            touched.insert(r.target.clone());
        }
    }
}

fn diff_enums(
    a: &Ontology,
    b: &Ontology,
    changes: &mut Vec<Change>,
    touched: &mut BTreeSet<String>,
) {
    let old: BTreeMap<&str, _> = a.enums.iter().map(|e| (e.id.as_str(), e)).collect();
    let new: BTreeMap<&str, _> = b.enums.iter().map(|e| (e.id.as_str(), e)).collect();

    for (id, e) in &new {
        if !old.contains_key(id) {
            changes.push(added(format!("enum:{id}"), e.name.clone(), false));
        }
    }
    for (id, e) in &old {
        if !new.contains_key(id) {
            changes.push(removed(format!("enum:{id}"), e.name.clone(), true));
            touched.insert(format!("enum:{id}"));
        }
    }
    for (id, e) in &new {
        let Some(oe) = old.get(id) else { continue };
        let old_values: BTreeMap<&str, &str> = oe
            .values
            .iter()
            .map(|v| (v.value.as_str(), v.label.as_str()))
            .collect();
        let new_values: BTreeMap<&str, &str> = e
            .values
            .iter()
            .map(|v| (v.value.as_str(), v.label.as_str()))
            .collect();
        for value in new_values.keys() {
            if !old_values.contains_key(value) {
                changes.push(added(
                    format!("enum:{id}.value:{value}"),
                    String::new(),
                    false,
                ));
            }
        }
        for value in old_values.keys() {
            if !new_values.contains_key(value) {
                changes.push(removed(
                    format!("enum:{id}.value:{value}"),
                    String::new(),
                    true,
                ));
                touched.insert(format!("enum:{id}"));
            }
        }
    }
}

/// 找出依赖了被破坏元素的对象类型：继承、引用属性、关系两端、枚举属性。
fn impacted_object_types(onto: &Ontology, touched: &BTreeSet<String>) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for ot in &onto.object_types {
        let mut hit = touched.contains(&ot.id);
        if let Some(parent) = &ot.extends {
            hit |= touched.contains(parent);
        }
        for iface in &ot.interfaces {
            hit |= touched.contains(iface);
        }
        for p in &ot.properties {
            if let Some(r) = &p.reference {
                hit |= touched.contains(r);
            }
            if let Some(r) = &p.enum_ref {
                hit |= touched.contains(&format!("enum:{r}"));
            }
        }
        if hit {
            out.insert(ot.id.clone());
        }
    }
    for r in &onto.relation_types {
        // 只有关系本身被改/删才把两端算进来；某一端类型自身的变化已由上面的循环覆盖
        if touched.contains(&r.id) {
            out.insert(r.source.clone());
            out.insert(r.target.clone());
        }
    }
    out.into_iter().collect()
}

/// 业务动作差异：动作被删或改写行为（对象、参数、条件、赋值、审批）算破坏，
/// 改动会波及所挂对象类型及其依赖方；改名、改标签、改 AI 治理标记不算破坏。
fn diff_actions(
    a: &Ontology,
    b: &Ontology,
    changes: &mut Vec<Change>,
    touched: &mut BTreeSet<String>,
) {
    let old: BTreeMap<&str, _> = a.actions.iter().map(|x| (x.id.as_str(), x)).collect();
    let new: BTreeMap<&str, _> = b.actions.iter().map(|x| (x.id.as_str(), x)).collect();

    for (id, act) in &new {
        if !old.contains_key(id) {
            changes.push(added(format!("action:{id}"), act.name.clone(), false));
        }
    }
    for (id, act) in &old {
        if !new.contains_key(id) {
            changes.push(removed(format!("action:{id}"), act.name.clone(), true));
            touched.insert(act.object_type.clone());
        }
    }
    for (id, new_act) in &new {
        let Some(old_act) = old.get(id) else { continue };
        let path = format!("action:{id}");
        if old_act.name != new_act.name {
            changes.push(changed(
                format!("{path}.name"),
                old_act.name.clone(),
                new_act.name.clone(),
                false,
            ));
        }
        if old_act.label != new_act.label {
            changes.push(changed(
                format!("{path}.label"),
                old_act.label.clone(),
                new_act.label.clone(),
                false,
            ));
        }
        if old_act.object_type != new_act.object_type {
            changes.push(changed(
                format!("{path}.object_type"),
                old_act.object_type.clone(),
                new_act.object_type.clone(),
                true,
            ));
            touched.insert(old_act.object_type.clone());
            touched.insert(new_act.object_type.clone());
        }
        if old_act.params != new_act.params {
            changes.push(changed(
                format!("{path}.params"),
                format!("{:?}", old_act.params),
                format!("{:?}", new_act.params),
                true,
            ));
            touched.insert(new_act.object_type.clone());
        }
        if old_act.condition != new_act.condition {
            changes.push(changed(
                format!("{path}.condition"),
                old_act.condition.clone().unwrap_or_default(),
                new_act.condition.clone().unwrap_or_default(),
                true,
            ));
            touched.insert(new_act.object_type.clone());
        }
        if old_act.assignments != new_act.assignments {
            changes.push(changed(
                format!("{path}.assignments"),
                format!("{:?}", old_act.assignments),
                format!("{:?}", new_act.assignments),
                true,
            ));
            touched.insert(new_act.object_type.clone());
        }
        if old_act.approval != new_act.approval {
            changes.push(changed(
                format!("{path}.approval"),
                format!("{:?}", old_act.approval),
                format!("{:?}", new_act.approval),
                true,
            ));
            touched.insert(new_act.object_type.clone());
        }
        if old_act.ai != new_act.ai {
            changes.push(changed(
                format!("{path}.ai"),
                format!("{:?}", old_act.ai),
                format!("{:?}", new_act.ai),
                false,
            ));
        }
    }
}

/// 函数库差异：删函数或改参数/函数体算破坏（调用方结果可能变化），
/// 被动作表达式引用的函数变动会波及这些动作所挂的对象类型；改名、改标签/说明不算破坏。
fn diff_functions(
    a: &Ontology,
    b: &Ontology,
    changes: &mut Vec<Change>,
    touched: &mut BTreeSet<String>,
) {
    let old: BTreeMap<&str, &FunctionDef> =
        a.functions.iter().map(|f| (f.id.as_str(), f)).collect();
    let new: BTreeMap<&str, &FunctionDef> =
        b.functions.iter().map(|f| (f.id.as_str(), f)).collect();

    for (id, f) in &new {
        if !old.contains_key(id) {
            changes.push(added(format!("function:{id}"), f.name.clone(), false));
        }
    }
    for (id, f) in &old {
        if !new.contains_key(id) {
            changes.push(removed(format!("function:{id}"), f.name.clone(), true));
            touch_function_callers(b, &f.name, touched);
        }
    }
    for (id, new_f) in &new {
        let Some(old_f) = old.get(id) else { continue };
        let path = format!("function:{id}");
        if old_f.name != new_f.name {
            changes.push(changed(
                format!("{path}.name"),
                old_f.name.clone(),
                new_f.name.clone(),
                true,
            ));
            touch_function_callers(b, &old_f.name, touched);
            touch_function_callers(b, &new_f.name, touched);
        }
        if old_f.label != new_f.label {
            changes.push(changed(
                format!("{path}.label"),
                old_f.label.clone(),
                new_f.label.clone(),
                false,
            ));
        }
        if old_f.description != new_f.description {
            changes.push(changed(
                format!("{path}.description"),
                old_f.description.clone(),
                new_f.description.clone(),
                false,
            ));
        }
        if old_f.params != new_f.params {
            changes.push(changed(
                format!("{path}.params"),
                format!("{:?}", old_f.params),
                format!("{:?}", new_f.params),
                true,
            ));
            touch_function_callers(b, &new_f.name, touched);
        }
        if old_f.expression != new_f.expression {
            changes.push(changed(
                format!("{path}.expression"),
                old_f.expression.clone(),
                new_f.expression.clone(),
                true,
            ));
            touch_function_callers(b, &new_f.name, touched);
        }
    }
}

/// 找出新版本里调用了指定函数名的动作，把它们所挂对象类型记入影响面。
fn touch_function_callers(onto: &Ontology, name: &str, touched: &mut BTreeSet<String>) {
    for action in &onto.actions {
        if action_uses_function(action, name) {
            touched.insert(action.object_type.clone());
        }
    }
}

fn action_uses_function(action: &ActionDef, name: &str) -> bool {
    if let Some(cond) = action.condition.as_deref()
        && expr_calls_function(cond, name)
    {
        return true;
    }
    if action
        .assignments
        .iter()
        .any(|f| expr_calls_function(&f.expression, name))
    {
        return true;
    }
    action
        .approval
        .as_ref()
        .is_some_and(|ap| expr_calls_function(&ap.when, name))
}

/// 粗粒度扫描表达式里是否把 `name` 当作函数调用（跳过字符串字面量，忽略空白）。
fn expr_calls_function(expr: &str, name: &str) -> bool {
    let chars: Vec<char> = expr.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            if ident == name {
                let mut j = i;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && chars[j] == '(' {
                    return true;
                }
            }
            continue;
        }
        i += 1;
    }
    false
}
