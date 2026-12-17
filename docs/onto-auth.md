# onto-auth 实测：组织、角色、权限、登录会话与审计（一期 + 二期）

`onto/crates/onto-auth` 是治理与平台管理模块：**组织隔离角色与成员，角色携带权限模式，判定按成员的权限并集做模式匹配**；二期补齐**用户、密码登录、会话令牌（Cookie + Bearer）、审计日志**，并通过 `onto-api` 暴露 `/api/auth/*` HTTP 接口，另提供 `ONTO_AUTH_REQUIRED` 开关让业务写接口强制鉴权。存储是独立的 SQLite 库（`ONTO_AUTH_DB`，默认 `onto-auth.db`），与对象存储、执行账本互不阻塞。

- **一期（2026-12-17）**：组织 / 角色 / 成员绑定 / 权限模式判定。
- **二期（2026-12-18）**：用户（PBKDF2-HMAC-SHA256 口令）、登录会话（令牌仅存摘要、HttpOnly Cookie + Bearer）、审计日志、`ONTO_AUTH_REQUIRED` 强制鉴权与「actor 由会话推导、禁止冒名」。

## 怎么跑

```bash
cd onto
cargo test --workspace                       # core 19、store 11、exec 27、auth 36、api 26、文档 1（共 120）
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
# 打开业务写接口强制鉴权：
ONTO_AUTH_REQUIRED=1 ONTO_SESSION_TTL=43200 cargo run -p onto-api
```

- 三个库各自一个连接 + 互斥锁：`ONTO_DB`（本体与记录）、`ONTO_LEDGER`（回执/审批）、`ONTO_AUTH_DB`（组织/角色/成员/用户/会话/审计）
- `ONTO_AUTH_DB=:memory:` 可用于测试
- `ONTO_AUTH_REQUIRED` 接受 `1`/`true`/`yes`（忽略大小写与空白），默认关闭；`ONTO_SESSION_TTL` 为登录会话有效期秒数，默认 43200（12 小时）
- 路由层加锁顺序：既有路径仍固定「先执行器、后存储」；`/api/auth/*` 只在辅助函数内短暂锁认证库，不嵌套其他锁

## 权限模型（一期）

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

## 用户、登录会话与审计（二期）

### 用户与口令

- `User{id, email, name, actor, created_at, updated_at}`；响应与列表**不返回**口令哈希。`id` 自动生成 `usr_...`
- 邮箱：trim + 转小写，须恰含一个 `@`、本地与域名非空、域名含 `.`、无空白、≤254 字符；重复 → 409 `EMAIL_EXISTS`
- `actor`：沿用 `validate_actor`（1~128 字符，`[A-Za-z0-9_.@-]`），全局唯一，重复 → 409 `ACTOR_TAKEN`；它是成员绑定、权限判定、执行与审批里的身份标识
- 口令：8~128 字符；只存 **PBKDF2-HMAC-SHA256**（16 字节随机盐、10_000 次迭代、32 字节输出），编码 `pbkdf2-sha256$10000$<salt_hex>$<hash_hex>`；校验用常量时间比较，坏格式一律判否不 panic
- 建用户 `POST /api/auth/users`：`ONTO_AUTH_REQUIRED` 打开时，若库里还没有用户允许无令牌引导建首个管理员；已有用户后必须带有效会话（当前任意登录用户均可管理用户，见「没做的事」）

### 会话

- 登录 `POST /api/auth/login`（`email` + `password`）：成功返回 `{token, session, user}`，并下发 `Set-Cookie: onto_session=<token>; Path=/; HttpOnly; SameSite=Lax; Max-Age=<ttl>`
  - `token` 是 32 随机字节的 64 位 hex，只在登录响应出现一次；`sessions` 表只存其 SHA-256 摘要（`token_hash`）
  - `session`：`{id: ses_..., user_id, actor, created_at, expires_at, revoked_at?}`；`expires_at = created_at + ttl`（`ttl_seconds == 0` 立即过期，供测试；`ONTO_SESSION_TTL` 默认 12h）
  - 错误：邮箱不存在或口令错误统一 401 `INVALID_CREDENTIALS`（同一文案「邮箱或密码不正确」，失败登录写审计）
- 取当前身份 `GET /api/auth/me`：接受 `Authorization: Bearer <token>` 或 `Cookie: onto_session=<token>`（Bearer 优先），返回 `{user, session}`
  - 缺令牌 401 `AUTH_REQUIRED`；令牌不存在 401 `INVALID_SESSION`；已登出 401 `SESSION_REVOKED`；过期 401 `SESSION_EXPIRED`
- 登出 `POST /api/auth/logout`：把当前令牌对应会话的 `revoked_at` 置为当前时间并清 Cookie（`Max-Age=0`），幂等（重复/未知令牌也返回 204）

### 审计日志

- 表 `auth_audit{id: aud_..., at, actor, action, resource, outcome, detail}`，`GET /api/auth/audit?limit=&action=` 按 `at DESC, id DESC` 返回 `{count, audit}`；`limit` 默认 100、clamp 1..=500；`action` 精确过滤
- 自动记录的动作：
  - `auth.login`（成功/失败）、`auth.logout`（由 `AuthStore` 内部写）
  - `auth.user.create`、`auth.org.create` / `auth.org.update` / `auth.org.delete`、`auth.role.create` / `auth.role.update` / `auth.role.delete`、`auth.member.set` / `auth.member.remove`（由 `onto-api` 写，均为尽力而为，不因审计失败影响主操作）
- 审计 `actor` 取当前请求携带的有效会话的 `actor`，无会话时记 `anonymous`；读接口与 `/api/auth/check` 不写审计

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
| `POST /api/auth/check` | `{"actor", "permission", "organization_id"?}` | 200 `CheckResult`（始终不需登录） |
| `POST /api/auth/users` | `{"email", "name"?, "actor", "password"}` | 201 `User`（强制鉴权下首个用户可无令牌引导） |
| `GET /api/auth/users` | - | 200 `{"count", "users"}` |
| `POST /api/auth/login` | `{"email", "password"}` | 200 `{token, session, user}` + `Set-Cookie: onto_session=...; HttpOnly; SameSite=Lax` |
| `GET /api/auth/me` | - | 200 `{"user", "session"}`（Bearer 或 Cookie） |
| `POST /api/auth/logout` | - | 204 + 清 Cookie（幂等） |
| `GET /api/auth/audit?limit=&action=` | - | 200 `{"count", "audit"}` |

统一错误外壳与既有接口一致：`{"error":{"code":"...","message":"..."}}`。

| 状态 | 错误码 |
| --- | --- |
| 400 | `INVALID_ORG_NAME`、`INVALID_ORG_ID`、`INVALID_ROLE_NAME`、`INVALID_PERMISSION`、`INVALID_ACTOR`、`ROLE_NOT_IN_ORG`、`INVALID_EMAIL`、`INVALID_PASSWORD`、`INVALID_USER_NAME`、`INVALID_JSON` |
| 401 | `AUTH_REQUIRED`、`INVALID_CREDENTIALS`、`INVALID_SESSION`、`SESSION_EXPIRED`、`SESSION_REVOKED` |
| 403 | `ACTOR_MISMATCH` |
| 404 | `ORG_NOT_FOUND`、`ROLE_NOT_FOUND`、`MEMBER_NOT_FOUND`、`USER_NOT_FOUND`、`ROUTE_NOT_FOUND` |
| 409 | `ORG_EXISTS`、`ROLE_NAME_EXISTS`、`EMAIL_EXISTS`、`ACTOR_TAKEN` |
| 500 | `AUTH_BACKEND_ERROR`、`AUTH_RNG_ERROR` |

校验规则：

- 组织：`name` 去空白非空且不超过 128 字符；可选 `id` 非空、≤64 字符、只允许 `[A-Za-z0-9_-]`，省略时生成 `org_...`；`description` 任意
- 角色：`name` 去空白非空、≤128 字符、只允许 `[A-Za-z0-9_.-]`；`permissions` 逐个按权限格式校验，重复项去重保序；角色 id 生成 `role_...`
- 成员：`actor` 1~128 字符，只允许 `[A-Za-z0-9_.@-]`；`roles` 去重保序，且每个角色 id 必须存在并属于该组织
- 用户：邮箱规则如上；`name` 省略或空白回退为 `actor`、最长 64 字符；口令 8~128 字符
- 时间戳为 UTC `YYYY-MM-DDTHH:MM:SSZ`；局部更新只改给定字段并刷新 `updated_at`；更新成员角色保留原 `created_at`

## 强制鉴权（`ONTO_AUTH_REQUIRED=1`）

默认关闭，既有「`actor`/`approver` 由请求体自报」的行为完全不变（便于本地演示与兼容旧流程）。打开后：

- **业务写接口必须带有效会话**（Bearer 或 `onto_session` Cookie），否则 401 `AUTH_REQUIRED`：
  `PUT /api/ontologies/{id}`、`POST /api/ontologies/{id}/records`、`PATCH`/`DELETE .../records/{rid}`、`POST .../relations`、`POST .../actions/{aid}/execute`、`POST .../execute-batch`、`POST .../receipts/{key}/compensate`、`POST .../approvals/{aid}/approve`、`POST .../approvals/{aid}/reject`
- **执行与审批的身份从会话推导**：请求体的 `actor` / `approver` 留空时使用会话用户 `actor`；显式填写但与登录身份不一致 → 403 `ACTOR_MISMATCH`（冒名拦截）；一致则通过
- **认证管理接口也需要会话**：组织/角色/成员的读写、`GET /api/auth/users`、`GET /api/auth/audit`；`POST /api/auth/users` 仅在库中无用户时允许无令牌引导建首个用户，否则需要会话
- **保持开放**：`POST /api/auth/login`、`POST /api/auth/check`、`GET /api/auth/me`、`POST /api/auth/logout` 与所有业务 GET 读接口

## 真实请求实测（2026-12-17）：一期 55 步

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-auth-store.db ONTO_LEDGER=/tmp/onto-auth-ledger.db ONTO_AUTH_DB=/tmp/onto-auth-verify.db ONTO_ADDR=127.0.0.1:18790`。55 步原始请求与响应在 `evidence/onto-auth-flow.json`，重启后的读取与重新判定在 `evidence/onto-auth-restart.json`。（2026-12-18 二期落地后用默认模式重跑同一 55 步脚本仍通过，记录在 `evidence/onto-auth-p1-regression.json`。）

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

持久化：停进程用同一 `ONTO_AUTH_DB` 重启；核对脚本读到组织 1 个、角色 2 个、成员 1 人，重新判定结果一致，脚本输出 `restart ok: orgs 1 roles 2 members 1 alice shift:read True matched 2`。

## 真实请求实测（2026-12-18）：二期 45 步

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-authp2-store.db ONTO_LEDGER=/tmp/onto-authp2-ledger.db ONTO_AUTH_DB=/tmp/onto-authp2-auth.db ONTO_ADDR=127.0.0.1:18791 ONTO_AUTH_REQUIRED=1`。45 步原始请求与响应在 `evidence/onto-auth-p2-flow.json`，重启核对在 `evidence/onto-auth-p2-restart.json`。最小本体 `onto_authdemo`（对象 `order`：`name` 必填唯一、`promised_date`、`note`；动作 `change_date` 写 `promised_date`）。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 1-2 | 引导建管理员 `admin@lab.test`（邮箱大小写归一、`actor=admin`）；已有用户后无令牌再建用户 | 201 `usr_...`（`email` 归一小写）/ 401 `AUTH_REQUIRED` |
| 3-4 | 错密码登录；正确登录 | 401 `INVALID_CREDENTIALS` 无 Set-Cookie / 200 返回 64 位 hex `token`、`ses_...` 会话、用户，`Set-Cookie: onto_session=...; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200` |
| 5-7 | `/me` 用 Bearer、用 Cookie、无令牌 | 200 ×2（同一用户/会话）/ 401 `AUTH_REQUIRED` |
| 8-12 | 带令牌建 `bob`；重复邮箱；`actor` 被占用；非法邮箱 `not-an-email`；短密码 `short` | 201 / 409 `EMAIL_EXISTS` / 409 `ACTOR_TAKEN` / 400 `INVALID_EMAIL` / 400 `INVALID_PASSWORD` |
| 13-14 | 用户列表带令牌、无令牌 | 200 列 2 人且无任何密码字段 / 401 `AUTH_REQUIRED` |
| 15-18 | 无令牌建组织；带令牌建组织、建角色 `dispatcher`（`shift:read`、`shift:*`）、绑定 `alice` | 401 `AUTH_REQUIRED` / 201 / 201 / 200 |
| 19 | `/api/auth/check` 不登录判定 `alice shift:read` | 200 `allowed=true`（判定接口保持开放） |
| 20-22 | 审计列表无令牌；带令牌；按 `action=auth.login` 过滤 | 401 `AUTH_REQUIRED` / 200 含 `auth.login`（含失败一条）、`auth.user.create`、`auth.org.create`、`auth.role.create`、`auth.member.set` / 200 过滤后全为 `auth.login` |
| 23-24 | 保存本体无令牌；带令牌 | 401 `AUTH_REQUIRED` / 200 |
| 25-27 | 建记录无令牌；带令牌建 SO-1、SO-2 | 401 / 201 ×2 |
| 28-31 | 执行 `change_date`：无令牌；带令牌但 `actor=mallory`；带令牌 `actor` 留空；带令牌 `actor=admin` | 401 `AUTH_REQUIRED` / 403 `ACTOR_MISMATCH` / 201 且 `receipt.actor=admin` / 201 且 `receipt.actor=admin` |
| 32-34 | 批量执行：无令牌；带令牌 `actor=bob`（冒名）；带令牌 `actor` 留空 | 401 / 403 `ACTOR_MISMATCH` / 200 `succeeded=1` 且首条 `receipt.actor=admin` |
| 35-36 | PATCH 记录：无令牌；带令牌 | 401 / 200 `note=ok` |
| 37-38 | 登录 `bob` 并用 bob 令牌执行 | 200 登录 + 201 且 `receipt.actor=bob` |
| 39-41 | 登出 admin；用旧令牌 `/me`；重复登出 | 204 + `Max-Age=0` / 401 `SESSION_REVOKED` / 204（幂等） |
| 42 | 登出后判定接口仍开放（`alice shift:delete`） | 200 `allowed=true` |
| 43 | `bob` 查看审计（含 `auth.logout` ok） | 200 |
| 44-45 | 收尾：读本体、读 SO-1（`promised_date=2027-01-21`） | 200 ×2 |

持久化：停进程用同一 `ONTO_AUTH_DB`/`ONTO_DB`/`ONTO_LEDGER` 重启，`bob` 的旧令牌仍能 `/me`、已登出的 admin 令牌仍 `SESSION_REVOKED`、可重新登录 admin；用户 2、审计 10 条以上（含 failed 登录与 `auth.logout`）、成员绑定 1、SO-1 `2027-01-21`、SO-2 `2027-02-05` 与 `note=ok` 都在；重启后用 `bob` 会话再执行一次仍写为 `receipt.actor=bob`；脚本输出 `restart ok: users 2 audit 10 members 1 r2 2027-02-06`。

自动化测试：`onto-auth` 36 个（`password.rs` 6 个单元测试含 PBKDF2 向量与坏格式；`tests/auth.rs` 一期 19 个；`tests/session.rs` 11 个覆盖建用户/登录/过期/登出/隔离/审计/持久化）；`onto-api` 新增 `tests/auth_login.rs` 7 个（用户登录与 Cookie/审计、强制鉴权下引导与管理接口、业务写与冒名、审批接口强制鉴权、多级会签 HTTP 语义、404/过滤/非法 JSON、默认关闭时的旧行为）；既有 api 6、actions 7、auth 6 保持不变。

## 这一版没做的事

- **没有权限粒度更细的管理员**：`ONTO_AUTH_REQUIRED=1` 时任何已登录用户都能建用户、改组织/角色/成员；没有超级管理员、资源级管理权限或自助个人资料接口
- 没有令牌刷新、记住我、多设备会话管理接口、限流/锁定/验证码、密码修改/重置/强度策略；会话令牌放在 JSON 响应里便于本地调试，生产建议只靠 HttpOnly Cookie 并加 CSRF 防护（当前仅靠 `SameSite=Lax`）
- 审计只覆盖登录/登出与认证管理写操作；读操作、`/api/auth/check`、执行动作不写此审计（执行留痕在 `onto-exec` 回执账本）；没有审计导出/归档/防篡改
- 角色只支持「权限模式列表」，没有继承、条件权限（按对象类型/部门范围）、资源实例级授权与拒绝规则（deny）
- 组织没有层级与配额；成员绑定是整表覆盖（`PUT`），没有独立「追加/移除单个角色」接口；列表没有分页与模糊搜索
- 只支持 SQLite；没有接 OIDC/SSO 或把登录用户与 `onto-exec` 审批人进一步绑定（执行接口只校验登录身份一致性，`approver` 还需在动作的审批人清单里）
