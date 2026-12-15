# 对象授权与岗位审批实测

这一份记录两件在同一个下午补上的事：把「谁可以改」从全员写完改成一张授权矩阵，以及把审批人从写死的用户 id 改成岗位。

起点是上一轮留下的窟窿。审批流跑通了，但对象权限还是全员可读写——意味着任何人都能绕过审批直接改订单，前面三道门一起失效。

## 一、默认集收紧

`src/security/member.permission.ts` 里原来是 `allowRead/allowCreate/allowEdit` 全开。改成：订单、生产计划、产线、产品一律只读。

平台里的 `member` 集是 `isDefault`，每个登录成员都自动持有，所以这一改的覆盖面是全部成员。

## 二、新增交付负责人集

`src/security/delivery.permission.ts`，权限集名 `order_lab_delivery_owner`，按后果分而不是按界面分：

| 对象 | 读 | 建 | 改 | 删 |
| --- | --- | --- | --- | --- |
| 订单 order_lab_order | ✔ | ✔ | ✔ | ✘ |
| 生产计划 order_lab_production_plan | ✔ | ✔ | ✔ | ✘ |
| 产线 order_lab_production_line | ✔ | ✘ | ✘ | ✘ |
| 产品 order_lab_product | ✔ | ✘ | ✘ | ✘ |
| 人事（person / org / appointment） | ✔ | ✘ | ✘ | ✘ |

理由写在文件注释里：改产能是工厂的决定，改一次会把所有读它的计划重算；任职历史是「三月谁在位」这个问题的答案，能改答案的人不该是同一个人。

一律不给 `allowDelete`。

## 三、岗位挂权限，也挂审批人

`src/security/delivery_head.position.ts` 声明岗位 `order_lab_delivery_head`（交付负责人），`permissionSets: ['order_lab_delivery_owner']`，`delegatable: true`。

同一份声明被流程拿去当审批人：

```ts
approvers: [{ type: 'position', value: 'order_lab_delivery_head' }]
```

人换岗不用改流程，平台在进节点那一刻查谁在岗。

`pnpm validate` 通过，并给出一条提醒（不是错误）：

```
Security: 1 Positions  3 Permissions
ℹ flow "order_lab_delivery_extension_approval" · node "delivery_review":
  every approver on this node routes to a group (position/team/…), so if none is
  staffed the request opens on the organization's administrators, and (lockRecord)
  the record stays locked
```

这条提醒值得留着：岗位空着时请求落到组织管理员，记录照旧锁着，不会因为没人接就悄悄放行。

## 四、三个真返回

建第二个账号（本机自注册是关的，走管理员接口）：

```
POST /api/v1/auth/admin/create-user
{"email":"sales@objectos.ai","password":"…","name":"Sales Rep","role":"user"}
→ {"id":"R7K63Bhy9CtZs9BITIwsqZtY0lonsjMQ","mustChangePassword":true,"membershipCreated":true}
```

首次登录会先要求改密码（`PASSWORD_RESET_REQUIRED`），并要 `POST /api/v1/auth/organization/set-active` 选定当前组织，否则读也是 403。这两步不写在文档里会卡住人。

改完之后：

| 动作 | 返回 |
| --- | --- |
| 普通成员读订单 | `200` |
| 普通成员改订单 risk | `403 PERMISSION_DENIED order_lab_order` |
| 授 `order_lab_delivery_owner` 后同一请求 | `200` |
| 非在岗人批准审批 | `403 actor 'R7K63…' is not a pending approver` |
| 在岗人批准 | 承诺日期写成本次申请日，`days_left` 121，状态 approved |

投稿那一条的实测（`SO-2026-102`）：销售账号提申请 → `delivery_approval=pending`、`promised_date` 不动；审批请求 `areq_96a51f9f-e3cf-482d-b58a-18622332048b` 的 `node_config_json` 是岗位，`pending_approvers` 解析成 `ZtVBchmn…`（Dev Admin），`pending_approver_labels` 是「Dev Admin」，`current_step_label` 是「交付负责人审批」。

授权那一行是普通数据，不是配置：

```
POST /api/v1/data/sys_user_permission_set
{"user_id":"R7K63…","permission_set":"order_lab_delivery_owner",
 "permission_set_package":"com.example.order-lab","organization_id":"org_…","reason":"…"}
```

## 五、还没做的

- 岗位任命是手工一行 `sys_user_position`，没接组织目录/HR 同步
- 只有一张矩阵，剩下七个对象还是只有默认集
- 没有「临时授权、到期自动收回」的验证（字段 `valid_from` / `valid_until` 存在，没测）
- 越权只验了 REST 一层，没验 MCP 与导入接口在矩阵下的表现
