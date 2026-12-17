# Ontology Lab

**第 1 个业务域：订单交付（order delivery）。**

一套跑在本机的**本体平台最小实装**，用来验证一件事：AI 要改业务数据，到底靠什么拦得住。

名字里的 lab 是实验台，不是产品名：这里只有一个业务域、十一个对象、四个动作、一条审批流程与一张动作执行账本，够证明这条链能跑，不够当平台用。

不是 ERP，也不是通用低代码。它只做四件事：查得到、算得出、改得受控、留得下痕。

## 它证明的四条结论

1. 动作上的显示条件（`visible`）只挡界面，直接打接口照样写入
2. 对象上的校验规则（`validations`）才挡得住，Console、动作、REST、MCP 都绕不开
3. 动作上的确认标记（`ai.requiresConfirmation`）会让 Agent 拿到 `428`，并被禁止换工具重试
4. 大跨度延期只能走审批：申请不动承诺日期，批准后由流程写入，审批期间记录被锁；Agent 连申请都发不出去

四条都有真实返回码，不是从文档抄的。实测记录见 `docs/import-test.md`、`docs/approval-test.md` 与 `docs/idempotency-test.md`。

## 快速开始

需要 Node 22 和 pnpm 10.15 以上。本机 pnpm 9.x 会被 `engines` 拒绝，所以用 npx 指定版本：

```bash
npx --yes pnpm@10.20.0 install
npx --yes pnpm@10.20.0 validate   # 通过后继续
npx --yes pnpm@10.20.0 dev        # 默认 3000，被占用会自动换端口
```

起来后打开控制台，登录 `admin@objectos.ai` / `admin123`：

```
http://localhost:3002/_console/
```

## 里面有什么

| 场景 | 对象 | 看点 |
| --- | --- | --- |
| 订单交付 | Order / Company / Product / ProductionPlan / ProductionLine | 五对象四关系、`days_left` 公式字段、改期动作、关闭后锁日期 |
| 组织与任职 | Person / Organization / Appointment | 任职带 `valid_from` / `valid_to`，按 as-of 日期查谁在任 |
| 审批 | Order 上的 `requested_date` / `delivery_approval` + 一条流程 | 延期超 14 天必须申请，批准后流程写承诺日期；审批人是岗位不是人 |
| 授权 | `order_lab_delivery_owner` 权限集 + `order_lab_delivery_head` 岗位 | 默认集只读，改承诺要持岗；岗位同时充当审批人 |
| 执行账本 | Action Receipt（请求编号唯一） | 幂等改期按 `request_key` 重放返回原回执；失败留痕；补偿回滚并校验冲突 |

十一个对象、七十四个字段、四个动作、一条审批流程、三个权限集、一个岗位，手写九百多行。

代码位置：

```
src/objects/      本体定义：字段、关系、公式、校验规则
src/actions/      受控动作：参数、显示条件、确认文案、AI 暴露开关
src/views/        列表视图
src/apps/         导航菜单
src/security/     权限集、岗位，谁可以改和谁可以批写在同一处
src/data/         种子数据，装完就有东西可看
```

## 三个可以自己验的动作

1. 在订单列表改掉某条订单的承诺交付日，回来看 `Days to Promise` —— 这个数没有存储字段，是每次重算
2. 点开 SO-2026-001，右侧自动出现它的生产计划 —— 页面没配过，是对象里写了关联
3. 对比 SO-2026-001（在产）和 SO-2026-003（已关闭）—— 前者有「改交付日期」，后者没有；但接口仍然放行
4. 把某张订单的承诺日往后推 30 天，直接被拒；改用「申请延期」，去「系统管理 → 审批请求」点通过，日期才动

## 自带 React 工作台

`web/` 是独立的 React 19 + TypeScript + Vite 前端，直接调平台 REST：

```bash
cd web && npm install
npm run dev        # http://localhost:5173，/api 代理到 3000
npm run build && npm run preview   # http://localhost:4173
```

页面：订单交付、订单详情（改期/延期/补偿三张动作卡）、执行回执、延期审批。实测与接口外壳说明见 `docs/react-frontend.md`，截屏在 `../evidence/web/`。

## 已知缺口

- 没有真实 ERP / MES 接入，全是种子数据
- 审批只做了一级，没有多级会签与超时升级
- 岗位任命是手工一行 `sys_user_position`，没接组织目录；授权矩阵只覆盖一个集，剩下七个对象仍只有默认集
- 动作账本的 `external_ref` 是本地生成的占位回执号，没有真实 ERP 回调；补偿没有失败重试队列
- React 前端没有单测，也没做静态托管部署；表单字段按当前四个动作手写，没从对象元数据生成
- 没有压测，没有 Schema 变更影响面分析

## 许可

自建部分采用 MIT。底层依赖 [ObjectStack](https://github.com/objectstack-ai/objectstack)（Apache-2.0），使用与分发时请保留其版权与许可声明。
