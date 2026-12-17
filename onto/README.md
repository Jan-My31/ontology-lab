# onto：qOntology 的 Rust 复刻

在 `ontology-lab` 仓库里用 Rust 复刻 qOntology 的平台能力，不搬 Java 代码，按能力模块逐片重写；前端沿用 `../web`（React）。

## 与 qOntology 的能力对照

| qOntology 能力模块 | Rust crate | 状态 |
| --- | --- | --- |
| 本体建模（对象类型、属性、关系、约束、枚举、术语） | `onto-core` | 第一片：模型 + 结构校验 + 实例字段校验 |
| 治理：版本与变更影响 | `onto-core::version` | 第一片：差异、破坏性判定、影响面 |
| 数据集成与知识构建（数据源、映射、抽取、实体对齐、血缘） | `onto-ingest` | 未开始 |
| 对象与知识服务（搜索、详情、对象集、关系遍历、图谱、向量） | `onto-store` + `onto-api` | 未开始 |
| 业务逻辑与执行（函数、Action、执行中心、审批） | `onto-exec` | 未开始（order-lab 已有 TypeScript 版执行账本可作参照） |
| 治理与平台管理（组织、角色、权限、审计） | `onto-auth` | 未开始 |
| 本体应用（问答、看板、场景推演） | 前端 + `onto-api` | 未开始 |

## 第一片：`onto-core`

纯数据 + 纯函数，不碰存储与网络。

- `model`：对象类型（含继承、接口契约）、属性（类型、必填、唯一、枚举/引用指向）、关系类型（两端、基数、关系属性）、约束（必填/唯一/区间/脚本/状态机）、枚举、术语
- `validate::validate`：模型自洽性——id 与名称重复、属性重复、枚举/引用/父类型/接口/关系两端指向不存在、继承成环、约束指向不存在的属性、术语指向不存在的元素；约束缺提示文案、术语缺定义只给警告
- `validate::validate_record`：单条实例记录的必填、类型、枚举取值校验，未定义字段给警告；唯一性跨记录留给存储层
- `version::diff`：两份本体的差异（新增/删除/修改）、破坏性判定（删属性、加必填、改类型、删枚举值、删关系、改关系形状、约束表达式变更都算破坏）、影响面（继承、引用属性、枚举属性、关系两端指向被破坏元素的对象类型）

```bash
cd onto
cargo test          # 14 个单测 + 1 个文档测试
cargo clippy --all-targets
cargo fmt
```

## 与 rust-anything 的分工

- `rust-anything`（`../rust/build-ngl-rs`）负责把已有 TypeScript/Java 热点函数**原样移植**并用录制用例过 `gate`
- 本目录是**从零写**的 Rust 代码，走 `cargo test` / `clippy` / `fmt`；两者不冲突
