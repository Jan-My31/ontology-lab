# onto-exec 实测：函数库、动作执行、幂等账本、审批与补偿、批量执行

`onto/crates/onto-exec` 把动作定义（`onto-core::ActionDef`）执行成受控写入，并把执行过程落到独立账本库。当前覆盖：**函数库（可复用表达式函数）、动作表达式（条件/赋值/审批触发）、参数校验、AI 治理、幂等执行账本、审批锁与批准写回、原路补偿、批量执行**，并通过 `onto-api` 暴露 HTTP 接口。

## 怎么跑

```bash
cd onto
cargo test --workspace                       # core 18、store 11、exec 20（11 执行 + 9 表达式）、api 13（6 基础 + 7 动作）、文档 1
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db cargo run -p onto-api
```

- 对象存储与账本分库：`ONTO_DB`（本体与记录）与 `ONTO_LEDGER`（回执/审批），各自一个连接 + 互斥锁；路由层固定「先锁执行器、再锁存储」
- 账本也可以用 `:memory:`（测试与单元测试用）

## 函数库（写在 Ontology JSON 的 `functions` 里）

```json
{
  "id": "fn_is_big_shift",
  "name": "isBigShift",
  "label": "是否大跨度延期",
  "params": [
    {"name": "from_date", "data_type": "date"},
    {"name": "to_date", "data_type": "date"}
  ],
  "expression": "daysBetween(params.from_date, params.to_date) > 14"
}
```

- 调用方式：在动作的 `condition`、`assignments[].expression`、`approval.when`（以及其他函数体）里写 `name(args...)`；实参按位置绑定到函数的 `params.<参数名>`
- 作用域：函数体只能读自己的参数、`today` 与内置函数/其他函数，**看不到调用方的 `record`**；需要记录字段时由调用方显式传参，如 `isBigShift(record.promised_date, params.new_date)`
- 结构校验（`onto-core::validate`）：函数 id / 名称唯一、名称须为合法标识符且不能占用 `record` / `params` / `today` / `true` / `false` / `null` 与内置函数名、参数不重名、参数枚举/引用存在、函数体非空
- 表达式校验（`onto-exec::Executor::validate_expressions`）：函数体与动作表达式必须能解析；根标识符受作用域限制（函数体仅 `params` / `today`，动作可用 `record` / `params` / `today`）；调用的函数必须已定义；调用用户函数的实参个数必须匹配；函数调用图在保存时做三色 DFS 查环，直接/间接递归返回 422 `recursive_function`；运行时另有 16 层深度兜底
- 版本差异（`onto-core::version`）：新增函数非破坏；删除函数、改函数名/参数/函数体算破坏，并把调用了该函数的动作所挂对象类型记入 `impacted`；改标签/说明不算破坏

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

- 保存本体时做两道校验：`onto-core::validate`（动作 id 唯一、`object_type` 存在、参数重名、`params` 的枚举/引用指向存在、赋值目标必须是该对象类型的属性、审批策略要有条件与审批人）与 `onto-exec::Executor::validate_expressions`（动作与函数的表达式静态校验：语法、作用域、未定义函数、用户函数实参个数、递归环）。任一条 error 422 不落库
- `condition` 为空表示始终可执行；写了空串直接报 `action_condition_blank`
- `assignments` 全部对**改前记录**与 `params` 求值，一次性组成补丁；只允许写声明过的属性
- `ai.exposed=false` 的动作智能体拿不到（403 `ACTION_NOT_EXPOSED`）；`requires_confirmation=true` 时智能体调用返回 428，人执行不受影响
- `approval.when` 为真时不写记录，生成审批请求并锁记录；`approvers` 是审批主体标识（后续可由 `onto-auth` 的岗位解析替换）

## 表达式小语言

| 能力 | 写法 |
| --- | --- |
| 记录与参数 | `record.promised_date`、`params.new_date`；缺失成员按 `null` |
| 自定义函数 | `isBigShift(record.promised_date, params.new_date)`（定义在本体 `functions`，可嵌套调用） |
| 日期与函数 | `today` 或 `today()`（UTC 日期）、`daysBetween(from, to)`（`to - from` 天数）、`len(x)`、`coalesce(a, b, ...)` |
| 比较与逻辑 | `== != < <= > >=`、`&& \|\| !`（短路）；数字按数值比，日期用 ISO 字符串字典序 |
| 算术 | `+ - * /`、括号、一元负号；`+` 左侧是字符串时做拼接 |
| 字面量 | 字符串（单/双引号）、整数/小数、`true`/`false`/`null` |

求值错误给稳定消息：未知标识符、未知函数、不能比较大小、除数为 0、不是日期、`len` 不支持的类型。语法错误带字符位置。

## 执行顺序（`Executor::execute`）

> 保存本体时 `validate_expressions` 已确保条件/赋值/审批里的函数都能解析；执行时按当前请求的 `record` 与 `params` 求值。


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
| POST | `/api/ontologies/{id}/actions/{aid}/execute-batch` | 请求体 `{actor, as_agent?, items:[{record_id, params?, request_key}]}`；单次最多 100 条、批内请求编号不可重复 | 200 `{action_id,total,succeeded,awaiting_approval,failed,idempotent,results[]}`；信封错误 400/403/404/428 |
| GET | `/api/ontologies/{id}/receipts` | 执行账本 | `{count, receipts[]}` |
| POST | `/api/ontologies/{id}/receipts/{key}/compensate` | 请求体 `{reason}` | `{already_compensated, receipt}` |
| GET | `/api/ontologies/{id}/approvals` | 审批列表，待审批排前 | `{count, approvals[]}` |
| POST | `/api/ontologies/{id}/approvals/{aid}/approve` | 请求体 `{approver, note?}` | `{approval, receipt}` |
| POST | `/api/ontologies/{id}/approvals/{aid}/reject` | 请求体 `{approver, note?}` | `{approval}` |

既有的 `PATCH`/`DELETE` 记录接口增加锁检查：记录有待审批请求时返回 409 `RECORD_LOCKED`。

执行层错误沿用统一外壳 `{"error":{"code","message","issues"}}`：

| 状态码 | `code` |
| --- | --- |
| 400 | `REQUEST_KEY_REQUIRED`、`ACTOR_REQUIRED`、`RECORD_ID_REQUIRED`、`BATCH_EMPTY`、`BATCH_TOO_LARGE`、`DUPLICATE_REQUEST_KEY` |
| 403 | `ACTION_NOT_EXPOSED`、`NOT_AN_APPROVER` |
| 404 | `ACTION_NOT_FOUND`、`RECORD_NOT_FOUND`、`RECEIPT_NOT_FOUND`、`APPROVAL_NOT_FOUND` |
| 409 | `IDEMPOTENCY_KEY_REUSED`、`REQUEST_KEY_COMPENSATED`、`RECORD_LOCKED`、`COMPENSATION_CONFLICT`、`RECEIPT_NOT_COMPENSABLE`、`APPROVAL_ALREADY_DECIDED`、`UNIQUE_VIOLATION` / 其他存储冲突码 |
| 422 | `VALIDATION_FAILED`（含 `issues`）、`PRECONDITION_FAILED`、`OBJECT_TYPE_MISMATCH`、`ASSIGNMENT_FAILED`、`CONDITION_ERROR`、`APPROVAL_CONDITION_ERROR` |
| 428 | `ACTION_CONFIRMATION_REQUIRED`（文案明确「未执行任何写入，请不要换用其他工具绕过」） |
| 500 | `LEDGER_ERROR`、`BACKEND_ERROR` |

保存本体时的表达式/函数校验以 422 `VALIDATION_FAILED` 返回，`issues` 里的 `code` 有：`invalid_condition_expression`、`invalid_assignment_expression`、`invalid_approval_expression`、`invalid_function_expression`、`invalid_expression_identifier`、`unknown_function`、`function_arity_mismatch`、`recursive_function`；函数结构问题由 `onto-core` 报 `duplicate_function_id`、`duplicate_function_name`、`invalid_function_name`、`function_without_expression`、`duplicate_function_param` 等。


## 批量执行语义

- **信封级拒绝**（在动任何一条之前整批返回，无写入）：`actor` 为空 400 `ACTOR_REQUIRED`；`items` 为空 400 `BATCH_EMPTY`；超过 100 条 400 `BATCH_TOO_LARGE`；动作不存在 404 `ACTION_NOT_FOUND`；智能体调未暴露动作 403 `ACTION_NOT_EXPOSED`；智能体调需确认动作 428 `ACTION_CONFIRMATION_REQUIRED`；某条 `record_id` 为空 400 `RECORD_ID_REQUIRED`；某条 `request_key` 为空 400 `REQUEST_KEY_REQUIRED`；批内请求编号重复 400 `DUPLICATE_REQUEST_KEY`
- **通过信封校验后逐条执行**：每条调用与单条接口相同的 `execute`，各自带幂等、AI 治理、前置条件、审批与回执；某条业务失败（422 参数/条件、404 记录不存在、409 记录被锁/幂等冲突等）只记在该条 `results[i].error`，其余条目继续执行
- **不保证跨条原子性**：批量不是事务，前面成功的条目不会因后面失败而回滚；每条 `ok=true` 的 `status` 与单条接口一致（201 首次、200 重放、202 待审批），`idempotent` 统计重放条数（含待审批重放）
- 同一批里前一条命中审批会锁住对应记录，同批后面针对**同一记录**的条目会得到 409 `RECORD_LOCKED`；需要并发改同一记录时请拆批或等审批结束
- 批量重放同一批请求：已完成条目幂等 200，待审批条目拿回同一张审批单，不重复写入

## 真实请求实测（2026-12-17）

### 阶段一：动作执行、审批与补偿（35 步）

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

### 阶段二：函数库与批量执行（31 步）

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-s2-verify.db ONTO_LEDGER=/tmp/onto-s2-ledger.db ONTO_ADDR=127.0.0.1:18789`。31 步原始请求响应在 `evidence/onto-exec-stage2-flow.json`，重启核对在 `evidence/onto-exec-stage2-restart.json`。

本体：`order`（同阶段一字段），`functions` 里 `isBigShift(from_date, to_date) = daysBetween(params.from_date, params.to_date) > 14`、`noteFor(to_date) = "改期至 " + params.to_date`；`change_date` 的 `note` 赋值调用 `noteFor`，`request_extension` 的审批条件调用 `isBigShift`。初始 SO-1 / SO-2 / SO-3 承诺日 2027-01-10。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 1 | 保存函数体语法错误 `daysBetween(` | 422 `VALIDATION_FAILED`，issue `invalid_function_expression` |
| 2 | 保存动作调用 `noSuchFn(...)` | 422，issue `unknown_function` |
| 3 | 保存自递归函数 `isBigShift(...)` | 422，issue `recursive_function` |
| 4 | 校验失败后读本体 | 404（未落库） |
| 5-6 | 保存合法本体、读回 | 200，函数 2 个，审批条件为 `isBigShift(record.promised_date, params.new_date)` |
| 7-9 | 建 SO-1 / SO-2 / SO-3，关闭 SO-3 | 201 ×3、200 |
| 10 | 批量 `change_date`：SO-1（HB1）、SO-3（HB3）、missing（HB4） | 200；汇总 `total=3 succeeded=1 failed=2 awaiting_approval=0 idempotent=0`；首条 201 且回执 `after.note="改期至 2027-01-20"`；第二条 422 `PRECONDITION_FAILED`；第三条 404 `RECORD_NOT_FOUND` |
| 11 | 读 SO-1 / SO-3 | SO-1 承诺日 2027-01-20、原因「批量改期」、`note` 由函数生成；SO-3 仍 2027-01-10 且无 `note` |
| 12 | 重放同一批 | 200；`succeeded=1 failed=2 idempotent=1`；首条 200 `outcome.idempotent=true` |
| 13-16 | 批内重复请求编号、空 `items`、101 条、智能体批量调需确认动作 | 400 `DUPLICATE_REQUEST_KEY` / 400 `BATCH_EMPTY` / 400 `BATCH_TOO_LARGE` / 428 `ACTION_CONFIRMATION_REQUIRED`（文案含「不要换用其他工具绕过」）；每次后读 SO-2 均未变 |
| 17 | 批量 `request_extension`：SO-1 延到 2027-03-01（HE1）、SO-2 延到 2027-01-21（HE2） | 200；`awaiting_approval=1 succeeded=1 failed=0`；首条 202 待审批（审批条件走 `isBigShift`），次条 201 直接写 |
| 18 | 重放同一批延期 | `awaiting_approval=1 succeeded=1 idempotent=2`；待审批拿回同一张审批单 id，审批列表仍 1 张 |
| 19-20 | 读 SO-1 / SO-2 | SO-1 仍 2027-01-20、`requested_date` 为空；SO-2 已写 2027-01-21、「小改」 |
| 21 | 审批期间 PATCH SO-1 | 409 `RECORD_LOCKED` |
| 22 | `delivery_head` 批准 HE1 | 200，审批 `approved`，回执 `approved_by=delivery_head` |
| 23 | 读 SO-1 | 承诺日 2027-03-01、申请日 2027-03-01、原因「大批量」 |
| 24-25 | 回执账本、审批列表 | 回执 3 条均 `succeeded`（其中 1 条 `via_approval`）；审批 1 条 `approved` |

持久化：停进程用同一 `ONTO_DB` 与 `ONTO_LEDGER` 重启，函数 2 个仍在、回执 3 条均 `succeeded`、审批 1 条 `approved`、记录 3 条（SO-1 2027-03-01、SO-2 2027-01-21、SO-3 closed），核对脚本输出 `restart ok: receipts 3 approvals 1 records 3 functions 2`。

自动化测试：`onto-core` 18 个单元测试（含函数结构校验、函数变更破坏性差异与影响面）；`onto-exec` 11 个执行测试（新增函数库静态校验、函数在条件/赋值中的执行、批量部分失败/重放/信封拒绝）与 9 个表达式测试（新增自定义函数调用/嵌套/递归兜底、根标识符与调用提取）；`onto-api` 7 个动作测试（新增函数库保存校验拦截、批量执行 HTTP 全流程）与 6 个既有接口测试。

## 这一版没做的事

- 没有执行中心页面、批量定时调度与跨条事务；动作只支持「表达式赋值」一种类型，没有外部 HTTP 调用与补偿重试队列；批量单次上限 100 条且只有逐条 `request_key`（没有整批级幂等键与统一回滚）
- 函数库没有默认参数/可变参数/函数级版本号；函数只能读参数与 `today`，不能直接读 `record`
- `external_ref` 保留字段但未接入真实外部系统，回执里为空
- 审批人是一个字符串清单，没有接组织/岗位解析；审批通过后也没有多级会签与超时升级
- 审批依据的是申请时快照的 `after`，记录在锁定期被数据库外直接改写时，批准会用旧快照覆盖（`onto-api` 之外直连存储不受锁约束）
- 账本与对象存储不在同一个事务里：写入成功但回执落库失败时可能出现「有写入无回执」；单机 SQLite 未做并发与崩溃恢复测试
- HTTP 仍无鉴权：`actor`、`approver` 都是调用方自报；`as_agent` 也是自报标记（等 `onto-auth` 落地后由身份推导）
- React 工作台尚未切到 onto 服务（订单列表/详情/审批页仍在 ObjectStack 上），下一步是把 `web/` 的取数切到 `onto-api`
