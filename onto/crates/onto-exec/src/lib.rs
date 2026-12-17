//! onto-exec：业务动作执行。
//!
//! 把「动作定义（`onto-core::ActionDef`）」执行成受控写入：
//! - 参数按属性定义校验，前置条件/赋值用同一套小表达式求值（[`expr`]）
//! - AI 治理：未暴露给智能体的动作拒绝智能体调用；`requires_confirmation` 返回 428 且不写入
//! - 幂等账本：同请求编号同参数重放返回首次回执；同键不同参数 409；失败先落 `failed` 回执再原样报错
//! - 审批：审批策略命中时不写记录、创建审批请求并锁定记录；批准后由审批人代写并补回执
//! - 补偿：按请求编号把被赋值字段恢复为改前值，当前值与回执写入值不一致时 409 冲突

pub mod expr;
pub mod ledger;

use expr::{EvalContext, check_syntax, truthy, values_equal};
use ledger::{
    ApprovalRequest, ApprovalStatus, Ledger, LedgerError, Receipt, ReceiptStatus, new_id, now_iso,
    today_iso,
};
use onto_core::{ActionDef, Issue, Ontology, Severity, check_properties};
use onto_store::{Backend, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;

/// 执行层错误：带 HTTP 语义的状态码、稳定错误码、可读文案与可选 issues。
#[derive(Debug, Clone, PartialEq)]
pub struct ExecError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub issues: Vec<Issue>,
}

impl ExecError {
    pub fn new(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.to_string(),
            message: message.into(),
            issues: Vec::new(),
        }
    }

    fn with_issues(
        status: u16,
        code: &str,
        message: impl Into<String>,
        issues: Vec<Issue>,
    ) -> Self {
        Self {
            status,
            code: code.to_string(),
            message: message.into(),
            issues,
        }
    }

    fn from_store(err: StoreError) -> Self {
        match err {
            StoreError::Issues(issues) => {
                let text: Vec<String> = issues
                    .iter()
                    .filter(|i| i.severity == Severity::Error)
                    .map(|i| format!("{}: {}", i.path, i.message))
                    .collect();
                let message = if text.is_empty() {
                    "校验未通过".to_string()
                } else {
                    text.join("；")
                };
                Self::with_issues(422, "VALIDATION_FAILED", message, issues)
            }
            StoreError::Invalid(m) => Self::new(400, "INVALID", m),
            StoreError::NotFound(m) => Self::new(404, "RECORD_NOT_FOUND", m),
            StoreError::Conflict { code, message } => Self::new(409, &code.to_uppercase(), message),
            StoreError::Backend(m) => Self::new(500, "BACKEND_ERROR", m),
        }
    }

    fn from_ledger(err: LedgerError) -> Self {
        Self::new(500, "LEDGER_ERROR", err.0)
    }
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}: {}", self.status, self.code, self.message)
    }
}

impl std::error::Error for ExecError {}

/// 执行请求。
pub struct ExecuteRequest<'a> {
    pub action_id: &'a str,
    pub record_id: &'a str,
    pub params: &'a Map<String, Value>,
    pub request_key: &'a str,
    pub actor: &'a str,
    /// 是否由智能体发起：只影响 AI 治理（暴露范围与确认门槛）。
    pub as_agent: bool,
}

/// 执行结果：已执行或等待审批。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ExecOutcome {
    Done {
        idempotent: bool,
        receipt: Receipt,
    },
    AwaitingApproval {
        idempotent: bool,
        approval: ApprovalRequest,
    },
}

/// 补偿结果：`already_compensated` 为真是对已补偿回执的幂等重放。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Compensation {
    pub already_compensated: bool,
    pub receipt: Receipt,
}

/// 审批通过的结果：审批单与因此生成的执行回执。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResult {
    pub approval: ApprovalRequest,
    pub receipt: Receipt,
}

/// 动作执行器：持有账本连接，存储通过参数传入。
pub struct Executor {
    ledger: Ledger,
}

impl Executor {
    pub fn new(ledger: Ledger) -> Self {
        Self { ledger }
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// 校验动作里的表达式语法（结构校验在 `onto-core::validate`）。
    pub fn validate_actions(onto: &Ontology) -> Vec<Issue> {
        let mut issues = Vec::new();
        for action in &onto.actions {
            if let Some(cond) = action.condition.as_deref()
                && let Err(e) = check_syntax(cond)
            {
                issues.push(Issue {
                    severity: Severity::Error,
                    code: "invalid_condition_expression".into(),
                    path: format!("action:{}.condition", action.id),
                    message: format!("前置条件表达式无法解析：{e}"),
                });
            }
            for f in &action.assignments {
                if let Err(e) = check_syntax(&f.expression) {
                    issues.push(Issue {
                        severity: Severity::Error,
                        code: "invalid_assignment_expression".into(),
                        path: format!("action:{}.assignment:{}", action.id, f.property),
                        message: format!("赋值表达式无法解析：{e}"),
                    });
                }
            }
            if let Some(ap) = &action.approval
                && let Err(e) = check_syntax(&ap.when)
            {
                issues.push(Issue {
                    severity: Severity::Error,
                    code: "invalid_approval_expression".into(),
                    path: format!("action:{}.approval.when", action.id),
                    message: format!("审批触发条件无法解析：{e}"),
                });
            }
        }
        issues
    }

    /// 记录上是否有待审批请求；有则拒绝其他写入。
    pub fn check_unlocked(&self, ontology_id: &str, record_id: &str) -> Result<(), ExecError> {
        match self
            .ledger
            .pending_for_record(ontology_id, record_id)
            .map_err(ExecError::from_ledger)?
        {
            Some(p) => Err(ExecError::new(
                409,
                "RECORD_LOCKED",
                format!("记录 {record_id} 有待审批请求 {}，审批期间记录被锁定", p.id),
            )),
            None => Ok(()),
        }
    }

    /// 执行一个动作。
    pub fn execute<B: Backend + ?Sized>(
        &self,
        store: &B,
        onto: &Ontology,
        req: &ExecuteRequest<'_>,
    ) -> Result<ExecOutcome, ExecError> {
        if req.request_key.trim().is_empty() {
            return Err(ExecError::new(
                400,
                "REQUEST_KEY_REQUIRED",
                "动作执行必须带非空的请求编号 request_key",
            ));
        }
        if req.actor.trim().is_empty() {
            return Err(ExecError::new(
                400,
                "ACTOR_REQUIRED",
                "动作执行必须说明调用方 actor",
            ));
        }
        let Some(action) = onto.action(req.action_id) else {
            return Err(ExecError::new(
                404,
                "ACTION_NOT_FOUND",
                format!("动作 {} 不存在", req.action_id),
            ));
        };
        if req.as_agent && !action.ai.exposed {
            return Err(ExecError::new(
                403,
                "ACTION_NOT_EXPOSED",
                format!("动作 {} 未暴露给智能体", action.id),
            ));
        }
        let record = store
            .get_record(&onto.id, req.record_id)
            .map_err(|e| match e {
                StoreError::NotFound(_) => ExecError::new(
                    404,
                    "RECORD_NOT_FOUND",
                    format!("记录 {} 不存在", req.record_id),
                ),
                other => ExecError::from_store(other),
            })?;
        if record.object_type != action.object_type {
            return Err(ExecError::new(
                422,
                "OBJECT_TYPE_MISMATCH",
                format!(
                    "动作 {} 挂在对象类型 {}，记录 {} 是 {}",
                    action.id, action.object_type, req.record_id, record.object_type
                ),
            ));
        }
        validate_params(onto, action, req.params)?;

        let today = today_iso();
        let ctx = EvalContext {
            record: &record.data,
            params: req.params,
            today: &today,
        };
        if req.as_agent && action.ai.requires_confirmation {
            return Err(ExecError::new(
                428,
                "ACTION_CONFIRMATION_REQUIRED",
                format!(
                    "动作 {}（{}）声明 ai.requires_confirmation，需要人工确认；未执行任何写入，请不要换用其他工具绕过。",
                    action.id,
                    label_of(action)
                ),
            ));
        }
        let fp = fingerprint(&action.id, &action.object_type, req.record_id, req.params);
        let existing = self
            .ledger
            .get_receipt(req.request_key)
            .map_err(ExecError::from_ledger)?;
        let mut attempts = 1u32;
        if let Some(r) = &existing {
            if r.fingerprint != fp {
                return Err(ExecError::new(
                    409,
                    "IDEMPOTENCY_KEY_REUSED",
                    format!(
                        "请求编号 {} 已用于 {}@{}，不能换动作、记录或参数重放",
                        req.request_key, r.action_id, r.record_id
                    ),
                ));
            }
            match r.status {
                ReceiptStatus::Succeeded => {
                    return Ok(ExecOutcome::Done {
                        idempotent: true,
                        receipt: r.clone(),
                    });
                }
                ReceiptStatus::Compensated => {
                    return Err(ExecError::new(
                        409,
                        "REQUEST_KEY_COMPENSATED",
                        format!(
                            "请求编号 {} 已被补偿撤销，不能重放；请换新的请求编号",
                            req.request_key
                        ),
                    ));
                }
                ReceiptStatus::Failed => attempts = r.attempts.saturating_add(1),
            }
        }
        if let Some(a) = self
            .ledger
            .get_approval_by_key(req.request_key)
            .map_err(ExecError::from_ledger)?
        {
            if a.status == ApprovalStatus::Pending {
                if a.action_id == action.id
                    && a.record_id == req.record_id
                    && a.params == *req.params
                {
                    return Ok(ExecOutcome::AwaitingApproval {
                        idempotent: true,
                        approval: a,
                    });
                }
                return Err(ExecError::new(
                    409,
                    "IDEMPOTENCY_KEY_REUSED",
                    format!("请求编号 {} 已提交另一笔审批申请", req.request_key),
                ));
            }
            return Err(ExecError::new(
                409,
                "APPROVAL_ALREADY_DECIDED",
                format!(
                    "请求编号 {} 的审批申请 {} 已有结论（{}），请换新的请求编号",
                    req.request_key,
                    a.id,
                    approval_status_text(a.status)
                ),
            ));
        }

        // 同键重放先于锁检查：待审批请求自己重放要返回同一张审批单，而不是 RECORD_LOCKED
        self.check_unlocked(&onto.id, req.record_id)?;
        if let Some(cond) = action.condition.as_deref() {
            let expr = expr::parse(cond).map_err(|e| {
                ExecError::new(422, "CONDITION_ERROR", format!("前置条件无法解析：{e}"))
            })?;
            let value = expr.eval(&ctx).map_err(|e| {
                ExecError::new(422, "CONDITION_ERROR", format!("前置条件求值失败：{e}"))
            })?;
            if !truthy(&value) {
                return Err(ExecError::new(
                    422,
                    "PRECONDITION_FAILED",
                    format!("动作 {} 的前置条件不满足", label_of(action)),
                ));
            }
        }

        let before = current_values(&record.data, action);
        let created_at = existing
            .as_ref()
            .map(|r| r.created_at.clone())
            .unwrap_or_else(now_iso);
        let base = |status: ReceiptStatus,
                    after: Map<String, Value>,
                    error_code: Option<String>,
                    error_message: Option<String>,
                    updated_at: String| Receipt {
            request_key: req.request_key.to_string(),
            ontology_id: onto.id.clone(),
            action_id: action.id.clone(),
            object_type: action.object_type.clone(),
            record_id: req.record_id.to_string(),
            actor: req.actor.to_string(),
            params: req.params.clone(),
            fingerprint: fp.clone(),
            status,
            before: before.clone(),
            after,
            error_code,
            error_message,
            external_ref: None,
            attempts,
            via_approval: None,
            approved_by: None,
            created_at: created_at.clone(),
            updated_at,
            compensated_at: None,
            compensation_reason: None,
        };

        let after = match compute_after(action, &ctx) {
            Ok(map) => map,
            Err(message) => {
                let err = ExecError::new(422, "ASSIGNMENT_FAILED", message.clone());
                let now = now_iso();
                let failed = base(
                    ReceiptStatus::Failed,
                    Map::new(),
                    Some(err.code.clone()),
                    Some(message),
                    now,
                );
                self.ledger
                    .upsert_receipt(&failed)
                    .map_err(ExecError::from_ledger)?;
                return Err(err);
            }
        };

        // 审批策略
        if let Some(policy) = &action.approval {
            let expr = expr::parse(&policy.when).map_err(|e| {
                ExecError::new(
                    422,
                    "APPROVAL_CONDITION_ERROR",
                    format!("审批条件无法解析：{e}"),
                )
            })?;
            let needs = expr.eval(&ctx).map_err(|e| {
                ExecError::new(
                    422,
                    "APPROVAL_CONDITION_ERROR",
                    format!("审批条件求值失败：{e}"),
                )
            })?;
            if truthy(&needs) {
                let now = now_iso();
                let approval = ApprovalRequest {
                    id: new_id("apr"),
                    request_key: req.request_key.to_string(),
                    ontology_id: onto.id.clone(),
                    action_id: action.id.clone(),
                    object_type: action.object_type.clone(),
                    record_id: req.record_id.to_string(),
                    actor: req.actor.to_string(),
                    params: req.params.clone(),
                    before: before.clone(),
                    after: after.clone(),
                    approvers: policy.approvers.clone(),
                    status: ApprovalStatus::Pending,
                    decided_by: None,
                    decided_at: None,
                    decision_reason: None,
                    created_at: now,
                };
                self.ledger
                    .insert_approval(&approval)
                    .map_err(ExecError::from_ledger)?;
                return Ok(ExecOutcome::AwaitingApproval {
                    idempotent: false,
                    approval,
                });
            }
        }

        let now = now_iso();
        let mut receipt = base(ReceiptStatus::Succeeded, after.clone(), None, None, now);
        match store.update_record(&onto.id, req.record_id, &after) {
            Ok(_) => {
                self.ledger
                    .upsert_receipt(&receipt)
                    .map_err(ExecError::from_ledger)?;
                Ok(ExecOutcome::Done {
                    idempotent: false,
                    receipt,
                })
            }
            Err(e) => {
                let ee = ExecError::from_store(e);
                receipt.status = ReceiptStatus::Failed;
                receipt.error_code = Some(ee.code.clone());
                receipt.error_message = Some(ee.message.clone());
                self.ledger
                    .upsert_receipt(&receipt)
                    .map_err(ExecError::from_ledger)?;
                Err(ee)
            }
        }
    }

    /// 按请求编号补偿：把被赋值字段恢复为改前值。
    pub fn compensate<B: Backend + ?Sized>(
        &self,
        store: &B,
        ontology_id: &str,
        request_key: &str,
        reason: &str,
    ) -> Result<Compensation, ExecError> {
        let Some(mut receipt) = self
            .ledger
            .get_receipt(request_key)
            .map_err(ExecError::from_ledger)?
        else {
            return Err(ExecError::new(
                404,
                "RECEIPT_NOT_FOUND",
                format!("请求编号 {request_key} 没有回执"),
            ));
        };
        if receipt.ontology_id != ontology_id {
            return Err(ExecError::new(
                404,
                "RECEIPT_NOT_FOUND",
                format!("本体 {ontology_id} 下没有请求编号 {request_key} 的回执"),
            ));
        }
        match receipt.status {
            ReceiptStatus::Compensated => {
                return Ok(Compensation {
                    already_compensated: true,
                    receipt,
                });
            }
            ReceiptStatus::Failed => {
                return Err(ExecError::new(
                    409,
                    "RECEIPT_NOT_COMPENSABLE",
                    format!("请求编号 {request_key} 的回执是失败状态，没有可补偿的写入"),
                ));
            }
            ReceiptStatus::Succeeded => {}
        }
        self.check_unlocked(ontology_id, &receipt.record_id)?;
        let record = store
            .get_record(ontology_id, &receipt.record_id)
            .map_err(ExecError::from_store)?;
        for (field, expected) in &receipt.after {
            let current = record.data.get(field).cloned().unwrap_or(Value::Null);
            if !values_equal(&current, expected) {
                return Err(ExecError::new(
                    409,
                    "COMPENSATION_CONFLICT",
                    format!(
                        "字段 {field} 当前值是 {current}，与回执写入值 {expected} 不一致，不能按原路补偿"
                    ),
                ));
            }
        }
        store
            .update_record(ontology_id, &receipt.record_id, &receipt.before)
            .map_err(ExecError::from_store)?;
        let now = now_iso();
        receipt.status = ReceiptStatus::Compensated;
        receipt.compensated_at = Some(now.clone());
        receipt.compensation_reason = Some(reason.to_string());
        receipt.updated_at = now;
        self.ledger
            .upsert_receipt(&receipt)
            .map_err(ExecError::from_ledger)?;
        Ok(Compensation {
            already_compensated: false,
            receipt,
        })
    }

    /// 批准待审批请求：代写记录并生成执行回执。
    pub fn approve<B: Backend + ?Sized>(
        &self,
        store: &B,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalResult, ExecError> {
        let Some(mut approval) = self
            .ledger
            .get_approval(approval_id)
            .map_err(ExecError::from_ledger)?
        else {
            return Err(ExecError::new(
                404,
                "APPROVAL_NOT_FOUND",
                format!("审批请求 {approval_id} 不存在"),
            ));
        };
        if approval.ontology_id != ontology_id {
            return Err(ExecError::new(
                404,
                "APPROVAL_NOT_FOUND",
                format!("本体 {ontology_id} 下没有审批请求 {approval_id}"),
            ));
        }
        if approval.status != ApprovalStatus::Pending {
            return Err(ExecError::new(
                409,
                "APPROVAL_ALREADY_DECIDED",
                format!(
                    "审批请求 {approval_id} 已是{}状态",
                    approval_status_text(approval.status)
                ),
            ));
        }
        if !approval.approvers.iter().any(|a| a == approver) {
            return Err(ExecError::new(
                403,
                "NOT_AN_APPROVER",
                format!("{approver} 不是审批请求 {approval_id} 指定的审批人"),
            ));
        }
        store
            .update_record(ontology_id, &approval.record_id, &approval.after)
            .map_err(ExecError::from_store)?;
        let now = now_iso();
        let receipt = Receipt {
            request_key: approval.request_key.clone(),
            ontology_id: approval.ontology_id.clone(),
            action_id: approval.action_id.clone(),
            object_type: approval.object_type.clone(),
            record_id: approval.record_id.clone(),
            actor: approval.actor.clone(),
            params: approval.params.clone(),
            fingerprint: fingerprint(
                &approval.action_id,
                &approval.object_type,
                &approval.record_id,
                &approval.params,
            ),
            status: ReceiptStatus::Succeeded,
            before: approval.before.clone(),
            after: approval.after.clone(),
            error_code: None,
            error_message: None,
            external_ref: None,
            attempts: 1,
            via_approval: Some(approval.id.clone()),
            approved_by: Some(approver.to_string()),
            created_at: now.clone(),
            updated_at: now.clone(),
            compensated_at: None,
            compensation_reason: None,
        };
        self.ledger
            .upsert_receipt(&receipt)
            .map_err(ExecError::from_ledger)?;
        approval.status = ApprovalStatus::Approved;
        approval.decided_by = Some(approver.to_string());
        approval.decided_at = Some(now);
        approval.decision_reason = note.map(str::to_string);
        self.ledger
            .save_approval(&approval)
            .map_err(ExecError::from_ledger)?;
        Ok(ApprovalResult { approval, receipt })
    }

    /// 驳回待审批请求：记录不动，锁随审批状态解除。
    pub fn reject(
        &self,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalRequest, ExecError> {
        let Some(mut approval) = self
            .ledger
            .get_approval(approval_id)
            .map_err(ExecError::from_ledger)?
        else {
            return Err(ExecError::new(
                404,
                "APPROVAL_NOT_FOUND",
                format!("审批请求 {approval_id} 不存在"),
            ));
        };
        if approval.ontology_id != ontology_id {
            return Err(ExecError::new(
                404,
                "APPROVAL_NOT_FOUND",
                format!("本体 {ontology_id} 下没有审批请求 {approval_id}"),
            ));
        }
        if approval.status != ApprovalStatus::Pending {
            return Err(ExecError::new(
                409,
                "APPROVAL_ALREADY_DECIDED",
                format!(
                    "审批请求 {approval_id} 已是{}状态",
                    approval_status_text(approval.status)
                ),
            ));
        }
        if !approval.approvers.iter().any(|a| a == approver) {
            return Err(ExecError::new(
                403,
                "NOT_AN_APPROVER",
                format!("{approver} 不是审批请求 {approval_id} 指定的审批人"),
            ));
        }
        approval.status = ApprovalStatus::Rejected;
        approval.decided_by = Some(approver.to_string());
        approval.decided_at = Some(now_iso());
        approval.decision_reason = note.map(str::to_string);
        self.ledger
            .save_approval(&approval)
            .map_err(ExecError::from_ledger)?;
        Ok(approval)
    }

    pub fn list_receipts(&self, ontology_id: &str) -> Result<Vec<Receipt>, ExecError> {
        self.ledger
            .list_receipts(ontology_id)
            .map_err(ExecError::from_ledger)
    }

    pub fn list_approvals(&self, ontology_id: &str) -> Result<Vec<ApprovalRequest>, ExecError> {
        self.ledger
            .list_approvals(ontology_id)
            .map_err(ExecError::from_ledger)
    }
}

fn approval_status_text(s: ApprovalStatus) -> &'static str {
    match s {
        ApprovalStatus::Pending => "待审批",
        ApprovalStatus::Approved => "已批准",
        ApprovalStatus::Rejected => "已驳回",
    }
}

fn label_of(action: &ActionDef) -> &str {
    if !action.label.is_empty() {
        &action.label
    } else if !action.name.is_empty() {
        &action.name
    } else {
        &action.id
    }
}

fn validate_params(
    onto: &Ontology,
    action: &ActionDef,
    params: &Map<String, Value>,
) -> Result<(), ExecError> {
    let issues = check_properties(
        onto,
        &action.params,
        params,
        &format!("action:{}.params", action.id),
    );
    if issues.iter().any(|i| i.severity == Severity::Error) {
        let text: Vec<String> = issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .map(|i| format!("{}: {}", i.path, i.message))
            .collect();
        return Err(ExecError::with_issues(
            422,
            "VALIDATION_FAILED",
            text.join("；"),
            issues,
        ));
    }
    Ok(())
}

fn current_values(data: &Map<String, Value>, action: &ActionDef) -> Map<String, Value> {
    let mut out = Map::new();
    for f in &action.assignments {
        out.insert(
            f.property.clone(),
            data.get(&f.property).cloned().unwrap_or(Value::Null),
        );
    }
    out
}

fn compute_after(action: &ActionDef, ctx: &EvalContext<'_>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for f in &action.assignments {
        let expr = expr::parse(&f.expression)
            .map_err(|e| format!("赋值 {}.{} 的表达式无法解析：{e}", action.id, f.property))?;
        let value = expr
            .eval(ctx)
            .map_err(|e| format!("赋值 {}.{} 求值失败：{e}", action.id, f.property))?;
        out.insert(f.property.clone(), value);
    }
    Ok(out)
}

/// 请求指纹：动作 + 对象类型 + 记录 + 参数（对象键按字典序规范化）。
fn fingerprint(
    action_id: &str,
    object_type: &str,
    record_id: &str,
    params: &Map<String, Value>,
) -> String {
    format!(
        "action={action_id};object={object_type};record={record_id};params={}",
        canonical(&Value::Object(params.clone()))
    )
}

fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, &Value> = m.iter().collect();
            let parts: Vec<String> = sorted
                .iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => {
            let parts: Vec<String> = a.iter().map(canonical).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}
