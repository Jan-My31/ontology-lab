//! 执行账本与审批请求的 SQLite 存储。
//!
//! 账本独立于本体存储：`onto-store` 只管对象与关系，这里管「谁在什么时候用什么请求编号
//! 调了什么动作、写前写后值、失败原因、审批人」。

use onto_core::ApprovalStage;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub struct LedgerError(pub String);

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for LedgerError {}

impl From<rusqlite::Error> for LedgerError {
    fn from(e: rusqlite::Error) -> Self {
        Self(e.to_string())
    }
}

pub type LResult<T> = Result<T, LedgerError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Succeeded,
    Failed,
    Compensated,
}

impl ReceiptStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Compensated => "compensated",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "succeeded" => Self::Succeeded,
            "compensated" => Self::Compensated,
            _ => Self::Failed,
        }
    }
}

/// 一次动作执行的账本行。`request_key` 是幂等键。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub request_key: String,
    pub ontology_id: String,
    pub action_id: String,
    pub object_type: String,
    pub record_id: String,
    pub actor: String,
    pub params: Map<String, Value>,
    /// 请求指纹（动作 + 记录 + 参数），同键不同指纹判冲突。
    pub fingerprint: String,
    pub status: ReceiptStatus,
    /// 被赋值属性的改前值。
    pub before: Map<String, Value>,
    /// 写入后的目标值。
    pub after: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_approval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compensated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compensation_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
}

impl ApprovalStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "approved" => Self::Approved,
            "rejected" => Self::Rejected,
            _ => Self::Pending,
        }
    }
}

/// 一次表决记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalDecision {
    /// 表决时所在级（0 起）。
    pub stage: usize,
    pub approver: String,
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub at: String,
}

/// 审批请求：申请时拍下的改前/改后快照与审批主体。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub request_key: String,
    pub ontology_id: String,
    pub action_id: String,
    pub object_type: String,
    pub record_id: String,
    pub actor: String,
    pub params: Map<String, Value>,
    pub before: Map<String, Value>,
    pub after: Map<String, Value>,
    pub approvers: Vec<String>,
    pub status: ApprovalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
    pub created_at: String,
    /// 生效的审批阶段快照（至少 1 级；单级 `approvers` 也会归一化为 1 级）。
    #[serde(default)]
    pub stages: Vec<ApprovalStage>,
    /// 当前待表决级（0 起）。
    #[serde(default)]
    pub current_stage: usize,
    /// 已发生的表决（按时间顺序）。
    #[serde(default)]
    pub decisions: Vec<ApprovalDecision>,
    /// 当前级开始时间（UTC ISO）。
    #[serde(default)]
    pub stage_started_at: String,
    /// 当前级是否因超时升级过。
    #[serde(default)]
    pub escalated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_at: Option<String>,
}

const RECEIPT_COLS: &str = "request_key, ontology_id, action_id, object_type, record_id, actor, params, fingerprint, status, before, after, error_code, error_message, external_ref, attempts, via_approval, approved_by, created_at, updated_at, compensated_at, compensation_reason";

const APPROVAL_COLS: &str = "id, request_key, ontology_id, action_id, object_type, record_id, actor, params, before, after, approvers, status, decided_by, decided_at, decision_reason, created_at, stages, current_stage, decisions, stage_started_at, escalated, escalated_at";

/// SQLite 账本（文件或 `:memory:`）。
pub struct Ledger {
    conn: Connection,
}

impl Ledger {
    pub fn open(path: &str) -> LResult<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        migrate_approvals(&conn)?;
        Ok(Self { conn })
    }

    pub fn get_receipt(&self, request_key: &str) -> LResult<Option<Receipt>> {
        let sql = format!("SELECT {RECEIPT_COLS} FROM exec_receipts WHERE request_key = ?1");
        Ok(self
            .conn
            .query_row(&sql, params![request_key], receipt_row)
            .optional()?)
    }

    /// 写入或覆盖一条回执（同一请求编号重试时覆盖失败回执）。
    pub fn upsert_receipt(&self, r: &Receipt) -> LResult<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO exec_receipts ({RECEIPT_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)
                 ON CONFLICT(request_key) DO UPDATE SET
                   ontology_id = excluded.ontology_id, action_id = excluded.action_id,
                   object_type = excluded.object_type, record_id = excluded.record_id,
                   actor = excluded.actor, params = excluded.params, fingerprint = excluded.fingerprint,
                   status = excluded.status, before = excluded.before, after = excluded.after,
                   error_code = excluded.error_code, error_message = excluded.error_message,
                   external_ref = excluded.external_ref, attempts = excluded.attempts,
                   via_approval = excluded.via_approval, approved_by = excluded.approved_by,
                   updated_at = excluded.updated_at, compensated_at = excluded.compensated_at,
                   compensation_reason = excluded.compensation_reason"
            ),
            params![
                r.request_key,
                r.ontology_id,
                r.action_id,
                r.object_type,
                r.record_id,
                r.actor,
                serde_json::to_string(&r.params).unwrap_or_default(),
                r.fingerprint,
                r.status.as_str(),
                serde_json::to_string(&r.before).unwrap_or_default(),
                serde_json::to_string(&r.after).unwrap_or_default(),
                r.error_code,
                r.error_message,
                r.external_ref,
                r.attempts,
                r.via_approval,
                r.approved_by,
                r.created_at,
                r.updated_at,
                r.compensated_at,
                r.compensation_reason,
            ],
        )?;
        Ok(())
    }

    pub fn list_receipts(&self, ontology_id: &str) -> LResult<Vec<Receipt>> {
        let sql = format!(
            "SELECT {RECEIPT_COLS} FROM exec_receipts WHERE ontology_id = ?1 ORDER BY created_at DESC, request_key"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![ontology_id], receipt_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_approval(&self, id: &str) -> LResult<Option<ApprovalRequest>> {
        let sql = format!("SELECT {APPROVAL_COLS} FROM exec_approvals WHERE id = ?1");
        Ok(self
            .conn
            .query_row(&sql, params![id], approval_row)
            .optional()?)
    }

    pub fn get_approval_by_key(&self, request_key: &str) -> LResult<Option<ApprovalRequest>> {
        let sql = format!("SELECT {APPROVAL_COLS} FROM exec_approvals WHERE request_key = ?1");
        Ok(self
            .conn
            .query_row(&sql, params![request_key], approval_row)
            .optional()?)
    }

    pub fn insert_approval(&self, a: &ApprovalRequest) -> LResult<()> {
        self.conn.execute(
            &format!(
                "INSERT INTO exec_approvals ({APPROVAL_COLS}) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"
            ),
            params![
                a.id,
                a.request_key,
                a.ontology_id,
                a.action_id,
                a.object_type,
                a.record_id,
                a.actor,
                serde_json::to_string(&a.params).unwrap_or_default(),
                serde_json::to_string(&a.before).unwrap_or_default(),
                serde_json::to_string(&a.after).unwrap_or_default(),
                serde_json::to_string(&a.approvers).unwrap_or_default(),
                a.status.as_str(),
                a.decided_by,
                a.decided_at,
                a.decision_reason,
                a.created_at,
                serde_json::to_string(&a.stages).unwrap_or_default(),
                i64::try_from(a.current_stage).unwrap_or(i64::MAX),
                serde_json::to_string(&a.decisions).unwrap_or_default(),
                a.stage_started_at,
                if a.escalated { 1i64 } else { 0i64 },
                a.escalated_at,
            ],
        )?;
        Ok(())
    }

    pub fn save_approval(&self, a: &ApprovalRequest) -> LResult<()> {
        self.conn.execute(
            "UPDATE exec_approvals SET status = ?2, decided_by = ?3, decided_at = ?4,
             decision_reason = ?5, current_stage = ?6, decisions = ?7, stage_started_at = ?8,
             escalated = ?9, escalated_at = ?10 WHERE id = ?1",
            params![
                a.id,
                a.status.as_str(),
                a.decided_by,
                a.decided_at,
                a.decision_reason,
                i64::try_from(a.current_stage).unwrap_or(i64::MAX),
                serde_json::to_string(&a.decisions).unwrap_or_default(),
                a.stage_started_at,
                if a.escalated { 1i64 } else { 0i64 },
                a.escalated_at,
            ],
        )?;
        Ok(())
    }

    /// 待审批排前，其余按时间倒序。
    pub fn list_approvals(&self, ontology_id: &str) -> LResult<Vec<ApprovalRequest>> {
        let sql = format!(
            "SELECT {APPROVAL_COLS} FROM exec_approvals WHERE ontology_id = ?1
             ORDER BY CASE status WHEN 'pending' THEN 0 ELSE 1 END, created_at DESC, id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![ontology_id], approval_row)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// 某条记录上仍待审批的请求（有则记录处于锁定状态）。
    pub fn pending_for_record(
        &self,
        ontology_id: &str,
        record_id: &str,
    ) -> LResult<Option<ApprovalRequest>> {
        let sql = format!(
            "SELECT {APPROVAL_COLS} FROM exec_approvals
             WHERE ontology_id = ?1 AND record_id = ?2 AND status = 'pending' LIMIT 1"
        );
        Ok(self
            .conn
            .query_row(&sql, params![ontology_id, record_id], approval_row)
            .optional()?)
    }
}

fn receipt_row(row: &Row<'_>) -> rusqlite::Result<Receipt> {
    Ok(Receipt {
        request_key: row.get(0)?,
        ontology_id: row.get(1)?,
        action_id: row.get(2)?,
        object_type: row.get(3)?,
        record_id: row.get(4)?,
        actor: row.get(5)?,
        params: parse_map(row.get::<_, String>(6)?),
        fingerprint: row.get(7)?,
        status: ReceiptStatus::parse(&row.get::<_, String>(8)?),
        before: parse_map(row.get::<_, String>(9)?),
        after: parse_map(row.get::<_, String>(10)?),
        error_code: row.get(11)?,
        error_message: row.get(12)?,
        external_ref: row.get(13)?,
        attempts: row.get::<_, i64>(14)?.max(0) as u32,
        via_approval: row.get(15)?,
        approved_by: row.get(16)?,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
        compensated_at: row.get(19)?,
        compensation_reason: row.get(20)?,
    })
}

fn approval_row(row: &Row<'_>) -> rusqlite::Result<ApprovalRequest> {
    let approvers: Vec<String> =
        serde_json::from_str(&row.get::<_, String>(10)?).unwrap_or_default();
    let created_at: String = row.get(15)?;
    let mut stages: Vec<ApprovalStage> =
        serde_json::from_str(&row.get::<_, String>(16)?).unwrap_or_default();
    if stages.is_empty() {
        stages.push(ApprovalStage {
            name: String::new(),
            approvers: approvers.clone(),
            approver_roles: Vec::new(),
            timeout_seconds: None,
            escalate_to: Vec::new(),
        });
    }
    let max_stage = stages.len().saturating_sub(1);
    let raw_stage: i64 = row.get(17)?;
    let current_stage = usize::try_from(raw_stage).unwrap_or(0).min(max_stage);
    let decisions: Vec<ApprovalDecision> =
        serde_json::from_str(&row.get::<_, String>(18)?).unwrap_or_default();
    let mut stage_started_at: String = row.get(19)?;
    if stage_started_at.is_empty() {
        stage_started_at = created_at.clone();
    }
    let escalated_at: Option<String> = row.get(21)?;
    Ok(ApprovalRequest {
        id: row.get(0)?,
        request_key: row.get(1)?,
        ontology_id: row.get(2)?,
        action_id: row.get(3)?,
        object_type: row.get(4)?,
        record_id: row.get(5)?,
        actor: row.get(6)?,
        params: parse_map(row.get::<_, String>(7)?),
        before: parse_map(row.get::<_, String>(8)?),
        after: parse_map(row.get::<_, String>(9)?),
        approvers,
        status: ApprovalStatus::parse(&row.get::<_, String>(11)?),
        decided_by: row.get(12)?,
        decided_at: row.get(13)?,
        decision_reason: row.get(14)?,
        created_at,
        stages,
        current_stage,
        decisions,
        stage_started_at,
        escalated: row.get::<_, i64>(20)? != 0,
        escalated_at,
    })
}

/// 旧库补列：`exec_approvals` 增加多级会签与超时升级相关列（幂等）。
fn migrate_approvals(conn: &Connection) -> LResult<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(exec_approvals)")?;
    let existing: std::collections::HashSet<String> = stmt
        .query_map(params![], |row| row.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    let columns: [(&str, &str); 6] = [
        ("stages", "TEXT NOT NULL DEFAULT '[]'"),
        ("current_stage", "INTEGER NOT NULL DEFAULT 0"),
        ("decisions", "TEXT NOT NULL DEFAULT '[]'"),
        ("stage_started_at", "TEXT NOT NULL DEFAULT ''"),
        ("escalated", "INTEGER NOT NULL DEFAULT 0"),
        ("escalated_at", "TEXT"),
    ];
    for (name, ddl) in columns {
        if !existing.contains(name) {
            conn.execute(
                &format!("ALTER TABLE exec_approvals ADD COLUMN {name} {ddl}"),
                params![],
            )?;
        }
    }
    conn.execute(
        "UPDATE exec_approvals SET stage_started_at = created_at WHERE stage_started_at = ''",
        params![],
    )?;
    Ok(())
}

fn parse_map(text: String) -> Map<String, Value> {
    serde_json::from_str(&text).unwrap_or_default()
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS exec_receipts (
  request_key TEXT PRIMARY KEY,
  ontology_id TEXT NOT NULL,
  action_id TEXT NOT NULL,
  object_type TEXT NOT NULL,
  record_id TEXT NOT NULL,
  actor TEXT NOT NULL,
  params TEXT NOT NULL,
  fingerprint TEXT NOT NULL,
  status TEXT NOT NULL,
  before TEXT NOT NULL,
  after TEXT NOT NULL,
  error_code TEXT,
  error_message TEXT,
  external_ref TEXT,
  attempts INTEGER NOT NULL,
  via_approval TEXT,
  approved_by TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  compensated_at TEXT,
  compensation_reason TEXT
);
CREATE INDEX IF NOT EXISTS exec_receipts_by_ontology ON exec_receipts(ontology_id, created_at);
CREATE TABLE IF NOT EXISTS exec_approvals (
  id TEXT PRIMARY KEY,
  request_key TEXT NOT NULL UNIQUE,
  ontology_id TEXT NOT NULL,
  action_id TEXT NOT NULL,
  object_type TEXT NOT NULL,
  record_id TEXT NOT NULL,
  actor TEXT NOT NULL,
  params TEXT NOT NULL,
  before TEXT NOT NULL,
  after TEXT NOT NULL,
  approvers TEXT NOT NULL,
  status TEXT NOT NULL,
  decided_by TEXT,
  decided_at TEXT,
  decision_reason TEXT,
  created_at TEXT NOT NULL,
  stages TEXT NOT NULL DEFAULT '[]',
  current_stage INTEGER NOT NULL DEFAULT 0,
  decisions TEXT NOT NULL DEFAULT '[]',
  stage_started_at TEXT NOT NULL DEFAULT '',
  escalated INTEGER NOT NULL DEFAULT 0,
  escalated_at TEXT
);
CREATE INDEX IF NOT EXISTS exec_approvals_by_record ON exec_approvals(ontology_id, record_id, status);
"#;

/// 生成带前缀的唯一 id（纳秒时间戳 + 进程内计数）。
pub fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{nanos:016x}{n:04x}")
}

/// 当前 UTC 时间（秒精度，形如 `2026-12-17T12:00:00Z`）。
pub fn now_iso() -> String {
    iso_from_secs(now_unix_secs())
}

/// 当前 Unix 时间戳（秒）。
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 把 Unix 秒格式化为 UTC `YYYY-MM-DDTHH:MM:SSZ`。
pub fn iso_from_secs(secs: i64) -> String {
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

/// 解析本模块格式的 UTC 时间 `YYYY-MM-DDTHH:MM:SSZ` 为 Unix 秒；非法返回 None。
pub fn parse_iso_secs(ts: &str) -> Option<i64> {
    let bytes = ts.as_bytes();
    if bytes.len() != 20 || !ts.is_ascii() {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return None;
    }
    let year: i64 = ts.get(0..4)?.parse().ok()?;
    let month: u32 = ts.get(5..7)?.parse().ok()?;
    let day: u32 = ts.get(8..10)?.parse().ok()?;
    let hour: i64 = ts.get(11..13)?.parse().ok()?;
    let minute: i64 = ts.get(14..16)?.parse().ok()?;
    let second: i64 = ts.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    days.checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)
}

/// 当前 UTC 日期 `YYYY-MM-DD`，作为表达式的 `today`。
pub fn today_iso() -> String {
    now_iso()[..10].to_string()
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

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
