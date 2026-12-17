# onto：qOntology 的 Rust 复刻

在 `ontology-lab` 仓库里用 Rust 复刻 qOntology 的平台能力，不搬 Java 代码，按能力模块逐片重写；前端沿用 `../web`（React）。

## 与 qOntology 的能力对照

| qOntology 能力模块 | Rust crate | 状态 |
| --- | --- | --- |
| 本体建模（对象类型、属性、关系、约束、枚举、术语） | `onto-core` | 已实现：模型 + 结构校验 + 实例字段校验（14 单测 + 1 文档测试） |
| 治理：版本与变更影响 | `onto-core::version` | 已实现：差异、破坏性判定、影响面 |
| 对象与知识服务（实例、关系、as-of 遍历、血缘、REST） | `onto-store` + `onto-api` | 已实现：Backend trait + SQLite 实测 11 例，PostgreSQL / MySQL / NebulaGraph 编译通过；REST 6 接口测试 + 26 步真实请求实测 |
| 数据集成与知识构建（数据源、映射、抽取、实体对齐、血缘） | `onto-ingest` | 未开始（关系与来源写入已由 `onto-store` 提供） |
| 业务逻辑与执行（函数、Action、执行中心、审批） | `onto-exec` | 未开始（order-lab 已有 TypeScript 版执行账本可作参照） |
| 治理与平台管理（组织、角色、权限、审计） | `onto-auth` | 未开始（`onto-api` 目前无鉴权） |
| 本体应用（问答、看板、场景推演） | 前端 + `onto-api` | 未开始（`onto-api` 已就绪，React 工作台尚未切换） |

```
onto/
  Cargo.toml           工作区：onto-core / onto-store / onto-api
  crates/
    onto-core/         模型、结构校验、版本差异与影响面
    onto-store/        Backend trait + SQL 方言（SQLite/PostgreSQL/MySQL）+ NebulaGraph
    onto-api/          axum REST + 可执行入口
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
cargo test --workspace                                   # core 14 + 文档 1、store 11、api 6
cargo clippy --workspace --all-targets
cargo run -p onto-api                                    # 默认 127.0.0.1:8787，ONTO_DB=onto.db
```

接口清单、错误码表与 26 步真实请求记录见 [`../docs/onto-api.md`](../docs/onto-api.md)，原始请求响应在 `../../evidence/onto-api-flow.json`。

## 与 rust-anything 的分工

- `rust-anything`（`../rust/build-ngl-rs`）负责把已有 TypeScript/Java 热点函数**原样移植**并用录制用例过 `gate`
- 本目录是**从零写**的 Rust 代码，走 `cargo test` / `clippy` / `fmt`；两者不冲突
