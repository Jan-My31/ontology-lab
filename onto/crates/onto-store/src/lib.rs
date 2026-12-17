//! 本体存储：把本体定义、对象实例、关系与来源血缘落到可替换的后端。
//!
//! 对应 qOntology 的「对象与知识服务」与「检查质量与追溯来源」：
//! 实例写入前过 `onto-core` 的字段校验，唯一性在存储层落，属性可以带来源记录。
//!
//! 后端可插拔：关系型走 [`sql::SqlStore`]（SQLite / PostgreSQL / MySQL 各是一个驱动），
//! 图库走 `nebula::NebulaStore`。调用方只认 [`Backend`]。

#[cfg(feature = "nebula")]
pub mod nebula;
pub mod sql;

use onto_core::{Issue, Ontology, Severity, validate, validate_record, validate_relation_record};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Data = Map<String, Value>;

#[derive(Debug)]
pub enum StoreError {
    /// 驱动或网络层的错误。
    Backend(String),
    Invalid(String),
    NotFound(String),
    Conflict {
        code: String,
        message: String,
    },
    /// 模型或记录没通过校验。
    Issues(Vec<Issue>),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(m) => write!(f, "backend: {m}"),
            Self::Invalid(m) => write!(f, "invalid: {m}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Conflict { code, message } => write!(f, "{code}: {message}"),
            Self::Issues(issues) => {
                let text: Vec<String> = issues
                    .iter()
                    .map(|i| format!("{} {}", i.path, i.message))
                    .collect();
                write!(f, "validation failed: {}", text.join("; "))
            }
        }
    }
}

impl std::error::Error for StoreError {}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub ontology_id: String,
    pub object_type: String,
    pub data: Data,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    pub id: String,
    pub ontology_id: String,
    pub relation_type: String,
    pub source_id: String,
    pub target_id: String,
    pub data: Data,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provenance {
    /// 属性名；为空表示整条记录的来源。
    #[serde(default)]
    pub property: Option<String>,
    /// 来源系统或文件，如 `erp`、`doc:合同.pdf`。
    pub source: String,
    #[serde(default)]
    pub source_field: Option<String>,
    #[serde(default)]
    pub source_value: Option<String>,
    /// 构建批次，用于回溯哪一次同步写进来的。
    #[serde(default)]
    pub batch_id: Option<String>,
    /// 采集时间由存储在写入时打点；调用方不传也可以。
    #[serde(default)]
    pub captured_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Out,
    In,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Neighbor {
    pub relation: Relation,
    pub record: Record,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OntologySummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub updated_at: String,
}

/// 存储后端。关系型与图库实现同一套语义：校验在 `onto-core`，唯一性与关系遍历在实现里。
pub trait Backend {
    /// 保存本体。结构校验有 error 就不落库；返回的 warning 供调用方提示。
    fn save_ontology(&self, onto: &Ontology) -> Result<Vec<Issue>>;
    fn get_ontology(&self, id: &str) -> Result<Ontology>;
    fn list_ontologies(&self) -> Result<Vec<OntologySummary>>;

    fn insert_record(
        &self,
        ontology_id: &str,
        object_type: &str,
        data: &Data,
        provenance: &[Provenance],
    ) -> Result<Record>;
    fn get_record(&self, ontology_id: &str, id: &str) -> Result<Record>;
    fn list_records(
        &self,
        ontology_id: &str,
        object_type: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<Record>>;
    /// 局部更新：只覆盖 patch 里的键，合并后整体重校验。
    fn update_record(&self, ontology_id: &str, id: &str, patch: &Data) -> Result<Record>;
    fn delete_record(&self, ontology_id: &str, id: &str) -> Result<bool>;
    fn provenance(&self, record_id: &str) -> Result<Vec<Provenance>>;

    fn add_relation(
        &self,
        ontology_id: &str,
        relation_type: &str,
        source_id: &str,
        target_id: &str,
        data: &Data,
    ) -> Result<Relation>;
    /// 关系遍历。`as_of` 按关系属性 `valid_from` / `valid_to` 过滤：闭区间，空的 `valid_to` 视为至今。
    fn neighbors(
        &self,
        ontology_id: &str,
        record_id: &str,
        relation_type: Option<&str>,
        direction: Direction,
        as_of: Option<&str>,
    ) -> Result<Vec<Neighbor>>;
}

pub(crate) static COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn new_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{nanos:016x}{n:04x}")
}

/// UTC 时间，形如 `2026-12-17T12:00:00Z`。不引时间库，按公历换算。
pub(crate) fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    iso_from_unix(secs)
}

pub(crate) fn iso_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Howard Hinnant 的 days→civil 算法。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub(crate) fn errors_only(issues: &[Issue]) -> bool {
    issues.iter().any(|i| i.severity == Severity::Error)
}

pub(crate) fn data_from_json(text: &str) -> Result<Data> {
    serde_json::from_str::<Data>(text)
        .map_err(|e| StoreError::Invalid(format!("data 不是对象: {e}")))
}

/// 关系在 `date` 是否有效：`valid_from` 缺失或 ≤ date，且 `valid_to` 缺失或 ≥ date。
pub(crate) fn is_effective(data: &Data, date: &str) -> bool {
    let from = data.get("valid_from").and_then(Value::as_str);
    let to = data.get("valid_to").and_then(Value::as_str);
    let started = from.is_none_or(|f| f.is_empty() || f <= date);
    let not_ended = to.is_none_or(|t| t.is_empty() || t >= date);
    started && not_ended
}

/// 唯一性比较用的标量文本：字符串取本身，数字与布尔取字面量，其余不参与唯一索引。
pub(crate) fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 写入前后的公共检查：模型校验、记录校验、关系两端类型。返回要落库的内容。
pub(crate) fn check_record(onto: &Ontology, object_type: &str, data: &Data) -> Result<()> {
    let issues = validate_record(onto, object_type, data);
    if errors_only(&issues) {
        return Err(StoreError::Issues(issues));
    }
    Ok(())
}

pub(crate) fn check_relation(
    onto: &Ontology,
    relation_type: &str,
    data: &Data,
) -> Result<onto_core::RelationType> {
    let Some(rt) = onto.relation_type(relation_type) else {
        return Err(StoreError::NotFound(format!(
            "relation_type {relation_type}"
        )));
    };
    let issues = validate_relation_record(onto, relation_type, data);
    if errors_only(&issues) {
        return Err(StoreError::Issues(issues));
    }
    Ok(rt.clone())
}

pub(crate) fn check_ontology(onto: &Ontology) -> Result<Vec<Issue>> {
    let issues = validate(onto);
    if errors_only(&issues) {
        return Err(StoreError::Issues(issues));
    }
    Ok(issues)
}

pub(crate) fn record_from_parts(
    ontology_id: &str,
    id: String,
    object_type: String,
    data: Data,
    created_at: String,
    updated_at: String,
) -> Record {
    Record {
        id,
        ontology_id: ontology_id.into(),
        object_type,
        data,
        created_at,
        updated_at,
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::sql::{SqlStore, Sqlite};
    use super::*;
    use onto_core::{Cardinality, DataType, ObjectType, Property, RelationType};

    fn prop(name: &str, data_type: DataType) -> Property {
        Property {
            name: name.into(),
            label: name.into(),
            data_type,
            ..Default::default()
        }
    }

    fn demo() -> Ontology {
        Ontology {
            id: "onto_demo".into(),
            name: "组织与任职".into(),
            version: "1.0.0".into(),
            object_types: vec![
                ObjectType {
                    id: "person".into(),
                    name: "Person".into(),
                    properties: vec![Property {
                        required: true,
                        unique: true,
                        ..prop("name", DataType::String)
                    }],
                    ..Default::default()
                },
                ObjectType {
                    id: "org".into(),
                    name: "Organization".into(),
                    properties: vec![Property {
                        required: true,
                        ..prop("name", DataType::String)
                    }],
                    ..Default::default()
                },
            ],
            relation_types: vec![RelationType {
                id: "serves".into(),
                name: "serves".into(),
                label: "任职".into(),
                source: "person".into(),
                target: "org".into(),
                cardinality: Cardinality::ManyToOne,
                properties: vec![
                    Property {
                        required: true,
                        ..prop("duty", DataType::String)
                    },
                    prop("valid_from", DataType::Date),
                    prop("valid_to", DataType::Date),
                ],
            }],
            ..Default::default()
        }
    }

    fn data(v: Value) -> Data {
        v.as_object().unwrap().clone()
    }

    fn store() -> SqlStore<Sqlite> {
        let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
        store.save_ontology(&demo()).unwrap();
        store
    }

    #[test]
    fn save_and_load_ontology() {
        let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
        store.save_ontology(&demo()).unwrap();
        assert_eq!(store.get_ontology("onto_demo").unwrap(), demo());
        assert_eq!(store.list_ontologies().unwrap().len(), 1);
    }

    #[test]
    fn invalid_ontology_is_not_saved() {
        let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
        let mut onto = demo();
        onto.relation_types[0].source = "ghost".into();
        assert!(matches!(
            store.save_ontology(&onto),
            Err(StoreError::Issues(_))
        ));
        assert!(matches!(
            store.get_ontology("onto_demo"),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn record_validation_blocks_bad_writes() {
        let store = store();
        let err = store
            .insert_record("onto_demo", "person", &data(serde_json::json!({})), &[])
            .unwrap_err();
        assert!(matches!(err, StoreError::Issues(_)));
    }

    #[test]
    fn unique_property_is_enforced_across_records() {
        let store = store();
        store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "张维明"})),
                &[],
            )
            .unwrap();
        let err = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "张维明"})),
                &[],
            )
            .unwrap_err();
        match err {
            StoreError::Conflict { code, .. } => assert_eq!(code, "unique_violation"),
            other => panic!("unexpected: {other}"),
        }
    }

    #[test]
    fn unique_property_allows_different_values() {
        let store = store();
        store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "张维明"})),
                &[],
            )
            .unwrap();
        store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "王琳"})),
                &[],
            )
            .unwrap();
        assert_eq!(
            store
                .list_records("onto_demo", Some("person"), 10, 0)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn update_merges_patch_and_keeps_self_unique() {
        let store = store();
        let p = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "王琳", "note": "x"})),
                &[],
            )
            .unwrap();
        let updated = store
            .update_record("onto_demo", &p.id, &data(serde_json::json!({"note": "y"})))
            .unwrap();
        assert_eq!(updated.data["name"], "王琳");
        assert_eq!(updated.data["note"], "y");
    }

    #[test]
    fn provenance_is_stored_per_property() {
        let store = store();
        let p = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "李振国"})),
                &[Provenance {
                    property: Some("name".into()),
                    source: "erp".into(),
                    source_field: Some("EMP_NAME".into()),
                    source_value: Some("李振国".into()),
                    batch_id: Some("batch-1".into()),
                    captured_at: String::new(),
                }],
            )
            .unwrap();
        let prov = store.provenance(&p.id).unwrap();
        assert_eq!(prov.len(), 1);
        assert_eq!(prov[0].source, "erp");
        assert_eq!(prov[0].batch_id.as_deref(), Some("batch-1"));
    }

    #[test]
    fn relation_endpoints_must_match_types() {
        let store = store();
        let p = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "A"})),
                &[],
            )
            .unwrap();
        let o = store
            .insert_record(
                "onto_demo",
                "org",
                &data(serde_json::json!({"name": "B"})),
                &[],
            )
            .unwrap();
        let err = store
            .add_relation(
                "onto_demo",
                "serves",
                &o.id,
                &p.id,
                &data(serde_json::json!({"duty": "工程师"})),
            )
            .unwrap_err();
        assert!(matches!(err, StoreError::Conflict { .. }));
    }

    #[test]
    fn neighbors_respect_as_of_window() {
        let store = store();
        let p = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "张维明"})),
                &[],
            )
            .unwrap();
        let o1 = store
            .insert_record(
                "onto_demo",
                "org",
                &data(serde_json::json!({"name": "研发部"})),
                &[],
            )
            .unwrap();
        let o2 = store
            .insert_record(
                "onto_demo",
                "org",
                &data(serde_json::json!({"name": "运营部"})),
                &[],
            )
            .unwrap();
        store
            .add_relation(
                "onto_demo",
                "serves",
                &p.id,
                &o1.id,
                &data(serde_json::json!({"duty": "工程师", "valid_from": "2020-01-01", "valid_to": "2023-12-31"})),
            )
            .unwrap();
        store
            .add_relation(
                "onto_demo",
                "serves",
                &p.id,
                &o2.id,
                &data(serde_json::json!({"duty": "总监", "valid_from": "2024-01-01"})),
            )
            .unwrap();

        let at_2022 = store
            .neighbors(
                "onto_demo",
                &p.id,
                Some("serves"),
                Direction::Out,
                Some("2022-06-01"),
            )
            .unwrap();
        assert_eq!(at_2022.len(), 1);
        assert_eq!(at_2022[0].record.data["name"], "研发部");

        let at_2026 = store
            .neighbors(
                "onto_demo",
                &p.id,
                Some("serves"),
                Direction::Out,
                Some("2026-12-17"),
            )
            .unwrap();
        assert_eq!(at_2026.len(), 1);
        assert_eq!(at_2026[0].record.data["name"], "运营部");

        assert_eq!(
            store
                .neighbors("onto_demo", &p.id, None, Direction::Out, None)
                .unwrap()
                .len(),
            2
        );
        let inbound = store
            .neighbors("onto_demo", &o2.id, None, Direction::In, None)
            .unwrap();
        assert_eq!(inbound.len(), 1);
        assert_eq!(inbound[0].record.data["name"], "张维明");
    }

    #[test]
    fn deleting_a_record_removes_its_relations() {
        let store = store();
        let p = store
            .insert_record(
                "onto_demo",
                "person",
                &data(serde_json::json!({"name": "A"})),
                &[],
            )
            .unwrap();
        let o = store
            .insert_record(
                "onto_demo",
                "org",
                &data(serde_json::json!({"name": "B"})),
                &[],
            )
            .unwrap();
        store
            .add_relation(
                "onto_demo",
                "serves",
                &p.id,
                &o.id,
                &data(serde_json::json!({"duty": "工程师"})),
            )
            .unwrap();
        assert!(store.delete_record("onto_demo", &p.id).unwrap());
        assert!(
            store
                .neighbors("onto_demo", &o.id, None, Direction::Both, None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn iso_time_conversion_is_correct() {
        assert_eq!(iso_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_from_unix(1_767_225_600), "2026-01-01T00:00:00Z");
    }
}
