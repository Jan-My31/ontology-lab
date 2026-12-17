use onto_core::Ontology;
use onto_exec::ledger::{ApprovalRequest, ApprovalStatus, Ledger, ReceiptStatus, new_id};
use onto_exec::{ApprovalResult, ExecError, ExecOutcome, ExecuteRequest, Executor};
use onto_store::Backend;
use onto_store::sql::{SqlStore, Sqlite};
use serde_json::{Map, Value, json};

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn ontology(approval: Value) -> Ontology {
    serde_json::from_value(json!({
        "id": "onto_order",
        "name": "订单交付",
        "version": "1.0.0",
        "object_types": [{
            "id": "order",
            "name": "Order",
            "properties": [
                {"name": "name", "data_type": "string", "required": true},
                {"name": "promised_date", "data_type": "date"},
                {"name": "note", "data_type": "text"}
            ]
        }],
        "actions": [{
            "id": "request_extension",
            "name": "requestExtension",
            "object_type": "order",
            "params": [{"name": "new_date", "data_type": "date", "required": true}],
            "assignments": [
                {"property": "promised_date", "expression": "params.new_date"},
                {"property": "note", "expression": "\"申请改期\""}
            ],
            "approval": approval
        }]
    }))
    .unwrap()
}

struct Harness {
    store: SqlStore<Sqlite>,
    exec: Executor,
    onto: Ontology,
    record: String,
}

impl Harness {
    fn new(approval: Value) -> Self {
        let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
        let onto = ontology(approval);
        store.save_ontology(&onto).unwrap();
        let record = store
            .insert_record(
                &onto.id,
                "order",
                &obj(json!({"name": "SO-1", "promised_date": "2027-01-10"})),
                &[],
            )
            .unwrap()
            .id;
        let exec = Executor::new(Ledger::open(":memory:").unwrap());
        Self {
            store,
            exec,
            onto,
            record,
        }
    }

    fn request(&self, key: &str) -> ApprovalRequest {
        let params = obj(json!({"new_date": "2027-02-10"}));
        let out = self
            .exec
            .execute(
                &self.store,
                &self.onto,
                &ExecuteRequest {
                    action_id: "request_extension",
                    record_id: &self.record,
                    params: &params,
                    request_key: key,
                    actor: "alice",
                    as_agent: false,
                },
            )
            .unwrap();
        match out {
            ExecOutcome::AwaitingApproval { approval, .. } => approval,
            other => panic!("expected awaiting approval, got {other:?}"),
        }
    }

    fn approve(
        &self,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalResult, ExecError> {
        self.exec
            .approve(&self.store, &self.onto.id, approval_id, approver, note)
    }

    fn reject(
        &self,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalRequest, ExecError> {
        self.exec.reject(&self.onto.id, approval_id, approver, note)
    }

    fn promised_date(&self) -> Value {
        self.store
            .get_record(&self.onto.id, &self.record)
            .unwrap()
            .data
            .get("promised_date")
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn lock_code(&self) -> Option<String> {
        self.exec
            .check_unlocked(&self.onto.id, &self.record)
            .err()
            .map(|e| e.code)
    }
}

#[test]
fn staged_approval_advances_only_after_each_stage() {
    let h = Harness::new(json!({
        "when": "true",
        "stages": [
            {"name": "leader", "approvers": ["lead"]},
            {"name": "head", "approvers": ["head"]}
        ]
    }));
    let approval = h.request("A1");
    assert_eq!(approval.status, ApprovalStatus::Pending);
    assert_eq!(approval.stages.len(), 2);
    assert_eq!(approval.current_stage, 0);
    assert_eq!(approval.approvers, vec!["lead".to_string()]);
    assert!(approval.decisions.is_empty());
    assert!(!approval.escalated);

    // 第二级的审批人不能在 0 级提前表决
    let err = h.approve(&approval.id, "head", None).unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "NOT_AN_APPROVER");

    // 0 级通过：仅推进审批单，不写记录、不出回执、不释放锁
    let stage1 = h.approve(&approval.id, "lead", Some("一级同意")).unwrap();
    assert!(stage1.pending);
    assert!(stage1.receipt.is_none());
    assert_eq!(stage1.approval.status, ApprovalStatus::Pending);
    assert_eq!(stage1.approval.current_stage, 1);
    assert_eq!(stage1.approval.decisions.len(), 1);
    assert_eq!(stage1.approval.decisions[0].stage, 0);
    assert_eq!(stage1.approval.decisions[0].approver, "lead");
    assert!(stage1.approval.decisions[0].approved);
    assert_eq!(
        stage1.approval.decisions[0].note.as_deref(),
        Some("一级同意")
    );
    assert_eq!(h.promised_date(), json!("2027-01-10"));
    assert_eq!(h.lock_code().as_deref(), Some("RECORD_LOCKED"));
    assert!(h.exec.list_receipts(&h.onto.id).unwrap().is_empty());

    // 0 级的 lead 不能在 1 级再次表决
    let err = h.approve(&approval.id, "lead", None).unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "NOT_AN_APPROVER");

    // 最后一级通过：写记录、生成回执、解锁
    let done = h.approve(&approval.id, "head", Some("终审同意")).unwrap();
    assert!(!done.pending);
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decided_by.as_deref(), Some("head"));
    assert_eq!(done.approval.decision_reason.as_deref(), Some("终审同意"));
    assert_eq!(done.approval.decisions.len(), 2);
    assert_eq!(done.approval.decisions[1].stage, 1);
    assert_eq!(done.approval.decisions[1].approver, "head");
    assert!(done.approval.decisions[1].approved);
    let receipt = done.receipt.as_ref().expect("final stage writes receipt");
    assert_eq!(receipt.status, ReceiptStatus::Succeeded);
    assert_eq!(receipt.via_approval.as_deref(), Some(approval.id.as_str()));
    assert_eq!(receipt.approved_by.as_deref(), Some("head"));
    assert_eq!(receipt.attempts, 1);
    assert_eq!(receipt.before["promised_date"], "2027-01-10");
    assert_eq!(receipt.after["promised_date"], "2027-02-10");
    assert_eq!(h.promised_date(), json!("2027-02-10"));
    assert_eq!(h.lock_code(), None);
}

#[test]
fn duplicate_approver_cannot_vote_twice() {
    let h = Harness::new(json!({
        "when": "true",
        "stages": [
            {"approvers": ["boss"]},
            {"approvers": ["boss", "deputy"]}
        ]
    }));
    let approval = h.request("B1");
    let first = h.approve(&approval.id, "boss", None).unwrap();
    assert!(first.pending);
    assert!(first.receipt.is_none());
    assert_eq!(first.approval.current_stage, 1);
    assert_eq!(h.promised_date(), json!("2027-01-10"));

    // 同一人跨级重复表决被拒绝，且不推进
    let err = h.approve(&approval.id, "boss", None).unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "APPROVER_ALREADY_DECIDED");
    let still = h.exec.ledger().get_approval(&approval.id).unwrap().unwrap();
    assert_eq!(still.current_stage, 1);
    assert_eq!(still.decisions.len(), 1);
    assert_eq!(h.promised_date(), json!("2027-01-10"));

    // 本级另一位审批人可以完成最后一级
    let done = h.approve(&approval.id, "deputy", Some("副职同意")).unwrap();
    assert!(!done.pending);
    assert!(done.receipt.is_some());
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decisions.len(), 2);
    assert_eq!(done.approval.decisions[1].approver, "deputy");
    assert_eq!(
        done.receipt.as_ref().unwrap().approved_by.as_deref(),
        Some("deputy")
    );
    assert_eq!(h.promised_date(), json!("2027-02-10"));
}

#[test]
fn rejection_at_later_stage_releases_lock() {
    let h = Harness::new(json!({
        "when": "true",
        "stages": [
            {"approvers": ["lead"]},
            {"approvers": ["head"]}
        ]
    }));
    let approval = h.request("C1");
    let first = h.approve(&approval.id, "lead", None).unwrap();
    assert!(first.pending);
    assert_eq!(first.approval.current_stage, 1);

    let rejected = h.reject(&approval.id, "head", Some("不同意延期")).unwrap();
    assert_eq!(rejected.status, ApprovalStatus::Rejected);
    assert_eq!(rejected.decided_by.as_deref(), Some("head"));
    assert_eq!(rejected.decision_reason.as_deref(), Some("不同意延期"));
    assert_eq!(rejected.decisions.len(), 2);
    assert_eq!(rejected.decisions[1].stage, 1);
    assert_eq!(rejected.decisions[1].approver, "head");
    assert!(!rejected.decisions[1].approved);
    assert_eq!(rejected.decisions[1].note.as_deref(), Some("不同意延期"));
    assert_eq!(h.promised_date(), json!("2027-01-10"));
    assert_eq!(h.lock_code(), None);
    assert!(h.exec.list_receipts(&h.onto.id).unwrap().is_empty());

    // 结论已定后不能再批准或驳回
    assert_eq!(
        h.approve(&approval.id, "head", None).unwrap_err().code,
        "APPROVAL_ALREADY_DECIDED"
    );
    assert_eq!(
        h.reject(&approval.id, "lead", None).unwrap_err().code,
        "APPROVAL_ALREADY_DECIDED"
    );
}

#[test]
fn timeout_escalates_current_stage_approvers() {
    let approval_policy = json!({
        "when": "true",
        "stages": [{
            "approvers": ["lead"],
            "timeout_seconds": 1,
            "escalate_to": ["head"]
        }]
    });
    let h = Harness::new(approval_policy);
    let first = h.request("D1");
    assert!(!first.escalated);

    // 未超时前 head 不是审批人
    let err = h.approve(&first.id, "head", None).unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "NOT_AN_APPROVER");

    std::thread::sleep(std::time::Duration::from_millis(1200));
    let listed = h.exec.list_approvals(&h.onto.id).unwrap();
    let escalated = listed
        .iter()
        .find(|a| a.id == first.id)
        .expect("approval listed");
    assert!(escalated.escalated);
    assert!(escalated.escalated_at.is_some());
    assert_eq!(escalated.status, ApprovalStatus::Pending);
    assert_eq!(escalated.current_stage, 0);

    // 升级后追加的审批人可批准最后一级
    let done = h.approve(&first.id, "head", Some("超时代批")).unwrap();
    assert!(!done.pending);
    assert!(done.receipt.is_some());
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decided_by.as_deref(), Some("head"));
    assert_eq!(
        done.receipt.as_ref().unwrap().approved_by.as_deref(),
        Some("head")
    );
    assert_eq!(h.promised_date(), json!("2027-02-10"));

    // 升级后原审批人仍在本级有效名单内（并集）
    let second = h.request("D2");
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let listed = h.exec.list_approvals(&h.onto.id).unwrap();
    let escalated = listed
        .iter()
        .find(|a| a.id == second.id)
        .expect("approval listed");
    assert!(escalated.escalated);
    let done2 = h.approve(&second.id, "lead", None).unwrap();
    assert!(!done2.pending);
    assert!(done2.receipt.is_some());
    assert_eq!(done2.approval.status, ApprovalStatus::Approved);
    assert_eq!(
        done2.receipt.as_ref().unwrap().approved_by.as_deref(),
        Some("lead")
    );
}

#[test]
fn single_stage_policy_normalizes_to_one_stage() {
    let h = Harness::new(json!({
        "when": "true",
        "approvers": ["delivery_head"]
    }));
    let approval = h.request("S1");
    assert_eq!(approval.stages.len(), 1);
    assert_eq!(
        approval.stages[0].approvers,
        vec!["delivery_head".to_string()]
    );
    assert_eq!(approval.approvers, vec!["delivery_head".to_string()]);
    assert_eq!(approval.current_stage, 0);
    assert_eq!(approval.stage_started_at, approval.created_at);
    assert!(approval.decisions.is_empty());
    assert!(approval.stages[0].timeout_seconds.is_none());
    assert!(!approval.escalated);

    let err = h.approve(&approval.id, "bob", None).unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "NOT_AN_APPROVER");

    let done = h.approve(&approval.id, "delivery_head", None).unwrap();
    assert!(!done.pending);
    assert!(done.receipt.is_some());
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decisions.len(), 1);
    assert_eq!(h.promised_date(), json!("2027-02-10"));

    // 单级同样可驳回
    let second = h.request("S2");
    let err = h.reject(&second.id, "bob", None).unwrap_err();
    assert_eq!(err.code, "NOT_AN_APPROVER");
    let rejected = h.reject(&second.id, "delivery_head", Some("不批")).unwrap();
    assert_eq!(rejected.status, ApprovalStatus::Rejected);
    assert_eq!(rejected.decision_reason.as_deref(), Some("不批"));
    assert_eq!(rejected.decisions.len(), 1);
    assert!(!rejected.decisions[0].approved);
    assert_eq!(h.lock_code(), None);
    assert_eq!(h.promised_date(), json!("2027-02-10"));
}

struct TempDb(std::path::PathBuf);

impl TempDb {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("onto_old_ledger_{}.db", new_id("t")));
        Self(path)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
        let _ = std::fs::remove_file(format!("{}-shm", self.0.display()));
    }
}

const OLD_APPROVALS_SCHEMA: &str = r#"
CREATE TABLE exec_approvals (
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
  created_at TEXT NOT NULL
);
"#;

#[test]
fn old_ledger_schema_migrates_on_open() {
    let db = TempDb::new();
    let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
    let onto = ontology(json!({"when": "true", "approvers": ["head"]}));
    store.save_ontology(&onto).unwrap();
    let record = store
        .insert_record(
            &onto.id,
            "order",
            &obj(json!({"name": "SO-1", "promised_date": "2027-01-10"})),
            &[],
        )
        .unwrap()
        .id;

    // 手工建旧版账本表并写入一条旧审批（旧 schema 只有 approvers，没有多级字段）
    {
        let conn = rusqlite::Connection::open(&db.0).unwrap();
        conn.execute_batch(OLD_APPROVALS_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO exec_approvals
             (id, request_key, ontology_id, action_id, object_type, record_id, actor, params,
              before, after, approvers, status, decided_by, decided_at, decision_reason, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            rusqlite::params![
                "apr_old_1",
                "OLD1",
                "onto_order",
                "request_extension",
                "order",
                &record,
                "alice",
                r#"{"new_date":"2027-02-10"}"#,
                r#"{"promised_date":"2027-01-10","note":null}"#,
                r#"{"promised_date":"2027-02-10","note":"申请改期"}"#,
                r#"["head"]"#,
                "pending",
                None::<String>,
                None::<String>,
                None::<String>,
                "2026-01-01T00:00:00Z",
            ],
        )
        .unwrap();
    }

    let ledger = Ledger::open(db.0.to_str().unwrap()).unwrap();
    let migrated = ledger.get_approval("apr_old_1").unwrap().unwrap();
    assert_eq!(migrated.stages.len(), 1);
    assert_eq!(migrated.stages[0].approvers, vec!["head".to_string()]);
    assert_eq!(migrated.approvers, vec!["head".to_string()]);
    assert_eq!(migrated.current_stage, 0);
    assert!(migrated.decisions.is_empty());
    assert_eq!(migrated.stage_started_at, "2026-01-01T00:00:00Z");
    assert!(!migrated.escalated);
    assert!(migrated.escalated_at.is_none());
    assert_eq!(migrated.status, ApprovalStatus::Pending);

    let exec = Executor::new(ledger);
    let listed = exec.list_approvals(&onto.id).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "apr_old_1");

    // 迁移后的旧审批可直接完成批准并写记录
    let done = exec
        .approve(&store, &onto.id, "apr_old_1", "head", Some("补批"))
        .unwrap();
    assert!(!done.pending);
    let receipt = done.receipt.as_ref().expect("approval writes receipt");
    assert_eq!(receipt.status, ReceiptStatus::Succeeded);
    assert_eq!(receipt.via_approval.as_deref(), Some("apr_old_1"));
    assert_eq!(receipt.approved_by.as_deref(), Some("head"));
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decisions.len(), 1);
    let data = store.get_record(&onto.id, &record).unwrap().data;
    assert_eq!(data.get("promised_date"), Some(&json!("2027-02-10")));
    assert_eq!(data.get("note"), Some(&json!("申请改期")));
}

#[test]
fn list_approvals_does_not_escalate_before_timeout() {
    let h = Harness::new(json!({
        "when": "true",
        "stages": [{
            "approvers": ["lead"],
            "timeout_seconds": 3600,
            "escalate_to": ["head"]
        }]
    }));
    let approval = h.request("N1");
    let listed = h.exec.list_approvals(&h.onto.id).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, approval.id);
    assert!(!listed[0].escalated);
    assert!(listed[0].escalated_at.is_none());
    assert_eq!(listed[0].status, ApprovalStatus::Pending);

    // 未升级时追加审批人仍无权表决
    let err = h.approve(&approval.id, "head", None).unwrap_err();
    assert_eq!(err.code, "NOT_AN_APPROVER");

    // 再次列出仍不误升级
    let again = h.exec.list_approvals(&h.onto.id).unwrap();
    assert!(!again[0].escalated);
    assert!(again[0].escalated_at.is_none());
}
