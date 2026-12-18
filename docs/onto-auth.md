# onto-auth 实测：组织、角色、权限、账号、登录会话、审计与 SSO（一期 + 二期 + 三期 + 四期）

`onto/crates/onto-auth` 是治理与平台管理模块：**组织隔离角色与成员，角色携带权限模式并支持继承、条件权限与拒绝规则，判定按成员的权限并集做模式匹配并支持资源级上下文**；二期补齐**用户、密码登录、会话令牌（Cookie + Bearer）、审计日志**，通过 `onto-api` 暴露 `/api/auth/*` HTTP 接口并用 `ONTO_AUTH_REQUIRED` 让业务写接口强制鉴权；三期补齐**角色继承、平台管理员与末位管理员保护、会话列表/撤销、自助改密与管理员重置口令**；四期补齐**条件权限与 deny、组织层级与配额、成员单角色、口令策略/过期/强制改密/忘记密码、停用启用删除、登录失败锁定与算术验证码、刷新令牌/滑动会话/登出其它设备/管理员批量撤销、审计哈希链/归档/导出/分页搜索/读与判定审计、执行层动作权限点与按角色动态审批人、OIDC/SSO 与 CSRF 自定义头防护**。存储是独立的 SQLite 库（`ONTO_AUTH_DB`，默认 `onto-auth.db`），与对象存储、执行账本互不阻塞。

- **一期（2026-12-17）**：组织 / 角色 / 成员绑定 / 权限模式判定。
- **二期（2026-12-18）**：用户（PBKDF2-HMAC-SHA256 口令）、登录会话（令牌仅存摘要、HttpOnly Cookie + Bearer）、审计日志、`ONTO_AUTH_REQUIRED` 强制鉴权与「actor 由会话推导、禁止冒名」。
- **三期（2026-12-18）**：角色继承（`inherits`，防环与删除清理）、平台管理员（`is_admin`，首个用户自动管理员、末位保护）、账号安全（会话列表/撤销、自助改密、管理员重置口令，改密撤销其它会话）、旧库自动补列迁移。
- **四期（2026-12-18）**：条件权限（对象类型/部门/字段/资源范围）与拒绝规则（`deny`）、资源级上下文判定、跨组织继承；组织层级（`parent_id`，子组织继承父组织成员角色）与角色/成员配额；成员单角色追加/移除；口令复杂度/过期/强制改密、忘记密码验证码、用户停用/启用/删除与最后可用管理员保护；刷新令牌（旋转）、滑动会话、记住我、登出其它设备与管理员批量撤销全部会话；登录失败锁定与算术验证码；审计哈希链防篡改、归档、JSON/CSV 导出、分页与模糊搜索、业务读操作与 `/api/auth/check` 审计；执行层按 `ActionDef.permission` 校验动作权限点、审批人按 `approver_roles` 动态解析；OIDC/SSO（本地 HS256 ID Token 校验、身份绑定、自动建号）；CSRF 防护（Cookie 会话状态变更必须带 `X-Requested-With: onto-api`）。

## 怎么跑

```bash
cd onto
cargo test --workspace                       # core 19、store 11、exec 27、auth 50、api 37、文档 1（共 145）
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
# 打开业务写接口强制鉴权：
ONTO_AUTH_REQUIRED=1 ONTO_SESSION_TTL=43200 cargo run -p onto-api
# 四期可选环境变量（不设一律用默认值，行为与三期一致）：
ONTO_SESSION_SLIDING=1                 # 滑动会话：解析成功顺延 expires_at
ONTO_PASSWORD_MIN_LENGTH=8 ONTO_PASSWORD_MAX_LENGTH=128 ONTO_PASSWORD_MIN_CLASSES=2 ONTO_PASSWORD_MAX_AGE_DAYS=90
ONTO_MAX_FAILED_ATTEMPTS=5 ONTO_LOCK_SECONDS=900 ONTO_CAPTCHA_THRESHOLD=3 ONTO_CAPTCHA_TTL=300
ONTO_OIDC_ISSUER=... ONTO_OIDC_AUDIENCE=... ONTO_OIDC_HS256_SECRET=... ONTO_OIDC_AUTO_PROVISION=1
ONTO_EXPOSE_RESET_CODE=1               # 仅联调：/api/auth/password/forgot 回显验证码与用户 id
```

- 三个库各自一个连接 + 互斥锁：`ONTO_DB`（本体与记录）、`ONTO_LEDGER`（回执/审批）、`ONTO_AUTH_DB`（组织/角色/成员/用户/会话/审计）
- `ONTO_AUTH_DB=:memory:` 可用于测试
- `ONTO_AUTH_REQUIRED` 接受 `1`/`true`/`yes`（忽略大小写与空白），默认关闭；`ONTO_SESSION_TTL` 为登录会话有效期秒数，默认 43200（12 小时）
- 四期 `AuthOptions` 默认值：`PasswordPolicy{min_length: 8, max_length: 128, min_classes: 2, max_age_days: 90}`、`sliding_sessions: false`、`max_failed_attempts: 5`、`lock_seconds: 900`、`captcha_threshold: 3`、`captcha_ttl_seconds: 300`；数值环境变量解析失败时回退默认值，`max_age_days=0` 表示口令永不过期
- 路由层加锁顺序：既有路径仍固定「先执行器、后存储」；`/api/auth/*` 只在辅助函数内短暂锁认证库，不嵌套其他锁；动作权限点判定与动态审批人解析均先释放各自锁（`approve`/`reject` 先取审批快照释放执行器锁，再锁 auth 解析角色，最后按「执行器→存储」锁定）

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

- `User{id, email, name, actor, is_admin, created_at, updated_at}`（`is_admin` 为三期新增）；响应与列表**不返回**口令哈希。`id` 自动生成 `usr_...`
- 邮箱：trim + 转小写，须恰含一个 `@`、本地与域名非空、域名含 `.`、无空白、≤254 字符；重复 → 409 `EMAIL_EXISTS`
- `actor`：沿用 `validate_actor`（1~128 字符，`[A-Za-z0-9_.@-]`），全局唯一，重复 → 409 `ACTOR_TAKEN`；它是成员绑定、权限判定、执行与审批里的身份标识
- 口令：8~128 字符；只存 **PBKDF2-HMAC-SHA256**（16 字节随机盐、10_000 次迭代、32 字节输出），编码 `pbkdf2-sha256$10000$<salt_hex>$<hash_hex>`；校验用常量时间比较，坏格式一律判否不 panic
- 建用户 `POST /api/auth/users`：库里没有用户时创建的首个用户自动成为平台管理员（`is_admin=true`）；`ONTO_AUTH_REQUIRED` 打开时仅库中无用户时允许无令牌引导建首个管理员，已有用户后必须由管理员会话操作（见三期）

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
  - `auth.user.create`、`auth.user.update`、`auth.user.password.reset`、`auth.password.change`、`auth.session.revoke`、`auth.org.create` / `auth.org.update` / `auth.org.delete`、`auth.role.create` / `auth.role.update` / `auth.role.delete`、`auth.member.set` / `auth.member.remove`（由 `onto-api` / `AuthStore` 写，均为尽力而为，不因审计失败影响主操作；前三期新增动作自三期起记录）
- 审计 `actor` 取当前请求携带的有效会话的 `actor`，无会话时记 `anonymous`；读接口与 `/api/auth/check` 不写审计

## 角色继承、平台管理员与账号治理（三期）

### 角色继承（`inherits`）

- `Role.inherits: Vec<String>`（创建/更新可传 `inherits`），指向同组织的父角色；**去重保序**，更新传 `[]` 清空
- 校验：目标不存在或属于其它组织 → 400 `ROLE_NOT_IN_ORG`（文案「继承的角色不存在或不属于该组织：{id}」）；合并后的继承图用三色 DFS 查环，自继承或任意长度环 → 400 `ROLE_INHERITANCE_CYCLE`（不会写库）
- 判定（`AuthStore::check`）：从成员绑定的角色出发，**广度优先**沿 `inherits` 展开继承闭包，收集自身 `permissions` 中存在模式匹配目标权限的角色；`matched_roles` 为这些角色 id（去重保序：直接绑定的角色在前，再逐层展开继承角色）。例如 `lead → dispatcher → base` 时，alice 仅绑定 `lead`，`shift:read` 命中 `matched_roles=[base]`
- 删除父角色（`DELETE .../roles/{rid}`）：事务内同时从成员绑定与同组织其它角色的 `inherits` 中移除该 id；此后经该父角色获得的权限失效
- 继承只影响权限判定，不复制权限列表；角色列表/读取直接返回 `inherits`
- 已知取舍：`matched_roles` 只报「自身权限模式直接命中」的角色（即权限的来源角色），不把只负责继承的子角色算作命中

### 平台管理员（`is_admin`）

- `User.is_admin: bool`（响应可见）；**第一个创建的用户自动为平台管理员**（无论是否开启强制鉴权）；之后创建的用户默认非管理员
- `PATCH /api/auth/users/{uid}` 局部更新 `name`（去首尾空白、非空、≤64 字符，否则 400 `INVALID_USER_NAME`）与 `is_admin`
- 不能降级**最后一个**管理员：只剩一个 `is_admin=true` 的用户时把其设为 `false` → 409 `LAST_ADMIN`「至少保留一个平台管理员」（两个管理员时可以先降级一个再降级另一个）
- 强制鉴权（`ONTO_AUTH_REQUIRED=1`）下的权限收敛：
  - **平台管理员专属**：组织/角色/成员的读与写（`/api/auth/organizations*`）、`GET /api/auth/users`、`POST /api/auth/users`（库中无用户时的首个引导例外）、`GET/PATCH /api/auth/users/{uid}`、`POST /api/auth/users/{uid}/password`、`GET /api/auth/audit`；已登录但不是管理员 → 403 `ADMIN_REQUIRED`
  - **任意有效会话**：`GET /api/auth/me`、`POST /api/auth/logout`、`POST /api/auth/me/password`、`GET /api/auth/sessions`、`DELETE /api/auth/sessions/{sid}`；无令牌/会话失效按 401 认证错误码
  - **保持开放**：`POST /api/auth/login`、`POST /api/auth/check`；业务 GET 读接口与根 `/health` 保持开放
  - 关闭强制鉴权时行为与二期一致（管理接口不做管理员校验，便于本地演示）
- 旧库迁移：打开旧库时 `PRAGMA table_info` 检测缺列并补列；`users.is_admin` 新增且库中已有用户时，把**最早创建的用户**提升为管理员，避免升级后强制鉴权下无人可管理
- `POST /api/auth/users` 的审计 detail 追加 `is_admin=...`；`auth.user.update`、`auth.user.password.reset` 由 `onto-api` 写入

### 口令与会话自助管理

- 管理员重置口令 `POST /api/auth/users/{uid}/password`（`{new_password}` → 204）：校验新口令 8~128 字符（否则 400 `INVALID_PASSWORD`），重算 PBKDF2 哈希并**撤销该用户全部会话**（含当前会话）；未知用户 404 `USER_NOT_FOUND`
- 自助改密 `POST /api/auth/me/password`（`{current_password, new_password}` → 204）：始终要求有效会话；新口令格式 400 `INVALID_PASSWORD`，当前口令不符 400 `INVALID_CURRENT_PASSWORD`；更新哈希并**撤销该用户除当前会话外的其它会话**，当前令牌继续有效；写 `auth.password.change` 审计（actor 为用户本人）
- 会话列表 `GET /api/auth/sessions?user_id=`：默认列自己的会话（含已撤销），管理员可指定他人 `user_id`；响应 `{count, sessions, current_session_id}`，按 `created_at DESC, id DESC`；非管理员查他人 → 403 `ADMIN_REQUIRED`，未知用户 404 `USER_NOT_FOUND`
- 撤销会话 `DELETE /api/auth/sessions/{sid}` → 204：本人或管理员可撤销；非管理员撤销他人 → 403 `ADMIN_REQUIRED`；未知会话 404 `SESSION_NOT_FOUND`；已撤销幂等成功；写 `auth.session.revoke` 审计（actor 为操作者）；撤销当前会话后该令牌立即失效（`SESSION_REVOKED`）
- 管理员重置口令与改密不校验旧会话是否仍有效（重置由管理员会话鉴权，改密由当前会话鉴权）

## 四期：条件权限、组织层级、账号治理、审计增强与 SSO（2026-12-18）

### 条件权限、拒绝规则与跨组织继承

- `Role` 新增 `deny: Vec<String>`（拒绝模式列表）与 `conditions: Vec<PermissionCondition>`（条件权限规则），创建/更新均可传；两者格式校验与 `permissions` 相同（非法 → 400 `INVALID_PERMISSION`），去重保序；条件各维度的值去空白、非空且不含空白，否则 400 `INVALID_CONDITION`
- `PermissionCondition{permission, object_types, fields, departments, resources}`：`permission` 是权限模式（如 `order:write`、`order:*`）；其余维度列表为空表示不限制；匹配规则为 `*` 全匹配、以 `*` 结尾按前缀匹配、其余精确匹配（如 `dept-*` 匹配 `dept-sales`）
- 判定（`AuthStore::check_with_context(actor, permission, organization_id, &AuthContext)`）：`AuthContext{object_type, department, resource, fields}` 是资源级上下文；`check(actor, permission, organization_id)` 等价于传默认空上下文
  - **允许**：某可达角色（成员绑定 + 继承闭包）的 `permissions` 命中目标，或任一 `conditions` 的 `permission` 命中且条件满足（对象类型 / 部门 / 资源任一非空时要求上下文对应值存在且匹配；`fields` 非空时要求上下文 `fields` 非空且**每一个**字段都命中允许列表）；`matched_roles` 记录命中的来源角色 id（去重保序）
  - **拒绝优先**：任一可达角色的 `deny` 命中目标权限即进入 `denied_by`（去重保序）；`denied_by` 非空时 `allowed=false` 且 `matched_roles=[]`，覆盖其它角色的允许。指定组织时只看该组织的 deny；未指定组织时按组织 id 扫描，跳过有 deny 命中的组织、取第一个允许的组织，全部未通过时返回收集到的 `denied_by`
  - `POST /api/auth/check` 请求体新增 `object_type`、`department`、`resource`、`fields` 或嵌套 `context`（顶层同名字段优先），返回 `CheckResult{allowed, actor, permission, organization_id, matched_roles, denied_by}`；每次判定写一条 `auth.check` 审计（outcome `allowed`/`denied`，resource `permission:{permission}`，detail 含 `actor=... permission=... org=... context_org=...`）
- 跨组织继承：`inherits` 目标不再要求同组织，只要求角色存在（未知 id 仍 400 `ROLE_NOT_IN_ORG`），继承图成环（含任意长度环）仍 400 `ROLE_INHERITANCE_CYCLE`；`fetch_role_any` 按 id 跨组织解析，删除角色时从**全库**其它角色的 `inherits` 中清理该 id
- `actors_with_role(role_ref)`：按角色 id 或角色名匹配目标角色，反向展开继承闭包（谁继承它 / 谁通过继承持有它），收集其成员绑定的 actor 去重排序，供动态审批人解析

### 组织层级、配额与成员单角色

- `Organization` 新增 `parent_id: Option<String>`、`role_quota: u32`、`member_quota: u32`（`0` 表示不限）；创建/更新可传；更新时 `parent_id: ""` 表示清空父组织
- 父组织校验：创建时父组织必须存在（否则 400 `ORG_PARENT_INVALID`）；更新时父组织不存在 → 400 `ORG_PARENT_INVALID`，指向自己或自己的后代（成环）→ 400 `ORG_HIERARCHY_CYCLE`；祖先链遍历带 64 层与环保护
- 层级继承：`check` / `check_with_context` 判定某组织时，沿「自身 → 父 → 祖父 …」合并成员绑定角色（`evaluate_org`），即子组织成员自动获得父组织成员绑定带来的角色，反之不成立
- 配额：`role_quota > 0` 时组织内角色数已达上限再建角色 → 409 `ORG_QUOTA_EXCEEDED`（只在创建角色时检查）；`member_quota > 0` 时组织内成员行已达上限再新增成员 → 409 `ORG_QUOTA_EXCEEDED`（`PUT` 覆盖已有成员不占新名额，`POST .../roles/{rid}` 新建成员受配额限制）
- 成员单角色追加/移除（不覆盖整表）：`POST /api/auth/organizations/{oid}/members/{actor}/roles/{rid}`（成员不存在时先创建，角色必须属于该组织）→ 200 `Membership`，写 `auth.member.add_role` 审计；`DELETE` 同一路径 → 200 `Membership`，未绑定时 404 `ROLE_NOT_ASSIGNED`、成员不存在 404 `MEMBER_NOT_FOUND`，写 `auth.member.remove_role` 审计

### 口令策略、账号生命周期与强制改密

- `PasswordPolicy{min_length: 8, max_length: 128, min_classes: 2, max_age_days: 90}`（由 `AuthOptions.password_policy` 携带）：长度区间校验；字符类按小写字母 / 大写字母 / 数字 / 非字母数字且非空白符号计 `classes`，须 `>= min_classes`；不满足统一 400 `INVALID_PASSWORD`
- 口令过期：创建/重置/改密时按 `max_age_days` 写 `users.password_expires_at`（UTC ISO；`0` 为 `NULL` 永不过期）；登录发现已过期则置 `must_change_password=1` 仍签发会话（允许用户去改密），其余受限接口返回 403 `PASSWORD_CHANGE_REQUIRED`
- `User` 新增 `disabled: bool`、`must_change_password: bool`、`password_changed_at`、`password_expires_at: Option<String>`；`NewUser` 可传 `must_change_password`（`#[serde(default)]`）；`UpdateUser` 可传 `name` / `is_admin` / `disabled` / `must_change_password`
- 停用 `POST /api/auth/users/{uid}/disable` → 200 `User`（写 `auth.user.disable`）：置 `disabled=true` 并立即撤销该用户全部会话与刷新令牌；停用的是最后一个**可用**管理员 → 409 `LAST_ADMIN`。启用 `POST .../enable` → 200 `User`（写 `auth.user.enable`）
- 删除 `DELETE /api/auth/users/{uid}` → 204（写 `auth.user.delete`）：不能删除当前登录用户（400 `CANNOT_DELETE_SELF`），不能删除最后一个可用管理员（409 `LAST_ADMIN`），同时清理该 actor 在全部组织的成员绑定并删除用户行
- 管理员重置口令 `POST /api/auth/users/{uid}/password` 与新建用户的口令都按当前 `PasswordPolicy` 校验；`set_password` 重置后置 `must_change_password=1` 并撤销全部会话与刷新令牌；自助改密 `change_password` 校验当前口令（400 `INVALID_CURRENT_PASSWORD`）、新口令不能与当前相同（400 `INVALID_PASSWORD`）、清除 `must_change_password`、保留当前会话并撤销其它会话与刷新令牌
- 强制改密拦截（`auth_guard::ensure_password_current`）：`must_change_password=true` 的用户在强制鉴权模式下调用业务写接口、动作执行/审批以及认证管理接口 → 403 `PASSWORD_CHANGE_REQUIRED`；`/me`、`/me/password`、`/logout`、`/logout/others`、`/sessions*`、`/login`、`/password/forgot`、`/password/reset`、`/refresh` 不拦截，便于完成改密与登出

### 忘记密码、验证码与登录锁定

- `POST /api/auth/password/forgot`（`{email}`，开放）：始终 200 `{"sent": true, "expires_in": 900}`，未知邮箱不生成也不泄露；已知用户生成一次性 6 位数字验证码（15 分钟有效、最多 5 次尝试，库中只存验证码 SHA-256）；`ONTO_EXPOSE_RESET_CODE=1` 时响应额外回显 `code` 与 `user_id`（仅联调）
- `POST /api/auth/password/reset`（`{email, code, new_password}`，开放）：按当前口令策略校验新口令；验证码错误/过期/已用/超过 5 次 → 400 `INVALID_RESET_CODE`；成功 204，更新口令哈希且清除 `must_change_password`、撤销该用户全部会话与刷新令牌，写 `auth.password.reset` 审计（detail `by=reset_code`）
- 登录 `POST /api/auth/login` 请求体扩展为 `{email, password, remember_me?, captcha_id?, captcha_answer?}`；失败计数按归一化邮箱记在 `login_throttle`：
  - 失败次数达到 `captcha_threshold`（默认 3）后再登录必须携带有效验证码：缺验证码 → 400 `CAPTCHA_REQUIRED`；验证码错误、已使用或过期 → 400 `CAPTCHA_INVALID`
  - 连续失败达到 `max_failed_attempts`（默认 5）后写入 `locked_until = now + lock_seconds`（默认 900s），锁定期间即使口令正确也返回 429 `ACCOUNT_LOCKED`
  - 停用账号登录返回 403 `ACCOUNT_DISABLED`（写失败审计）；登录成功清除失败计数；所有失败登录写 `auth.login` 审计（outcome `failed`）
- `POST /api/auth/captcha`（开放）：返回 `CaptchaChallenge{id, question, expires_at}`，`question` 形如 `计算：a + b = ?`（两个 1..=9 的随机整数），答案只存 SHA-256；默认 300 秒有效，校验通过后一次性失效

### 刷新令牌、滑动会话与批量登出

- 登录响应 `LoginResult{token, refresh_token, session, user}` 新增 `refresh_token`（库表 `refresh_tokens` 只存 SHA-256 摘要）：`remember_me=true` 时刷新令牌 30 天有效，否则 `max(ttl * 7, 86400)` 秒；`token` 仍是访问令牌、只存摘要
- `POST /api/auth/refresh`（`{refresh_token}`，开放）：校验未撤销/未过期且所属会话未撤销，成功 200 返回新 `token` + 新 `refresh_token` + `session` + `user` 并下发新 Cookie；**旋转**旧刷新令牌（撤销）、替换该会话的访问令牌摘要并顺延过期（旧访问令牌立即 401 `INVALID_SESSION`），写 `auth.session.refresh` 审计；未知/已撤销/会话已撤销 → 401 `INVALID_REFRESH_TOKEN`，已过期 → 401 `REFRESH_TOKEN_EXPIRED`，停用用户 → 403 `ACCOUNT_DISABLED`
- 滑动会话：`ONTO_SESSION_SLIDING=1`（`AuthOptions.sliding_sessions`）时 `resolve_session` 每次成功解析并把 `expires_at` 顺延为 `now + ttl_seconds` 落库；默认关闭，保持固定 12h
- `resolve_session` 错误优先级：停用账号 → 403 `ACCOUNT_DISABLED`，已撤销 → 401 `SESSION_REVOKED`，已过期 → 401 `SESSION_EXPIRED`，不存在 → 401 `INVALID_SESSION`
- 登出 `POST /api/auth/logout` 除置会话 `revoked_at` 外同时撤销该会话的刷新令牌；`POST /api/auth/logout/others`（需有效会话）撤销当前用户除当前会话外的全部会话与刷新令牌，返回 `{"revoked": n}`，写 `auth.session.revoke_all` 审计
- 管理员批量撤销 `POST /api/auth/users/{uid}/sessions/revoke-all`（强制鉴权下管理员可撤销他人，非管理员只能撤销自己，否则 403 `ADMIN_REQUIRED`）→ `{"revoked": n}`；`revoke_all_sessions(user_id, requester_user_id, requester_is_admin, keep_session_id)` 返回撤销条数并写 `auth.session.revoke_all`（detail `revoked={n}`）

### 审计增强：哈希链、归档、导出与检索

- 审计表 `auth_audit` 新增 `prev_hash`、`hash`：`hash = SHA-256("prev_hash|id|at|actor|action|resource|outcome|detail")`，`prev_hash` 为前一条的 `hash`（首条为空串），写入时自动串链；归档表 `auth_audit_archive` 保留原样
- `GET /api/auth/audit/verify`：按 `rowid` 先校验归档表、再校验当前表，逐条核对 `prev_hash` 与重算 `hash`，返回 `{valid, checked, broken_at?}`（首个断链/被篡改条目 id）；归档不破坏链
- `POST /api/auth/audit/archive`（`{before?}`）：把 `at < before` 的当前审计搬到归档表（省略或 `null` 表示全部归档），返回 `{"archived": n}` 并写 `auth.audit.archive` 审计（detail `archived={n} before={...}`）
- `GET /api/auth/audit?limit=&offset=&action=&q=`：`limit` 默认及范围沿用二期（clamp 1..=500），`offset` 默认 0，`action` 精确过滤，`q` 对 actor / action / resource / outcome / detail 做不区分大小写的子串匹配；响应 `{count, total, offset, limit, audit}`（`count` 为当前页条数、`total` 为过滤后总数）
- `GET /api/auth/audit/export?format=json|csv`（强制鉴权下管理员）：导出归档 + 当前的全部审计（按原顺序），`Content-Type` 分别 `application/json; charset=utf-8` / `text/csv; charset=utf-8`，附 `Content-Disposition: attachment; filename="onto-audit.json|csv"`；CSV 表头 `id,at,actor,action,resource,outcome,detail,prev_hash,hash` 并做 RFC4180 转义；非法格式 → 400 `INVALID_FORMAT`
- 读操作审计：业务读接口（本体列表/读取/差异、记录列表/读取、来源血缘、关系遍历、回执列表、审批列表）写 `data.read` 审计（resource 如 `ontology:{id}` / `record:{id}`，detail 含操作名），actor 取有效会话否则 `anonymous`，尽力而为不影响响应；写操作仍以认证管理审计与 `onto-exec` 回执账本为准
- 认证管理新增审计动作：`auth.user.disable`、`auth.user.enable`、`auth.user.delete`、`auth.member.add_role`、`auth.member.remove_role`、`auth.session.refresh`、`auth.session.revoke_all`、`auth.password.reset`（忘记密码重置）、`auth.sso.login`、`auth.audit.archive`、`auth.check`

### 执行层权限点与动态审批人

- `ActionDef.permission: Option<String>`（可选，权限模式，校验格式）：动作声明后，`POST .../actions/{aid}/execute` 与 `.../execute-batch` 在执行前按操作者（`actor` 由会话或请求推导）判定该权限点；拒绝 → 403 `PERMISSION_DENIED`（文案附 `denied_by` 角色）；每次判定写 `auth.check` 审计
  - 判定上下文：`object_type` 取动作所属对象类型；`department`、`resource`、`organization_id` 取请求体新增的可选字段（`ExecuteBody`/`BatchExecuteBody` 均支持 `organization_id/department/resource/fields`）；`resource` 未传默认 `record_id`（批量逐条默认该条 `record_id`）；`fields` 未传默认取 `params` 的键；批量逐条判定，空 `items` 时按批级上下文判定一次
- `ApprovalStage` / `ApprovalPolicy` 新增 `approver_roles: Vec<String>`（角色 id 或角色名列表）；`ApprovalStage` 的有效审批人仍可为 `approvers` 与 `approver_roles` 并集（校验允许只配角色），`echo` 等旧字段不变
- 动态审批人：`approve`/`reject` 先 `GET` 快照对应的当前级（无阶段时取首级）`approver_roles`，逐个调用 `actors_with_role` 沿继承闭包跨组织解析成员 actor 并去重合并为 `extra_approvers`，再调用 `approve_with_extra` / `reject_with_extra`（`Executor` 新增 `get_approval(ontology_id, approval_id)` 供快照）；不在允许名单 → 403 `NOT_AN_APPROVER`（文案沿用「当前审批人无权处理」）；角色成员变动立即影响审批资格

### OIDC/SSO 与 CSRF 防护

- `OidcConfig{issuer, audience, secret, auto_provision}`（`from_env` 读 `ONTO_OIDC_ISSUER`/`ONTO_OIDC_AUDIENCE`/`ONTO_OIDC_HS256_SECRET`/`ONTO_OIDC_AUTO_PROVISION`，`secret` 非空即启用）
- `POST /api/auth/sso/login`（`{id_token, remember_me?, provider?}`，`provider` 默认 `oidc`）：本地校验 HS256 JWT（`header.payload.signature`，`alg` 必须 `HS256`、`typ` 可缺省；HMAC-SHA256 常量时间比较；`exp` 必须未过期；配置了 `iss`/`aud` 才校验对应声明），未配置密钥 → 400 `OIDC_NOT_CONFIGURED`，格式/签名/载荷不合法 → 401 `INVALID_SSO_TOKEN`，过期 → 401 `SSO_TOKEN_EXPIRED`
- 身份绑定 `login_with_sso`：按 `(provider, sub)` 查 `user_identities` 复用本地用户；否则按 `email` 找已有本地用户并绑定；`auto_provision=true` 且仍无用户时自动建号（随机口令、actor 取 `preferred_username` 或邮箱前缀，冲突追加 `_n`）；未找到且不允许自动建号 → 403 `SSO_USER_NOT_FOUND`；停用 → 403 `ACCOUNT_DISABLED`；成功签发会话与刷新令牌并写 `auth.sso.login` 审计（detail `provider=... sub=...`）
- CSRF 中间件 `csrf_guard`：在 `SameSite=Lax` 基础上，非 GET/HEAD/OPTIONS 且路径不属于豁免名单（`/api/auth/login`、`/logout`、`/refresh`、`/password/forgot`、`/password/reset`、`/captcha`、`/sso/login`）时，若请求**没有** `Authorization: Bearer` 但带 `onto_session` Cookie，必须携带 `X-Requested-With: onto-api`，否则 403 `CSRF_REQUIRED`；Bearer 请求与豁免路径不受限（`/api/auth/logout` 与 `/refresh` 依赖 Cookie 才能清/轮换，放行后仅能触发登出/刷新，无越权写入）



## HTTP 接口

| 方法 + 路径 | 请求体 / 查询 | 成功响应 |
| --- | --- | --- |
| `POST /api/auth/organizations` | `{"id"?, "name", "description"?, "parent_id"?, "role_quota"?, "member_quota"?}` | 201 `Organization` |
| `GET /api/auth/organizations?limit=&offset=&q=` | - | 200 `{"count", "total", "offset", "limit"?, "organizations"}`（`q` 匹配 id/名称/描述/父 id） |
| `GET /api/auth/organizations/{oid}` | - | 200 `Organization` |
| `PATCH /api/auth/organizations/{oid}` | `{"name"?, "description"?, "parent_id"?, "role_quota"?, "member_quota"?}`（`parent_id: ""` 清空父组织） | 200 `Organization` |
| `DELETE /api/auth/organizations/{oid}` | - | 204（级联删除角色与成员） |
| `POST /api/auth/organizations/{oid}/roles` | `{"name", "label"?, "description"?, "permissions"?, "deny"?, "conditions"?, "inherits"?}` | 201 `Role` |
| `GET /api/auth/organizations/{oid}/roles?limit=&offset=&q=` | - | 200 `{"count", "total", "offset", "limit"?, "roles"}`（`q` 匹配 id/名称/标签/描述/权限） |
| `GET /api/auth/organizations/{oid}/roles/{rid}` | - | 200 `Role` |
| `PATCH /api/auth/organizations/{oid}/roles/{rid}` | `{"name"?, "label"?, "description"?, "permissions"?, "deny"?, "conditions"?, "inherits"?}` | 200 `Role` |
| `DELETE /api/auth/organizations/{oid}/roles/{rid}` | - | 204（同时从成员绑定与全库其它角色 `inherits` 里移除该角色） |
| `PUT /api/auth/organizations/{oid}/members/{actor}` | `{"roles": ["role_..."]}` | 200 `Membership`（新建或覆盖角色列表） |
| `GET /api/auth/organizations/{oid}/members?limit=&offset=&q=` | - | 200 `{"count", "total", "offset", "limit"?, "members"}`（`q` 匹配 actor/角色 id） |
| `GET /api/auth/organizations/{oid}/members/{actor}` | - | 200 `Membership` |
| `DELETE /api/auth/organizations/{oid}/members/{actor}` | - | 204 |
| `POST /api/auth/organizations/{oid}/members/{actor}/roles/{rid}` | - | 200 `Membership`（追加单个角色；成员不存在时创建，受成员配额限制） |
| `DELETE /api/auth/organizations/{oid}/members/{actor}/roles/{rid}` | - | 200 `Membership`（未绑定该角色 404 `ROLE_NOT_ASSIGNED`） |
| `POST /api/auth/check` | `{"actor", "permission", "organization_id"?, "object_type"?, "department"?, "resource"?, "fields"?, "context"?}` | 200 `CheckResult`（始终不需登录；写 `auth.check` 审计） |
| `POST /api/auth/users` | `{"email", "name"?, "actor", "password", "must_change_password"?}` | 201 `User`（首个用户自动管理员；强制鉴权下库中无用户时可无令牌引导） |
| `GET /api/auth/users?limit=&offset=&q=` | - | 200 `{"count", "total", "offset", "limit"?, "users"}`（`q` 匹配邮箱/名称/actor） |
| `GET /api/auth/users/{uid}` | - | 200 `User` |
| `PATCH /api/auth/users/{uid}` | `{"name"?, "is_admin"?, "disabled"?, "must_change_password"?}` | 200 `User`（末位管理员不可降级/停用 409 `LAST_ADMIN`；停用立即撤销会话与刷新令牌） |
| `DELETE /api/auth/users/{uid}` | - | 204（不能删自己 400 `CANNOT_DELETE_SELF`，不能删最后一个可用管理员 409 `LAST_ADMIN`） |
| `POST /api/auth/users/{uid}/disable` | - | 200 `User`（停用并撤销全部会话与刷新令牌） |
| `POST /api/auth/users/{uid}/enable` | - | 200 `User` |
| `POST /api/auth/users/{uid}/password` | `{"new_password"}` | 204（管理员重置口令，置强制改密并撤销该用户全部会话/刷新令牌） |
| `POST /api/auth/users/{uid}/sessions/revoke-all` | - | 200 `{"revoked": n}`（管理员撤销他人或本人撤销自己全部会话） |
| `POST /api/auth/login` | `{"email", "password", "remember_me"?, "captcha_id"?, "captcha_answer"?}` | 200 `{token, refresh_token, session, user}` + `Set-Cookie: onto_session=...; HttpOnly; SameSite=Lax` |
| `POST /api/auth/refresh` | `{"refresh_token"}` | 200 新 `{token, refresh_token, session, user}` + 新 `Set-Cookie`（旧刷新令牌旋转失效） |
| `POST /api/auth/captcha` | - | 200 `{"id", "question", "expires_at"}` |
| `POST /api/auth/sso/login` | `{"id_token", "remember_me"?, "provider"?}` | 200 `{token, refresh_token, session, user}` + `Set-Cookie`（未配置 OIDC 400 `OIDC_NOT_CONFIGURED`） |
| `GET /api/auth/me` | - | 200 `{"user", "session"}`（Bearer 或 Cookie） |
| `POST /api/auth/me/password` | `{"current_password", "new_password"}` | 204（自助改密，清除强制改密，保留当前会话、撤销其它会话与刷新令牌） |
| `POST /api/auth/password/forgot` | `{"email"}` | 200 `{"sent": true, "expires_in": 900}`（`expose_reset_code` 时附 `code`/`user_id`） |
| `POST /api/auth/password/reset` | `{"email", "code", "new_password"}` | 204（验证码一次性，最多 5 次尝试，成功撤销全部会话与刷新令牌） |
| `POST /api/auth/logout` | - | 204 + 清 Cookie（幂等；同时撤销该会话刷新令牌） |
| `POST /api/auth/logout/others` | - | 200 `{"revoked": n}`（撤销当前用户除当前会话外全部会话与刷新令牌） |
| `GET /api/auth/sessions?user_id=` | - | 200 `{"count", "sessions", "current_session_id"}`（默认本人，管理员可查他人） |
| `DELETE /api/auth/sessions/{sid}` | - | 204（本人或管理员撤销会话，幂等） |
| `GET /api/auth/audit?limit=&offset=&action=&q=` | - | 200 `{"count", "total", "offset", "limit", "audit"}`（`q` 子串匹配 actor/action/resource/outcome/detail） |
| `GET /api/auth/audit/verify` | - | 200 `{"valid", "checked", "broken_at"?}`（校验归档表 + 当前表完整哈希链） |
| `POST /api/auth/audit/archive` | `{"before"?}`（省略/`null` 归档全部） | 200 `{"archived": n}` |
| `GET /api/auth/audit/export?format=json\|csv` | - | 200 附件下载（`Content-Disposition: attachment; filename="onto-audit.<ext>"`；非法格式 400 `INVALID_FORMAT`） |

行动作与审批接口（四期扩展，其余请求/响应形状同 `docs/onto-exec.md`）：

- `POST /api/ontologies/{id}/actions/{aid}/execute` / `execute-batch`：请求体可带 `organization_id`、`department`、`resource`、`fields` 作为权限点判定上下文；动作声明 `permission` 时先判定，无权 403 `PERMISSION_DENIED`（批量逐条判定，空批按批级上下文判定一次），判定写 `auth.check` 审计
- `POST .../approvals/{aid}/approve` / `reject`：审批人资格 = 当前级 `approvers` ∪ 由 `approver_roles` 动态解析出的成员 actor；不在名单 403 `NOT_AN_APPROVER`
- 业务 GET 读接口（本体列表/读取/差异、记录列表/读取、来源血缘、关系遍历、回执列表、审批列表）写 `data.read` 审计；列表类错误的查询参数解析失败返回 400 `INVALID_QUERY`（`INVALID_FORMAT` 仅用于导出）

统一错误外壳与既有接口一致：`{"error":{"code":"...","message":"..."}}`。

| 状态 | 错误码 |
| --- | --- |
| 400 | `INVALID_ORG_NAME`、`INVALID_ORG_ID`、`ORG_PARENT_INVALID`、`ORG_HIERARCHY_CYCLE`、`INVALID_ROLE_NAME`、`INVALID_PERMISSION`、`INVALID_CONDITION`、`INVALID_ACTOR`、`ROLE_NOT_IN_ORG`、`ROLE_INHERITANCE_CYCLE`、`INVALID_EMAIL`、`INVALID_PASSWORD`、`INVALID_CURRENT_PASSWORD`、`INVALID_USER_NAME`、`INVALID_RESET_CODE`、`CAPTCHA_REQUIRED`、`CAPTCHA_INVALID`、`CANNOT_DELETE_SELF`、`INVALID_FORMAT`、`INVALID_QUERY`、`OIDC_NOT_CONFIGURED`、`INVALID_JSON` |
| 401 | `AUTH_REQUIRED`、`INVALID_CREDENTIALS`、`INVALID_SESSION`、`SESSION_EXPIRED`、`SESSION_REVOKED`、`INVALID_REFRESH_TOKEN`、`REFRESH_TOKEN_EXPIRED`、`INVALID_SSO_TOKEN`、`SSO_TOKEN_EXPIRED` |
| 403 | `ACTOR_MISMATCH`、`ADMIN_REQUIRED`、`ACCOUNT_DISABLED`、`PASSWORD_CHANGE_REQUIRED`、`PERMISSION_DENIED`、`CSRF_REQUIRED`、`SSO_USER_NOT_FOUND`、`NOT_AN_APPROVER` |
| 404 | `ORG_NOT_FOUND`、`ROLE_NOT_FOUND`、`MEMBER_NOT_FOUND`、`ROLE_NOT_ASSIGNED`、`USER_NOT_FOUND`、`SESSION_NOT_FOUND`、`ROUTE_NOT_FOUND` |
| 409 | `ORG_EXISTS`、`ORG_QUOTA_EXCEEDED`、`ROLE_NAME_EXISTS`、`EMAIL_EXISTS`、`ACTOR_TAKEN`、`LAST_ADMIN` |
| 429 | `ACCOUNT_LOCKED` |
| 500 | `AUTH_BACKEND_ERROR`、`AUTH_RNG_ERROR`、`INVALID_COOKIE` |

校验规则：

- 组织：`name` 去空白非空且不超过 128 字符；可选 `id` 非空、≤64 字符、只允许 `[A-Za-z0-9_-]`，省略时生成 `org_...`；`description` 任意；`parent_id` 须存在且不得成环；`role_quota`/`member_quota` 为 `u32`（0 不限）
- 角色：`name` 去空白非空、≤128 字符、只允许 `[A-Za-z0-9_.-]`；`permissions`、`deny`、`conditions[].permission` 逐个按权限格式校验并去重保序；`conditions` 各维度值去空白、非空且不含空白；`inherits` 为父角色 id 列表（去重保序、须存在——可跨组织、合并后不得成环含自继承）；角色 id 生成 `role_...`
- 成员：`actor` 1~128 字符，只允许 `[A-Za-z0-9_.@-]`；`roles` 去重保序，且每个角色 id 必须存在并属于该组织；新建成员行受 `member_quota` 限制
- 用户：邮箱规则如上；`name` 省略或空白回退为 `actor`、最长 64 字符；口令满足 `PasswordPolicy`（长度区间与字符类数）；`email`、`actor` 唯一；`must_change_password` 缺省 `false`
- 时间戳为 UTC `YYYY-MM-DDTHH:MM:SSZ`；局部更新只改给定字段并刷新 `updated_at`；更新成员角色保留原 `created_at`

## 强制鉴权（`ONTO_AUTH_REQUIRED=1`）

默认关闭，既有「`actor`/`approver` 由请求体自报」的行为完全不变（便于本地演示与兼容旧流程）。打开后：

- **业务写接口必须带有效会话**（Bearer 或 `onto_session` Cookie），否则 401 `AUTH_REQUIRED`：
  `PUT /api/ontologies/{id}`、`POST /api/ontologies/{id}/records`、`PATCH`/`DELETE .../records/{rid}`、`POST .../relations`、`POST .../actions/{aid}/execute`、`POST .../execute-batch`、`POST .../receipts/{key}/compensate`、`POST .../approvals/{aid}/approve`、`POST .../approvals/{aid}/reject`
- **执行与审批的身份从会话推导**：请求体的 `actor` / `approver` 留空时使用会话用户 `actor`；显式填写但与登录身份不一致 → 403 `ACTOR_MISMATCH`（冒名拦截）；一致则通过
- **认证管理接口仅平台管理员可用**（`is_admin=true`，非管理员 403 `ADMIN_REQUIRED`）：组织/角色/成员的读写（含成员单角色追加/移除）、`GET/POST /api/auth/users`、`GET/PATCH/DELETE /api/auth/users/{uid}`、停用/启用、重置口令、批量撤销会话、`GET /api/auth/audit`、`/audit/verify`、`/audit/archive`、`/audit/export`；`POST /api/auth/users` 在库中无用户时允许无令牌引导建首个管理员（该用户自动为管理员）
- **强制改密**：四期起 `must_change_password=true` 的用户（管理员重置口令、口令过期、创建时指定或 PATCH 置真）在强制鉴权下调用业务写接口、动作执行/审批及上述管理接口 → 403 `PASSWORD_CHANGE_REQUIRED`；仅 `/me`、`/me/password`、`/logout`、`/logout/others`、`/sessions*` 等自助接口仍可用
- **保持开放**：`POST /api/auth/login`、`POST /api/auth/refresh`、`POST /api/auth/captcha`、`POST /api/auth/sso/login`、`POST /api/auth/password/forgot`、`POST /api/auth/password/reset`、`POST /api/auth/check` 与所有业务 GET 读接口；`/me`、`/me/password`、`/logout`、`/logout/others`、`/sessions*` 仅要求任意有效会话（不受管理员限制）
- **CSRF 防护**对强制鉴权开启与否都生效：用 `onto_session` Cookie 鉴权的非 GET/HEAD/OPTIONS 请求须带 `X-Requested-With: onto-api`，否则 403 `CSRF_REQUIRED`（Bearer 请求与登录/登出/刷新/验证码/忘记密码/重置/SSO 豁免）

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
| 43 | `bob` 查看审计（含 `auth.logout` ok） | 200（三期起 `GET /api/auth/audit` 仅管理员；三期把该步改为抓 403 `ADMIN_REQUIRED` 后重跑，45 步仍全部通过，见 `evidence/onto-auth-p2-compat.json`） |
| 44-45 | 收尾：读本体、读 SO-1（`promised_date=2027-01-21`） | 200 ×2 |

持久化：停进程用同一 `ONTO_AUTH_DB`/`ONTO_DB`/`ONTO_LEDGER` 重启，`bob` 的旧令牌仍能 `/me`、已登出的 admin 令牌仍 `SESSION_REVOKED`、可重新登录 admin；用户 2、审计 10 条以上（含 failed 登录与 `auth.logout`）、成员绑定 1、SO-1 `2027-01-21`、SO-2 `2027-02-05` 与 `note=ok` 都在；重启后用 `bob` 会话再执行一次仍写为 `receipt.actor=bob`；脚本输出 `restart ok: users 2 audit 10 members 1 r2 2027-02-06`。

自动化测试：`onto-auth` 36 个（`password.rs` 6 个单元测试含 PBKDF2 向量与坏格式；`tests/auth.rs` 一期 19 个；`tests/session.rs` 11 个覆盖建用户/登录/过期/登出/隔离/审计/持久化）；`onto-api` 新增 `tests/auth_login.rs` 7 个（用户登录与 Cookie/审计、强制鉴权下引导与管理接口、业务写与冒名、审批接口强制鉴权、多级会签 HTTP 语义、404/过滤/非法 JSON、默认关闭时的旧行为）；既有 api 6、actions 7、auth 6 保持不变。

## 真实请求实测（2026-12-18）：三期 64 步

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-authp3-store.db ONTO_LEDGER=/tmp/onto-authp3-ledger.db ONTO_AUTH_DB=/tmp/onto-authp3-auth.db ONTO_ADDR=127.0.0.1:18793 ONTO_AUTH_REQUIRED=1`（纯认证流程，不建本体）。64 步原始请求与响应在 `evidence/onto-auth-p3-flow.json`，停进程后同一组库重启核对在 `evidence/onto-auth-p3-restart.json`。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 1-2 | 库空时无令牌建 `admin@lab.test`（`actor=admin`）；再建哨兵 `bob@lab.test`（`actor=bob`，需管理员会话） | 201 且 `is_admin=true` / 201 且 `is_admin=false`，`bob` id 留用 |
| 3-4 | 错口令登录 admin；正确登录 admin | 401 `INVALID_CREDENTIALS` / 200 + `Set-Cookie`，admin 令牌留用 |
| 5-7 | 带管理员令牌 `/me`；建 `bob` 同名邮箱、非法邮箱 | 200 `is_admin=true` / 409 `EMAIL_EXISTS` / 400 `INVALID_EMAIL` |
| 8-10 | 登录 `bob`；无令牌 `/me`；无令牌建组织 | 200（bob 令牌）/ 401 `AUTH_REQUIRED` / 401 `AUTH_REQUIRED` |
| 11-15 | `bob`（非管理员）访问 5 个管理接口：建组织、组织列表、用户列表、建用户、读审计 | 全部 403 `ADMIN_REQUIRED` |
| 16-22 | admin 建组织 `交付中心`、建角色 `base`（`shift:read`）、`dispatcher`（`shift:approve`、`inherits=[base]`）、`lead`（`inherits=[dispatcher]`）、绑定 `alice` 到 `[lead]` | 201 / 201 / 201 / 201 / 201 / 200 |
| 23-26 | 判定 `alice shift:read`、`alice shift:approve`、`alice invoice:read`、`bob shift:read` | 200：前两条 `allowed=true`，`matched_roles=[base]` / `[dispatcher]` / `[base]`，第三条 `allowed=false`，第四条 `allowed=false`（bob 无成员绑定） |
| 27-31 | 角色 `inherits` 校验：未知目标、自继承、三元环（`base→lead`）、合法加 `base` 继承 `dispatcher` 后解除、删除 `base` | 400 `ROLE_NOT_IN_ORG` / 400 `ROLE_INHERITANCE_CYCLE` / 400 `ROLE_INHERITANCE_CYCLE` / 200 / 204 |
| 32-35 | 读 `dispatcher`、读 `lead`、PATCH 修改但未提交环、删除后读 `alice` 成员 | 200 `inherits` 仍为 `[base]` 未被环请求污染 / 200 / 200 / 200 |
| 36-40 | 管理接口：`GET`/`PATCH` 用户 `bob`（改名称与提升管理员）、再降级 bob、把 admin 自身降级（末位） | 200 / 200（`name` 裁剪、`is_admin=true`）/ 200（`is_admin=false`）/ 409 `LAST_ADMIN` |
| 41-46 | PATCH 用户空名称、非法 ID、`bob` 再次登录、admin 列 `bob` 会话、`bob` 查 `admin` 会话、`bob` 查自己会话 | 400 `INVALID_USER_NAME` / 404 `USER_NOT_FOUND` / 200 / 200 `count=2` / 403 `ADMIN_REQUIRED` / 200 `count=1` |
| 47-51 | admin 撤销 `bob` 一个会话后用其令牌 `/me`；`bob` 自助改密：错当前密码、短新口令、正确改密 | 204 → 401 `SESSION_REVOKED` / 400 `INVALID_CURRENT_PASSWORD` / 400 `INVALID_PASSWORD` / 204（当前 `bob` 会话保留、另一个被撤销） |
| 52-55 | 用旧口令登录 `bob`；用新口令登录 `bob`；admin 重置 `bob` 口令；用重置前 `bob` 令牌 `/me` | 401 `INVALID_CREDENTIALS` / 200 / 204 / 401 `SESSION_REVOKED`（该用户全部会话被撤销） |
| 56-60 | `bob` 新口令登录并尝试撤销 admin 会话（非管理员撤销他人）；撤销未知会话；admin 列 `bob` 会话 | 403 `ADMIN_REQUIRED` / 404 `SESSION_NOT_FOUND` / 200（`count=2` 含已撤销） |
| 61-64 | admin 删 `base` 后读 `dispatcher`、判定 `alice shift:read`、`alice shift:approve`、读 `alice` 成员与角色列表（收尾） | 200 `inherits=[]` / `allowed=false` / `allowed=true` / 200 绑定 `[lead]`、角色 2 个（`dispatcher`/`lead`）；用户列表 2 人无密码字段且 `is_admin` 为 `[true,false]`；审计 23 条含 `auth.login`（含 failed）、`auth.user.create`、`auth.user.update`、`auth.org.create`、`auth.role.create`、`auth.member.set`、`auth.session.revoke`、`auth.password.change`、`auth.user.password.reset`、`auth.role.delete` |

持久化：停进程用同一 `ONTO_AUTH_DB`（`ONTO_DB`/`ONTO_LEDGER` 保持）重启，不读旧令牌、只用流程里保存的 `bob` 用户 id：`bob` 会话 5 条中 4 条 `revoked`、1 条有效，用户 2 人（`admin` 管理员、`bob` 普通）、组织 1 个、角色 2 个（`dispatcher` 继承 `[]`、`lead` 继承 `[dispatcher]`）、审计 24 条；脚本输出 `restart ok: users 2 orgs 1 roles 2 sessions 5 revoked 4 audit 24 inherits 0/1`。

兼容回归：一期 55 步默认模式脚本重跑通过（`evidence/onto-auth-p1-regression.json`）；二期 45 步强制鉴权脚本仅把第 43 步「`bob` 查看审计」改为断言 403 `ADMIN_REQUIRED` 后重跑通过（`evidence/onto-auth-p2-compat.json`）。

自动化测试（三期后）：`cargo test --workspace` 共 131 个 —— `onto-core` 19、`onto-store` 11、`onto-exec` 27、`onto-auth` 42（`password.rs` 单元 6 + `tests/auth.rs` 19 + `tests/session.rs` 11 + 新增 `tests/governance.rs` 6 覆盖继承/管理员/口令与会话/旧库迁移）、`onto-api` 31（既有 `api` 6 + `actions` 7 + `auth` 6 + `auth_login` 7 + 新增 `auth_governance` 5 覆盖强制鉴权管理员收敛、末位管理员、继承 HTTP 语义、改密/重置、会话列表与撤销）、文档 1。

## 真实请求实测（2026-12-18）：四期 126 步

服务：`target/debug/onto-api`，`ONTO_ADDR=127.0.0.1:18794 ONTO_AUTH_REQUIRED=1 ONTO_SESSION_TTL=3600 ONTO_SESSION_SLIDING=1 ONTO_EXPOSE_RESET_CODE=1 ONTO_MAX_FAILED_ATTEMPTS=4 ONTO_CAPTCHA_THRESHOLD=2 ONTO_LOCK_SECONDS=600 ONTO_OIDC_ISSUER=https://idp.lab.test ONTO_OIDC_AUDIENCE=onto-lab ONTO_OIDC_HS256_SECRET=lab-oidc-secret ONTO_OIDC_AUTO_PROVISION=1`，库在 `/tmp/onto_p4_verify/`。126 步原始请求与响应在 `evidence/onto-auth-p4-flow.json`，停进程后同一组库重启核对在 `evidence/onto-auth-p4-restart.json`。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 1-2 | 库空无令牌建管理员 `admin@lab.test`；管理员用 `remember_me=true` 登录 | 201 首个用户自动 `is_admin=true` / 200 返回 `token`、`refresh_token`、`session`、`user` + `Set-Cookie` |
| 3-4 | 管理员建 `bob`；建 `evan` 并置 `must_change_password=true` | 201 ×2（`is_admin=false`） |
| 5-6 | `bob` 登录；`bob` 读用户列表 | 200 / 403 `ADMIN_REQUIRED` |
| 7-10 | 建根组织 `org-hq`（`role_quota=2, member_quota=2`）、子组织 `org-sub`（`parent_id=org-hq`）；建组织指向不存在父组织；PATCH `org-hq` 父组织改成其后代 `org-sub` | 201 / 201 / 400 `ORG_PARENT_INVALID` / 400 `ORG_HIERARCHY_CYCLE` |
| 11-16 | `org-hq` 建角色 `hq-reader` 与第二个角色；建第三个角色；成员追加单角色 `alice`、`bob`；追加 `dave` 成为第三个成员 | 201 / 201 / 409 `ORG_QUOTA_EXCEEDED` / 200 ×2 / 409 `ORG_QUOTA_EXCEEDED` |
| 17 | `org-sub` 内判定成员权限（成员只绑在父组织 `org-hq`） | 200 `allowed=true`（沿 `parent_id` 继承父组织成员角色） |
| 18-22 | `org-sub` 建角色：条件角色 `ctx-role`、拒绝角色 `deny-role`、`operator`（含动作权限点）、`finance-role`、`plain` | 201 ×5 |
| 23-25 | `org-sub` 成员追加单角色后再移除；移除未绑定角色 | 200 / 200（`roles` 相应增减）/ 404 `ROLE_NOT_ASSIGNED` |
| 26-28 | 重新给 `carol` 绑定 `plain`；绑定 `dave`、`erin` | 200 ×3 |
| 29-31 | 条件权限判定：上下文满足条件 → 允许；缺失部门 → 拒绝；命中 `deny-role` 同时也有允许角色 → 拒绝 | 200 `allowed=true` / 200 `allowed=false` / 200 `allowed=false` 且 `denied_by` 非空（deny 优先于 allow） |
| 32-39 | 停用 `bob`；`bob` 用旧令牌 `/me`；`bob` 登录；启用 `bob`；PATCH 改 `bob` 名称；PATCH 强制其改密再取消；再次 PATCH 取消；`bob` 登录 | 200 / 403 `ACCOUNT_DISABLED` / 403 `ACCOUNT_DISABLED` / 200 / 200 / 200 / 200 / 200（停用撤销会话、启用后可登录） |
| 40-44 | 建临时用户 `temp`；删除 `temp`；读已删用户；删除当前登录管理员；停用最后一个可用管理员 | 201 / 204 / 404 `USER_NOT_FOUND` / 400 `CANNOT_DELETE_SELF` / 409 `LAST_ADMIN` |
| 45-51 | `evan` 登录（带强制改密标记）；未改密写记录；未改密读用户列表；自助改密错当前口令；自助改密成功；`/me`；用新口令再次登录 | 200 / 403 `PASSWORD_CHANGE_REQUIRED` / 403 `PASSWORD_CHANGE_REQUIRED` / 400 `INVALID_CURRENT_PASSWORD` / 204 / 200 且 `must_change_password=false` / 200 |
| 52-59 | 建 `forgetful`；未知邮箱忘记密码；生成验证码；错误验证码重置；正确验证码重置；旧口令登录；新口令登录；复用已用验证码 | 201 / 200（`sent=true` 无 `code`，不泄露）/ 200（回显 `code`）/ 400 `INVALID_RESET_CODE` / 204 / 401 `INVALID_CREDENTIALS` / 200 / 400 `INVALID_RESET_CODE` |
| 60-70 | 建 `locky`；错密两次；第三次缺验证码；取算术验证码；错验证码；两次带正确结构验证码的错密；第 4 次失败后锁定；锁定中用正确口令登录 | 201 / 401 ×2 / 400 `CAPTCHA_REQUIRED` / 200 `CaptchaChallenge` / 400 `CAPTCHA_INVALID` / 401 ×2 / 429 `ACCOUNT_LOCKED` / 429 `ACCOUNT_LOCKED` |
| 71-82 | 管理员登录；刷新令牌换新令牌；旧刷新令牌复用；刷新前访问令牌 `/me`；刷新后新访问令牌 `/me`；重新登录；登出其它设备；被登出会话 `/me`；当前会话 `/me`；再登录一个会话；管理员批量撤销自己全部会话；批量撤销后 `/me` | 200 / 200（新 `token` + 新 `refresh_token`）/ 401 `INVALID_REFRESH_TOKEN` / 401 `INVALID_SESSION` / 200 / 200 / 200 `revoked=1` / 401 `SESSION_REVOKED` / 200 / 200 / 200 `revoked=2` / 401 `SESSION_REVOKED` |
| 83-95 | 重新登录；审计链校验；审计查询含 `auth.check`；读本体列表；`q=data.read` 模糊搜索；`limit=2&offset=1` 分页；CSV 导出；JSON 导出；非法格式导出；归档全部当前审计；归档后再校验链；归档后导出；审计列表查 `auth.audit.archive` | 200 / 200 `valid=true, checked` / 200 含 `auth.check` / 200（触发 `data.read` 审计）/ 200 全部为 `data.read` / 200 `count=2` 且 `total>=2` / 200 带 CSV 头与附件头 / 200 JSON 数组 / 400 `INVALID_FORMAT` / 200 `archived=54` / 200 `valid=true` / 200 同时含归档与新审计 / 200 含归档动作 |
| 96-111 | 保存含动作权限点与 `approver_roles` 的本体；建订单记录、建 `alice`/`carol` 并绑定角色、`bob` 绑定 `finance-role`、三人登录；`alice`（有权限点）执行动作；`carol`（缺权限点）执行动作；`carol` 发起走角色审批的动作；非角色成员 `alice` 审批；`finance-role` 成员 `bob` 审批；读审批写回后的记录 | 200 / 201 / 201 ×2 / 200 ×3 / 200 ×3 / 201 / 403 `PERMISSION_DENIED` / 202 待审批 / 403 `NOT_AN_APPROVER` / 200 写回 / 200 记录日期 2027-03-01 |
| 112-116 | 外部身份首次 SSO 登录；同 `sub` 再次 SSO 登录；错签名 ID Token；过期 ID Token；审计查 SSO 记录 | 200 自动建号（`usr_...`）/ 200 复用同一 `user_id` / 401 `INVALID_SSO_TOKEN` / 401 `SSO_TOKEN_EXPIRED` / 200 含 `auth.sso.login` |
| 117-120 | Cookie 会话改密不带 `X-Requested-With`；带 `X-Requested-With: onto-api` 再改密；登录 `evan`；Bearer 改密不带该头 | 403 `CSRF_REQUIRED` / 204 / 200 / 204 |
| 121-126 | 组织列表 `q=HQ` 分页；用户列表 `q=alice`；收尾读用户列表、组织列表、当前审计列表、导出全部审计（含归档） | 200 均带 `count/total/offset`；组织 `total=2`、用户 `total=1`；归档 + 当前合计 80 条 |

持久化：停进程用同一 `ONTO_DB`/`ONTO_LEDGER`/`ONTO_AUTH_DB` 重启核对（`evidence/onto-auth-p4-restart.json`）：用户 8、组织 2、`org-sub` 角色 5（条件角色 `conditions`、拒绝角色 `deny` 均已落库）、父组织 `parent_id` 与配额保留、条件/deny/父组织继承判定结果一致、记录日期 `2027-03-01`、审批单 `approved by bob` 且含 `approver_roles`、刷新令牌旋转后可继续刷新且旧令牌 401、OIDC 同 `sub` 复用同一账号、审计链 `checked=80 valid=true`、全量导出 80 条含 `auth.sso.login`/`auth.password.reset`/`auth.user.delete`/`auth.audit.archive`/`auth.session.revoke_all`/`auth.member.remove_role`/`auth.check`/`data.read`、`audit?q=denied` 可查；脚本输出 `restart ok: users 8 orgs 2 roles_sub 5 record 2027-03-01 approval approved audit_checked 80 export 80`。

回归实测（2026-12-18 重跑）：

- 一期 55 步默认模式（端口 18790，`/tmp/onto_auth_verify.py`）→ `auth ok: steps 55`；重启核对 `restart ok: orgs 1 roles 2 members 1 alice shift:read True matched 2`（`evidence/onto-auth-p1-regression.json`、`onto-auth-restart.json`）
- 二期 45 步强制鉴权兼容（端口 18791，`ONTO_AUTH_REQUIRED=1`，`/tmp/onto_auth_p2_compat.py`）→ `auth-p2 ok: steps 45`；重启核对 `restart ok: users 2 audit 15 members 1 r2 2027-02-06`（重启脚本在三期后把管理读接口改为管理员令牌、并断言 `bob` 读用户列表 403 `ADMIN_REQUIRED`，`evidence/onto-auth-p2-compat.json`、`onto-auth-p2-compat-restart.json`）
- 三期 64 步强制鉴权（端口 18793，`/tmp/onto_auth_p3_verify.py`）→ `auth-p3 ok: steps 64`；重启核对 `restart ok: users 2 orgs 1 roles 2 sessions 5 revoked 4 audit 32 inherits 0/1`（`evidence/onto-auth-p3-flow.json`、`onto-auth-p3-restart.json`）

自动化测试（四期后）：`cargo test --workspace` 共 145 个 —— `onto-core` 19、`onto-store` 11、`onto-exec` 27（阶段三 7 + 执行 11 + 表达式 9）、`onto-auth` 50（`password.rs` 单元 7 + `tests/auth.rs` 19 + `tests/session.rs` 11 + `tests/governance.rs` 6 + 新增 `tests/enterprise.rs` 7 覆盖条件/deny/跨组织继承、组织层级配额与成员单角色、口令生命周期与末位管理员、验证码与锁定、刷新/滑动/批量撤销、审计链篡改检测与归档导出搜索、动态角色解析与 SSO 身份绑定）、`onto-api` 37（`api` 6 + `actions` 7 + `auth` 6 + `auth_login` 7 + `auth_governance` 5 + 新增 `auth_enterprise.rs` 6 覆盖 HTTP 层四期全链路）、文档 1；`cargo fmt --all --check` 干净、`cargo clippy --workspace --all-targets --offline -- -D warnings` 无警告。

## 这一版没做的事

- 真实 OIDC/企业 IdP 对接：只做本地 HS256 ID Token 校验，没有 RS256/JWKS、发现文档与授权码/设备码流程，也不管理 IdP 侧会话或组/角色映射；生产接真实 IdP 需替换签名校验与密钥轮换
- 条件权限与 deny 只在 `AuthStore::check` / HTTP 判定 / 动作权限点入口求值，`onto-store` 查询层未下推过滤（列表返回前不做字段级裁剪）；`fields` 条件语义是「请求列出的字段全部被允许」的粗粒度，不区分读/写；资源与部门上下文由调用方传入，未与成员组织/部门目录联动；无字段级脱敏与行级查询改写
- 审计哈希链是无密钥 SHA-256（可发现单条篡改/断链，无法防持有库写权限者整体重算），无外部锚定/WORM；归档只有「全部/按时间」搬移，无定时归档、保留期清理、按组织隔离或完整性签名；`data.read` 仅覆盖所列业务读接口
- 登录限流按归一化邮箱计数，无 IP/设备级限流、无图形/滑块验证码、无锁定通知与自动解锁任务（解锁靠时间比较）；算术验证码与联调回显仅适合本地/内网
- 刷新令牌旋转未做复用检测与令牌家族吊销（旧刷新令牌复用仅返回 401，不连带吊销其会话）；滑动会话无绝对最长寿命；`token`/`refresh_token` 仍在登录 JSON 中返回（生产建议只走 HttpOnly Cookie + CSRF）
- 认证库仍只有 SQLite；组织层级是单父链继承，无多父/组织树移动的批量影响分析、无部门/岗位目录；配额只在创建角色与新增成员时检查，下调配额不追溯存量
- `ActionDef.permission` 只做单个权限点判定，不支持记录级/字段级数据范围，批量执行为逐条判定且不保证跨条原子性；`approver_roles` 动态解析只按角色成员（无岗位/汇报线/代理/加签），审批人资格实时解析不固化快照
- React 工作台与前端仍未切到 onto 服务；无用户注册/邀请/邮件发送（忘记密码验证码依赖 `ONTO_EXPOSE_RESET_CODE` 回显联调）；无多租户、无第三方联邦登出
