# onto：自研本体平台核心（Rust）

在 `ontology-lab` 仓库里用 Rust 从零实现本体平台核心，按能力模块逐片推进；前端沿用 `../web`（React）。

## 能力模块对照

| 能力模块 | Rust crate | 状态 |
| --- | --- | --- |
| 本体建模（对象类型、属性、关系、约束、枚举、术语） | `onto-core` | 已实现：模型 + 结构校验 + 实例字段校验（14 单测 + 1 文档测试） |
| 治理：版本与变更影响 | `onto-core::version` | 已实现：差异、破坏性判定、影响面 |
| 对象与知识服务（实例、关系、as-of 遍历、血缘、REST） | `onto-store` + `onto-api` | 已实现：Backend trait + SQLite 实测 11 例，PostgreSQL / MySQL / NebulaGraph 编译通过；REST 11 接口测试 + 真实请求实测 |
| 数据集成与知识构建（数据源、映射、抽取、实体对齐、血缘） | `onto-ingest` | 未开始（关系与来源写入已由 `onto-store` 提供） |
| 业务逻辑与执行（函数库、动作表达式、幂等执行账本、审批、补偿、批量执行） | `onto-exec` + `onto-api` | 阶段一/二已实现：函数库、动作定义/条件与赋值表达式、幂等回执、审批锁与批准写回、原路补偿、批量执行；20 单测 + 7 HTTP 测试 + 35+31 步真实请求实测；执行中心页面/外部调用/补偿重试队列未做 |
| 治理与平台管理（组织、角色、权限、审计） | `onto-auth` + `onto-api` | 一期已实现：组织/角色/成员绑定/权限模式判定 + `/api/auth/*`；19 单测 + 6 HTTP 测试 + 55 步真实请求实测；登录会话、执行接口强制鉴权、审计未做 |
| 本体应用（问答、看板、场景推演） | 前端 + `onto-api` | 未开始（`onto-api` 已就绪，React 工作台尚未切换） |

```
onto/
  Cargo.toml           工作区：onto-core / onto-store / onto-exec / onto-auth / onto-api
  crates/
    onto-core/         模型、结构校验、版本差异与影响面（含 ActionDef、FunctionDef）
    onto-store/        Backend trait + SQL 方言（SQLite/PostgreSQL/MySQL）+ NebulaGraph
    onto-exec/         动作表达式、函数库、幂等执行账本、审批与补偿、批量执行
    onto-auth/         组织、角色、成员与权限模式判定（独立 SQLite）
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
cargo test --workspace                                   # core 18 + 文档 1、store 11、exec 20、auth 19、api 19
cargo clippy --workspace --all-targets
cargo run -p onto-api                                    # 默认 127.0.0.1:8787，ONTO_DB=onto.db，ONTO_LEDGER=onto-exec.db，ONTO_AUTH_DB=onto-auth.db
```

接口清单、错误码表与 26 步真实请求记录见 [`../docs/onto-api.md`](../docs/onto-api.md)，原始请求响应在 `../../evidence/onto-api-flow.json`。

## 第四片：`onto-exec`

把 `onto-core::ActionDef` 执行成受控写入，账本独立一库（`ONTO_LEDGER`）：

- `expr`：条件/赋值/审批触发共用的小表达式语言（成员访问、比较、逻辑短路、算术、`today()`、`daysBetween`、`len`、`coalesce`），带位置的语法错误与稳定求值错误
- 执行：参数校验 → AI 治理（未暴露 403 / 需确认 428 不落笔）→ 幂等键（同键同参重放原回执、同键换参 409、已补偿 409、失败可重试且 attempts 累加）→ 前置条件 → 赋值 → 审批策略或直接写
- 失败留痕：赋值失败与存储校验/冲突失败都先落 `failed` 回执，再原样返回错误
- 审批：命中策略生成待审批单并锁记录（`PATCH`/`DELETE`/其他动作都 409 `RECORD_LOCKED`），批准由审批人代写并补回执，驳回释放锁
- 补偿：按请求编号恢复改前值；当前值与回执写入值不一致 409 `COMPENSATION_CONFLICT`；重复补偿幂等；已补偿键不可重放
- 函数库：本体 `functions` 里定义可复用表达式函数（参数 + 函数体），动作条件/赋值/审批触发按 `name(args...)` 调用；函数体只读自己的参数与 `today`；保存时静态校验作用域、未定义函数、实参个数与调用环（`recursive_function`），版本差异把函数变更波及到调用它的动作所在对象类型
- 批量执行：`POST /api/ontologies/{id}/actions/{aid}/execute-batch`（`Executor::execute_batch`），同一动作处理多条记录（最多 100 条、批内请求编号不可重复）；信封校验整批拒绝，通过后逐条独立执行（各自幂等/审批/回执），部分失败在 `results` 里逐条可观测，不保证跨条原子性

```bash
cd onto
cargo test --workspace        # core 18、store 11、exec 20、auth 19、api 19、文档 1
ONTO_DB=onto.db ONTO_LEDGER=onto-exec.db ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
```

接口清单、错误码与 35 步（阶段一）+ 31 步（阶段二）实测见 [`../docs/onto-exec.md`](../docs/onto-exec.md)，证据在 `../../evidence/onto-exec-flow.json`、`onto-exec-restart.json` 与 `onto-exec-stage2-flow.json`、`onto-exec-stage2-restart.json`。

## 第五片：`onto-auth`（一期）

组织、角色、成员与权限判定，独立 SQLite（`ONTO_AUTH_DB`，默认 `onto-auth.db`），与对象存储、执行账本分库：

- 组织：隔离角色与成员；`POST/GET/PATCH/DELETE /api/auth/organizations[/{oid}]`，删除级联清角色与成员
- 角色：权限模式列表，格式 `domain:action[:resource]`（2~3 段，段可为 `*` 或小写字母/数字/`_`/`-`）；同组织内名称唯一，权限去重保序；删角色同步从成员绑定里移除
- 成员：`PUT /api/auth/organizations/{oid}/members/{actor}` 覆盖绑定角色 id 列表（必须属于该组织）；`GET` 读单个/列表、`DELETE` 移除
- 判定：`POST /api/auth/check` 按成员角色权限并集做模式匹配，返回 `allowed`、命中的 `organization_id` 与 `matched_roles`；模式段数不得多于目标，多出的尾部段仅当模式以 `*` 结尾才覆盖（`shift:*` 覆盖 `shift:read:assembly`，`*:read` 不覆盖三段权限）；指定组织未命中仍回该组织，未指定取第一个命中组织
- 统一错误码：400 `INVALID_ORG_NAME` / `INVALID_ORG_ID` / `INVALID_ROLE_NAME` / `INVALID_PERMISSION` / `INVALID_ACTOR` / `ROLE_NOT_IN_ORG`，404 `ORG_NOT_FOUND` / `ROLE_NOT_FOUND` / `MEMBER_NOT_FOUND`，409 `ORG_EXISTS` / `ROLE_NAME_EXISTS`
- 一期不做登录会话、令牌签发与执行接口强制鉴权（`actor` 仍由请求自报），也没有审计日志与角色继承

```bash
cd onto
cargo test --workspace        # auth 19：核心 19 个单测；api +6 认证 HTTP 测试
ONTO_AUTH_DB=onto-auth.db cargo run -p onto-api
```

接口清单、权限模型、错误码与 55 步实测（含重启核对）见 [`../docs/onto-auth.md`](../docs/onto-auth.md)，证据在 `../../evidence/onto-auth-flow.json` 与 `onto-auth-restart.json`。

## 与 rust-anything 的分工

- `rust-anything`（`../rust/build-ngl-rs`）负责把已有 TypeScript/Java 热点函数**原样移植**并用录制用例过 `gate`
- 本目录是**从零写**的 Rust 代码，走 `cargo test` / `clippy` / `fmt`；两者不冲突
