//! 关系型后端：一份 SQL 逻辑，三种方言（SQLite / PostgreSQL / MySQL）。
//!
//! 方言只管三件事：占位符写法、upsert 尾巴、JSON 取值表达式；其余逻辑（校验、唯一性、关系遍历、
//! 血缘）在这里统一实现，驱动只负责把参数绑进去、把行读出来。

#[cfg(feature = "mysql")]
pub mod mysql;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "sqlite")]
pub mod sqlite;

#[cfg(feature = "mysql")]
pub use mysql::MySql;
#[cfg(feature = "postgres")]
pub use postgres::Postgres;
#[cfg(feature = "sqlite")]
pub use sqlite::Sqlite;

use crate::{
    Backend, Data, Direction, Neighbor, OntologySummary, Provenance, Record, Relation, Result,
    StoreError, check_ontology, check_record, check_relation, data_from_json, is_effective, new_id,
    now_iso, record_from_parts, scalar_text,
};
use onto_core::{Issue, Ontology};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Text(String),
    Int(i64),
    Null,
}

impl Param {
    pub fn text(s: impl Into<String>) -> Self {
        Self::Text(s.into())
    }
    pub fn int(i: i64) -> Self {
        Self::Int(i)
    }
    pub fn opt(value: Option<&str>) -> Self {
        value.map_or(Self::Null, Self::text)
    }
}

/// 一行查询结果，列按文本读出（NULL 为 None）。
pub type Row = Vec<Option<String>>;

pub trait Dialect {
    /// 第 n 个参数的占位符（从 1 开始）。
    fn ph(&self, n: usize) -> String;
    /// 建表脚本。
    fn ddl(&self) -> &'static str;
    /// `INSERT INTO ontologies ... VALUES (...)` 之后的 upsert 尾巴。
    fn upsert_ontology(&self) -> &'static str;
    /// 唯一性判定片段：`p` 是路径占位符序号，`v` 是值占位符序号。
    fn unique_predicate(&self, p: usize, v: usize) -> String;
    /// 属性名对应的 JSON 路径。
    fn unique_path(&self, property: &str) -> String;
}

pub trait SqlDriver {
    fn dialect(&self) -> &dyn Dialect;
    fn execute_batch(&self, sql: &str) -> Result<()>;
    fn execute(&self, sql: &str, params: &[Param]) -> Result<u64>;
    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>>;
}

pub struct SqlStore<D: SqlDriver> {
    driver: D,
}

impl<D: SqlDriver> SqlStore<D> {
    pub fn new(driver: D) -> Result<Self> {
        driver.execute_batch(driver.dialect().ddl())?;
        Ok(Self { driver })
    }

    pub fn driver(&self) -> &D {
        &self.driver
    }

    fn ph(&self, n: usize) -> String {
        self.driver.dialect().ph(n)
    }

    fn query_one(&self, sql: &str, params: &[Param]) -> Result<Option<Row>> {
        Ok(self.driver.query(sql, params)?.into_iter().next())
    }

    fn col(row: &Row, i: usize) -> Result<String> {
        row.get(i)
            .and_then(Clone::clone)
            .ok_or_else(|| StoreError::Backend(format!("第 {i} 列是 NULL")))
    }

    fn load_ontology(&self, id: &str) -> Result<Ontology> {
        let sql = format!(
            "SELECT definition FROM ontologies WHERE id = {}",
            self.ph(1)
        );
        match self.query_one(&sql, &[Param::text(id)])? {
            Some(row) => serde_json::from_str(&Self::col(&row, 0)?)
                .map_err(|e| StoreError::Invalid(e.to_string())),
            None => Err(StoreError::NotFound(format!("ontology {id}"))),
        }
    }

    fn load_record(&self, ontology_id: &str, id: &str) -> Result<Record> {
        let sql = format!(
            "SELECT object_type, data, created_at, updated_at FROM records WHERE id = {} AND ontology_id = {}",
            self.ph(1),
            self.ph(2)
        );
        match self.query_one(&sql, &[Param::text(id), Param::text(ontology_id)])? {
            Some(row) => Ok(record_from_parts(
                ontology_id,
                id.to_string(),
                Self::col(&row, 0)?,
                data_from_json(&Self::col(&row, 1)?)?,
                Self::col(&row, 2)?,
                Self::col(&row, 3)?,
            )),
            None => Err(StoreError::NotFound(format!("record {id}"))),
        }
    }

    /// 唯一属性跨记录检查。`exclude` 是更新时排除自己。
    fn check_unique(
        &self,
        onto: &Ontology,
        ontology_id: &str,
        object_type: &str,
        data: &Data,
        exclude: Option<&str>,
    ) -> Result<()> {
        for p in onto.effective_properties(object_type) {
            if !p.unique {
                continue;
            }
            let Some(value) = data.get(&p.name).and_then(scalar_text) else {
                continue;
            };
            let mut params = vec![
                Param::text(ontology_id),
                Param::text(object_type),
                Param::text(self.driver.dialect().unique_path(&p.name)),
                Param::text(value.clone()),
            ];
            let mut sql = format!(
                "SELECT id FROM records WHERE ontology_id = {o} AND object_type = {t} AND {pred}",
                o = self.ph(1),
                t = self.ph(2),
                pred = self.driver.dialect().unique_predicate(3, 4),
            );
            if let Some(id) = exclude {
                params.push(Param::text(id));
                sql.push_str(&format!(" AND id <> {}", self.ph(5)));
            }
            sql.push_str(" LIMIT 1");
            if self.query_one(&sql, &params)?.is_some() {
                let label = if p.label.is_empty() {
                    p.name.clone()
                } else {
                    p.label.clone()
                };
                return Err(StoreError::Conflict {
                    code: "unique_violation".into(),
                    message: format!("{label} 已存在（{value}）"),
                });
            }
        }
        Ok(())
    }

    fn write_provenance(&self, record_id: &str, provenance: &[Provenance]) -> Result<()> {
        let now = now_iso();
        let sql = format!(
            "INSERT INTO provenance (record_id, property, source, source_field, source_value, batch_id, captured_at)
             VALUES ({}, {}, {}, {}, {}, {}, {})",
            self.ph(1),
            self.ph(2),
            self.ph(3),
            self.ph(4),
            self.ph(5),
            self.ph(6),
            self.ph(7)
        );
        for p in provenance {
            self.driver.execute(
                &sql,
                &[
                    Param::text(record_id),
                    Param::opt(p.property.as_deref()),
                    Param::text(p.source.clone()),
                    Param::opt(p.source_field.as_deref()),
                    Param::opt(p.source_value.as_deref()),
                    Param::opt(p.batch_id.as_deref()),
                    Param::text(now.clone()),
                ],
            )?;
        }
        Ok(())
    }
}

impl<D: SqlDriver> Backend for SqlStore<D> {
    fn save_ontology(&self, onto: &Ontology) -> Result<Vec<Issue>> {
        let issues = check_ontology(onto)?;
        let definition =
            serde_json::to_string(onto).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let now = now_iso();
        let sql = format!(
            "INSERT INTO ontologies (id, name, version, definition, created_at, updated_at)
             VALUES ({}, {}, {}, {}, {}, {}) {}",
            self.ph(1),
            self.ph(2),
            self.ph(3),
            self.ph(4),
            self.ph(5),
            self.ph(6),
            self.driver.dialect().upsert_ontology()
        );
        self.driver.execute(
            &sql,
            &[
                Param::text(onto.id.clone()),
                Param::text(onto.name.clone()),
                Param::text(onto.version.clone()),
                Param::text(definition),
                Param::text(now.clone()),
                Param::text(now),
            ],
        )?;
        Ok(issues)
    }

    fn get_ontology(&self, id: &str) -> Result<Ontology> {
        self.load_ontology(id)
    }

    fn list_ontologies(&self) -> Result<Vec<OntologySummary>> {
        let rows = self.driver.query(
            "SELECT id, name, version, updated_at FROM ontologies ORDER BY updated_at DESC, id",
            &[],
        )?;
        rows.iter()
            .map(|r| {
                Ok(OntologySummary {
                    id: Self::col(r, 0)?,
                    name: Self::col(r, 1)?,
                    version: Self::col(r, 2)?,
                    updated_at: Self::col(r, 3)?,
                })
            })
            .collect()
    }

    fn insert_record(
        &self,
        ontology_id: &str,
        object_type: &str,
        data: &Data,
        provenance: &[Provenance],
    ) -> Result<Record> {
        let onto = self.load_ontology(ontology_id)?;
        check_record(&onto, object_type, data)?;
        self.check_unique(&onto, ontology_id, object_type, data, None)?;
        let now = now_iso();
        let id = new_id("rec");
        let sql = format!(
            "INSERT INTO records (id, ontology_id, object_type, data, created_at, updated_at) VALUES ({}, {}, {}, {}, {}, {})",
            self.ph(1),
            self.ph(2),
            self.ph(3),
            self.ph(4),
            self.ph(5),
            self.ph(6)
        );
        self.driver.execute(
            &sql,
            &[
                Param::text(id.clone()),
                Param::text(ontology_id),
                Param::text(object_type),
                Param::text(Value::Object(data.clone()).to_string()),
                Param::text(now.clone()),
                Param::text(now.clone()),
            ],
        )?;
        self.write_provenance(&id, provenance)?;
        Ok(record_from_parts(
            ontology_id,
            id,
            object_type.to_string(),
            data.clone(),
            now.clone(),
            now,
        ))
    }

    fn get_record(&self, ontology_id: &str, id: &str) -> Result<Record> {
        self.load_record(ontology_id, id)
    }

    fn list_records(
        &self,
        ontology_id: &str,
        object_type: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<Record>> {
        let mut params = vec![Param::text(ontology_id)];
        let mut sql = format!(
            "SELECT id, object_type, data, created_at, updated_at FROM records WHERE ontology_id = {}",
            self.ph(1)
        );
        if let Some(t) = object_type {
            params.push(Param::text(t));
            sql.push_str(&format!(" AND object_type = {}", self.ph(2)));
        }
        params.push(Param::int(i64::from(limit)));
        params.push(Param::int(i64::from(offset)));
        let n = params.len();
        sql.push_str(&format!(
            " ORDER BY created_at, id LIMIT {} OFFSET {}",
            self.ph(n - 1),
            self.ph(n)
        ));
        let rows = self.driver.query(&sql, &params)?;
        rows.iter()
            .map(|r| {
                Ok(record_from_parts(
                    ontology_id,
                    Self::col(r, 0)?,
                    Self::col(r, 1)?,
                    data_from_json(&Self::col(r, 2)?)?,
                    Self::col(r, 3)?,
                    Self::col(r, 4)?,
                ))
            })
            .collect()
    }

    fn update_record(&self, ontology_id: &str, id: &str, patch: &Data) -> Result<Record> {
        let current = self.load_record(ontology_id, id)?;
        let onto = self.load_ontology(ontology_id)?;
        let mut merged = current.data.clone();
        for (k, v) in patch {
            merged.insert(k.clone(), v.clone());
        }
        check_record(&onto, &current.object_type, &merged)?;
        self.check_unique(&onto, ontology_id, &current.object_type, &merged, Some(id))?;
        let now = now_iso();
        let sql = format!(
            "UPDATE records SET data = {}, updated_at = {} WHERE id = {} AND ontology_id = {}",
            self.ph(1),
            self.ph(2),
            self.ph(3),
            self.ph(4)
        );
        self.driver.execute(
            &sql,
            &[
                Param::text(Value::Object(merged.clone()).to_string()),
                Param::text(now.clone()),
                Param::text(id),
                Param::text(ontology_id),
            ],
        )?;
        Ok(record_from_parts(
            ontology_id,
            id.to_string(),
            current.object_type,
            merged,
            current.created_at,
            now,
        ))
    }

    fn delete_record(&self, ontology_id: &str, id: &str) -> Result<bool> {
        let sql = format!(
            "DELETE FROM records WHERE id = {} AND ontology_id = {}",
            self.ph(1),
            self.ph(2)
        );
        Ok(self
            .driver
            .execute(&sql, &[Param::text(id), Param::text(ontology_id)])?
            > 0)
    }

    fn provenance(&self, record_id: &str) -> Result<Vec<Provenance>> {
        let sql = format!(
            "SELECT property, source, source_field, source_value, batch_id, captured_at
             FROM provenance WHERE record_id = {} ORDER BY id",
            self.ph(1)
        );
        let rows = self.driver.query(&sql, &[Param::text(record_id)])?;
        rows.iter()
            .map(|r| {
                Ok(Provenance {
                    property: r.first().cloned().flatten(),
                    source: Self::col(r, 1)?,
                    source_field: r.get(2).cloned().flatten(),
                    source_value: r.get(3).cloned().flatten(),
                    batch_id: r.get(4).cloned().flatten(),
                    captured_at: Self::col(r, 5)?,
                })
            })
            .collect()
    }

    fn add_relation(
        &self,
        ontology_id: &str,
        relation_type: &str,
        source_id: &str,
        target_id: &str,
        data: &Data,
    ) -> Result<Relation> {
        let onto = self.load_ontology(ontology_id)?;
        let rt = check_relation(&onto, relation_type, data)?;
        let source = self.load_record(ontology_id, source_id)?;
        let target = self.load_record(ontology_id, target_id)?;
        if source.object_type != rt.source {
            return Err(StoreError::Conflict {
                code: "relation_source_mismatch".into(),
                message: format!("源记录是 {}，关系要求 {}", source.object_type, rt.source),
            });
        }
        if target.object_type != rt.target {
            return Err(StoreError::Conflict {
                code: "relation_target_mismatch".into(),
                message: format!("目标记录是 {}，关系要求 {}", target.object_type, rt.target),
            });
        }
        let now = now_iso();
        let id = new_id("rel");
        let sql = format!(
            "INSERT INTO relations (id, ontology_id, relation_type, source_id, target_id, data, created_at)
             VALUES ({}, {}, {}, {}, {}, {}, {})",
            self.ph(1),
            self.ph(2),
            self.ph(3),
            self.ph(4),
            self.ph(5),
            self.ph(6),
            self.ph(7)
        );
        self.driver.execute(
            &sql,
            &[
                Param::text(id.clone()),
                Param::text(ontology_id),
                Param::text(relation_type),
                Param::text(source_id),
                Param::text(target_id),
                Param::text(Value::Object(data.clone()).to_string()),
                Param::text(now.clone()),
            ],
        )?;
        Ok(Relation {
            id,
            ontology_id: ontology_id.into(),
            relation_type: relation_type.into(),
            source_id: source_id.into(),
            target_id: target_id.into(),
            data: data.clone(),
            created_at: now,
        })
    }

    fn neighbors(
        &self,
        ontology_id: &str,
        record_id: &str,
        relation_type: Option<&str>,
        direction: Direction,
        as_of: Option<&str>,
    ) -> Result<Vec<Neighbor>> {
        let mut out = Vec::new();
        let dirs: Vec<Direction> = match direction {
            Direction::Both => vec![Direction::Out, Direction::In],
            d => vec![d],
        };
        for dir in dirs {
            let join_col = match dir {
                Direction::Out => "source_id",
                _ => "target_id",
            };
            let mut params = vec![Param::text(ontology_id), Param::text(record_id)];
            let mut sql = format!(
                "SELECT id, relation_type, source_id, target_id, data, created_at
                 FROM relations WHERE ontology_id = {o} AND {join_col} = {r}",
                o = self.ph(1),
                r = self.ph(2),
            );
            if let Some(t) = relation_type {
                params.push(Param::text(t));
                sql.push_str(&format!(" AND relation_type = {}", self.ph(3)));
            }
            sql.push_str(" ORDER BY created_at, id");
            for row in self.driver.query(&sql, &params)? {
                let data = data_from_json(&Self::col(&row, 4)?)?;
                if let Some(date) = as_of
                    && !is_effective(&data, date)
                {
                    continue;
                }
                let source_id = Self::col(&row, 2)?;
                let target_id = Self::col(&row, 3)?;
                let other = if dir == Direction::Out {
                    target_id.clone()
                } else {
                    source_id.clone()
                };
                out.push(Neighbor {
                    relation: Relation {
                        id: Self::col(&row, 0)?,
                        ontology_id: ontology_id.into(),
                        relation_type: Self::col(&row, 1)?,
                        source_id,
                        target_id,
                        data,
                        created_at: Self::col(&row, 5)?,
                    },
                    record: self.load_record(ontology_id, &other)?,
                });
            }
        }
        Ok(out)
    }
}
