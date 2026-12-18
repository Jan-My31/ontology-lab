//! 本体模型：对象类型、属性、关系、约束、枚举与术语。
//!
//! 对应 qOntology 的「定义业务语义」：领域模型、共享属性、枚举与参考数据、建模目标覆盖。
//! 这里只放纯数据与纯函数，不依赖存储与网络，方便单测和离线审查。

use serde::{Deserialize, Serialize};

/// 一份完整的本体定义。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ontology {
    pub id: String,
    pub name: String,
    /// 语义化版本，形如 `1.2.0`。
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub object_types: Vec<ObjectType>,
    #[serde(default)]
    pub relation_types: Vec<RelationType>,
    #[serde(default)]
    pub enums: Vec<EnumDef>,
    #[serde(default)]
    pub terms: Vec<Term>,
    /// 业务动作：挂在对象类型上的可执行能力（参数、条件、赋值、AI 治理、审批策略）。
    #[serde(default)]
    pub actions: Vec<ActionDef>,
    /// 可复用函数：动作表达式里按 `name(args...)` 调用，函数体只读自己的参数与内置函数。
    #[serde(default)]
    pub functions: Vec<FunctionDef>,
}

/// 对象类型：一类业务事物的含义与结构。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectType {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// 继承的父对象类型 id。
    #[serde(default)]
    pub extends: Option<String>,
    /// 实现的接口契约 id（接口也是对象类型，用 `is_interface` 标记）。
    #[serde(default)]
    pub interfaces: Vec<String>,
    #[serde(default)]
    pub is_interface: bool,
    #[serde(default)]
    pub properties: Vec<Property>,
    #[serde(default)]
    pub constraints: Vec<Constraint>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Property {
    pub name: String,
    #[serde(default)]
    pub label: String,
    pub data_type: DataType,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub unique: bool,
    /// `data_type = Enum` 时指向枚举 id。
    #[serde(default)]
    pub enum_ref: Option<String>,
    /// `data_type = Reference` 时指向对象类型 id。
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataType {
    #[default]
    String,
    Text,
    Integer,
    Decimal,
    Boolean,
    Date,
    DateTime,
    Enum,
    Reference,
}

/// 对象之间的关系类型。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RelationType {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// 源对象类型 id。
    pub source: String,
    /// 目标对象类型 id。
    pub target: String,
    pub cardinality: Cardinality,
    /// 关系自身带的属性（如任职的 valid_from / valid_to）。
    #[serde(default)]
    pub properties: Vec<Property>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cardinality {
    OneToOne,
    OneToMany,
    #[default]
    ManyToOne,
    ManyToMany,
}

/// 约束：必填、唯一、区间、脚本、状态机。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    pub name: String,
    pub kind: ConstraintKind,
    /// 受约束的属性名；`Script` / `StateMachine` 可为空。
    #[serde(default)]
    pub property: Option<String>,
    /// 规则表达式或状态机定义。
    #[serde(default)]
    pub expression: String,
    /// 违反时给用户看的话。
    pub message: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintKind {
    #[default]
    Required,
    Unique,
    Range,
    Script,
    StateMachine,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnumDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub values: Vec<EnumValue>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnumValue {
    pub value: String,
    #[serde(default)]
    pub label: String,
}

/// 术语：把业务叫法统一到本体元素上。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Term {
    pub id: String,
    pub term: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub definition: String,
    /// 指向对象类型、属性或关系：`object:<id>` / `property:<objectId>.<name>` / `relation:<id>`。
    #[serde(default)]
    pub element_ref: Option<String>,
}

/// 业务动作定义。表达式是字符串，由 `onto-exec` 解析与求值；这里只存形状。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionDef {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// 挂在哪个对象类型上；动作只改写该类型的实例。
    pub object_type: String,
    /// 调用参数（与属性同一套类型/必填/枚举定义）。
    #[serde(default)]
    pub params: Vec<Property>,
    /// 可执行前置条件；为空表示始终可执行。为 false 时执行被拒绝，不只是隐藏入口。
    #[serde(default)]
    pub condition: Option<String>,
    /// 写入计划：每个目标属性一条表达式，只允许写声明过的属性。
    #[serde(default)]
    pub assignments: Vec<FieldAssignment>,
    /// AI 治理：是否暴露给智能体、是否必须由人确认。
    #[serde(default)]
    pub ai: AiGovernance,
    /// 执行该动作所需的权限点（`domain:action[:resource]`，如 `order:change`）；
    /// 为空表示不额外校验权限（仍受登录身份与审批约束）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    /// 审批策略：`when` 为真时走审批而不是直接写。
    #[serde(default)]
    pub approval: Option<ApprovalPolicy>,
}

/// 可复用函数定义。
///
/// 在动作的条件、赋值、审批触发表达式里按 `name(arg1, arg2, ...)` 调用；
/// 函数体只能读自己的参数（`params.<参数名>`）、`today`、内置函数与其他函数，
/// 不直接读记录——需要记录字段时由调用方显式传参。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FunctionDef {
    pub id: String,
    /// 表达式里的调用名，必须是合法标识符且不能与内置名冲突。
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// 参数定义（与属性同一套类型/必填/枚举/引用定义）。
    #[serde(default)]
    pub params: Vec<Property>,
    /// 函数体表达式。
    pub expression: String,
}

/// 一个字段赋值：执行时对 `expression` 求值后写入 `property`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldAssignment {
    pub property: String,
    pub expression: String,
}

/// AI 治理标记。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AiGovernance {
    /// 是否出现在智能体的可用动作清单里。
    #[serde(default)]
    pub exposed: bool,
    /// 为真时智能体直接调用会被拒绝（需人确认）。
    #[serde(default)]
    pub requires_confirmation: bool,
}

/// 单级审批：本级任一审批人通过即进入下一级；超时后追加升级审批人。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalStage {
    /// 级名（可空），仅展示/文案。
    #[serde(default)]
    pub name: String,
    /// 本级有权表决的主体。
    #[serde(default)]
    pub approvers: Vec<String>,
    /// 按角色动态解析的审批主体：角色 id 或角色名（成员持有该角色即有权表决）。
    #[serde(default)]
    pub approver_roles: Vec<String>,
    /// 进入本级多少秒后视为超时并追加 escalate_to；None 不升级。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    /// 超时后追加的可表决主体。
    #[serde(default)]
    pub escalate_to: Vec<String>,
}

/// 审批策略。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApprovalPolicy {
    /// 条件为真时进入审批；对 `record` 与 `params` 求值。
    pub when: String,
    /// 有权批准/驳回的主体（如岗位 id）。
    #[serde(default)]
    pub approvers: Vec<String>,
    /// 按角色动态解析的审批主体（角色 id 或角色名）。
    #[serde(default)]
    pub approver_roles: Vec<String>,
    /// 多级会签（按顺序逐级批准）；非空时覆盖 `approvers`/`approver_roles`。
    #[serde(default)]
    pub stages: Vec<ApprovalStage>,
}

impl Ontology {
    pub fn action(&self, id: &str) -> Option<&ActionDef> {
        self.actions.iter().find(|a| a.id == id)
    }

    pub fn function(&self, id: &str) -> Option<&FunctionDef> {
        self.functions.iter().find(|f| f.id == id)
    }

    /// 按表达式里的调用名查函数。
    pub fn function_by_name(&self, name: &str) -> Option<&FunctionDef> {
        self.functions.iter().find(|f| f.name == name)
    }

    pub fn object_type(&self, id: &str) -> Option<&ObjectType> {
        self.object_types.iter().find(|o| o.id == id)
    }

    pub fn relation_type(&self, id: &str) -> Option<&RelationType> {
        self.relation_types.iter().find(|r| r.id == id)
    }

    pub fn enum_def(&self, id: &str) -> Option<&EnumDef> {
        self.enums.iter().find(|e| e.id == id)
    }

    /// 沿 `extends` 展开继承链上的全部属性（父在前、子在后，子同名属性覆盖父）。
    pub fn effective_properties(&self, object_type_id: &str) -> Vec<Property> {
        let mut chain = Vec::new();
        let mut cursor = self.object_type(object_type_id);
        let mut guard = 0usize;
        while let Some(ot) = cursor {
            chain.push(ot);
            cursor = ot.extends.as_deref().and_then(|p| self.object_type(p));
            guard += 1;
            if guard > self.object_types.len() {
                break; // 继承成环时由 validate 报错，这里只保证不死循环
            }
        }
        let mut props: Vec<Property> = Vec::new();
        for ot in chain.into_iter().rev() {
            for p in &ot.properties {
                match props.iter_mut().find(|x| x.name == p.name) {
                    Some(slot) => *slot = p.clone(),
                    None => props.push(p.clone()),
                }
            }
        }
        props
    }
}
