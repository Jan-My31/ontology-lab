//! MySQL 驱动：`mysql://user:pass@host:3306/db`。
//!
//! MySQL 的占位符是位置参数，所以这里把 `?1`、`?2` 统一改写成 `?`，并按出现顺序绑定。
//! 库与表名在连接串里给出；JSON 列用 `LONGTEXT` 存，唯一性靠 `JSON_UNQUOTE(JSON_EXTRACT(...))`。

use super::{Dialect, Param, Row, SqlDriver};
use crate::{Result, StoreError};
use mysql::prelude::Queryable;
use mysql::{Conn, Params, Value as MyValue};
use std::cell::RefCell;

pub struct MySql {
    conn: RefCell<Conn>,
    dialect: MySqlDialect,
}

pub struct MySqlDialect;

impl MySql {
    pub fn connect(url: &str) -> Result<Self> {
        let conn = Conn::new(url).map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(Self {
            conn: RefCell::new(conn),
            dialect: MySqlDialect,
        })
    }
}

impl Dialect for MySqlDialect {
    fn ph(&self, _n: usize) -> String {
        // 位置参数：调用方保证参数按占位符出现顺序传入
        "?".to_string()
    }

    fn ddl(&self) -> &'static str {
        r#"
CREATE TABLE IF NOT EXISTS ontologies (
  id          VARCHAR(128) NOT NULL PRIMARY KEY,
  name        VARCHAR(255) NOT NULL,
  version     VARCHAR(64) NOT NULL,
  definition  LONGTEXT NOT NULL,
  created_at  VARCHAR(32) NOT NULL,
  updated_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE IF NOT EXISTS records (
  id           VARCHAR(128) NOT NULL PRIMARY KEY,
  ontology_id  VARCHAR(128) NOT NULL,
  object_type  VARCHAR(128) NOT NULL,
  data         LONGTEXT NOT NULL,
  created_at   VARCHAR(32) NOT NULL,
  updated_at   VARCHAR(32) NOT NULL,
  KEY records_by_type (ontology_id, object_type),
  CONSTRAINT fk_records_ontology FOREIGN KEY (ontology_id) REFERENCES ontologies(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE IF NOT EXISTS relations (
  id            VARCHAR(128) NOT NULL PRIMARY KEY,
  ontology_id   VARCHAR(128) NOT NULL,
  relation_type VARCHAR(128) NOT NULL,
  source_id     VARCHAR(128) NOT NULL,
  target_id     VARCHAR(128) NOT NULL,
  data          LONGTEXT NOT NULL,
  created_at    VARCHAR(32) NOT NULL,
  KEY relations_by_source (ontology_id, relation_type, source_id),
  KEY relations_by_target (ontology_id, relation_type, target_id),
  CONSTRAINT fk_relations_source FOREIGN KEY (source_id) REFERENCES records(id) ON DELETE CASCADE,
  CONSTRAINT fk_relations_target FOREIGN KEY (target_id) REFERENCES records(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE IF NOT EXISTS provenance (
  id           BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,
  record_id    VARCHAR(128) NOT NULL,
  property     VARCHAR(128) NULL,
  source       VARCHAR(255) NOT NULL,
  source_field VARCHAR(255) NULL,
  source_value TEXT NULL,
  batch_id     VARCHAR(128) NULL,
  captured_at  VARCHAR(32) NOT NULL,
  KEY provenance_by_record (record_id),
  CONSTRAINT fk_provenance_record FOREIGN KEY (record_id) REFERENCES records(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
"#
    }

    fn upsert_ontology(&self) -> &'static str {
        "ON DUPLICATE KEY UPDATE name = VALUES(name), version = VALUES(version), definition = VALUES(definition), updated_at = VALUES(updated_at)"
    }

    fn unique_predicate(&self, p: usize, v: usize) -> String {
        format!(
            "JSON_UNQUOTE(JSON_EXTRACT(data, {})) = {}",
            self.ph(p),
            self.ph(v)
        )
    }

    fn unique_path(&self, property: &str) -> String {
        format!("$.{property}")
    }
}

/// 把 `?N` 改写成 `?`，并把参数按占位符序号排好（重复使用的序号会重复绑定）。
fn rewrite(sql: &str, params: &[Param]) -> (String, Vec<MyValue>) {
    let mut out = String::with_capacity(sql.len());
    let mut ordered: Vec<MyValue> = Vec::new();
    let bytes: Vec<char> = sql.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '?' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            let mut n = 0usize;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                n = n * 10 + bytes[j].to_digit(10).unwrap_or(0) as usize;
                j += 1;
            }
            out.push('?');
            match params.get(n.saturating_sub(1)) {
                Some(Param::Text(s)) => ordered.push(MyValue::Bytes(s.clone().into_bytes())),
                Some(Param::Int(v)) => ordered.push(MyValue::Int(*v)),
                Some(Param::Null) | None => ordered.push(MyValue::NULL),
            }
            i = j;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    (out, ordered)
}

fn cell(value: &MyValue) -> Option<String> {
    match value {
        MyValue::NULL => None,
        MyValue::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
        MyValue::Int(i) => Some(i.to_string()),
        MyValue::UInt(u) => Some(u.to_string()),
        MyValue::Float(f) => Some(f.to_string()),
        MyValue::Double(d) => Some(d.to_string()),
        other => Some(format!("{other:?}")),
    }
}

impl SqlDriver for MySql {
    fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    fn execute_batch(&self, sql: &str) -> Result<()> {
        let mut conn = self.conn.borrow_mut();
        for stmt in sql.split(';') {
            if stmt.trim().is_empty() {
                continue;
            }
            conn.query_drop(stmt)
                .map_err(|e| StoreError::Backend(e.to_string()))?;
        }
        Ok(())
    }

    fn execute(&self, sql: &str, params: &[Param]) -> Result<u64> {
        let (sql, values) = rewrite(sql, params);
        self.conn
            .borrow_mut()
            .exec_iter(&sql, Params::Positional(values))
            .map(|res| res.affected_rows())
            .map_err(|e| StoreError::Backend(e.to_string()))
    }

    fn query(&self, sql: &str, params: &[Param]) -> Result<Vec<Row>> {
        let (sql, values) = rewrite(sql, params);
        let mut conn = self.conn.borrow_mut();
        let rows: Vec<mysql::Row> = conn
            .exec(&sql, Params::Positional(values))
            .map_err(|e| StoreError::Backend(e.to_string()))?;
        Ok(rows
            .iter()
            .map(|row| {
                (0..row.len())
                    .map(|i| row.as_ref(i).and_then(cell))
                    .collect()
            })
            .collect())
    }
}
