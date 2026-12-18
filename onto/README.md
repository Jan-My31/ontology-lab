# onto：自研本体平台核心（Rust）

在 `ontology-lab` 仓库里用 Rust 从零实现本体平台核心，按能力模块逐片推进；前端沿用 `../web`（React）。

## 能力模块对照

| 能力模块 | Rust crate | 状态 |
| --- | --- | --- |
| 本体建模（对象类型、属性、关系、约束、枚举、术语） | `onto-core` | 已实现：模型 + 结构校验 + 实例字段校验（14 单测 + 1 文档测试） |
| 治理：版本与变更影响 | `onto-core::version` | 已实现：差异、破坏性判定、影响面 |
| 对象与知识服务（实例、关系、as-of 遍历、血缘、REST） | `onto-store` + `onto-api` | 已实现：Backend trait + SQLite 实测 11 例，PostgreSQL / MySQL / NebulaGraph 编译通过；REST 11 接口测试 + 真实请求实测 |
| 数据集成与知识构建（数据源、映射、抽取、实体对齐、血缘） | `onto-ingest` | 未开始（关系与来源写入已由 `onto-store` 提供） |
| 业务逻辑与执行（函数库、动作表达式、幂等执行账本、审批、补偿、批量执行、多级会签、动作权限点、按角色动态审批） | `onto-exec` + `onto-api` | 阶段一/二/三/四期已实现：函数库、动作定义/条件与赋值表达式、幂等回执、审批锁与批准写回、多级会签与超时升级、原路补偿、批量执行、`ActionDef.permission` 权限点与 `approver_roles` 动态审批人；core 19 + exec 27 单测、26 HTTP 测试、35+31+29 步执行实测 + auth 四期 126 步联动实测；执行中心页面/外部调用/补偿重试队列/定时升级扫描未做 |
| 治理与平台管理（组织、角色、权限、角色继承、条件权限/deny、用户、平台管理员、登录会话、口令策略、审计、OIDC/SSO） | `onto-auth` + `onto-api` | 一期~四期已实现：组织层级与配额、角色/成员/权限模式判定、角色继承（跨组织、防环与删除清理）、条件权限与拒绝规则、用户与 PBKDF2 口令、平台管理员（`is_admin`，首用户自动管理员、末位可用管理员保护）、口令策略/过期/强制改密/忘记密码验证码、用户停用/启用/删除、登录会话与刷新令牌（旋转、滑动过期、记住我、批量撤销、锁定与验证码）、审计哈希链/归档/导出/分页模糊搜索、`ONTO_AUTH_REQUIRED` 强制鉴权、动作权限点与动态审批角色、OIDC/SSO（HS256）与 CSRF 防护 + `/api/auth/*`；auth 50 + api 37 测试 + 55+45+64+126 步实测与重启核对；真实 OIDC（RS256/JWKS）、按权限点过滤数据行/字段未做 |
| 本体应用（问答、看板、场景推演） | 前端 + `onto-api` | 未开始（`onto-api` 已就绪，React 工作台尚未切换） |

```
onto/
  Cargo.toml           工作区：onto-core / onto-store / onto-exec / onto-auth / onto-api
  crates/
    onto-core/         模型、结构校验、版本差异与影响面（含 ActionDef、FunctionDef）
    onto-store/        Backend trait + SQL 方言（SQLite/PostgreSQL/MySQL）+ NebulaGraph
    onto-exec/         动作表达式、函数库、幂等执行账本、审批（多级会签与超时升级）、补偿、批量执行
    onto-auth/         组织、角色（含继承）、成员、权限模式判定、用户、平台管理员、登录会话与口令管理、审计（独立 SQLite）
    onto-api/          axum REST（本体/实例/关系/动作/回执/审批/认证）+ 可执行入口
```

## 第一片：`onto-core`

纯数据 + 纯函数，不碰存储与网络。

- `model`：对象类型（含继承、接口契约）、属性（类型、必填、唯一、枚举/引用指向）、关系类型（两端、基数、关系属性）、约束（必填/唯一/区间/脚本/状态机）、枚举、术语
- `validate::validate`：模型自洽性——id 与名称重复、属性重复、枚举/引用/父类型/接口/关系两端指向不存在、继承成环、约束指向不存在的属性、术语指向不存在的元素；约束缺提示文案、术语缺定义只给警告
- `validate::validate_record`：单条实例记录的必填、类型、枚举取值校验，未定义字段给警告；唯一性跨记录留给存储层
- `version::diff`：两份本体的差异（新增/删除/修改）、破坏性判定（删属性、加必填、改类型、删枚举值、删关系、改关系形状、约束表达式变更都算破坏）、影响面（继承、引用属性、枚举属性、关系两端指向被破坏元素的对象类型）

## 第二片：`onto-store`

`Backend` trait 一份语义，两种存储形态：

- **关系型**（`sql::SqlStore<D>`）：一份 SQL 逻辑 + 三种方言，方言只管占位符、upsert 尾巴、JSON 取值表达式
  - `Sqlite`（默认 feature）：实测 11 例——保存/读取本体、非法本体不落库、字段校验拦截、唯一属性跨记录、局部更新保留自身唯一性、关系两端类型校验、as-of 时间窗遍历、删记录连带删关系、来源血缘按属性落库、时间换算
  - `Postgres` / `MySql`：驱动编译通过，未连真实实例
- **图库**（`nebula::NebulaStore`，feature `nebula`）：顶点与边，编译通过，未连真实实例

写入路径统一在 `onto-core` 校验之后才落库：记录必填/类型/枚举不合规返回 `Issues`，唯一冲突返回 `Conflict{unique_violation}`，关系两端类型不匹配返回 `Conflict{relation_source_mismatch}` / `relation_target_mismatch`。来源血缘 `Provenance` 按属性存储，`captured_at` 由存储层打点。

## 第三片：`onto-api`

把 `Backend` 暴露成 REST：本体（读取/保存/版本差异）、实例（增删改查）、关系（添加/按 as-of 遍历）、来源血缘。校验、唯一性、类型检查都不在 HTTP 层复制，只做参数解包与错误码映射。

```bash
cd onto
cargo test --workspace                                   # core 19 + 文档 1、store 11、exec 27（7 阶段三 + 11 执行 + 9 表达式）、auth 50、api 37（6 基础 + 7 动作 + 6 auth + 7 auth_login + 5 auth_governance + 6 auth_enterprise）
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo run -p onto-api                                    # 默认 127.0.0.1:8787，ONTO_DB=onto.db，ONTO_LEDGER=onto-exec.db，ONTO_AUTH_DB=onto-auth.db
```

接口清单、错误码表与 26 步真实请求记录见 [`../docs/onto-api.md`](../docs/onto-api.md)，原始请求响应在 `../../evidence/onto-api-flow.json`。

## 第四片：`onto-exec`

把 `onto-core::ActionDef` 执行成受控写入，账本独立一库（`ONTO_LEDGER`）：

- `expr`：条件/赋值/审批触发共用的小表达式语言（成员访问、比较、逻辑短路、算术、`today()`、`daysBetween`、`len`、`coalesce`），带位置的语法错误与稳定求值错误
- 执行：参数校验 → AI 治理（未暴露 403 / 需确认 428 不落笔）→ 幂等键（同键同参重放原回执、同键换参 409、已补偿 409、失败可重试且 attempts 累加）→ 前置条件 → 赋值 → 审批策略或直接写
- 失败留痕：赋值失败与存储校验/冲突失败都先落 `failed` 回执，再原样返回错误
- 审批：命中策略生成待审批单并锁记录（`PATCH`/`DELETE`/其他动作都 409 `RECORD_LOCKED`），批准由审批人代写并补回执，驳回释放锁
- 多级会签与超时升级：`approval.stages` 按顺序逐级会签（当前级有效审批人才能表决，中间级 202 `pending:true` 无回执不写记录，最后一级 200 写回并生成回执，任一级可驳回，同一人不可重复表决）；每级可配 `timeout_seconds` + `escalate_to`，到期后在 `GET approvals`/`approve`/`reject` 入口惰性升级（本级表决人并集为 `approvers ∪ escalate_to`）；旧账本表自动补列迁移
- 补偿：按请求编号恢复改前值；当前值与回执写入值不一致 409 `COMPENSATION_CONFLICT`；重复补偿幂等；已补偿键不可重放
- 函数库：本体 `functions` 里定义可复用表达式函数（参数 + 函数体），动作条件/赋值/审批触发按 `name(args...)` 调用；函数体只读自己的参数与 `today`；保存时静态校验作用域、未定义函数、实参个数与调用环（`recursive_function`），版本差异把函数变更波及到调用它的动作所在对象类型
- 批量执行：`POST /api/ontologies/{id}/actions/{aid}/execute-batch`（`Executor::execute_batch`），同一动作处理多条记录（最多 100 条、批内请求编号不可重复）；信封校验整批拒绝，通过后逐条独立执行（各自幂等/审批/回执），部分失败在 `results` 里逐条可观测，不保证跨条原子性

```bash
cd onto
cargo test --workspace        # core 19、store 11、exec 27、auth 50、api 37、文档 1（共 145）
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
```

接口清单、错误码与 35 步（阶段一）+ 31 步（阶段二）+ 29 步（阶段三）实测见 [`../docs/onto-exec.md`](../docs/onto-exec.md)，证据在 `../../evidence/onto-exec-flow.json`、`onto-exec-restart.json`、`onto-exec-stage2-flow.json`、`onto-exec-stage2-restart.json` 与 `onto-exec-p3-flow.json`、`onto-exec-p3-restart.json`。

## 第五片：`onto-auth`（一期 + 二期 + 三期 + 四期）

组织、角色、成员、权限判定（含条件权限/deny/跨组织继承/组织层级），以及用户、平台管理员、口令策略、登录会话与刷新令牌、审计哈希链、OIDC/SSO，独立 SQLite（`ONTO_AUTH_DB`，默认 `onto-auth.db`），与对象存储、执行账本分库：

- 组织：隔离角色与成员；`POST/GET/PATCH/DELETE /api/auth/organizations[/{oid}]`，删除级联清角色与成员
- 角色：权限模式列表，格式 `domain:action[:resource]`（2~3 段，段可为 `*` 或小写字母/数字/`_`/`-`）；同组织内名称唯一，权限去重保序；删角色同步从成员绑定里移除
- 成员：`PUT /api/auth/organizations/{oid}/members/{actor}` 覆盖绑定角色 id 列表（必须属于该组织）；`GET` 读单个/列表、`DELETE` 移除
- 判定：`POST /api/auth/check` 按成员角色权限并集做模式匹配，返回 `allowed`、命中的 `organization_id` 与 `matched_roles`；模式段数不得多于目标，多出的尾部段仅当模式以 `*` 结尾才覆盖（`shift:*` 覆盖 `shift:read:assembly`，`*:read` 不覆盖三段权限）；指定组织未命中仍回该组织，未指定取第一个命中组织
- 用户与口令（二期）：`POST/GET /api/auth/users`，`id=usr_...`，邮箱归一唯一、`actor` 唯一；口令 8~128 字符，只存 PBKDF2-HMAC-SHA256（16 字节盐、10_000 次迭代）编码，响应不回传哈希
- 会话（二期）：`POST /api/auth/login` 签发 64 位 hex 令牌并下发 `Set-Cookie: onto_session=...; Path=/; HttpOnly; SameSite=Lax; Max-Age=<ttl>`（默认 12h），库中只存令牌 SHA-256；`GET /api/auth/me` 接受 `Authorization: Bearer` 或 Cookie；`POST /api/auth/logout` 置 `revoked_at` 并清 Cookie（幂等）；过期/已撤销/不存在分别 401 `SESSION_EXPIRED`/`SESSION_REVOKED`/`INVALID_SESSION`
- 审计（二期）：`GET /api/auth/audit?limit=&action=`，记录登录/登出与认证管理写操作（`auth.user.create`、`auth.org.*`、`auth.role.*`、`auth.member.*`），`actor` 取有效会话，无会话记 `anonymous`
- 角色继承（三期）：`Role.inherits` 指向同组织父角色（去重保序、须在本组织且合并后不得成环，否则 400 `ROLE_NOT_IN_ORG` / `ROLE_INHERITANCE_CYCLE`）；`check` 从成员绑定角色出发 BFS 展开继承闭包，`matched_roles` 只回报自身模式直接命中的来源角色；删角色同时清理成员绑定与其它角色 `inherits` 中的引用
- 平台管理员（三期）：`User.is_admin`，首个创建的用户自动成为管理员；`PATCH /api/auth/users/{uid}` 改 `name`/`is_admin`，`GET /api/auth/users/{uid}` 读单个；把最后一个管理员降级 → 409 `LAST_ADMIN`
- 口令与会话管理（三期）：`POST /api/auth/users/{uid}/password` 管理员重置口令并撤销该用户全部会话；`POST /api/auth/me/password` 自助改密（400 `INVALID_CURRENT_PASSWORD`）保留当前会话、撤销其它；`GET /api/auth/sessions?user_id=` 列表（含已撤销，非管理员查他人 403 `ADMIN_REQUIRED`）；`DELETE /api/auth/sessions/{sid}` 本人或管理员撤销（幂等，未知 404 `SESSION_NOT_FOUND`）
- 旧库迁移（三期）：打开旧库时 `PRAGMA table_info` 检测并补 `roles.inherits`、`users.is_admin`；补 `is_admin` 且库中已有用户时把最早创建的用户提升为管理员
- 强制鉴权（二期，三期收敛）：`ONTO_AUTH_REQUIRED=1`（`true`/`yes` 同义）时业务写接口与认证管理接口必须带有效会话；三期起认证管理接口（组织/角色/成员/用户管理、审计）仅平台管理员可用，非管理员 403 `ADMIN_REQUIRED`（库空时引导建首个管理员例外），`/me`、`/me/password`、`/logout`、`/sessions*` 仅需任意有效会话，`login`、`check`、业务 GET 保持开放；执行与审批的 `actor`/`approver` 留空取会话身份，显式填写但与登录身份不一致 → 403 `ACTOR_MISMATCH`；默认关闭时行为与一期一致
- 统一错误码（三期新增）：400 `ROLE_INHERITANCE_CYCLE` / `INVALID_CURRENT_PASSWORD`，403 `ADMIN_REQUIRED`，404 `SESSION_NOT_FOUND`，409 `LAST_ADMIN`；二期错误码见下：400 `INVALID_EMAIL` / `INVALID_PASSWORD` / `INVALID_USER_NAME`，401 `AUTH_REQUIRED` / `INVALID_CREDENTIALS` / `INVALID_SESSION` / `SESSION_EXPIRED` / `SESSION_REVOKED`，403 `ACTOR_MISMATCH`，404 `USER_NOT_FOUND`，409 `EMAIL_EXISTS` / `ACTOR_TAKEN`，500 `AUTH_RNG_ERROR`
- 条件权限与拒绝规则（四期）：`Role.deny`、`Role.conditions`（`PermissionCondition{permission, object_types, fields, departments, resources}`，`*`/前缀/精确匹配）；`check_with_context(actor, permission, org, AuthContext)`，deny 命中优先于 allow 返回 `denied_by` 且 `matched_roles=[]`；`POST /api/auth/check` 接受上下文顶层字段或 `context` 并写 `auth.check` 审计
- 跨组织继承（四期）：`inherits` 可指向任意组织现有角色（成环仍 400 `ROLE_INHERITANCE_CYCLE`，未知 id 400 `ROLE_NOT_IN_ORG`），删除角色清理全库引用；`actors_with_role` 按角色 id/名反向展开继承闭包收集成员
- 组织层级、配额与成员单角色（四期）：`Organization{parent_id, role_quota, member_quota}`，父组织不存在 400 `ORG_PARENT_INVALID`、成环 400 `ORG_HIERARCHY_CYCLE`；`check` 沿父链合并成员角色；角色/成员超配额 409 `ORG_QUOTA_EXCEEDED`；`POST/DELETE .../members/{actor}/roles/{rid}` 追加/移除单角色（未绑定 404 `ROLE_NOT_ASSIGNED`）
- 口令策略与账号生命周期（四期）：`PasswordPolicy{min_length 8, max_length 128, min_classes 2, max_age_days 90}`（按小写/大写/数字/符号计类），到期登录置 `must_change_password`；`User{disabled, must_change_password, password_changed_at, password_expires_at}`；停用/启用 `POST .../users/{uid}/disable|enable`（停用撤销全部会话与刷新令牌）、删除 `DELETE .../users/{uid}`（禁删自己 400 `CANNOT_DELETE_SELF`、最后可用管理员 409 `LAST_ADMIN`）；`ensure_password_current` 对未改密用户访问业务写/管理接口返回 403 `PASSWORD_CHANGE_REQUIRED`
- 忘记密码、验证码与锁定（四期）：`POST /api/auth/password/forgot`（始终 200，未知邮箱不泄露，6 位码 15 分钟 5 次尝试）、`POST /api/auth/password/reset`（失败 400 `INVALID_RESET_CODE`，成功撤销全部会话/刷新令牌）；`POST /api/auth/captcha` 算术验证码（一次性，默认 300s）；登录按失败次数先要求验证码（400 `CAPTCHA_REQUIRED`/`CAPTCHA_INVALID`），达到 `max_failed_attempts` 锁定 429 `ACCOUNT_LOCKED`
- 刷新令牌与批量登出（四期）：`LoginResult.refresh_token`（记住我 30 天，否则 `max(ttl*7, 86400)`，只存摘要）；`POST /api/auth/refresh` 校验并旋转刷新令牌/访问令牌（旧刷新 401 `INVALID_REFRESH_TOKEN`、过期 401 `REFRESH_TOKEN_EXPIRED`、停用 403 `ACCOUNT_DISABLED`）；`ONTO_SESSION_SLIDING=1` 解析成功顺延 `expires_at`；`POST /api/auth/logout/others` 与 `POST /api/auth/users/{uid}/sessions/revoke-all` 返回 `{"revoked": n}`
- 审计增强（四期）：`AuditEntry{prev_hash, hash}` 哈希链 `SHA-256(prev|id|at|actor|action|resource|outcome|detail)`；`GET /api/auth/audit/verify` 校验归档表+当前表返回 `{valid, checked, broken_at?}`；`POST /api/auth/audit/archive` 搬移归档；`GET /api/auth/audit?limit=&offset=&action=&q=` 分页与模糊搜索；`GET /api/auth/audit/export?format=json|csv` 附件导出全部审计；业务读接口写 `data.read`，`check` 写 `auth.check`
- 动作权限点与动态审批角色（四期）：`ActionDef.permission` 可选权限点，`execute`/`execute-batch` 按 `AuthContext{object_type, department, resource(默认 record_id), fields(默认 params 键)}` 判定，无权 403 `PERMISSION_DENIED`；`ApprovalStage/ApprovalPolicy.approver_roles` 与 `approvers` 并集作为有效审批人，`approve`/`reject` 通过 `actors_with_role` 动态解析（`Executor::get_approval`、`approve_with_extra`/`reject_with_extra`，非名单 403 `NOT_AN_APPROVER`）
- OIDC/SSO 与 CSRF（四期）：`OidcConfig` 读 `ONTO_OIDC_*`，`POST /api/auth/sso/login` 校验 HS256 ID Token（`iss`/`aud`/`exp`，400 `OIDC_NOT_CONFIGURED`、401 `INVALID_SSO_TOKEN`/`SSO_TOKEN_EXPIRED`），按 `provider+sub` 绑定 `user_identities`/按邮箱匹配/`auto_provision` 自动建号（403 `SSO_USER_NOT_FOUND`）；`csrf_guard` 对 Cookie 会话的非安全方法要求 `X-Requested-With: onto-api`（否则 403 `CSRF_REQUIRED`），Bearer 与登录/登出/刷新/验证码/忘记密码/重置/SSO 豁免
- 四期环境变量：`ONTO_SESSION_SLIDING`、`ONTO_PASSWORD_MIN_LENGTH/MAX_LENGTH/MIN_CLASSES/MAX_AGE_DAYS`、`ONTO_MAX_FAILED_ATTEMPTS`、`ONTO_LOCK_SECONDS`、`ONTO_CAPTCHA_THRESHOLD`、`ONTO_CAPTCHA_TTL`、`ONTO_OIDC_ISSUER/AUDIENCE/HS256_SECRET/AUTO_PROVISION`、`ONTO_EXPOSE_RESET_CODE`（均缺省回退默认值）
- 仍未做：真实 OIDC（RS256/JWKS/授权码流程与组映射）、查询层行/字段级过滤、无密钥哈希链的外部锚定与定时归档、IP 级限流与刷新令牌复用检测、多租户、前端工作台切换

```bash
cd onto
cargo test --workspace        # auth 50：单元 7 + auth 19 + session 11 + governance 6 + enterprise 7；api 37（6 基础 + 7 动作 + 6 auth + 7 auth_login + 5 auth_governance + 6 auth_enterprise）
ONTO_AUTH_REQUIRED=1 ONTO_SESSION_TTL=43200 ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
```

接口清单、权限模型、错误码、55 步一期实测、45 步二期实测、64 步三期实测、126 步四期实测与重启核对见 [`../docs/onto-auth.md`](../docs/onto-auth.md)，证据在 `../../evidence/onto-auth-flow.json`、`onto-auth-restart.json`、`onto-auth-p2-flow.json`、`onto-auth-p2-restart.json`、`onto-auth-p1-regression.json`、`onto-auth-p2-compat.json`、`onto-auth-p2-compat-restart.json`、`onto-auth-p3-flow.json`、`onto-auth-p3-restart.json`、`onto-auth-p4-flow.json`、`onto-auth-p4-restart.json`。

## 与 rust-anything 的分工

- `rust-anything`（`../rust/build-ngl-rs`）负责把已有 TypeScript/Java 热点函数**原样移植**并用录制用例过 `gate`
- 本目录是**从零写**的 Rust 代码，走 `cargo test` / `clippy` / `fmt`；两者不冲突
