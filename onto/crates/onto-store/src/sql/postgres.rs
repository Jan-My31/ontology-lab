//! PostgreSQL 驱动：`postgres://user:pass@host:5432/db`。

use super::{Dialect, Param, Row, SqlDriver};
use crate::{Result, StoreError};
use postgres::types::{IsNull, ToSql, Type};
use postgres::{Client, NoTls};
use std::cell::RefCell;
use std::error::Error;

pub struct Postgres {
    client: RefCell<Client>,
    dialect: PostgresDialect,
}

pub struct PostgresDialect;

impl Postgres {
    pub fn connect(url: &str) -> Result<Self> {
        let client = Client::connect(url, NoTls).map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(Self {
            client: RefCell::new(client),
            dialect: PostgresDialect,
        })
    }
}

impl Dialect for PostgresDialect {
    fn ph(&self, n: usize) -> String {
        format!("${n}")
    }

    fn ddl(&self) -> &'static str {
        r#"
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
  id           BIGSERIAL PRIMARY KEY,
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
        "ON CONFLICT(id) DO UPDATE SET name = EXCLUDED.name, version = EXCLUDED.version, definition = EXCLUDED.definition, updated_at = EXCLUDED.updated_at"
    }

    fn unique_predicate(&self, p: usize, v: usize) -> String {
        format!("(data::jsonb ->> {}) = {}", self.ph(p), self.ph(v))
    }

    fn unique_path(&self, property: &str) -> String {
        property.to_string()
    }
}

#[derive(Debug)]
enum PgParam<'a> {
    Text(&'a str),
    Int(i64),
    Null,
}

impl ToSql for PgParam<'_> {
    fn to_sql(
        &self,
        ty: &Type,
        out: &mut postgres::types::private::BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn Error + Sync + Send>> {
        match self {
            Self::Text(s) => s.to_sql(ty, out),
            Self::Int(i) => i.to_sql(ty, out),
            Self::Null => Ok(IsNull::Yes),
        }
    }

    fn to_sql_checked(
        &self,
        ty: &Type,
        out: &mut postgres::types::private::BytesMut,
    ) -> std::result::Result<IsNull, Box<dyn Error + Sync + Send>> {
        self.to_sql(ty, out)
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

fn bind(params: &[Param]) -> Vec<PgParam<'_>> {
    params
        .iter()
        .map(|p| match p {
            Param::Text(s) => PgParam::Text(s.as_str()),
            Param::Int(i) => PgParam::Int(*i),
            Param::Null => PgParam::Null,
        })
        .collect()
}

fn refs<'a>(params: &'a [PgParam<'a>]) -> Vec<&'a (dyn ToSql + Sync)> {
    params.iter().map(|p| p as &(dyn ToSql + Sync)).collect()
}

fn cell(row: &postgres::Row, i: usize) -> Option<String> {
    if let Ok(v) = row.try_get::<_, Option<String>>(i) {
        return v;
    }
    if let Ok(v) = row.try_get::<_, Option<i64>>(i) {
        return v.map(|x| x.to_string());
    }
    if let Ok(v) = row.try_get::<_, Option<f64>>(i) {
        return v.map(|x| x.to_string());
    }
    if let Ok(v) = row.try_get::<_, Option<bool>>(i) {
        return v.map(|x| x.to_string());
    }
    None
}

impl SqlDriver for Postgres {
    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    fn execute_batch(&self, sql: &str) -> Result<()> {
        self.client
            .borrow_mut()
            .batch_execute(sql)
            .map_err(|e| StoreError::Backend(e.to_string()))
    }

    fn execute(&self, sql: &str, params: &[Param]) -> Result<u64> {
        let values = bind(params);
        self.client
            .borrow_mut()
            .execute(sql, &refs(&values))
            .map_err(|e| StoreError::Backend(e.to_string()))
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>> {
        let values = bind(params);
        let rows = self
            .client
            .borrow_mut()
            .query(sql, &refs(&values))
            .map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(rows
            .iter()
            .map(|row| (0..row.len()).map(|i| cell(row, i)).collect())
            .collect())
    }
}
