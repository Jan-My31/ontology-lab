//! SQLite 驱动：默认后端，单文件、零运维，适合本机与测试。

use super::{Dialect, Param, Row, SqlDriver};
use crate::{Result, StoreError};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};

pub struct Sqlite {
    conn: Connection,
    dialect: SqliteDialect,
}

pub struct SqliteDialect;

impl Sqlite {
    /// `":memory:"` 用于测试；文件路径不存在时自动创建。
    pub fn open(path: &str) -> Result<Self> {
        let conn = Connection::open(path).map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(Self {
            conn,
            dialect: SqliteDialect,
        })
    }
}

impl Dialect for SqliteDialect {
    fn ph(&self, n: usize) -> String {
        format!("?{n}")
    }

    fn ddl(&self) -> &'static str {
        r#"
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS ontologies (
  id          TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  version     TEXT NOT NULL,
  definition  TEXT NOT NULL,
  created_at  TEXT NOT NULL,
  updated_at  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS records (
  id           TEXT PRIMARY KEY,
  ontology_id  TEXT NOT NULL REFERENCES ontologies(id) ON DELETE CASCADE,
  object_type  TEXT NOT NULL,
  data         TEXT NOT NULL,
  created_at   TEXT NOT NULL,
  updated_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS records_by_type ON records(ontology_id, object_type);
CREATE TABLE IF NOT EXISTS relations (
  id            TEXT PRIMARY KEY,
  ontology_id   TEXT NOT NULL REFERENCES ontologies(id) ON DELETE CASCADE,
  relation_type TEXT NOT NULL,
  source_id     TEXT NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  target_id     TEXT NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  data          TEXT NOT NULL,
  created_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS relations_by_source ON relations(ontology_id, relation_type, source_id);
CREATE INDEX IF NOT EXISTS relations_by_target ON relations(ontology_id, relation_type, target_id);
CREATE TABLE IF NOT EXISTS provenance (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  record_id    TEXT NOT NULL REFERENCES records(id) ON DELETE CASCADE,
  property     TEXT,
  source       TEXT NOT NULL,
  source_field TEXT,
  source_value TEXT,
  batch_id     TEXT,
  captured_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS provenance_by_record ON provenance(record_id);
"#
    }

    fn upsert_ontology(&self) -> &'static str {
        "ON CONFLICT(id) DO UPDATE SET name = excluded.name, version = excluded.version, definition = excluded.definition, updated_at = excluded.updated_at"
    }

    fn unique_predicate(&self, p: usize, v: usize) -> String {
        format!(
            "CAST(json_extract(data, {}) AS TEXT) = {}",
            self.ph(p),
            self.ph(v)
        )
    }

    fn unique_path(&self, property: &str) -> String {
        format!("$.{property}")
    }
}

fn to_sql_value(p: &Param) -> SqlValue {
    match p {
        Param::Text(s) => SqlValue::Text(s.clone()),
        Param::Int(i) => SqlValue::Integer(*i),
        Param::Null => SqlValue::Null,
    }
}

fn value_text(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    }
}

impl SqlDriver for Sqlite {
    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    fn execute_batch(&self, sql: &str) -> Result<()> {
        self.conn
            .execute_batch(sql)
            .map_err(|e| StoreError::Backend(e.to_string()))
    }

    fn execute(&self, sql: &str, params: &[Param]) -> Result<u64> {
        let values: Vec<SqlValue> = params.iter().map(to_sql_value).collect();
        self.conn
            .execute(sql, params_from_iter(values.iter()))
            .map(|n| n as u64)
            .map_err(|e| StoreError::Backend(e.to_string()))
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>> {
        let values: Vec<SqlValue> = params.iter().map(to_sql_value).collect();
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| StoreError::Backend(e.to_string()))?;
        let column_count = stmt.column_count();
        let rows = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                let mut out = Vec::with_capacity(column_count);
                for i in 0..column_count {
                    out.push(row.get_ref(i).ok().and_then(value_text));
                }
                Ok(out)
            })
            .map_err(|e| StoreError::Backend(e.to_string()))?;
        rows.collect::<std::result::Result<Vec<Row>, _>>()
            .map_err(|e| StoreError::Backend(e.to_string()))
    }
}
