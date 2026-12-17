# onto-auth 实测：组织、角色与权限（一期）

`onto/crates/onto-auth` 是治理与平台管理的第一片：**组织隔离角色与成员，角色携带权限模式，判定按成员的权限并集做模式匹配**，并通过 `onto-api` 暴露 `/api/auth/*` HTTP 接口。存储是独立的 SQLite 库（`ONTO_AUTH_DB`，默认 `onto-auth.db`），与对象存储、执行账本互不阻塞。

一期只做「组织 / 角色 / 成员绑定 / 权限判定」，不做登录会话、不签发令牌、不对既有执行接口强制鉴权。

## 怎么跑

```bash
cd onto
cargo test --workspace                       # core 18、store 11、exec 20、auth 19、api 19（6 基础 + 7 动作 + 6 认证）、文档 1
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
```

- 三个库各自一个连接 + 互斥锁：`ONTO_DB`（本体与记录）、`ONTO_LEDGER`（回执/审批）、`ONTO_AUTH_DB`（组织/角色/成员）
- `ONTO_AUTH_DB=:memory:` 可用于测试
- 路由层加锁顺序：既有路径仍固定「先执行器、后存储」；`/api/auth/*` 只锁认证库，不嵌套其他锁

## 权限模型

权限是 `domain:action[:resource]` 两段或三段字符串，按 `:` 分段：

- 每段要么是通配符 `*`，要么是非空的小写字母 / 数字 / `_` / `-` 串（如 `shift:read`、`report:export:pdf`、`shift:*`、`*:read:*`）
- 角色保存的是**权限模式**列表（可含 `*`），判定时拿模式匹配具体权限：模式段数不得多于目标段数，且逐段「相等或模式段为 `*`」；若目标段数比模式多，只有模式以 `*` 结尾时才覆盖多出来的尾部段（避免两段授权意外覆盖三段资源级权限）
  - `shift:*` 覆盖 `shift:read` 与 `shift:read:assembly`；`*:read` 覆盖 `shift:read`，但**不**覆盖 `shift:read:assembly`（未以 `*` 结尾）
  - `report:export:*` 不覆盖 `report:export`（模式段更多）；`shift:read` 不覆盖 `shift:read:assembly`
  - 单独 `*` 只有一段，不是合法权限（段数须为 2 或 3），`matches("*", ...)` 返回 `false`
- 组织是隔离边界：角色属于一个组织，成员绑定是「actor 在某组织内持有哪些角色 id」；角色名在同组织内唯一，不同组织可重名
- 判定（`AuthStore::check`）：`actor` 的成员关系里，所有角色的权限取并集；任一模式匹配即允许，返回 `allowed`、命中的 `organization_id` 与 `matched_roles`（授予该权限的角色 id，去重保序）
  - 指定 `organization_id`：只在该组织内查，未命中时 `allowed=false` 但 `organization_id` 仍回该组织
  - 未指定：按组织 id 遍历，取第一个命中的组织；都未命中时 `allowed=false` 且不返回 `organization_id`
  - 演员没有成员记录不是错误，返回 `allowed=false`

## HTTP 接口

| 方法 + 路径 | 请求体 | 成功响应 |
| --- | --- | --- |
| `POST /api/auth/organizations` | `{"id"?, "name", "description"?}` | 201 `Organization` |
| `GET /api/auth/organizations` | - | 200 `{"count", "organizations"}` |
| `GET /api/auth/organizations/{oid}` | - | 200 `Organization` |
| `PATCH /api/auth/organizations/{oid}` | `{"name"?, "description"?}` | 200 `Organization` |
| `DELETE /api/auth/organizations/{oid}` | - | 204（级联删除角色与成员） |
| `POST /api/auth/organizations/{oid}/roles` | `{"name", "label"?, "description"?, "permissions"?}` | 201 `Role` |
| `GET /api/auth/organizations/{oid}/roles` | - | 200 `{"count", "roles"}` |
| `GET /api/auth/organizations/{oid}/roles/{rid}` | - | 200 `Role` |
| `PATCH /api/auth/organizations/{oid}/roles/{rid}` | `{"name"?, "label"?, "description"?, "permissions"?}` | 200 `Role` |
| `DELETE /api/auth/organizations/{oid}/roles/{rid}` | - | 204（同时从成员绑定里移除该角色） |
| `PUT /api/auth/organizations/{oid}/members/{actor}` | `{"roles": ["role_..."]}` | 200 `Membership`（新建或覆盖角色列表） |
| `GET /api/auth/organizations/{oid}/members` | - | 200 `{"count", "members"}` |
| `GET /api/auth/organizations/{oid}/members/{actor}` | - | 200 `Membership` |
| `DELETE /api/auth/organizations/{oid}/members/{actor}` | - | 204 |
| `POST /api/auth/check` | `{"actor", "permission", "organization_id"?}` | 200 `CheckResult` |

统一错误外壳与既有接口一致：`{"error":{"code":"...","message":"..."}}`。

| 状态 | 错误码 |
| --- | --- |
| 400 | `INVALID_ORG_NAME`、`INVALID_ORG_ID`、`INVALID_ROLE_NAME`、`INVALID_PERMISSION`、`INVALID_ACTOR`、`ROLE_NOT_IN_ORG`、`INVALID_JSON` |
| 404 | `ORG_NOT_FOUND`、`ROLE_NOT_FOUND`、`MEMBER_NOT_FOUND`、`ROUTE_NOT_FOUND` |
| 409 | `ORG_EXISTS`、`ROLE_NAME_EXISTS` |
| 500 | `AUTH_BACKEND_ERROR` |

校验规则：

- 组织：`name` 去空白非空且不超过 128 字符；可选 `id` 非空、≤64 字符、只允许 `[A-Za-z0-9_-]`，省略时生成 `org_...`；`description` 任意
- 角色：`name` 去空白非空、≤128 字符、只允许 `[A-Za-z0-9_.-]`；`permissions` 逐个按权限格式校验，重复项去重保序；角色 id 生成 `role_...`
- 成员：`actor` 1~128 字符，只允许 `[A-Za-z0-9_.@-]`；`roles` 去重保序，且每个角色 id 必须存在并属于该组织
- 时间戳为 UTC `YYYY-MM-DDTHH:MM:SSZ`；局部更新只改给定字段并刷新 `updated_at`；更新成员角色保留原 `created_at`

## 真实请求实测（2026-12-17）

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-auth-store.db ONTO_LEDGER=/tmp/onto-auth-ledger.db ONTO_AUTH_DB=/tmp/onto-auth-verify.db ONTO_ADDR=127.0.0.1:18790`。55 步原始请求与响应在 `evidence/onto-auth-flow.json`，重启后的读取与重新判定在 `evidence/onto-auth-restart.json`。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 1-2 | 建组织：自动 id（`name=交付中心`）、指定 id `org_field` | 201 ×2，自动 id 以 `org_` 开头 |
| 3-5 | 重复 id `org_field` / 空名 / 非法 id `bad id!` | 409 `ORG_EXISTS` / 400 `INVALID_ORG_NAME` / 400 `INVALID_ORG_ID` |
| 6-9 | 组织列表、只改描述 PATCH、读单个、读不存在 | 200 列 2 个 / 200 名称不变描述更新 / 200 / 404 `ORG_NOT_FOUND` |
| 10-14 | 建角色 `dispatcher`（权限 `shift:read`、`shift:*`、`report:export:*` 且重复一次）、`approver`（`shift:approve`、`shift:read`）；非法权限 `Shift:Read`；同组织重名；角色列表 | 201 ×2（`dispatcher` 权限去重保序为 3 条）/ 400 `INVALID_PERMISSION` / 409 `ROLE_NAME_EXISTS` / 200 列 2 个 |
| 15 | `org_field` 下建同名角色 `dispatcher` | 201（跨组织同名允许） |
| 16-21 | `alice` 绑定 `[dispatcher, approver]`、`bob` 绑定 `[dispatcher]`；非法 actor `bad actor`；未知角色 `role_nope`；读成员；成员列表 | 200 ×2 / 400 `INVALID_ACTOR` / 400 `ROLE_NOT_IN_ORG` / 200 角色 2 个 / 200 列 2 人 |
| 22 | 读未绑定成员 `carol` | 404 `MEMBER_NOT_FOUND` |
| 23-25 | `alice` 判定 `shift:read`、`shift:delete`、`report:export:pdf` | 200 均 `allowed=true`：`shift:read` 命中 `[dispatcher, approver]`；另两条只命中 `dispatcher`（`shift:*`、`report:export:*`） |
| 26-28 | 判定 `report:export`（模式段多于目标）、`invoice:read`（无授权）、指定 `org_field` 判 `shift:read` | 200 均 `allowed=false`；前两条无 `organization_id`，指定组织时 `organization_id=org_field` |
| 29-30 | 判定非法权限 `Shift:Read`、指定不存在组织 `org_none` | 400 `INVALID_PERMISSION` / 404 `ORG_NOT_FOUND` |
| 31-34 | `org_field` 建 `auditor`（`audit:view`）并绑定 `alice`；判定 `alice audit:view`、`alice shift:approve` | 201、200；`audit:view` 仅命中 `org_field`；`shift:approve` 命中 `ORG1` 且角色为 `[dispatcher, approver]` |
| 35 | 判定 `bob shift:approve` | 200 `allowed=true`（`dispatcher` 的 `shift:*` 覆盖，仅 1 个角色） |
| 36-39 | PATCH `dispatcher` 收紧为 `["shift:read"]`；判定 `alice shift:delete`、`bob shift:approve`；PATCH 非法权限 `shift:` | 200（label 保留）；两次判定均 `allowed=false`；400 `INVALID_PERMISSION` |
| 40-42 | 删除角色 `auditor`、读 `org_field` 下 `alice`、判定 `alice audit:view` | 204；成员仍在且角色清空为 `[]`；`allowed=false` |
| 43-45 | 删除成员 `bob`、判定 `bob shift:read`、读不存在角色 | 204 / `allowed=false` / 404 `ROLE_NOT_FOUND` |
| 46-47 | 判定 `check` 发非法 JSON、缺 `permission` 字段 | 400 `INVALID_JSON` ×2 |
| 48-51 | 删除 `org_field`、读已删组织、已删组织的角色列表、未知认证路由 `/api/auth/nope` | 204 / 404 `ORG_NOT_FOUND` / 404 `ORG_NOT_FOUND` / 404 `ROUTE_NOT_FOUND` |
| 52-55 | 收尾：组织列表、角色列表、成员列表、判定 `alice shift:read` | 组织 1 个（`ORG1`）、角色 2 个、成员 1 人（`alice`）；`alice shift:read` 允许且命中 2 个角色 |

持久化：停进程用同一 `ONTO_AUTH_DB` 重启；核对脚本读到组织 1 个（描述为 `交付中心（一期）`）、角色 2 个（`dispatcher` 权限已收紧为 `["shift:read"]` 且 `label=调度员`，`approver` 权限 `["shift:approve","shift:read"]`）、成员 1 人（`alice` 绑定 `[dispatcher, approver]`；`bob` 仍 404 `MEMBER_NOT_FOUND`）；重新判定 `alice shift:read` 允许并命中 2 个角色、`alice shift:delete` 拒绝、`bob shift:read` 拒绝；脚本输出 `restart ok: orgs 1 roles 2 members 1 alice shift:read True matched 2`。

自动化测试：`onto-auth` 19 个测试（权限校验与通配匹配边界、actor 校验、组织/角色/成员 CRUD 与全部错误码、权限并集与组织隔离、级联删除与成员角色清理、文件库重开持久化）；`onto-api` 新增 6 个认证接口测试（组织/角色/成员 CRUD 与错误码、权限模式与三段资源、组织隔离与撤销、非法 JSON / 未知路由 / 错误外壳）；既有 api 6 个与动作 7 个测试保持不变。

## 这一版没做的事

- 没有登录、会话、令牌签发与密码校验；`/api/auth/check` 是给调用方/网关查权限的判定接口，既有 `/api/ontologies/*` 执行接口**仍不强制鉴权**，`actor` / `approver` 仍由请求自报
- 角色只支持「权限模式列表」，没有继承、条件权限（如按对象类型/部门范围）、资源实例级授权与拒绝规则（deny）
- 没有审计日志（谁在何时改了组织/角色/成员）；组织没有层级与配额
- 成员绑定是整表覆盖（`PUT`），没有独立的「追加/移除单个角色」接口
- 只支持 SQLite；没有分页与模糊搜索（列表一次返回全部）
- 没有把 `actor` 与 `onto-exec` 的审批人/执行人、或前端登录用户打通
