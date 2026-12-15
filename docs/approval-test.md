# 审批流实测（第 11 章）

一条真实的「申请 → 审批 → 生效」链路，不是配置说明。

## 装了什么

```
npx --yes pnpm@10.20.0 add @objectstack/plugin-approvals@19.0.0
```

`objectstack.config.ts` 里加 `plugins: [new ApprovalsServicePlugin()]`。`requires: ['automation','triggers','approvals']` 早就写了——它只声明能力，服务是代码，要插件来提供。启动日志里能看到 `com.objectstack.service.approvals`，否则审批节点报 `no executor for the node type`。

代价：一旦 `plugins:` 非空，这个应用就只能作为托管包安装（unmanaged），不能当可编辑的模板副本分发。暖启动期间 `ApprovalsServicePlugin` 还会警告没有 `OS_BASE_URL`，邮件里的链接是相对路径。

## 形状

- Order 加两个字段：`requested_date`（申请的新交付日）、`delivery_approval`（none / pending / approved / rejected）
- 对象规则 `big_slip_needs_approval`：延期超过 14 天且 `delivery_approval != "approved"`，写入被拒
- 动作 `order_lab_request_delivery_extension`：`operation: update` + `patch: { delivery_approval: 'pending' }`，只写申请日，不动承诺日期
- 流程 `order_lab_delivery_extension_approval`：`record-after-update`，条件 `record.delivery_approval == "pending" && previous.delivery_approval != "pending"`，停在 `approval` 节点（`lockRecord: true`，`approvalStatusField: 'delivery_approval'`），approve 边走 `update_record` 写承诺日期，reject 边只标 rejected

## 实测

直接改大跨度日期，被对象规则拦：

```
400 {"error":"往后推超过 14 天要先走审批：订单 SO-2026-002 这一笔还没有获批。","code":"VALIDATION_FAILED"}
```

提申请（只写 pending）：

```
POST /api/v1/actions/order_lab/order_lab_order/order_lab_request_delivery_extension/{id}
{"params":{"requested_date":"2027-02-20","change_reason":"客户产线改造，整单顺延六周"}}
→ promised_date 仍是 2027-01-10，requested_date 2027-02-20，delivery_approval pending
```

审批请求自动生成：`sys_approval_request` 一行，`process_name = flow:order_lab_delivery_extension_approval`，`current_step = delivery_review`。

记录被锁，锁着的时候改别的字段也拒：

```
PATCH /api/v1/data/order_lab_order/{id} {"risk":"high"}
→ {"error":"Order 'SO-2026-002' is locked while an approval is in progress...","code":"RECORD_LOCKED"}
GET /api/v1/approvals/records/order_lab_order/{id}/lock → {"locked":true,"lockSource":"record"}
```

批准：

```
POST /api/v1/approvals/requests/{request_id}/approve {"comment":"批：客户产线改造属实，六周顺延已与生产对齐"}
→ 流程继续，写入 promised_date = 2027-02-20，delivery_approval = approved，days_left 26 → 67，锁释放
```

拒绝（另一张单 SO-2026-004）：`promised_date` 原地不动，只把 `delivery_approval` 置 `rejected`。

审批请求列表一眼三种状态：待审批 / 已批准 / 已驳回。

## Agent 侧

`list_actions` 里能看到 `order_lab_request_delivery_extension`（要确认），也能看到平台自带的 `approval_approve` / `approval_reject` / `approval_recall` 等（都 `requiresConfirmation: true`）。

但真调：

```
run_action({actionName:'order_lab_request_delivery_extension', ...})
→ 428 ACTION_CONFIRMATION_REQUIRED "…a person confirms it — nothing was run… do not make the same change with another tool."

run_action({actionName:'approval_approve', ...})
→ 428，同一句
```

**结论：这一层挡住 AI 的不是「没有按钮」，是 `ai.requiresConfirmation` + 本机没有确认服务。** 申请和批准都得人点；把 `requiresConfirmation` 关掉就等于把这条路打开，那是配置选择，不是默认。

## 还没做

- 多人 / 多级审批（`behavior: unanimous`、连续两个 approval 节点）
- 审批人用位置（`position`）而不是写死 user id：本机只有一个账号，位置目录是空的
- 邮件里的可点击审批链接：需要 `OS_BASE_URL`，否则链接是相对路径
- 审批超时与升级（`wait` 节点 + `boundaryConfig`）
- 工作台左侧「审批」菜单的独立页面：本版本组件未注册（`Component not registered for workbench:approvals`），实际入口是「系统管理 → 审批请求」和记录页顶部的「通过 / 驳回」
