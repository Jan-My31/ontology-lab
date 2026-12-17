use onto_core::Ontology;
use onto_exec::ledger::{ApprovalRequest, ApprovalStatus, Ledger, ReceiptStatus};
use onto_exec::{ExecError, ExecOutcome, ExecuteRequest, Executor};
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
                    "when": "daysBetween(record.promised_date, params.new_date) > 14",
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
        assert!(onto_exec::Executor::validate_actions(&onto).is_empty());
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
    assert_eq!(
        done.receipt.via_approval.as_deref(),
        Some(approval.id.as_str())
    );
    assert_eq!(done.receipt.approved_by.as_deref(), Some("delivery_head"));
    assert_eq!(done.receipt.status, ReceiptStatus::Succeeded);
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
fn validate_actions_reports_expression_syntax() {
    let mut onto = demo();
    onto.actions[0].condition = Some("record.status ==".into());
    onto.actions[1].approval.as_mut().unwrap().when = "daysBetween(".into();
    onto.actions[2].assignments[0].expression = "params..x".into();
    let issues = Executor::validate_actions(&onto);
    let codes: Vec<&str> = issues.iter().map(|i| i.code.as_str()).collect();
    assert!(codes.contains(&"invalid_condition_expression"));
    assert!(codes.contains(&"invalid_approval_expression"));
    assert!(codes.contains(&"invalid_assignment_expression"));
    assert!(issues.iter().all(|i| i.path.starts_with("action:")));
}
