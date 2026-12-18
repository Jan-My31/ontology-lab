use onto_core::Ontology;
use onto_exec::ledger::{ApprovalRequest, ApprovalStatus, Ledger, ReceiptStatus};
use onto_exec::{
    BatchItem, BatchRequest, ExecError, ExecOutcome, ExecuteRequest, Executor, MAX_BATCH_ITEMS,
};
use onto_store::Backend;
use onto_store::sql::{SqlStore, Sqlite};
use serde_json::{Map, Value, json};

fn demo() -> Ontology {
    serde_json::from_value(json!({
        "id": "onto_order",
        "name": "订单交付",
        "version": "1.0.0",
        "object_types": [{
            "id": "order",
            "name": "Order",
            "properties": [
                {"name": "name", "data_type": "string", "required": true, "unique": true},
                {"name": "status", "data_type": "string"},
                {"name": "promised_date", "data_type": "date"},
                {"name": "requested_date", "data_type": "date"},
                {"name": "change_reason", "data_type": "text"},
                {"name": "note", "data_type": "text"}
            ]
        }],
        "functions": [
            {
                "id": "fn_is_big_shift",
                "name": "isBigShift",
                "label": "是否大跨度延期",
                "params": [
                    {"name": "from_date", "data_type": "date"},
                    {"name": "to_date", "data_type": "date"}
                ],
                "expression": "daysBetween(params.from_date, params.to_date) > 14"
            },
            {
                "id": "fn_note_for",
                "name": "noteFor",
                "label": "改期备注",
                "params": [{"name": "to_date", "data_type": "date"}],
                "expression": "\"改期至 \" + params.to_date"
            }
        ],
        "actions": [
            {
                "id": "change_date",
                "name": "changeDate",
                "label": "改交付日期",
                "object_type": "order",
                "params": [
                    {"name": "new_date", "data_type": "date", "required": true},
                    {"name": "reason", "data_type": "string"}
                ],
                "condition": "record.status != \"closed\"",
                "assignments": [
                    {"property": "promised_date", "expression": "params.new_date"},
                    {"property": "change_reason", "expression": "params.reason"}
                ],
                "ai": {"exposed": true, "requires_confirmation": true}
            },
            {
                "id": "request_extension",
                "name": "requestExtension",
                "label": "申请延期",
                "object_type": "order",
                "params": [
                    {"name": "new_date", "data_type": "date", "required": true},
                    {"name": "reason", "data_type": "string", "required": true}
                ],
                "condition": "record.status != \"closed\"",
                "assignments": [
                    {"property": "promised_date", "expression": "params.new_date"},
                    {"property": "requested_date", "expression": "params.new_date"},
                    {"property": "change_reason", "expression": "params.reason"}
                ],
                "approval": {
                    "when": "isBigShift(record.promised_date, params.new_date)",
                    "approvers": ["delivery_head"]
                }
            },
            {
                "id": "hidden_action",
                "name": "hidden",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "note", "expression": "params.new_date"}],
                "ai": {"exposed": false}
            },
            {
                "id": "bad_type_action",
                "name": "badType",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "promised_date", "expression": "1 + 1"}]
            },
            {
                "id": "broken_expr_action",
                "name": "brokenExpr",
                "object_type": "order",
                "params": [{"name": "new_date", "data_type": "date", "required": true}],
                "assignments": [{"property": "note", "expression": "params.new_date - 1"}]
            }
        ]
    }))
    .unwrap()
}

struct Env {
    store: SqlStore<Sqlite>,
    exec: Executor,
    onto: Ontology,
    open: String,
    closed: String,
}

impl Env {
    fn new() -> Self {
        let store = SqlStore::new(Sqlite::open(":memory:").unwrap()).unwrap();
        let onto = demo();
        assert!(onto_exec::Executor::validate_expressions(&onto).is_empty());
        store.save_ontology(&onto).unwrap();
        let open = store
            .insert_record(
                &onto.id,
                "order",
                &obj(json!({"name": "SO-1", "status": "open", "promised_date": "2027-01-10"})),
                &[],
            )
            .unwrap()
            .id;
        let closed = store
            .insert_record(
                &onto.id,
                "order",
                &obj(json!({"name": "SO-2", "status": "closed", "promised_date": "2027-01-05"})),
                &[],
            )
            .unwrap()
            .id;
        let exec = Executor::new(Ledger::open(":memory:").unwrap());
        Self {
            store,
            exec,
            onto,
            open,
            closed,
        }
    }

    fn run(
        &self,
        action: &str,
        record: &str,
        params: Value,
        key: &str,
        actor: &str,
        as_agent: bool,
    ) -> Result<ExecOutcome, ExecError> {
        let params = obj(params);
        self.exec.execute(
            &self.store,
            &self.onto,
            &ExecuteRequest {
                action_id: action,
                record_id: record,
                params: &params,
                request_key: key,
                actor,
                as_agent,
            },
        )
    }

    fn record(&self, id: &str) -> Value {
        Value::Object(self.store.get_record(&self.onto.id, id).unwrap().data)
    }
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

fn code(r: Result<ExecOutcome, ExecError>) -> String {
    r.unwrap_err().code
}

#[test]
fn execute_writes_and_replays_idempotently() {
    let env = Env::new();
    let first = env
        .run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-20", "reason": "客户要求"}),
            "K1",
            "alice",
            false,
        )
        .unwrap();
    let ExecOutcome::Done {
        idempotent,
        receipt,
    } = first
    else {
        panic!("expected done");
    };
    assert!(!idempotent);
    assert_eq!(receipt.status, ReceiptStatus::Succeeded);
    assert_eq!(receipt.before["promised_date"], "2027-01-10");
    assert_eq!(receipt.before["change_reason"], Value::Null);
    assert_eq!(receipt.after["promised_date"], "2027-01-20");
    assert_eq!(receipt.attempts, 1);
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-20");
    assert_eq!(env.record(&env.open)["change_reason"], "客户要求");

    // 同键同参数（参数键顺序不同也算同）重放：返回首次回执，不再写
    let replay = env
        .run(
            "change_date",
            &env.open,
            json!({"reason": "客户要求", "new_date": "2027-01-20"}),
            "K1",
            "alice",
            false,
        )
        .unwrap();
    assert_eq!(
        replay,
        ExecOutcome::Done {
            idempotent: true,
            receipt: receipt.clone()
        }
    );

    // 同键换参数：409
    assert_eq!(
        code(env.run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-25"}),
            "K1",
            "alice",
            false
        )),
        "IDEMPOTENCY_KEY_REUSED"
    );
    // 同键换记录：409（另一张满足前置条件的订单）
    let other = env
        .store
        .insert_record(
            &env.onto.id,
            "order",
            &obj(json!({"name": "SO-3", "status": "open", "promised_date": "2027-01-12"})),
            &[],
        )
        .unwrap()
        .id;
    assert_eq!(
        code(env.run(
            "change_date",
            &other,
            json!({"new_date": "2027-01-20", "reason": "客户要求"}),
            "K1",
            "alice",
            false
        )),
        "IDEMPOTENCY_KEY_REUSED"
    );
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-20");
}

#[test]
fn condition_blocks_and_leaves_no_receipt() {
    let env = Env::new();
    let err = env
        .run(
            "change_date",
            &env.closed,
            json!({"new_date": "2027-01-20"}),
            "C1",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(err.status, 422);
    assert_eq!(err.code, "PRECONDITION_FAILED");
    assert!(env.exec.ledger().get_receipt("C1").unwrap().is_none());
    assert_eq!(env.record(&env.closed)["promised_date"], "2027-01-05");
}

#[test]
fn params_validation_and_ai_governance() {
    let env = Env::new();
    // 缺必填参数
    let err = env
        .run(
            "change_date",
            &env.open,
            json!({"reason": "x"}),
            "P1",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(err.status, 422);
    assert_eq!(err.code, "VALIDATION_FAILED");
    assert!(err.issues.iter().any(|i| i.code == "required_missing"));
    // 类型不对
    assert_eq!(
        code(env.run(
            "change_date",
            &env.open,
            json!({"new_date": 20270120}),
            "P1",
            "alice",
            false
        )),
        "VALIDATION_FAILED"
    );

    // 智能体直调需要确认的动作：428，无写入、无回执
    let err = env
        .run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "A1",
            "agent",
            true,
        )
        .unwrap_err();
    assert_eq!(err.status, 428);
    assert_eq!(err.code, "ACTION_CONFIRMATION_REQUIRED");
    assert!(env.exec.ledger().get_receipt("A1").unwrap().is_none());
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-10");

    // 未暴露给智能体的动作：403
    let err = env
        .run(
            "hidden_action",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "A2",
            "agent",
            true,
        )
        .unwrap_err();
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "ACTION_NOT_EXPOSED");
    // 人可以用同一个未暴露动作
    assert!(
        env.run(
            "hidden_action",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "A2",
            "alice",
            false
        )
        .is_ok()
    );

    // 人来执行需要确认的动作：正常执行
    assert!(
        env.run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-21"}),
            "A3",
            "alice",
            false
        )
        .is_ok()
    );

    // 空请求编号 / 空调用方
    assert_eq!(
        code(env.run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-21"}),
            "",
            "alice",
            false
        )),
        "REQUEST_KEY_REQUIRED"
    );
    assert_eq!(
        code(env.run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-21"}),
            "A4",
            "  ",
            false
        )),
        "ACTOR_REQUIRED"
    );
    // 不存在的动作 / 记录 / 对象类型不匹配
    assert_eq!(
        code(env.run("nope", &env.open, json!({}), "A5", "alice", false)),
        "ACTION_NOT_FOUND"
    );
    assert_eq!(
        code(env.run(
            "change_date",
            "rec_missing",
            json!({"new_date": "2027-01-21"}),
            "A5",
            "alice",
            false
        )),
        "RECORD_NOT_FOUND"
    );
    assert_eq!(
        code(env.run(
            "change_date",
            &env.closed,
            json!({"new_date": "2027-01-21"}),
            "A5",
            "alice",
            false
        )),
        "PRECONDITION_FAILED"
    );
}

#[test]
fn failed_execution_leaves_failed_receipt_then_retries() {
    let env = Env::new();
    // 赋值结果类型不符：存储层校验失败，先落 failed 回执再原样报错
    let first = env
        .run(
            "bad_type_action",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "F1",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(first.status, 422);
    assert_eq!(first.code, "VALIDATION_FAILED");
    let r = env.exec.ledger().get_receipt("F1").unwrap().unwrap();
    assert_eq!(r.status, ReceiptStatus::Failed);
    assert_eq!(r.error_code.as_deref(), Some("VALIDATION_FAILED"));
    assert_eq!(r.attempts, 1);
    assert!(r.after["promised_date"].is_number());

    // 同键重试：attempts 累加，仍然失败
    let second = env
        .run(
            "bad_type_action",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "F1",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(second.code, "VALIDATION_FAILED");
    let r = env.exec.ledger().get_receipt("F1").unwrap().unwrap();
    assert_eq!(r.attempts, 2);
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-10");

    // 赋值表达式运行时错误
    let err = env
        .run(
            "broken_expr_action",
            &env.open,
            json!({"new_date": "2027-01-20"}),
            "F2",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(err.code, "ASSIGNMENT_FAILED");
    let r = env.exec.ledger().get_receipt("F2").unwrap().unwrap();
    assert_eq!(r.status, ReceiptStatus::Failed);
    assert_eq!(r.error_code.as_deref(), Some("ASSIGNMENT_FAILED"));
    assert!(r.error_message.unwrap().contains("赋值"));

    // 失败回执不可补偿
    let err = env
        .exec
        .compensate(&env.store, &env.onto.id, "F1", "不适用")
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "RECEIPT_NOT_COMPENSABLE");
}

#[test]
fn approval_locks_record_and_approve_writes_receipt() {
    let env = Env::new();
    let pending = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-02-10", "reason": "客户整批调整"}),
            "E1",
            "alice",
            false,
        )
        .unwrap();
    let ExecOutcome::AwaitingApproval {
        idempotent,
        approval,
    } = pending
    else {
        panic!("expected approval");
    };
    assert!(!idempotent);
    assert_eq!(approval.status, ApprovalStatus::Pending);
    assert_eq!(approval.approvers, vec!["delivery_head".to_string()]);
    assert_eq!(approval.before["promised_date"], "2027-01-10");
    assert_eq!(approval.after["requested_date"], "2027-02-10");
    // 申请不改记录
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-10");
    assert_eq!(env.record(&env.open)["requested_date"], Value::Null);

    // 审批期间记录被锁
    assert_eq!(
        env.exec
            .check_unlocked(&env.onto.id, &env.open)
            .unwrap_err()
            .code,
        "RECORD_LOCKED"
    );
    assert_eq!(
        code(env.run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-21"}),
            "E9",
            "bob",
            false
        )),
        "RECORD_LOCKED"
    );

    // 同键同参数重放：返回同一张审批单
    let replay = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-02-10", "reason": "客户整批调整"}),
            "E1",
            "alice",
            false,
        )
        .unwrap();
    assert_eq!(
        replay,
        ExecOutcome::AwaitingApproval {
            idempotent: true,
            approval: approval.clone()
        }
    );
    // 同键不同参数：409
    assert_eq!(
        code(env.run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-03-10", "reason": "x"}),
            "E1",
            "alice",
            false
        )),
        "IDEMPOTENCY_KEY_REUSED"
    );

    // 非审批人 / 不存在的审批单
    assert_eq!(
        env.exec
            .approve(&env.store, &env.onto.id, &approval.id, "bob", None)
            .unwrap_err()
            .code,
        "NOT_AN_APPROVER"
    );
    assert_eq!(
        env.exec
            .approve(
                &env.store,
                &env.onto.id,
                "apr_missing",
                "delivery_head",
                None
            )
            .unwrap_err()
            .code,
        "APPROVAL_NOT_FOUND"
    );

    // 批准：写记录 + 生成回执 + 解锁
    let done = env
        .exec
        .approve(
            &env.store,
            &env.onto.id,
            &approval.id,
            "delivery_head",
            Some("同意"),
        )
        .unwrap();
    assert_eq!(done.approval.status, ApprovalStatus::Approved);
    assert_eq!(done.approval.decided_by.as_deref(), Some("delivery_head"));
    assert_eq!(done.approval.decision_reason.as_deref(), Some("同意"));
    assert!(!done.pending);
    let receipt = done
        .receipt
        .as_ref()
        .expect("final approval writes receipt");
    assert_eq!(receipt.via_approval.as_deref(), Some(approval.id.as_str()));
    assert_eq!(receipt.approved_by.as_deref(), Some("delivery_head"));
    assert_eq!(receipt.status, ReceiptStatus::Succeeded);
    assert_eq!(env.record(&env.open)["promised_date"], "2027-02-10");
    assert_eq!(env.record(&env.open)["requested_date"], "2027-02-10");
    assert_eq!(env.record(&env.open)["change_reason"], "客户整批调整");
    assert!(env.exec.check_unlocked(&env.onto.id, &env.open).is_ok());

    // 重复审批：409
    assert_eq!(
        env.exec
            .approve(
                &env.store,
                &env.onto.id,
                &approval.id,
                "delivery_head",
                None
            )
            .unwrap_err()
            .code,
        "APPROVAL_ALREADY_DECIDED"
    );
    // 批准后同请求编号执行：返回回执（幂等，不重复写）
    let replay_after = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-02-10", "reason": "客户整批调整"}),
            "E1",
            "alice",
            false,
        )
        .unwrap();
    assert!(matches!(
        replay_after,
        ExecOutcome::Done {
            idempotent: true,
            ..
        }
    ));

    // 审批产生的回执同样可补偿：恢复原承诺日并清掉申请字段
    let comp = env
        .exec
        .compensate(&env.store, &env.onto.id, "E1", "审批结果撤销")
        .unwrap();
    assert!(!comp.already_compensated);
    assert_eq!(comp.receipt.status, ReceiptStatus::Compensated);
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-10");
    assert_eq!(env.record(&env.open)["requested_date"], Value::Null);
    assert_eq!(env.record(&env.open)["change_reason"], Value::Null);
}

#[test]
fn small_change_skips_approval_and_reject_releases_lock() {
    let env = Env::new();
    // 8 天 ≤ 14 天：不走审批直接执行
    let direct = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-01-18", "reason": "小幅调整"}),
            "S1",
            "alice",
            false,
        )
        .unwrap();
    assert!(matches!(
        direct,
        ExecOutcome::Done {
            idempotent: false,
            ..
        }
    ));
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-18");

    // 大跨度：待审批 → 驳回 → 解锁且记录不变
    let pending = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-03-01", "reason": "再推"}),
            "E2",
            "alice",
            false,
        )
        .unwrap();
    let ExecOutcome::AwaitingApproval { approval, .. } = pending else {
        panic!("expected approval");
    };
    assert_eq!(
        env.exec
            .reject(&env.onto.id, &approval.id, "bob", None)
            .unwrap_err()
            .code,
        "NOT_AN_APPROVER"
    );
    let rejected = env
        .exec
        .reject(&env.onto.id, &approval.id, "delivery_head", Some("不同意"))
        .unwrap();
    assert_eq!(rejected.status, ApprovalStatus::Rejected);
    assert!(env.exec.check_unlocked(&env.onto.id, &env.open).is_ok());
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-18");

    // 被驳回的请求编号不能再申请
    let err = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-03-01", "reason": "再推"}),
            "E2",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "APPROVAL_ALREADY_DECIDED");

    // 列表：待审批排前
    let pending2 = env
        .run(
            "request_extension",
            &env.open,
            json!({"new_date": "2027-03-05", "reason": "三推"}),
            "E3",
            "alice",
            false,
        )
        .unwrap();
    assert!(matches!(pending2, ExecOutcome::AwaitingApproval { .. }));
    let list: Vec<ApprovalRequest> = env.exec.list_approvals(&env.onto.id).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].status, ApprovalStatus::Pending);
    assert_eq!(list[1].status, ApprovalStatus::Rejected);
}

#[test]
fn compensate_restores_and_guards_conflicts() {
    let env = Env::new();
    env.run(
        "change_date",
        &env.open,
        json!({"new_date": "2027-01-20", "reason": "先改"}),
        "K1",
        "alice",
        false,
    )
    .unwrap();

    // 别人又改了同一字段：补偿冲突
    env.store
        .update_record(
            &env.onto.id,
            &env.open,
            &obj(json!({"promised_date": "2027-01-25"})),
        )
        .unwrap();
    let err = env
        .exec
        .compensate(&env.store, &env.onto.id, "K1", "撤回")
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "COMPENSATION_CONFLICT");
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-25");

    // 调回回执写入值后可补偿
    env.store
        .update_record(
            &env.onto.id,
            &env.open,
            &obj(json!({"promised_date": "2027-01-20"})),
        )
        .unwrap();
    let comp = env
        .exec
        .compensate(&env.store, &env.onto.id, "K1", "客户取消")
        .unwrap();
    assert!(!comp.already_compensated);
    assert_eq!(comp.receipt.status, ReceiptStatus::Compensated);
    assert_eq!(
        comp.receipt.compensation_reason.as_deref(),
        Some("客户取消")
    );
    assert!(comp.receipt.compensated_at.is_some());
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-10");
    assert_eq!(env.record(&env.open)["change_reason"], Value::Null);

    // 重复补偿幂等
    let again = env
        .exec
        .compensate(&env.store, &env.onto.id, "K1", "再撤一次")
        .unwrap();
    assert!(again.already_compensated);
    assert_eq!(
        again.receipt.compensation_reason.as_deref(),
        Some("客户取消")
    );

    // 已补偿的请求编号不能重放
    let err = env
        .run(
            "change_date",
            &env.open,
            json!({"new_date": "2027-01-20", "reason": "先改"}),
            "K1",
            "alice",
            false,
        )
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "REQUEST_KEY_COMPENSATED");

    // 不存在的回执 / 错本体
    assert_eq!(
        env.exec
            .compensate(&env.store, &env.onto.id, "nope", "x")
            .unwrap_err()
            .code,
        "RECEIPT_NOT_FOUND"
    );
    assert_eq!(
        env.exec
            .compensate(&env.store, "other_onto", "K1", "x")
            .unwrap_err()
            .code,
        "RECEIPT_NOT_FOUND"
    );

    // 待审批期间不能补偿其他回执
    env.run(
        "change_date",
        &env.open,
        json!({"new_date": "2027-01-21"}),
        "K2",
        "alice",
        false,
    )
    .unwrap();
    env.run(
        "request_extension",
        &env.open,
        json!({"new_date": "2027-04-01", "reason": "锁定"}),
        "E9",
        "alice",
        false,
    )
    .unwrap();
    let err = env
        .exec
        .compensate(&env.store, &env.onto.id, "K2", "撤回")
        .unwrap_err();
    assert_eq!(err.status, 409);
    assert_eq!(err.code, "RECORD_LOCKED");
}

#[test]
fn validate_expressions_reports_expression_syntax() {
    let mut onto = demo();
    onto.actions[0].condition = Some("record.status ==".into());
    onto.actions[1].approval.as_mut().unwrap().when = "daysBetween(".into();
    onto.actions[2].assignments[0].expression = "params..x".into();
    let issues = Executor::validate_expressions(&onto);
    let codes: Vec<&str> = issues.iter().map(|i| i.code.as_str()).collect();
    assert!(codes.contains(&"invalid_condition_expression"));
    assert!(codes.contains(&"invalid_approval_expression"));
    assert!(codes.contains(&"invalid_assignment_expression"));
    assert!(issues.iter().all(|i| i.path.starts_with("action:")));
}

#[test]
fn validate_expressions_checks_function_library() {
    // 正常：demo 本体（动作审批条件调用了 isBigShift）无问题
    assert!(Executor::validate_expressions(&demo()).is_empty());

    let mut onto = demo();
    // 函数体语法错误
    onto.functions[0].expression = "daysBetween(".into();
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues.iter().any(
            |i| i.code == "invalid_function_expression" && i.path == "function:fn_is_big_shift"
        ),
        "{issues:?}"
    );

    // 函数体里不能读 record（只能读 params 与 today）
    let mut onto = demo();
    onto.functions[0].expression = "record.status == \"open\"".into();
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues
            .iter()
            .any(|i| i.code == "invalid_expression_identifier"
                && i.path == "function:fn_is_big_shift"),
        "{issues:?}"
    );

    // 动作调用未定义函数 / 实参个数不符
    let mut onto = demo();
    onto.actions[0].condition = Some("noSuchFn(record.status)".into());
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues
            .iter()
            .any(|i| i.code == "unknown_function" && i.path == "action:change_date.condition"),
        "{issues:?}"
    );

    let mut onto = demo();
    onto.actions[1].approval = Some(onto_core::ApprovalPolicy {
        when: "isBigShift(record.promised_date)".to_string(),
        approvers: vec!["delivery_head".into()],
        approver_roles: vec![],
        stages: vec![],
    });
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues.iter().any(|i| i.code == "function_arity_mismatch"
            && i.path == "action:request_extension.approval.when"),
        "{issues:?}"
    );

    // 动作里用未知标识符
    let mut onto = demo();
    onto.actions[0].assignments[0].expression = "ghost.x".into();
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues
            .iter()
            .any(|i| i.code == "invalid_expression_identifier"
                && i.path == "action:change_date.assignment:promised_date"),
        "{issues:?}"
    );

    // 递归（含间接递归）在保存时拦截
    let mut onto = demo();
    onto.functions[1].expression = "isBigShift(params.to_date, params.to_date)".into();
    onto.functions.push(onto_core::FunctionDef {
        id: "fn_a".into(),
        name: "callA".into(),
        params: vec![],
        expression: "callB()".into(),
        ..Default::default()
    });
    onto.functions.push(onto_core::FunctionDef {
        id: "fn_b".into(),
        name: "callB".into(),
        params: vec![],
        expression: "callA()".into(),
        ..Default::default()
    });
    let issues = Executor::validate_expressions(&onto);
    assert!(
        issues.iter().any(|i| i.code == "recursive_function"),
        "{issues:?}"
    );
}

#[test]
fn functions_work_in_assignments_and_conditions() {
    let env = Env::new();
    let mut onto = env.onto.clone();
    onto.actions.push(onto_core::ActionDef {
        id: "annotate_change".into(),
        name: "annotateChange".into(),
        label: "带备注改期".into(),
        object_type: "order".into(),
        params: vec![onto_core::Property {
            name: "new_date".into(),
            data_type: onto_core::DataType::Date,
            required: true,
            ..Default::default()
        }],
        condition: Some("isBigShift(record.promised_date, params.new_date)".to_string()),
        assignments: vec![
            onto_core::FieldAssignment {
                property: "promised_date".into(),
                expression: "params.new_date".into(),
            },
            onto_core::FieldAssignment {
                property: "note".into(),
                expression: "noteFor(params.new_date)".into(),
            },
        ],
        ..Default::default()
    });
    assert!(Executor::validate_expressions(&onto).is_empty());

    // 条件：跨度 21 天 > 14，放行；赋值里 noteFor 把日期拼进备注
    let out = env
        .exec
        .execute(
            &env.store,
            &onto,
            &ExecuteRequest {
                action_id: "annotate_change",
                record_id: &env.open,
                params: &obj(json!({"new_date": "2027-01-31"})),
                request_key: "F1",
                actor: "alice",
                as_agent: false,
            },
        )
        .unwrap();
    assert!(matches!(out, ExecOutcome::Done { .. }));
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-31");
    assert_eq!(env.record(&env.open)["note"], "改期至 2027-01-31");

    // 条件：另一张已关闭的订单，跨度 21 天满足 isBigShift，但 status=closed 不满足？这里没写 status 条件，
    // 所以改为验证小跨度（3 天）被函数条件拦下，且不落回执
    let _ = &env.closed;
    let err = env
        .exec
        .execute(
            &env.store,
            &onto,
            &ExecuteRequest {
                action_id: "annotate_change",
                record_id: &env.open,
                params: &obj(json!({"new_date": "2027-02-03"})),
                request_key: "F2",
                actor: "alice",
                as_agent: false,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "PRECONDITION_FAILED");
    assert_eq!(err.status, 422);
    assert!(env.exec.ledger().get_receipt("F2").unwrap().is_none());
}

#[test]
fn execute_batch_handles_partial_failure_and_replay() {
    let env = Env::new();
    let p_dup1 = obj(json!({"new_date": "2027-01-20", "reason": "批量"}));
    let p_dup2 = obj(json!({"new_date": "2027-01-21", "reason": "批量"}));
    let dup_items = vec![
        BatchItem {
            record_id: &env.open,
            params: &p_dup1,
            request_key: "B1",
        },
        BatchItem {
            record_id: &env.closed,
            params: &p_dup2,
            request_key: "B1",
        },
    ];
    let err = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "alice",
                as_agent: false,
                items: &dup_items,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "DUPLICATE_REQUEST_KEY");
    // 信封错误时一条都不执行
    assert!(env.exec.ledger().get_receipt("B1").unwrap().is_none());

    // 正常批量：SO-1 成功、SO-2 已关闭被前置条件拦下（部分失败不回滚）、不存在的记录 404
    let p1 = obj(json!({"new_date": "2027-01-20", "reason": "批量改期"}));
    let p2 = obj(json!({"new_date": "2027-01-21", "reason": "批量改期"}));
    let p3 = obj(json!({"new_date": "2027-01-22", "reason": "批量改期"}));
    let items = vec![
        BatchItem {
            record_id: &env.open,
            params: &p1,
            request_key: "B1",
        },
        BatchItem {
            record_id: &env.closed,
            params: &p2,
            request_key: "B2",
        },
        BatchItem {
            record_id: "missing-record",
            params: &p3,
            request_key: "B3",
        },
    ];
    let batch = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "alice",
                as_agent: false,
                items: &items,
            },
        )
        .unwrap();
    assert_eq!(batch.total, 3);
    assert_eq!(batch.succeeded, 1);
    assert_eq!(batch.awaiting_approval, 0);
    assert_eq!(batch.failed, 2);
    assert_eq!(batch.idempotent, 0);
    assert_eq!(batch.results[0].status, 201);
    assert!(batch.results[0].ok);
    assert_eq!(batch.results[1].status, 422);
    assert_eq!(
        batch.results[1].error.as_ref().unwrap().code,
        "PRECONDITION_FAILED"
    );
    assert_eq!(batch.results[2].status, 404);
    assert_eq!(
        batch.results[2].error.as_ref().unwrap().code,
        "RECORD_NOT_FOUND"
    );
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-20");
    // 条件拦截与记录不存在都不落回执
    assert!(env.exec.ledger().get_receipt("B2").unwrap().is_none());
    assert!(env.exec.ledger().get_receipt("B3").unwrap().is_none());

    // 重跑同一批：B1 幂等重放（status 200），B2/B3 仍失败，不重复写
    let replay = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "alice",
                as_agent: false,
                items: &items,
            },
        )
        .unwrap();
    assert_eq!(replay.succeeded, 1);
    assert_eq!(replay.failed, 2);
    assert_eq!(replay.idempotent, 1);
    assert_eq!(replay.results[0].status, 200);
    assert_eq!(env.record(&env.open)["promised_date"], "2027-01-20");

    // 批量里命中审批策略的条目返回 202 待审批，未命中的直接 201
    let third = env
        .store
        .insert_record(
            &env.onto.id,
            "order",
            &obj(json!({"name": "SO-4", "status": "open", "promised_date": "2027-01-10"})),
            &[],
        )
        .unwrap()
        .id;
    let pe1 = obj(json!({"new_date": "2027-03-01", "reason": "大批量延期"}));
    let pe2 = obj(json!({"new_date": "2027-01-25", "reason": "小改"}));
    let ext_items = vec![
        BatchItem {
            record_id: &third,
            params: &pe1,
            request_key: "E-B1",
        },
        BatchItem {
            record_id: &env.open,
            params: &pe2,
            request_key: "E-B2",
        },
    ];
    let ext = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "request_extension",
                actor: "alice",
                as_agent: false,
                items: &ext_items,
            },
        )
        .unwrap();
    assert_eq!(ext.awaiting_approval, 1);
    assert_eq!(ext.succeeded, 1);
    assert_eq!(ext.failed, 0);
    assert_eq!(ext.results[0].status, 202);
    assert_eq!(ext.results[1].status, 201);

    // 信封级拒绝：空 items、actor 为空、超上限、动作不存在、智能体调未暴露动作
    let empty: Vec<BatchItem> = Vec::new();
    let err = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "alice",
                as_agent: false,
                items: &empty,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "BATCH_EMPTY");
    let one = vec![BatchItem {
        record_id: &env.open,
        params: &p1,
        request_key: "X1",
    }];
    let err = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "  ",
                as_agent: false,
                items: &one,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "ACTOR_REQUIRED");
    let err = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "no_such_action",
                actor: "alice",
                as_agent: false,
                items: &one,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "ACTION_NOT_FOUND");
    let mut big = Vec::new();
    let keys: Vec<String> = (0..=MAX_BATCH_ITEMS).map(|i| format!("K{i}")).collect();
    for k in &keys {
        big.push(BatchItem {
            record_id: &env.open,
            params: &p1,
            request_key: k,
        });
    }
    let err = env
        .exec
        .execute_batch(
            &env.store,
            &env.onto,
            &BatchRequest {
                action_id: "change_date",
                actor: "alice",
                as_agent: false,
                items: &big,
            },
        )
        .unwrap_err();
    assert_eq!(err.code, "BATCH_TOO_LARGE");
    // 超上限时一条都不执行
    assert!(env.exec.ledger().get_receipt("K0").unwrap().is_none());
}
