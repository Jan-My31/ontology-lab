<p align="center">  
  <img src="docs/assets/banner.svg" alt="Ontology Lab" width="100%">  
</p>

<p align="center">  
  <img src="docs/assets/logo.svg" alt="Logo" width="84">  
</p>

<p align="center">  
 <img src="https://img.shields.io/badge/Rust-1.97+-orange.svg" alt="Rust">  
 <img src="https://img.shields.io/badge/React-19-blue.svg" alt="React">  
 <img src="https://img.shields.io/badge/TypeScript-5-3178c6.svg" alt="TypeScript">  
 <img src="https://img.shields.io/badge/ObjectStack-19-15507a.svg" alt="ObjectStack">  
 <img src="https://img.shields.io/badge/storage-SQLite%20%7C%20PostgreSQL%20%7C%20MySQL%20%7C%20NebulaGraph-1f8fc0.svg" alt="Storage">  
 <img src="https://img.shields.io/badge/status-experimental-amber.svg" alt="Status">  
 <img src="https://img.shields.io/badge/license-MIT-green.svg" alt="License">  
</p>

<p align="center">  
  📖简体中文  
</p>

<p align="center">  
  [平台简介](#平台简介) ·  
  [快速开始](#快速开始) ·  
  [系统配图](#系统配图) ·  
  [功能架构](#功能架构) ·  
  [能力概览](#能力概览) ·  
  [开发与扩展](#开发与扩展) ·  
  [路线图](#路线图)  
</p>

## 平台简介

**围绕业务对象统一语义、关联数据，为应用与 AI 提供可复用的业务能力。**

Ontology Lab 是一套跑在本机的**本体平台实验台**：用一条真实业务域（订单交付）验证「AI 要改业务数据，到底靠什么拦得住」，同时用 Rust 从零实现本体平台核心、用 React 重做业务工作台。

它把业务中的对象、属性、关系和规则，与数据库、API 和文档中的真实数据建立联系，提供从领域建模、对象构建到查询、计算和业务执行的完整链路：

- **`order-lab/`** — 在 ObjectStack 上跑通的一条业务域：十一个对象、四个动作、一条审批流程、一张动作执行账本，证明对象规则、审批门槛、动作账本这条链真的能拦住写入
- **`order-lab/web/`** — React 19 + TypeScript + Vite 7 的交付工作台：订单列表、详情三张动作卡、执行回执、延期审批
- **`order-lab/onto/`** — 用 Rust 从零写的本体平台核心（建模、存储、REST、动作执行），可插拔 SQLite / PostgreSQL / MySQL / NebulaGraph
- **`order-lab/rust/build-ngl-rs/`** — 用 rust-anything 移植的 `buildNgl`（napi-rs）：36/36 录制用例一致，`gate` 通过

> 名字里的 lab 是实验台，不是产品名：这里只有一个业务域，够证明这条链能跑，不够当平台用。

不是 ERP，也不是通用低代码。它只做四件事：查得到、算得出、改得受控、留得下痕。

## 它证明的四条结论

1. 动作上的显示条件（`visible`）只挡界面，直接打接口照样写入
2. 对象上的校验规则（`validations`）才挡得住，Console、动作、REST、MCP 都绕不开
3. 动作上的确认标记（`ai.requiresConfirmation`）会让 Agent 拿到 `428`，并被禁止换工具重试
4. 大跨度延期只能走审批：申请不动承诺日期，批准后由流程写入，审批期间记录被锁；Agent 连申请都发不出去

四条都有真实返回码，不是从文档抄的。实测记录见 [`docs/import-test.md`](docs/import-test.md)、[`docs/approval-test.md`](docs/approval-test.md) 与 [`docs/idempotency-test.md`](docs/idempotency-test.md)。

## 核心特性

- ✅ **动作执行账本** — 改期带唯一请求编号：同编号同日期重放返回首次回执、不再写订单；同编号换日期 409 `IDEMPOTENCY_KEY_REUSED`；失败先落 `failed` 回执再原样报错
- ✅ **副作用补偿** — 按请求编号撤销已成功的改期，订单恢复改前承诺日；订单当前日期必须等于那次改期写入的日期，否则 409 `COMPENSATION_CONFLICT`
- ✅ **本体核心（Rust）** — 对象类型、继承与接口契约、属性、关系、约束、枚举、术语；结构校验、实例字段校验、版本差异与影响面
- ✅ **可插拔存储** — `Backend` trait，关系型共用一份 SQL 逻辑（方言只管占位符、upsert、JSON 取值），图库存顶点与边
- ✅ **React 工作台** — 直接调平台 REST，登录走会话 cookie，三张动作卡把校验与回执结果原样展示
- ✅ **rust-anything 移植** — 录制真实调用 → 写 `port.rs` → `diff` → `gate`，行为一致才算过

## 从一个业务对象开始

在 Ontology Lab 中，**对象类型**定义一类业务事物的含义与结构，**对象实例**对应现实中的具体订单、客户或人员。数据映射与知识抽取将真实记录关联到对象，Action 则让对象具备可调用的业务能力。

以订单交付为例，你可以这样组织自己的业务：

| 围绕订单组织什么  | 如何表达或实现                                             |
| --------- | --------------------------------------------------- |
| **业务定义**  | 定义订单、客户、产品、生产计划与产线，描述订单号、承诺交付日、风险与关联计划。             |
| **真实数据**  | 把 ERP 订单表与 Nebula 任职关系同步进来，保留属性与关系的来源。              |
| **查询与计算** | 查存在未关闭计划的订单，按 as-of 日期查谁在任，用 `days_left` 公式字段算剩余天数。 |
| **业务动作**  | 把改期封装为带幂等键的 Action，超 14 天走审批，在执行账本里追踪参数、状态、结果与回执。   |

这套对象模型和业务能力可以同时供业务页面、外部应用与智能体使用。

## 系统配图

<table><tr><td><img src="docs/assets/screenshots/01-login.png" alt="登录" data-type="Image"><p>登录 · 会话 cookie</p></td><td><img src="docs/assets/screenshots/02-orders.png" alt="订单交付列表" data-type="Image"><p>订单交付 · 状态页签与搜索</p></td></tr><tr><td><img src="docs/assets/screenshots/03-detail.png" alt="订单详情与三张动作卡" data-type="Image"><p>订单详情 · 三张动作卡 + 生产计划 + 本单回执</p></td><td><img src="docs/assets/screenshots/04-change-ok.png" alt="幂等改期成功回执" data-type="Image"><p>幂等改期 · 成功回执与外部回执号</p></td></tr><tr><td><img src="docs/assets/screenshots/05-compensated.png" alt="补偿撤销改期" data-type="Image"><p>补偿撤销 · 订单恢复改前承诺日</p></td><td><img src="docs/assets/screenshots/06-receipts.png" alt="执行回执账本" data-type="Image"><p>执行回执 · 状态页签与补偿原因</p></td></tr><tr><td><img src="docs/assets/screenshots/07-approvals.png" alt="延期审批" data-type="Image"><p>延期审批 · 待审批排前，展示申请时快照</p></td><td><img src="docs/assets/screenshots/03-detail.png" alt="交付工作台" data-type="Image"><p>承诺交付日大字块与剩余天数</p></td></tr></table>

## 功能架构

<p align="center">  
  <img src="docs/assets/architecture.svg" alt="功能架构" width="100%">  
</p>

## 快速开始

### 环境要求

- Node 22、pnpm 10.15 以上（本机 pnpm 9.x 会被 `engines` 拒绝，用 `npx --yes pnpm@10.20.0`）
- Rust 1.97 以上、Cargo
- 可选：PostgreSQL / MySQL / NebulaGraph（不装就用默认 SQLite）

### 本机体验

```bash
# 1. 业务域平台（默认 3000，被占用会自动换端口）
npx --yes pnpm@10.20.0 install
npx --yes pnpm@10.20.0 validate
npx --yes pnpm@10.20.0 dev

# 2. React 交付工作台（5173 开发，/api 代理到 3000）
cd web && npm install && npm run dev

# 3. Rust 本体核心 + REST 服务（8787）
cd ../onto && cargo test --workspace && cargo run -p onto-api

# 4. rust-anything 移植单元（可选）
rust-anything gate rust/build-ngl-rs
```

起来后打开控制台，登录 `admin@objectos.ai` / `admin123`：

```
http://localhost:3002/_console/
```

### 选择数据库

`onto-store` 的后端可切换，调用方只认 `Backend` trait：

| 后端          | 启用方式                  | 连接                                       |
| ----------- | --------------------- | ---------------------------------------- |
| SQLite（默认）  | 默认 feature `sqlite`   | `Sqlite::open("onto.db")` 或 `":memory:"` |
| PostgreSQL  | `--features postgres` | `postgres://user:pass@host:5432/db`      |
| MySQL       | `--features mysql`    | `mysql://user:pass@host:3306/db`         |
| NebulaGraph | `--features nebula`   | nebula-http-gateway 地址 + space 名         |

```bash
cd onto
cargo test --workspace                                                       # onto-core + onto-store + onto-api（SQLite）
cargo check -p onto-store --features postgres,mysql,nebula --all-targets    # 其余后端编译检查
```

> 拉不到 crates.io 时改用国内镜像：  
> `--config 'source.crates-io.replace-with="rsproxy"' --config 'source.rsproxy.registry="sparse+https://rsproxy.cn/index/"'`

## 里面有什么

| 场景    | 对象                                                            | 看点                                           |
| ----- | ------------------------------------------------------------- | -------------------------------------------- |
| 订单交付  | Order / Company / Product / ProductionPlan / ProductionLine   | 五对象四关系、`days_left` 公式字段、改期动作、关闭后锁日期          |
| 组织与任职 | Person / Organization / Appointment                           | 任职带 `valid_from` / `valid_to`，按 as-of 日期查谁在任 |
| 审批    | Order 上的 `requested_date` / `delivery_approval` + 一条流程        | 延期超 14 天必须申请，批准后流程写承诺日期；审批人是岗位不是人            |
| 授权    | `order_lab_delivery_owner` 权限集 + `order_lab_delivery_head` 岗位 | 默认集只读，改承诺要持岗；岗位同时充当审批人                       |
| 执行账本  | Action Receipt（请求编号唯一）                                        | 幂等改期按 `request_key` 重放返回原回执；失败留痕；补偿回滚并校验冲突   |

十一个对象、七十四个字段、四个动作、一条审批流程、三个权限集、一个岗位，手写九百多行。

## 三个可以自己验的动作

1. 在订单列表改掉某条订单的承诺交付日，回来看 `Days to Promise` —— 这个数没有存储字段，是每次重算
2. 点开 SO-2026-001，右侧自动出现它的生产计划 —— 页面没配过，是对象里写了关联
3. 对比 SO-2026-001（在产）和 SO-2026-003（已关闭）—— 前者有「改交付日期」，后者没有；但接口仍然放行
4. 把某张订单的承诺日往后推 30 天，直接被拒；改用「申请延期」，去「系统管理 → 审批请求」点通过，日期才动

## 能力概览

| 能力模块          | 主要功能                                                         | 落地位置                                                                                              | 状态  |
| ------------- | ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- | --- |
| **工作空间与资产管理** | 统一管理项目、本体空间和业务资料；术语、属性、类型、枚举、模型可跨项目引用。                       | `onto-core`（术语、枚举、接口契约）                                                                           | 部分  |
| **本体建模**      | 把业务对象、属性、关系、接口契约和约束写进可验证的本体模型；结构验证发现遗漏，导入导出复用模型。             | `onto-core::model` / `validate`                                                                   | 已实现 |
| **数据集成与知识构建** | 数据源连接、数据集映射、知识抽取、实体对齐、冲突处理、质量校验与来源追踪。                        | `onto-store` 血缘；`integrations/`；`onto-ingest` 未开始                                                 | 部分  |
| **对象与知识服务**   | 对象搜索、详情、关系与图谱探索；通过 REST API、SDK、MCP 提供服务。                    | `onto-store`（实例、关系、as-of）；`onto-api`（axum REST：本体/版本差异、实例、关系、血缘、动作执行/回执/审批）；搜索索引与 MCP 未做          | 部分  |
| **业务逻辑与执行**   | 用函数配置计算、指标、规则和 Action，支持测试、批量执行、审批和自动化，在执行中心追踪参数、状态、结果及外部回执。 | `src/actions` 动作账本与审批（ObjectStack 侧）；`onto-exec`（Rust）：函数库、动作表达式、幂等执行账本、多级会签与超时升级、审批锁与批准写回、原路补偿、批量执行（阶段一/二/三），`ActionDef.permission` 动作权限点与 `approver_roles` 动态审批角色（四期） | 部分  |
| **本体应用**      | 用同一套本体构建业务页面、看板与智能体，把对象列表、详情、表单与授权 Action 组合。                | `web/`（React 交付工作台）                                                                               | 部分  |
| **治理与平台管理**   | 组织、角色、资源权限与敏感数据控制贯穿建模、发布与运行；变更影响可检查、运行可审计。                   | `onto-core::version`（版本与影响面）+ `onto-api` 差异接口；`onto-auth`（Rust）：组织层级与配额、角色/成员/权限模式判定、角色继承与跨组织继承、条件权限与拒绝规则、用户与口令策略、平台管理员与末位保护、登录会话/刷新令牌/锁定验证码、审计哈希链/归档/导出、动作权限点与动态审批角色、OIDC/SSO、CSRF、`ONTO_AUTH_REQUIRED` 强制鉴权 + `/api/auth/*`（一期+二期+三期+四期，55+45+64+126 步实测、重启核对与兼容回归）；真实 OIDC（RS256/JWKS）、查询层行/字段级过滤、IP 限流未做 | 部分  |

## 定义业务语义

从业务问题出发，明确「有哪些对象、它们如何关联、需要满足哪些规则」，把这些定义沉淀成可复用的模型。

- **建立领域模型** — 定义对象类型、继承关系、属性、对象关系与约束；用接口契约约定多个对象类型共有的属性和语义
- **统一业务含义** — 维护术语、别名、数据类型、枚举与参考数据，关联对应的本体元素
- **结构验证** — id 与名称重复、属性重复、枚举/引用/父类型/接口/关系两端指向不存在、继承成环、约束指向不存在的属性、术语指向不存在的元素，都会报出稳定的错误码与路径
- **组织和复用模型资产** — 本体以 JSON 定义保存与导入导出；`onto-core::version` 对比两版差异

## 关联真实数据

让业务模型对应实际对象，需要明确对象身份、字段含义、关系来源，以及多个来源之间的取值规则。

- **连接数据并建立映射** — `integrations/erp-sync` 把 CSV 订单按业务主键映射成对象动作；`integrations/nebula-sync` 把人员、机构、任职映射成图库里的顶点与边
- **识别同一实体，处理不同取值** — 唯一属性在存储层跨记录校验，冲突返回 `unique_violation`；来源优先级与人工确认留待 `onto-ingest`
- **构建和更新对象** — 实例写入前过字段校验，局部更新合并后整体重校验；来源记录保存来源系统、源字段、源值与构建批次
- **检查质量与追溯来源** — 必填、类型、枚举取值在写入前校验；从对象属性可回溯到源字段或文档片段
- **关系有时间窗** — 任职等关系带 `valid_from` / `valid_to`，按 as-of 日期查谁在任；同一对顶点之间可并存多段关系

## 接入应用与 AI

应用可以围绕业务对象使用数据：通过对象服务读取信息，通过规则计算和判断，通过 Action 执行业务修改或外部调用。

### 查询对象，复用业务计算

按对象类型列出实例、按关系遍历邻居、按 as-of 日期过滤关系；把校验与影响面计算做成纯函数，供页面与智能体复用。

### 通过 Action 执行业务操作

业务动作带参数、前置条件与执行授权：超过 14 天的顺延只能申请延期，批准后由流程写入承诺日期；改期带唯一请求编号，重放返回首次回执、不再写订单；失败先落 `failed` 回执再原样报错；可按请求编号补偿撤销，订单恢复改前承诺日。

| 接入方式          | 使用范围                                                                                            | 状态 |
| ------------- | ----------------------------------------------------------------------------------------------- | -- |
| **REST API**  | 在已有应用中查询对象、遍历关系和调用预定义动作（`order-lab` 的 ObjectStack REST；`onto` 自研 axum REST 覆盖本体/实例/关系/血缘/动作/审批） | 可用 |
| **MCP**       | 向智能体提供对象查询与受控动作                                                                                 | 规划 |
| **React 工作台** | 订单列表、订单详情三张动作卡、执行回执、延期审批                                                                        | 可用 |

## 持续治理模型、数据与执行

模型、数据映射和应用会不断变化。Ontology Lab 把语义资产的维护、发布和使用联系起来。

- **版本与变更影响** — `onto-core::version` 对比两版本体，标出破坏性变更（删属性、加必填、改类型、删枚举值、删关系、改关系形状、改约束表达式），并算出被波及的对象类型
- **审核与发布** — 大跨度变更走审批流程，审批期间记录被锁
- **分层授权** — 动作上的显示条件只挡界面，对象上的校验规则才挡得住写入；权限集与岗位写在同一处
- **运行与审计** — 每次动作执行在账本里留下请求编号、状态、结果、外部回执号与补偿原因

## 实测与证据

| 文档                                                     | 内容                                    |
| ------------------------------------------------------ | ------------------------------------- |
| [`docs/import-test.md`](docs/import-test.md)           | 导入逐行校验、权限与授权矩阵                        |
| [`docs/approval-test.md`](docs/approval-test.md)       | 审批流程与记录锁                              |
| [`docs/idempotency-test.md`](docs/idempotency-test.md) | 动作幂等与副作用补偿（12 步实测）                    |
| [`docs/react-frontend.md`](docs/react-frontend.md)     | React 工作台与接口外壳说明                      |
| [`docs/rust-port.md`](docs/rust-port.md)               | rust-anything 移植 `buildNgl` 的全过程与性能结论 |
| [`docs/onto-api.md`](docs/onto-api.md)                 | onto-api 接口清单、错误码与 26 步真实请求实测         |
| [`docs/onto-exec.md`](docs/onto-exec.md)               | 动作表达式、函数库、幂等账本、审批与补偿、批量执行、多级会签（35+31+29 步实测）  |
| [`docs/onto-auth.md`](docs/onto-auth.md)               | 组织、角色、权限判定、条件权限与 deny、组织层级、用户与口令策略、平台管理员、登录会话与刷新令牌、审计与 SSO、动作权限点（55+45+64+126 步实测 + 重启核对） |
| [`../运行记录.md`](../运行记录.md)                             | 逐章实测记录（第 1–25 章）                      |
| [`../evidence/`](../evidence/)                         | 原始请求响应与前端截屏                           |


## 开发与扩展

| 层次 | 主要技术 |
| --- | --- |
| 本体核心 | Rust（edition 2024）、serde |
| 存储 | SQLite / PostgreSQL / MySQL / NebulaGraph，可插拔 `Backend` trait |
| 业务域平台 | ObjectStack 19、TypeScript |
| 前端 | React 19、TypeScript、Vite 7 |
| 集成 | Node 脚本（ERP CSV 同步、Nebula nGQL 同步） |
| 移植工具 | rust-anything 6.0.0（napi-rs 桥接） |

```
.
├── docs/                    实测文档与项目资源
│   ├── assets/              Logo、Banner、功能架构图、前端截屏
│   ├── idempotency-test.md
│   ├── onto-api.md
│   ├── onto-exec.md
│   ├── onto-auth.md
│   ├── react-frontend.md
│   └── rust-port.md
├── integrations/
│   ├── erp-sync/            ERP 订单同步（逐行校验、水位、报告）
│   └── nebula-sync/         任职关系同步（稳定 VID、边 rank、删边水位）
├── onto/                    用 Rust 从零写的本体平台核心
│   └── crates/
│       ├── onto-core/       本体模型、结构校验、版本与影响面
│       ├── onto-store/      Backend trait + SQLite/PostgreSQL/MySQL/NebulaGraph
│       ├── onto-exec/       动作表达式、函数库、幂等执行账本、审批（多级会签与超时升级）、补偿、批量执行
│       ├── onto-auth/       组织层级、角色（继承/条件/deny）、成员、权限判定、用户与口令策略、管理员、会话与刷新令牌、审计哈希链、OIDC/SSO（独立 SQLite）
│       └── onto-api/        axum REST（本体/实例/关系/动作/审批/认证）+ 可执行入口
├── rust/
│   └── build-ngl-rs/        rust-anything 移植单元（gate 通过）
├── src/                     业务域本体：对象、动作、视图、权限、种子数据
├── web/                     React 交付工作台
└── app.test.ts              菜单与装配断言
```

## 路线图

- [x] 对象规则、审批门槛、动作账本与幂等改期/补偿
- [x] React 交付工作台（登录、订单、详情三动作卡、回执、审批）
- [x] `onto-core`：本体模型、结构校验、版本与影响面
- [x] `onto-store`：SQLite 实测 + PostgreSQL / MySQL / NebulaGraph 驱动编译通过
- [x] rust-anything 移植 `buildNgl` 并过 `gate`
- [ ] PostgreSQL / MySQL / NebulaGraph 连库实测
- [x] `onto-api`：axum REST（本体/版本差异、实例、关系遍历、血缘），6 接口测试 + 26 步实测
- [ ] React 前端切到 onto 新服务（依赖 `onto-auth`）
- [x] `onto-exec` 阶段一：动作表达式、幂等执行账本、审批锁与批准写回、原路补偿
- [x] `onto-exec` 阶段二：函数库（表达式调用与静态校验）、批量执行（逐条幂等、部分失败可观测）
- [x] `onto-exec` 阶段三：多级会签、超时升级（条件升级、任意级驳回、旧账本表自动迁移，29 步实测）
- [ ] 执行中心页面、外部调用、补偿失败重试队列与定时升级扫描；`onto-auth` 接入真实身份后再切 React 工作台
- [ ] `onto-ingest`：数据源、映射、抽取、实体对齐
- [x] `onto-auth` 一期：组织、角色、成员绑定、权限模式判定 + `/api/auth/*`（55 步实测）
- [x] `onto-auth` 二期：用户与 PBKDF2 口令、登录会话与令牌（Bearer/Cookie）、`ONTO_AUTH_REQUIRED` 执行接口强制鉴权、审计日志（45 步实测）
- [x] `onto-auth` 三期：角色继承（防环与删除清理）、平台管理员与末位保护、会话列表/撤销、自助改密与管理员重置口令、旧库自动补列迁移（64 步实测 + 重启核对）
- [x] `onto-auth` 四期：条件权限与拒绝规则、跨组织继承、组织层级与配额、成员单角色、口令策略/过期/强制改密/忘记密码、用户停用启用删除、刷新令牌/滑动会话/记住我/批量撤销、登录失败锁定与验证码、审计哈希链/归档/导出/分页搜索、动作权限点与动态审批角色、OIDC/SSO（HS256）、CSRF 防护（126 步实测 + 重启核对）
- [ ] `onto-auth` 后续候选：真实 OIDC（RS256/JWKS/授权码流程与组映射）、查询层行/字段级过滤、无密钥哈希链外部锚定与定时归档、IP 级限流与刷新令牌复用检测、多租户；React 工作台切换
- [ ] 压测与 Schema 变更影响面分析

## 贡献

1. Fork 本仓库并创建分支：`git checkout -b feat/your-topic`
2. 改动前先跑通对应测试（`pnpm test` / `cargo test` / `npm run build`）
3. 提交时说明「改了什么、怎么验的」；涉及实测的补到 `docs/` 与证据目录
4. 发起 Pull Request

## 许可

自建部分采用 MIT。底层依赖 [ObjectStack](https://github.com/objectstack-ai/objectstack)（Apache-2.0），使用与分发时请保留其版权与许可声明。
