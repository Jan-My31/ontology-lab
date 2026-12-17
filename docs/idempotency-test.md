# 动作幂等与副作用补偿实测（第 15 章）

参考 qOntology「执行中心」的形状，给改期动作补两件事：**一条执行账本**、**一个补偿动作**。目的是回答两个之前答不上的问题：

1. 同一个请求重试时，系统能不能直接给出「上次已经成功、结果是什么」，而不是只回一句「重复了」？
2. 一次已经生效的改期，事后要撤销，凭什么证据、按什么顺序、会不会覆盖后面的新变更？

## 装了什么

没有加依赖，全部用平台已有能力：

- 新对象 `order_lab_action_receipt`（`src/objects/action_receipt.object.ts`）：执行回执。`request_key` 字段 `unique: true`（组织内唯一索引），记录 `status`（running / succeeded / failed / compensated）、改前改后日期、`change_reason`、`external_ref`、`attempt`、`error`、`result`、`compensated_at`、`compensation_reason`。
- 对象规则 `compensation_is_complete`：状态写成 `compensated` 时，补偿时间与原因缺一不可。
- 两个脚本动作（`type: 'script'`，QuickJS 沙箱，不碰进程与外网）：
  - `order_lab_record_delivery_change`：幂等改期。capabilities：`api.read`、`api.write`、`log`、`crypto.uuid`。
  - `order_lab_compensate_delivery_change`：补偿撤销。capabilities：`api.read`、`api.write`、`log`。
- 视图 `src/views/action_receipt.view.ts` + 导航「订单交付 → 执行回执」；`order_lab_member` 只读，`order_lab_delivery_owner` 可读可建可改、无删。

## 形状

**幂等改期**（`POST /api/v1/actions/order_lab/order_lab_order/order_lab_record_delivery_change/{order_id}`）：

1. 先按 `request_key` 查账本 `order_lab_action_receipt`；
   - 已成功且日期一致：直接返回原回执（`idempotent: true`），**不写订单**；
   - 已成功但日期不同：`409 IDEMPOTENCY_KEY_REUSED`，编号被拿去做了另一笔请求；
   - 已补偿：`409 REQUEST_KEY_COMPENSATED`，被撤销的请求不能借原编号复活；
   - 执行中：如果订单上已经是这次请求的值（上次写完订单但回执没落），修账本后返回；否则 `409 REQUEST_IN_PROGRESS`。
2. 没有账本先落一条 `running` 回执，再调 `ctx.api.object('order_lab_order').update` 写订单。写路径仍受对象校验约束：大跨度审批门槛、关闭锁定、状态机、`last_request_key` 重复保护一条不少。
3. 写成功置 `succeeded`；写失败先置 `failed` 保存错误原因，再把原错误抛给调用方。失败回执不放进事务，因为失败留痕本身就是要留下来的东西。

**补偿**（`POST /api/v1/actions/order_lab/order_lab_order/order_lab_compensate_delivery_change/{order_id}`）：

1. 只有 `succeeded` 的回执能补偿；`compensated` 再点一次按幂等返回，`failed` 没有可回滚的东西；
2. 订单当前 `promised_date` 必须仍等于回执的 `after_date`，否则 `409 COMPENSATION_CONFLICT`；
3. 回滚写 `promised_date = before_date`、`last_request_key = <key>:undo`，仍走订单对象校验——补偿不是绕过审批门槛或关闭锁定的旁路。

## 实测

测试对象 SO-2026-004（open，`promised_date` 2027-02-10，`delivery_approval` rejected）。原始请求与响应见 `../evidence/idempotency-flow.json`。

| 步骤 | 请求 | 结果 |
| --- | --- | --- |
| 大跨度改期 | `REQ-FLOW-BIG` → 2027-04-01（+50 天） | `400 VALIDATION_FAILED`：往后推超过 14 天要先走审批；回执 `REQ-FLOW-BIG` 留 `failed`，`error` 就是规则文案 |
| 正常改期 | `REQ-FLOW-OK-1` → 2027-02-18 | `200`，`before_date 2027-02-10`、`after_date 2027-02-18`、`external_ref RCPT-BA46E5423D0C`；订单 `promised_date` 变 2027-02-18，`days_left` 55 → 63 |
| 同编号同日期重放 | `REQ-FLOW-OK-1` → 2027-02-18 | `200 idempotent: true`，返回同一 `receipt_id`、同一 `external_ref`；订单不动 |
| 同编号换日期 | `REQ-FLOW-OK-1` → 2027-02-25 | `409 IDEMPOTENCY_KEY_REUSED`，订单仍是 2027-02-18 |
| 补偿 | `REQ-FLOW-OK-1` | `200`，订单恢复 2027-02-10，`days_left` 63 → 55，`last_request_key` 变 `REQ-FLOW-OK-1:undo`；回执 `compensated` 带时间与原因 |
| 再次补偿 | 同上 | `200 already_compensated: true` |
| 补偿后重放改期 | `REQ-FLOW-OK-1` → 2027-02-18 | `409 REQUEST_KEY_COMPENSATED` |
| 补偿不存在的回执 | `REQ-FLOW-NOPE-999` | `404 RECEIPT_NOT_FOUND` |
| 两笔连续改期后补偿旧的那笔 | `REQ-FLOW-2` 成功后又有 `REQ-FLOW-3`；先补偿 `REQ-FLOW-2` | `409 COMPENSATION_CONFLICT`：当前承诺日 2027-02-22 不是这次改期写入的 2027-02-15 |
| 按倒序补偿 | 先撤 `REQ-FLOW-3` 再撤 `REQ-FLOW-2` | 两次 `200`，订单 2027-02-22 → 2027-02-15 → 2027-02-10，回到原点 |
| 缺参数 / 坏日期 | 无 `request_key`；`2027/02/18` | `400 VALIDATION_ERROR`（平台参数校验先拦，不进脚本） |

最终账本四行：

```
REQ-FLOW-BIG    failed       before 2027-02-10  after 2027-04-01  RCPT-B57B10080614  attempt 1
REQ-FLOW-OK-1   compensated  before 2027-02-10  after 2027-02-18  RCPT-BA46E5423D0C  attempt 1
REQ-FLOW-2      compensated  before 2027-02-10  after 2027-02-15  RCPT-4CCD3319E42B  attempt 1
REQ-FLOW-3      compensated  before 2027-02-15  after 2027-02-22  RCPT-D3621421A4DF  attempt 1
```

## 几个实现上的事实

- 脚本动作的 wrapper 是 `(async (input, ctx) => { … })`，body 里不能再声明 `const input = ctx.input`，validate 的 `action-body-does-not-compile` 会直接报参数重名；改用 `params`。
- `ctx.record` 是只读快照，写它不会落库；持久化必须走 `ctx.api.object('<name>').update({ id, ...fields })`。脚本动作通过 `ctx.api` 写的记录照样过对象校验与权限门。
- 平台会在动作 `ctx.input` 里追加 `recordId` 与 `objectName`，脚本里用 `ctx.recordId || params.recordId` 拿主体记录。
- 脚本里抛 `Object.assign(new Error(msg), { code, status, userMessage })`，REST 能把它映射成带 `declaredCode` 的业务错误（如 `409 IDEMPOTENCY_KEY_REUSED`），不需要额外的处理器。
- 拒绝大跨度改期时，平台把对象规则的 `VALIDATION_FAILED` 抛回脚本的 catch；脚本先落 `failed` 回执再原样重抛，所以调用方看到的 400 文案不变，账本里多了一行失败记录。

## 还没做

- `external_ref` 是本地 `crypto.uuid` 生成的占位回执号，没有真实 ERP / MES 回调地址；接真实系统后应改为对方返回的单号，并收对方的异步确认（当前只保证「有编号可对账」）。
- 补偿只做了单步回滚，没有「补偿本身失败后的重试队列 / 人工接管」状态。
- 并发重入用 `request_key` 唯一索引兜底，但没做压测；MySQL/Postgres 下的隔离级别差异未验证（本机 SQLite）。
- 账本没有保留期与归档策略；视图只做了列表，没做按订单筛选的关联列表。
