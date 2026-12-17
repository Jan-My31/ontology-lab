//! NebulaGraph 后端：对象存顶点、关系存边，经 HTTP 网关（nebula-http-gateway）执行 nGQL。
//!
//! 形状：
//! - 本体定义：`ontology` 标签的顶点，VID 为 `onto:<id>`
//! - 对象实例：`record` 标签的顶点，VID 为记录 id；属性、来源血缘以 JSON 文本存 `data` / `provenance`
//! - 关系：`rel` 边，rank 取关系 id 的 FNV-1a（与 `rust/build-ngl-rs` 的 `edgeRank` 同一算法），
//!   允许同一对顶点之间并存多条同类型关系
//!
//! 唯一性没有下推到图库：Nebula 的索引与 JSON 取值都不适合做这件事，这里按对象类型取候选后在 Rust 里比。
//! 关系上的 `valid_from` / `valid_to` 同 SQL 后端一样在 Rust 里按 as-of 过滤。

use crate::{
    Backend, Data, Direction, Neighbor, OntologySummary, Provenance, Record, Relation, Result,
    StoreError, check_ontology, check_record, check_relation, data_from_json, is_effective, new_id,
    now_iso, record_from_parts, scalar_text,
};
use onto_core::{Issue, Ontology};
use serde_json::{Value, json};

pub struct NebulaStore {
    base: String,
    user: String,
    password: String,
    space: String,
    agent: ureq::Agent,
}

impl NebulaStore {
    /// `base` 形如 `http://127.0.0.1:8080`（nebula-http-gateway 地址）。
    pub fn new(base: &str, user: &str, password: &str, space: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            user: user.to_string(),
            password: password.to_string(),
            space: space.to_string(),
            agent: ureq::Agent::new_with_defaults(),
        }
    }

    /// 建 space 与 tag/edge。space 刚建好要等心跳（约 20 秒）才能 USE，
    /// 所以这一步失败时先等一会儿再重试，或让运维预建。
    pub fn init_schema(&self) -> Result<()> {
        self.run(&format!(
            "CREATE SPACE IF NOT EXISTS {s} (partition_num=1, replica_factor=1, vid_type=FIXED_STRING(160));",
            s = self.space
        ))?;
        self.run(&format!(
            "USE {s};
             CREATE TAG IF NOT EXISTS ontology(name string, version string, definition string, created_at string, updated_at string);
             CREATE TAG IF NOT EXISTS record(ontology_id string, object_type string, data string, provenance string, created_at string, updated_at string);
             CREATE EDGE IF NOT EXISTS rel(ontology_id string, relation_type string, data string, created_at string);",
            s = self.space
        ))?;
        Ok(())
    }

    /// 执行一段 nGQL，返回第一组结果的列名与行（单元格统一转成字符串）。
    fn run(&self, nql: &str) -> Result<(Vec<String>, Vec<Vec<Option<String>>>)> {
        let url = format!("{}/api/query", self.base);
        let mut resp = self
            .agent
            .get(&url)
            .query("username", &self.user)
            .query("password", &self.password)
            .query("query", nql)
            .call()
            .map_err(|e| StoreError::Backend(format!("nebula 请求失败: {e}")))?;
        let body: Value = resp
            .body_mut()
            .read_json()
            .map_err(|e| StoreError::Backend(format!("nebula 响应不是 JSON: {e}")))?;
        if body.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
            return Err(StoreError::Backend(format!(
                "nebula 报错: {}",
                body.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误")
            )));
        }
        let Some(first) = body
            .get("data")
            .and_then(|d| d.get("results"))
            .and_then(Value::as_array)
            .and_then(|rs| rs.first())
        else {
            return Ok((Vec::new(), Vec::new()));
        };
        let columns: Vec<String> = first
            .get("columns")
            .and_then(Value::as_array)
            .map(|cs| cs.iter().map(cell_text).collect::<Vec<_>>())
            .unwrap_or_default();
        let rows = first
            .get("rows")
            .and_then(Value::as_array)
            .map(|rs| {
                rs.iter()
                    .map(|r| {
                        r.as_array()
                            .map(|cells| cells.iter().map(|c| cell_opt(c)).collect())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok((columns, rows))
    }

    fn run_in_space(&self, nql: &str) -> Result<(Vec<String>, Vec<Vec<Option<String>>>)> {
        self.run(&format!("USE {}; {nql}", self.space))
    }
}

fn cell_text(v: &Value) -> String {
    cell_opt(v).unwrap_or_default()
}

fn cell_opt(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

/// nGQL 字符串字面量转义：反斜杠、引号、换行。
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    let mut in_newlines = false;
    for c in value.chars() {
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

fn q(value: &str) -> String {
    quote(value)
}

/// 关系 id 的 FNV-1a，取 int32 正区间做 rank。
fn rank_of(id: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for ch in id.chars() {
        h = ((h ^ ch as u32) as i32).wrapping_mul(0x0100_0193) as u32;
    }
    h % 2_147_483_647
}

fn pick(row: &[Option<String>], columns: &[String], name: &str) -> Result<String> {
    let idx = columns
        .iter()
        .position(|c| c == name)
        .ok_or_else(|| StoreError::Backend(format!("结果里没有列 {name}")))?;
    row.get(idx)
        .and_then(Clone::clone)
        .ok_or_else(|| StoreError::Backend(format!("列 {name} 是 NULL")))
}

impl Backend for NebulaStore {
    fn save_ontology(&self, onto: &Ontology) -> Result<Vec<Issue>> {
        let issues = check_ontology(onto)?;
        let definition =
            serde_json::to_string(onto).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let now = now_iso();
        let existed = self.get_ontology(&onto.id).is_ok();
        let vid = format!("onto:{}", onto.id);
        let nql = if existed {
            format!(
                "UPDATE VERTEX {v} SET ontology.name = {n}, ontology.version = {ver}, ontology.definition = {d}, ontology.updated_at = {u};",
                v = q(&vid),
                n = q(&onto.name),
                ver = q(&onto.version),
                d = q(&definition),
                u = q(&now),
            )
        } else {
            format!(
                "INSERT VERTEX ontology(name, version, definition, created_at, updated_at) VALUES {v}:({n}, {ver}, {d}, {c}, {u});",
                v = q(&vid),
                n = q(&onto.name),
                ver = q(&onto.version),
                d = q(&definition),
                c = q(&now),
                u = q(&now),
            )
        };
        self.run_in_space(&nql)?;
        Ok(issues)
    }

    fn get_ontology(&self, id: &str) -> Result<Ontology> {
        let (columns, rows) = self.run_in_space(&format!(
            "FETCH PROP ON ontology {v} YIELD ontology.definition AS definition;",
            v = q(&format!("onto:{id}"))
        ))?;
        let Some(row) = rows.first() else {
            return Err(StoreError::NotFound(format!("ontology {id}")));
        };
        serde_json::from_str(&pick(row, &columns, "definition")?)
            .map_err(|e| StoreError::Invalid(e.to_string()))
    }

    fn list_ontologies(&self) -> Result<Vec<OntologySummary>> {
        let (columns, rows) = self.run_in_space(
            "MATCH (v:ontology) RETURN id(v) AS vid, v.name AS name, v.version AS version, v.updated_at AS updated_at;",
        )?;
        rows.iter()
            .map(|row| {
                let vid = pick(row, &columns, "vid")?;
                Ok(OntologySummary {
                    id: vid.strip_prefix("onto:").unwrap_or(&vid).to_string(),
                    name: pick(row, &columns, "name")?,
                    version: pick(row, &columns, "version")?,
                    updated_at: pick(row, &columns, "updated_at")?,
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
        let onto = self.get_ontology(ontology_id)?;
        check_record(&onto, object_type, data)?;
        self.check_unique(&onto, ontology_id, object_type, data, None)?;
        let now = now_iso();
        let id = new_id("rec");
        let prov =
            serde_json::to_string(provenance).map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.run_in_space(&format!(
            "INSERT VERTEX record(ontology_id, object_type, data, provenance, created_at, updated_at)
             VALUES {v}:({o}, {t}, {d}, {p}, {c}, {u});",
            v = q(&id),
            o = q(ontology_id),
            t = q(object_type),
            d = q(&Value::Object(data.clone()).to_string()),
            p = q(&prov),
            c = q(&now),
            u = q(&now),
        ))?;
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
        let (columns, rows) = self.run_in_space(&format!(
            "FETCH PROP ON record {v} YIELD id(vertex) AS id, record.object_type AS object_type, record.data AS data,
             record.created_at AS created_at, record.updated_at AS updated_at;",
            v = q(id)
        ))?;
        let Some(row) = rows.first() else {
            return Err(StoreError::NotFound(format!("record {id}")));
        };
        Ok(record_from_parts(
            ontology_id,
            pick(row, &columns, "id")?,
            pick(row, &columns, "object_type")?,
            data_from_json(&pick(row, &columns, "data")?)?,
            pick(row, &columns, "created_at")?,
            pick(row, &columns, "updated_at")?,
        ))
    }

    fn list_records(
        &self,
        ontology_id: &str,
        object_type: Option<&str>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<Record>> {
        let filter =
            object_type.map_or_else(String::new, |t| format!(" AND v.object_type == {}", q(t)));
        let (columns, rows) = self.run_in_space(&format!(
            "MATCH (v:record) WHERE v.ontology_id == {o}{f}
             RETURN id(v) AS id, v.object_type AS object_type, v.data AS data, v.created_at AS created_at, v.updated_at AS updated_at
             | ORDER BY v.created_at, id(v) | LIMIT {limit} OFFSET {offset};",
            o = q(ontology_id),
            f = filter,
        ))?;
        rows.iter()
            .map(|row| {
                Ok(record_from_parts(
                    ontology_id,
                    pick(row, &columns, "id")?,
                    pick(row, &columns, "object_type")?,
                    data_from_json(&pick(row, &columns, "data")?)?,
                    pick(row, &columns, "created_at")?,
                    pick(row, &columns, "updated_at")?,
                ))
            })
            .collect()
    }

    fn update_record(&self, ontology_id: &str, id: &str, patch: &Data) -> Result<Record> {
        let current = self.get_record(ontology_id, id)?;
        let onto = self.get_ontology(ontology_id)?;
        let mut merged = current.data.clone();
        for (k, v) in patch {
            merged.insert(k.clone(), v.clone());
        }
        check_record(&onto, &current.object_type, &merged)?;
        self.check_unique(&onto, ontology_id, &current.object_type, &merged, Some(id))?;
        let now = now_iso();
        self.run_in_space(&format!(
            "UPDATE VERTEX {v} SET record.data = {d}, record.updated_at = {u};",
            v = q(id),
            d = q(&Value::Object(merged.clone()).to_string()),
            u = q(&now),
        ))?;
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
        if self.get_record(ontology_id, id).is_err() {
            return Ok(false);
        }
        self.run_in_space(&format!("DELETE VERTEX {v} WITH EDGE;", v = q(id)))?;
        Ok(true)
    }

    fn provenance(&self, record_id: &str) -> Result<Vec<Provenance>> {
        let (columns, rows) = self.run_in_space(&format!(
            "FETCH PROP ON record {v} YIELD record.provenance AS provenance;",
            v = q(record_id)
        ))?;
        let Some(row) = rows.first() else {
            return Err(StoreError::NotFound(format!("record {record_id}")));
        };
        let text = pick(row, &columns, "provenance")?;
        serde_json::from_str(&text).map_err(|e| StoreError::Invalid(e.to_string()))
    }

    fn add_relation(
        &self,
        ontology_id: &str,
        relation_type: &str,
        source_id: &str,
        target_id: &str,
        data: &Data,
    ) -> Result<Relation> {
        let onto = self.get_ontology(ontology_id)?;
        let rt = check_relation(&onto, relation_type, data)?;
        let source = self.get_record(ontology_id, source_id)?;
        let target = self.get_record(ontology_id, target_id)?;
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
        self.run_in_space(&format!(
            "INSERT EDGE rel(ontology_id, relation_type, data, created_at) VALUES {s}->{t}@{r}:({o}, {rt}, {d}, {c});",
            s = q(source_id),
            t = q(target_id),
            r = rank_of(&id),
            o = q(ontology_id),
            rt = q(relation_type),
            d = q(&Value::Object(data.clone()).to_string()),
            c = q(&now),
        ))?;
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
            let anchor = match dir {
                Direction::Out => "id(s)",
                _ => "id(t)",
            };
            let type_filter = relation_type
                .map_or_else(String::new, |t| format!(" AND e.relation_type == {}", q(t)));
            let (columns, rows) = self.run_in_space(&format!(
                "MATCH (s)-[e:rel]->(t) WHERE {anchor} == {v} AND e.ontology_id == {o}{f}
                 RETURN id(e) AS rel_id, e.relation_type AS relation_type, id(s) AS source_id, id(t) AS target_id,
                        e.data AS rel_data, e.created_at AS rel_created_at,
                        id({other}) AS other_id, {other}.object_type AS object_type, {other}.data AS data,
                        {other}.created_at AS created_at, {other}.updated_at AS updated_at;",
                anchor = anchor,
                v = q(record_id),
                o = q(ontology_id),
                f = type_filter,
                other = if dir == Direction::Out { "t" } else { "s" },
            ))?;
            for row in rows {
                let rel_data = data_from_json(&pick(&row, &columns, "rel_data")?)?;
                if let Some(date) = as_of
                    && !is_effective(&rel_data, date)
                {
                    continue;
                }
                out.push(Neighbor {
                    relation: Relation {
                        id: pick(&row, &columns, "rel_id")?,
                        ontology_id: ontology_id.into(),
                        relation_type: pick(&row, &columns, "relation_type")?,
                        source_id: pick(&row, &columns, "source_id")?,
                        target_id: pick(&row, &columns, "target_id")?,
                        data: rel_data,
                        created_at: pick(&row, &columns, "rel_created_at")?,
                    },
                    record: record_from_parts(
                        ontology_id,
                        pick(&row, &columns, "other_id")?,
                        pick(&row, &columns, "object_type")?,
                        data_from_json(&pick(&row, &columns, "data")?)?,
                        pick(&row, &columns, "created_at")?,
                        pick(&row, &columns, "updated_at")?,
                    ),
                });
            }
        }
        Ok(out)
    }
}

impl NebulaStore {
    /// 图库里没有 JSON 唯一索引：取该对象类型的记录在 Rust 里比。
    fn check_unique(
        &self,
        onto: &Ontology,
        ontology_id: &str,
        object_type: &str,
        data: &Data,
        exclude: Option<&str>,
    ) -> Result<()> {
        let uniques: Vec<_> = onto
            .effective_properties(object_type)
            .into_iter()
            .filter(|p| p.unique)
            .collect();
        if uniques.is_empty() {
            return Ok(());
        }
        for existing in self.list_records(ontology_id, Some(object_type), 10_000, 0)? {
            if Some(existing.id.as_str()) == exclude {
                continue;
            }
            for p in &uniques {
                let Some(value) = data.get(&p.name).and_then(scalar_text) else {
                    continue;
                };
                if existing.data.get(&p.name).and_then(scalar_text).as_deref()
                    == Some(value.as_str())
                {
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
        }
        Ok(())
    }
}

/// 供调用方拼装统计用：把一行结果转成 JSON。
pub fn row_json(columns: &[String], row: &[Option<String>]) -> Value {
    let mut map = serde_json::Map::new();
    for (i, name) in columns.iter().enumerate() {
        map.insert(
            name.clone(),
            row.get(i)
                .cloned()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
    }
    Value::Object(map)
}

#[allow(dead_code)]
fn _unused() -> Value {
    json!(null)
}
