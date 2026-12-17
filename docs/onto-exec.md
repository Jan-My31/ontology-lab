# onto-exec 实测：动作执行、幂等账本、审批与补偿

`onto/crates/onto-exec` 把动作定义（`onto-core::ActionDef`）执行成受控写入，并把执行过程落到独立账本库。对照 qOntology 的「业务逻辑与执行 + 执行中心 + 审批」，Rust 复刻第一版覆盖：**动作表达式（条件/赋值/审批触发）、参数校验、AI 治理、幂等执行账本、审批锁与批准写回、原路补偿**，并通过 `onto-api` 暴露 HTTP 接口。

## 怎么跑

```bash
cd onto
cargo test --workspace                       # core 16、store 11、exec 15（8 执行 + 7 表达式）、api 11、文档 1
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db cargo run -p onto-api
```

- 对象存储与账本分库：`ONTO_DB`（本体与记录）与 `ONTO_LEDGER`（回执/审批），各自一个连接 + 互斥锁；路由层固定「先锁执行器、再锁存储」
- 账本也可以用 `:memory:`（测试与单元测试用）

## 动作定义（写在 Ontology JSON 的 `actions` 里）

```json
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
  "ai": {"exposed": true, "requires_confirmation": true},
  "approval": {"when": "daysBetween(record.promised_date, params.new_date) > 14", "approvers": ["delivery_head"]}
}
```

- 保存本体时做两道校验：`onto-core::validate`（动作 id 唯一、`object_type` 存在、参数重名、`params` 的枚举/引用指向存在、赋值目标必须是该对象类型的属性、审批策略要有条件与审批人）与 `onto-exec::Executor::validate_actions`（三条表达式语法可解析）。任一条 error 422 不落库
- `condition` 为空表示始终可执行；写了空串直接报 `action_condition_blank`
- `assignments` 全部对**改前记录**与 `params` 求值，一次性组成补丁；只允许写声明过的属性
- `ai.exposed=false` 的动作智能体拿不到（403 `ACTION_NOT_EXPOSED`）；`requires_confirmation=true` 时智能体调用返回 428，人执行不受影响
- `approval.when` 为真时不写记录，生成审批请求并锁记录；`approvers` 是审批主体标识（后续可由 `onto-auth` 的岗位解析替换）

## 表达式小语言

| 能力 | 写法 |
| --- | --- |
| 记录与参数 | `record.promised_date`、`params.new_date`；缺失成员按 `null` |
| 日期与函数 | `today` 或 `today()`（UTC 日期）、`daysBetween(from, to)`（`to - from` 天数）、`len(x)`、`coalesce(a, b, ...)` |
| 比较与逻辑 | `== != < <= > >=`、`&& \|\| !`（短路）；数字按数值比，日期用 ISO 字符串字典序 |
| 算术 | `+ - * /`、括号、一元负号；`+` 左侧是字符串时做拼接 |
| 字面量 | 字符串（单/双引号）、整数/小数、`true`/`false`/`null` |

求值错误给稳定消息：未知标识符、未知函数、不能比较大小、除数为 0、不是日期、`len` 不支持的类型。语法错误带字符位置。

## 执行顺序（`Executor::execute`）

1. `request_key` / `actor` 非空（否则 400）
2. 动作存在（404）、智能体不能调用未暴露动作（403）
3. 记录存在（404）且对象类型匹配（422）
4. 参数按 `action.params` 走 `onto_core::check_properties`（422 带 issues）
5. 智能体 + `ai.requires_confirmation` → **428，无写入、无回执**
6. 幂等键：已有回执且指纹不同 → 409 `IDEMPOTENCY_KEY_REUSED`；已成功 → 原回执重放；已补偿 → 409 `REQUEST_KEY_COMPENSATED`；已失败 → 允许重试且 `attempts+1`
7. 已有同键审批单：待审批且同参数 → 返回同一张审批单（`idempotent=true`）；已有结论 → 409 `APPROVAL_ALREADY_DECIDED`（换新请求编号）
8. 记录被**其他**待审批请求锁住 → 409 `RECORD_LOCKED`
9. 前置条件为假 → 422 `PRECONDITION_FAILED`（不落回执）
10. 求赋值：失败先落 `failed` 回执（`ASSIGNMENT_FAILED`）再报错
11. 审批策略命中 → 建审批请求并返回 `awaiting_approval`（202）
12. 调 `Backend::update_record`：校验/唯一冲突等错误先落 `failed` 回执再原样报错；成功落 `succeeded` 回执

指纹 = 动作 id + 对象类型 + 记录 id + 参数（对象键按字典序规范化），所以参数键顺序不同仍算同一次请求。

## HTTP 接口（`onto-api` 新增）

| 方法 | 路径 | 说明 | 返回 |
| --- | --- | --- | --- |
| POST | `/api/ontologies/{id}/actions/{aid}/execute` | 请求体 `{record_id, params?, request_key, actor, as_agent?}` | 首次执行 201 `{outcome:"done", idempotent:false, receipt}`；重放 200 `idempotent:true`；待审批 202 `{outcome:"awaiting_approval", approval}` |
| GET | `/api/ontologies/{id}/receipts` | 执行账本 | `{count, receipts[]}` |
| POST | `/api/ontologies/{id}/receipts/{key}/compensate` | 请求体 `{reason}` | `{already_compensated, receipt}` |
| GET | `/api/ontologies/{id}/approvals` | 审批列表，待审批排前 | `{count, approvals[]}` |
| POST | `/api/ontologies/{id}/approvals/{aid}/approve` | 请求体 `{approver, note?}` | `{approval, receipt}` |
| POST | `/api/ontologies/{id}/approvals/{aid}/reject` | 请求体 `{approver, note?}` | `{approval}` |

既有的 `PATCH`/`DELETE` 记录接口增加锁检查：记录有待审批请求时返回 409 `RECORD_LOCKED`。

执行层错误沿用统一外壳 `{"error":{"code","message","issues"}}`：

| 状态码 | `code` |
| --- | --- |
| 400 | `REQUEST_KEY_REQUIRED`、`ACTOR_REQUIRED` |
| 403 | `ACTION_NOT_EXPOSED`、`NOT_AN_APPROVER` |
| 404 | `ACTION_NOT_FOUND`、`RECORD_NOT_FOUND`、`RECEIPT_NOT_FOUND`、`APPROVAL_NOT_FOUND` |
| 409 | `IDEMPOTENCY_KEY_REUSED`、`REQUEST_KEY_COMPENSATED`、`RECORD_LOCKED`、`COMPENSATION_CONFLICT`、`RECEIPT_NOT_COMPENSABLE`、`APPROVAL_ALREADY_DECIDED`、`UNIQUE_VIOLATION` / 其他存储冲突码 |
| 422 | `VALIDATION_FAILED`（含 `issues`）、`PRECONDITION_FAILED`、`OBJECT_TYPE_MISMATCH`、`ASSIGNMENT_FAILED`、`CONDITION_ERROR`、`APPROVAL_CONDITION_ERROR` |
| 428 | `ACTION_CONFIRMATION_REQUIRED`（文案明确「未执行任何写入，请不要换用其他工具绕过」） |
| 500 | `LEDGER_ERROR`、`BACKEND_ERROR` |

## 真实请求实测（2026-12-17）

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-exec-verify.db ONTO_LEDGER=/tmp/onto-exec-ledger.db ONTO_ADDR=127.0.0.1:18788`。35 步原始请求与响应在 `evidence/onto-exec-flow.json`，重启后的读取在 `evidence/onto-exec-restart.json`。

本体：`order`（name 必填唯一、status、promised_date、requested_date、change_reason、note）；动作 `change_date`（条件「未关闭」，改承诺日与原因，`requires_confirmation=true`）与 `request_extension`（条件同前，超过 14 天走审批，审批人 `delivery_head`）。初始两单 SO-1 / SO-2 承诺日 2027-01-10。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 2 | 保存条件写成 `record.status ==` 的本体 | 422 `VALIDATION_FAILED`，issue `invalid_condition_expression`，未落库 |
| 3 | 保存合法本体（两个动作） | 200 |
| 4-5 | 写入 SO-1、SO-2 | 201 各一条 |
| 6 | 人工执行 `change_date`：K1 改到 2027-01-20、原因「客户要求」 | 201 `done`，回执 `before.promised_date=2027-01-10`、`after=2027-01-20` |
| 7 | K1 同键同参数重放（键顺序不同） | 200 `idempotent=true`，回执与首次逐字段相同 |
| 8 | K1 同键换日期 2027-01-25 | 409 `IDEMPOTENCY_KEY_REUSED` |
| 9 | 智能体（`as_agent=true`）调 `change_date` | 428 `ACTION_CONFIRMATION_REQUIRED`，文案含「不要换用其他工具」 |
| 10 | 缺 `new_date` | 422 `VALIDATION_FAILED`，issue `required_missing` |
| 11 | `request_extension` E1：延到 2027-02-10（21 天） | 202 `awaiting_approval`，审批单 `apr_...` 待审批 |
| 12 | 读 SO-1 | 承诺日仍 2027-01-20，`requested_date` 未写 |
| 13 | 审批期间 `PATCH` SO-1 | 409 `RECORD_LOCKED` |
| 14 | E1 同键同参数重放 | 202 `idempotent=true`，同一审批单 id |
| 15 | `bob` 批准 | 403 `NOT_AN_APPROVER` |
| 16 | `delivery_head` 批准（意见「同意顺延」） | 200，审批 `approved`，回执 `via_approval=apr_...`、`approved_by=delivery_head` |
| 17 | 读 SO-1 | 承诺日 2027-02-10、`requested_date` 2027-02-10、原因「客户整批调整」 |
| 18 | 批准后 `PATCH` SO-1 备注 | 200，锁已释放 |
| 19 | 再次批准 | 409 `APPROVAL_ALREADY_DECIDED` |
| 20 | 另一人把承诺日改成 2027-02-15 | 200 |
| 21 | 此时补偿 E1 | 409 `COMPENSATION_CONFLICT` |
| 22 | 把承诺日调回 2027-02-10 | 200 |
| 23 | 补偿 E1（原因「客户取消」） | 200 `already_compensated=false`，承诺日回 2027-01-20，`requested_date`/申请字段复原 |
| 24 | 再补偿 E1（原因「再撤一次」） | 200 `already_compensated=true`，原补偿原因不变 |
| 25 | 补偿 K1（倒序第二笔） | 200，承诺日回 2027-01-10 |
| 26 | 读 SO-1 | 2027-01-10，`requested_date` / `change_reason` 为空 |
| 27 | 已补偿的 K1 重放执行 | 409 `REQUEST_KEY_COMPENSATED` |
| 28 | E2：SO-2 延到 2027-03-01（50 天） | 202，待审批 |
| 29 | 待审批期间 `DELETE` SO-2 | 409 `RECORD_LOCKED` |
| 30 | `delivery_head` 驳回 E2（「幅度太大」） | 200 `rejected` |
| 31 | 被驳回的 E2 请求编号再申请 | 409 `APPROVAL_ALREADY_DECIDED` |
| 32 | 驳回后解锁，`DELETE` SO-2 | 204 |
| 33 | `GET receipts` | 2 条，均为 `compensated` |
| 34 | `GET approvals` | 2 条（1 批准 1 驳回） |
| 35 | 补偿不存在的请求编号 | 404 `RECEIPT_NOT_FOUND` |

持久化：停进程后用同一 `ONTO_DB` 与 `ONTO_LEDGER` 重启，`receipts` 仍 2 条且均 `compensated`、`approvals` 仍 2 条、SO-2 已删、SO-1 承诺日回到 2027-01-10。

自动化测试：`onto-exec` 8 个执行测试（幂等重放/换参冲突、前置条件不落回执、参数校验、AI 治理、失败回执与重试计数、审批锁与批准写回、驳回解锁、补偿冲突与倒序补偿、表达式语法校验）与 7 个表达式测试；`onto-api` 新增 5 个 HTTP 动作测试（保存拦语法错误、执行重放冲突与 428、审批锁与批准、驳回解锁与删记录拦截、补偿与冲突），既有 6 个接口测试同步改为注入执行器。

## 这一版没做的事

- 没有函数库（自定义可复用函数定义）、没有批量执行调度与执行中心页面；动作只支持「表达式赋值」一种类型，没有外部 HTTP 调用与补偿重试队列
- `external_ref` 保留字段但未接入真实外部系统，回执里为空
- 审批人是一个字符串清单，没有接组织/岗位解析；审批通过后也没有多级会签与超时升级
- 审批依据的是申请时快照的 `after`，记录在锁定期被数据库外直接改写时，批准会用旧快照覆盖（`onto-api` 之外直连存储不受锁约束）
- 账本与对象存储不在同一个事务里：写入成功但回执落库失败时可能出现「有写入无回执」；单机 SQLite 未做并发与崩溃恢复测试
- HTTP 仍无鉴权：`actor`、`approver` 都是调用方自报；`as_agent` 也是自报标记（等 `onto-auth` 落地后由身份推导）
- React 工作台尚未切到 onto 服务（订单列表/详情/审批页仍在 ObjectStack 上），下一步是把 `web/` 的取数切到 `onto-api`
