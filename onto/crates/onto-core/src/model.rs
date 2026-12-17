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

impl Ontology {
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
