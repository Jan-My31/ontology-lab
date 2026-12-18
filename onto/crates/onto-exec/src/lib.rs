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

use expr::{EvalContext, truthy, values_equal};
use ledger::{
    ApprovalDecision, ApprovalRequest, ApprovalStatus, Ledger, LedgerError, Receipt, ReceiptStatus,
    new_id, now_iso, parse_iso_secs, today_iso,
};
use onto_core::{
    ActionDef, ApprovalStage, FunctionDef, Issue, Ontology, Severity, check_properties,
};
use onto_store::{Backend, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// 执行层错误：带 HTTP 语义的状态码、稳定错误码、可读文案与可选 issues。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecError {
    pub status: u16,
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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

/// 审批通过/推进的结果：审批单、最终回执（中间级为 None）与是否仍在等待后续审批。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalResult {
    pub approval: ApprovalRequest,
    /// 最终通过时生成的回执；中间级通过时为 None（尚未写记录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Receipt>,
    /// 为真表示本级已通过但还有后续审批级，记录仍被锁定。
    #[serde(default)]
    pub pending: bool,
}

/// 单次批量执行最多处理的条目数。
pub const MAX_BATCH_ITEMS: usize = 100;

/// 批量执行里的单条请求。
pub struct BatchItem<'a> {
    pub record_id: &'a str,
    pub params: &'a Map<String, Value>,
    pub request_key: &'a str,
}

/// 批量执行请求：同一动作作用于多条记录，每条自带幂等请求编号。
pub struct BatchRequest<'a> {
    pub action_id: &'a str,
    pub actor: &'a str,
    pub as_agent: bool,
    pub items: &'a [BatchItem<'a>],
}

/// 批量执行里每一条的结果：成功时带 `outcome`，失败时带 `error`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchItemResult {
    pub index: usize,
    pub record_id: String,
    pub request_key: String,
    pub ok: bool,
    /// 与单条接口一致的 HTTP 语义状态：201 首次执行、200 重放、202 待审批、其余为错误状态。
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<ExecOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ExecError>,
}

/// 批量执行汇总。逐条独立执行，**不是**跨条事务：失败的条目不影响已成功的条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchResult {
    pub action_id: String,
    pub total: usize,
    pub succeeded: usize,
    pub awaiting_approval: usize,
    pub failed: usize,
    pub idempotent: usize,
    pub results: Vec<BatchItemResult>,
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

    /// 校验动作与函数库里的表达式：
    /// 语法、根标识符（动作可用 `record` / `params` / `today`；函数体只能用 `params` / `today`）、
    /// 调用名是否存在（内置或函数库）、用户函数实参个数、函数调用是否成环。
    /// 结构校验（重名、赋值目标等）在 `onto-core::validate`。
    pub fn validate_expressions(onto: &Ontology) -> Vec<Issue> {
        const BUILTINS: [&str; 4] = ["today", "daysBetween", "len", "coalesce"];
        let functions: BTreeMap<&str, &FunctionDef> = onto
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f))
            .collect();
        let mut issues = Vec::new();
        let mut call_graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for f in &onto.functions {
            let path = format!("function:{}", f.id);
            match expr::parse(&f.expression) {
                Ok(parsed) => {
                    let called = check_expression(
                        &parsed,
                        &path,
                        &["params", "today"],
                        &BUILTINS,
                        &functions,
                        &mut issues,
                    );
                    call_graph.entry(f.name.clone()).or_default().extend(called);
                }
                Err(e) => issues.push(expr_issue(
                    "invalid_function_expression",
                    path,
                    format!("函数体表达式无法解析：{e}"),
                )),
            }
        }

        // 函数调用成环（含直接/间接递归）：保存时拦截，运行时另有深度兜底
        let mut state: BTreeMap<String, u8> = BTreeMap::new();
        for name in onto.functions.iter().map(|f| f.name.as_str()) {
            if state.get(name).copied().unwrap_or(0) == 0 {
                let mut stack = Vec::new();
                if let Some(cycle) = visit_function(name, &call_graph, &mut state, &mut stack) {
                    let first_id = onto
                        .function_by_name(&cycle[0])
                        .map(|f| f.id.clone())
                        .unwrap_or_else(|| cycle[0].clone());
                    issues.push(expr_issue(
                        "recursive_function",
                        format!("function:{first_id}"),
                        format!("函数调用成环：{}", cycle.join(" -> ")),
                    ));
                    break;
                }
            }
        }

        for action in &onto.actions {
            if let Some(cond) = action.condition.as_deref() {
                check_expression_source(
                    cond,
                    &format!("action:{}.condition", action.id),
                    "invalid_condition_expression",
                    "前置条件",
                    &["record", "params", "today"],
                    &BUILTINS,
                    &functions,
                    &mut issues,
                );
            }
            for f in &action.assignments {
                check_expression_source(
                    &f.expression,
                    &format!("action:{}.assignment:{}", action.id, f.property),
                    "invalid_assignment_expression",
                    "赋值",
                    &["record", "params", "today"],
                    &BUILTINS,
                    &functions,
                    &mut issues,
                );
            }
            if let Some(ap) = &action.approval {
                check_expression_source(
                    &ap.when,
                    &format!("action:{}.approval.when", action.id),
                    "invalid_approval_expression",
                    "审批触发",
                    &["record", "params", "today"],
                    &BUILTINS,
                    &functions,
                    &mut issues,
                );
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
            functions: &onto.functions,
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
                let stages = if policy.stages.is_empty() {
                    vec![ApprovalStage {
                        name: String::new(),
                        approvers: policy.approvers.clone(),
                        approver_roles: policy.approver_roles.clone(),
                        timeout_seconds: None,
                        escalate_to: Vec::new(),
                    }]
                } else {
                    policy.stages.clone()
                };
                let approvers = stages
                    .first()
                    .map(|s| s.approvers.clone())
                    .unwrap_or_default();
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
                    approvers,
                    status: ApprovalStatus::Pending,
                    decided_by: None,
                    decided_at: None,
                    decision_reason: None,
                    created_at: now.clone(),
                    stages,
                    current_stage: 0,
                    decisions: Vec::new(),
                    stage_started_at: now,
                    escalated: false,
                    escalated_at: None,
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

    /// 批量执行同一动作的多条请求。
    ///
    /// 信封级问题（actor 为空、items 为空/超上限、动作不存在/未暴露给智能体、批量内请求编号重复）
    /// 在动任何一条之前整批拒绝；通过后逐条调用 [`Executor::execute`]，单条业务错误
    /// （记录不存在、对象类型不符、参数校验失败、前置条件不满足、记录被锁等）只记在该条结果里，
    /// 其余条目继续执行。每条的幂等、审批与回执语义与单条接口完全一致。
    pub fn execute_batch<B: Backend + ?Sized>(
        &self,
        store: &B,
        onto: &Ontology,
        req: &BatchRequest<'_>,
    ) -> Result<BatchResult, ExecError> {
        if req.actor.trim().is_empty() {
            return Err(ExecError::new(
                400,
                "ACTOR_REQUIRED",
                "批量执行必须说明调用方 actor",
            ));
        }
        if req.items.is_empty() {
            return Err(ExecError::new(
                400,
                "BATCH_EMPTY",
                "批量执行至少要有 1 条请求",
            ));
        }
        if req.items.len() > MAX_BATCH_ITEMS {
            return Err(ExecError::new(
                400,
                "BATCH_TOO_LARGE",
                format!(
                    "批量执行最多 {MAX_BATCH_ITEMS} 条，收到 {} 条",
                    req.items.len()
                ),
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
        let mut seen_keys: BTreeSet<&str> = BTreeSet::new();
        for (index, item) in req.items.iter().enumerate() {
            if item.record_id.trim().is_empty() {
                return Err(ExecError::new(
                    400,
                    "RECORD_ID_REQUIRED",
                    format!("第 {index} 条缺少 record_id"),
                ));
            }
            if item.request_key.trim().is_empty() {
                return Err(ExecError::new(
                    400,
                    "REQUEST_KEY_REQUIRED",
                    format!("第 {index} 条缺少非空的请求编号 request_key"),
                ));
            }
            if !seen_keys.insert(item.request_key) {
                return Err(ExecError::new(
                    400,
                    "DUPLICATE_REQUEST_KEY",
                    format!("批量内请求编号 {} 重复（第 {index} 条）", item.request_key),
                ));
            }
        }

        let mut results = Vec::with_capacity(req.items.len());
        let mut succeeded = 0usize;
        let mut awaiting_approval = 0usize;
        let mut failed = 0usize;
        let mut idempotent = 0usize;
        for (index, item) in req.items.iter().enumerate() {
            let outcome = self.execute(
                store,
                onto,
                &ExecuteRequest {
                    action_id: req.action_id,
                    record_id: item.record_id,
                    params: item.params,
                    request_key: item.request_key,
                    actor: req.actor,
                    as_agent: req.as_agent,
                },
            );
            match outcome {
                Ok(out) => {
                    let status = match &out {
                        ExecOutcome::Done {
                            idempotent: false, ..
                        } => 201,
                        ExecOutcome::Done {
                            idempotent: true, ..
                        } => 200,
                        ExecOutcome::AwaitingApproval { .. } => 202,
                    };
                    let is_replay = match &out {
                        ExecOutcome::Done { idempotent, .. }
                        | ExecOutcome::AwaitingApproval { idempotent, .. } => *idempotent,
                    };
                    if is_replay {
                        idempotent += 1;
                    }
                    match &out {
                        ExecOutcome::Done { .. } => succeeded += 1,
                        ExecOutcome::AwaitingApproval { .. } => awaiting_approval += 1,
                    }
                    results.push(BatchItemResult {
                        index,
                        record_id: item.record_id.to_string(),
                        request_key: item.request_key.to_string(),
                        ok: true,
                        status,
                        outcome: Some(out),
                        error: None,
                    });
                }
                Err(err) => {
                    failed += 1;
                    let status = err.status;
                    results.push(BatchItemResult {
                        index,
                        record_id: item.record_id.to_string(),
                        request_key: item.request_key.to_string(),
                        ok: false,
                        status,
                        outcome: None,
                        error: Some(err),
                    });
                }
            }
        }
        Ok(BatchResult {
            action_id: req.action_id.to_string(),
            total: req.items.len(),
            succeeded,
            awaiting_approval,
            failed,
            idempotent,
            results,
        })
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

    /// 当前待表决级：优先取 `stages[current_stage]`，越界回退首级，空阶段回退为单级 `approvers`。
    fn stage_of(approval: &ApprovalRequest) -> ApprovalStage {
        approval
            .stages
            .get(approval.current_stage)
            .or_else(|| approval.stages.first())
            .cloned()
            .unwrap_or_else(|| ApprovalStage {
                name: String::new(),
                approvers: approval.approvers.clone(),
                approver_roles: Vec::new(),
                timeout_seconds: None,
                escalate_to: Vec::new(),
            })
    }

    /// 本级有效表决主体：本级 `approvers`，超时升级后并入 `escalate_to`。
    fn effective_approvers(stage: &ApprovalStage, escalated: bool) -> Vec<&str> {
        let mut out: Vec<&str> = stage.approvers.iter().map(String::as_str).collect();
        if escalated {
            for a in &stage.escalate_to {
                if !out.contains(&a.as_str()) {
                    out.push(a.as_str());
                }
            }
        }
        out
    }

    /// 当前级超时则追加升级审批人；非待审批或已升级不重复处理，升级时落库。
    fn escalate_if_due(
        &self,
        approval: &mut ApprovalRequest,
        now_iso: &str,
    ) -> Result<bool, ExecError> {
        if approval.status != ApprovalStatus::Pending || approval.escalated {
            return Ok(false);
        }
        let stage = Self::stage_of(approval);
        let Some(timeout) = stage.timeout_seconds else {
            return Ok(false);
        };
        let (Some(started), Some(now_secs)) = (
            parse_iso_secs(&approval.stage_started_at),
            parse_iso_secs(now_iso),
        ) else {
            return Ok(false);
        };
        let timeout = i64::try_from(timeout).unwrap_or(i64::MAX);
        if now_secs < started.saturating_add(timeout) {
            return Ok(false);
        }
        approval.escalated = true;
        approval.escalated_at = Some(now_iso.to_string());
        self.ledger
            .save_approval(approval)
            .map_err(ExecError::from_ledger)?;
        Ok(true)
    }

    /// 取单个审批请求快照（供 API 层解析动态审批角色）。
    pub fn get_approval(
        &self,
        ontology_id: &str,
        approval_id: &str,
    ) -> Result<Option<ApprovalRequest>, ExecError> {
        let approval = self
            .ledger
            .get_approval(approval_id)
            .map_err(ExecError::from_ledger)?;
        Ok(approval.filter(|a| a.ontology_id == ontology_id))
    }

    /// 批准待审批请求：多级会签逐级推进，最后一级通过后代写记录并生成执行回执。
    pub fn approve<B: Backend + ?Sized>(
        &self,
        store: &B,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalResult, ExecError> {
        self.approve_with_extra(store, ontology_id, approval_id, approver, note, &[])
    }

    /// 批准，并追加由 API 层按角色动态解析出的审批人（`extra_approvers`）。
    pub fn approve_with_extra<B: Backend + ?Sized>(
        &self,
        store: &B,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
        extra_approvers: &[String],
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
        let now = now_iso();
        self.escalate_if_due(&mut approval, &now)?;
        let stage_index = approval.current_stage;
        let stage = Self::stage_of(&approval);
        let allowed = Self::effective_approvers(&stage, approval.escalated);
        let allowed_extra = extra_approvers.iter().any(|a| a == approver);
        if !allowed.contains(&approver) && !allowed_extra {
            return Err(ExecError::new(
                403,
                "NOT_AN_APPROVER",
                format!(
                    "{approver} 不是审批请求 {approval_id} 第 {} 级的审批人",
                    stage_index + 1
                ),
            ));
        }
        if approval.decisions.iter().any(|d| d.approver == approver) {
            return Err(ExecError::new(
                409,
                "APPROVER_ALREADY_DECIDED",
                format!("{approver} 已在本审批中表决过，不能重复表决"),
            ));
        }
        approval.decisions.push(ApprovalDecision {
            stage: stage_index,
            approver: approver.to_string(),
            approved: true,
            note: note.map(str::to_string),
            at: now.clone(),
        });
        let total_stages = approval.stages.len().max(1);
        if stage_index + 1 < total_stages {
            approval.current_stage = stage_index + 1;
            approval.stage_started_at = now;
            approval.escalated = false;
            approval.escalated_at = None;
            self.ledger
                .save_approval(&approval)
                .map_err(ExecError::from_ledger)?;
            return Ok(ApprovalResult {
                approval,
                receipt: None,
                pending: true,
            });
        }
        store
            .update_record(ontology_id, &approval.record_id, &approval.after)
            .map_err(ExecError::from_store)?;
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
        Ok(ApprovalResult {
            approval,
            receipt: Some(receipt),
            pending: false,
        })
    }

    /// 驳回待审批请求：记录不动，锁随审批状态解除。
    pub fn reject(
        &self,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
    ) -> Result<ApprovalRequest, ExecError> {
        self.reject_with_extra(ontology_id, approval_id, approver, note, &[])
    }

    /// 驳回，并追加按角色动态解析出的审批人。
    pub fn reject_with_extra(
        &self,
        ontology_id: &str,
        approval_id: &str,
        approver: &str,
        note: Option<&str>,
        extra_approvers: &[String],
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
        let now = now_iso();
        self.escalate_if_due(&mut approval, &now)?;
        let stage_index = approval.current_stage;
        let stage = Self::stage_of(&approval);
        let allowed = Self::effective_approvers(&stage, approval.escalated);
        let allowed_extra = extra_approvers.iter().any(|a| a == approver);
        if !allowed.contains(&approver) && !allowed_extra {
            return Err(ExecError::new(
                403,
                "NOT_AN_APPROVER",
                format!(
                    "{approver} 不是审批请求 {approval_id} 第 {} 级的审批人",
                    stage_index + 1
                ),
            ));
        }
        approval.decisions.push(ApprovalDecision {
            stage: stage_index,
            approver: approver.to_string(),
            approved: false,
            note: note.map(str::to_string),
            at: now.clone(),
        });
        approval.status = ApprovalStatus::Rejected;
        approval.decided_by = Some(approver.to_string());
        approval.decided_at = Some(now);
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
        let mut approvals = self
            .ledger
            .list_approvals(ontology_id)
            .map_err(ExecError::from_ledger)?;
        let now = now_iso();
        for approval in &mut approvals {
            self.escalate_if_due(approval, &now)?;
        }
        Ok(approvals)
    }
}

fn expr_issue(code: &str, path: String, message: impl Into<String>) -> Issue {
    Issue {
        severity: Severity::Error,
        code: code.to_string(),
        path,
        message: message.into(),
    }
}

/// 解析并检查一段表达式；语法错误用调用方给定的稳定错误码。
#[allow(clippy::too_many_arguments)]
fn check_expression_source(
    src: &str,
    path: &str,
    syntax_code: &str,
    label: &str,
    allowed_roots: &[&str],
    builtins: &[&str],
    functions: &BTreeMap<&str, &FunctionDef>,
    issues: &mut Vec<Issue>,
) {
    match expr::parse(src) {
        Ok(parsed) => {
            check_expression(&parsed, path, allowed_roots, builtins, functions, issues);
        }
        Err(e) => issues.push(expr_issue(
            syntax_code,
            path.to_string(),
            format!("{label}表达式无法解析：{e}"),
        )),
    }
}

/// 检查根标识符与函数调用；返回本次用到的用户函数名（供调用图使用）。
fn check_expression(
    parsed: &expr::Expr,
    path: &str,
    allowed_roots: &[&str],
    builtins: &[&str],
    functions: &BTreeMap<&str, &FunctionDef>,
    issues: &mut Vec<Issue>,
) -> Vec<String> {
    for root in parsed.root_identifiers() {
        if !allowed_roots.contains(&root.as_str()) {
            issues.push(expr_issue(
                "invalid_expression_identifier",
                path.to_string(),
                format!(
                    "表达式里不能使用标识符 {root}；这里只允许 {}",
                    allowed_roots.join(" / ")
                ),
            ));
        }
    }
    let mut called_user = Vec::new();
    for (name, argc) in parsed.calls() {
        if builtins.contains(&name.as_str()) {
            continue;
        }
        match functions.get(name.as_str()) {
            Some(f) => {
                called_user.push(name.clone());
                if f.params.len() != argc {
                    issues.push(expr_issue(
                        "function_arity_mismatch",
                        path.to_string(),
                        format!(
                            "调用函数 {name} 需要 {} 个参数，实际传了 {argc} 个",
                            f.params.len()
                        ),
                    ));
                }
            }
            None => issues.push(expr_issue(
                "unknown_function",
                path.to_string(),
                format!("调用了未定义的函数 {name}"),
            )),
        }
    }
    called_user
}

/// 三色 DFS：返回成环路径（如 `a -> b -> a`），没有环返回 None。
fn visit_function(
    name: &str,
    graph: &BTreeMap<String, BTreeSet<String>>,
    state: &mut BTreeMap<String, u8>,
    stack: &mut Vec<String>,
) -> Option<Vec<String>> {
    state.insert(name.to_string(), 1);
    stack.push(name.to_string());
    if let Some(nexts) = graph.get(name) {
        for next in nexts {
            match state.get(next.as_str()).copied().unwrap_or(0) {
                1 => {
                    let pos = stack.iter().position(|x| x == next).unwrap_or(0);
                    let mut cycle = stack[pos..].to_vec();
                    cycle.push(next.clone());
                    return Some(cycle);
                }
                0 => {
                    if let Some(cycle) = visit_function(next, graph, state, stack) {
                        return Some(cycle);
                    }
                }
                _ => {}
            }
        }
    }
    stack.pop();
    state.insert(name.to_string(), 2);
    None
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
