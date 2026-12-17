# 自带 React 前端（交付工作台）实测

上一版页面都跑在 ObjectStack 自带控制台里，换主题、加交互都要跟着上游走。这次把订单交付工作台单独做成一个 React 应用，直接调平台 REST，控制台退回到「系统管理」角色。

## 技术选型

- React 19 + TypeScript 5.6 + Vite 7，不引入 UI 组件库、路由库、状态库：三个页面用 hash 路由手写，请求用一个 `fetch` 封装，样式一份 CSS 变量
- 登录沿用平台会话：`POST /api/v1/auth/sign-in/email` 拿 `HttpOnly` cookie，之后所有请求 `credentials: 'include'`；刷新页面先 `GET /api/v1/auth/get-session`，401 就退回登录页
- 开发与预览都走 Vite 代理把 `/api` 转到 `ORDER_LAB_API`（默认 `http://localhost:3000`），前端不写死后端地址
- 构建产物 `web/dist` 是纯静态文件，没有 Node 服务端依赖

## 目录

```
web/
  index.html          标题、favicon、挂载点
  vite.config.ts      5173 开发 / 4173 预览，/api 代理
  src/
    main.tsx          createRoot + StrictMode
    types.ts          Order / Receipt / ApprovalRequest 等接口
    api.ts            ApiError + 五个资源读取 + 动作调用 + 审批决定
    App.tsx           登录、订单列表、订单详情、执行回执、延期审批
    styles.css        设计变量与响应式（1080 / 820 断点）
```

## 什么时候用哪个页面

| 页面 | 路由 | 做什么 |
| --- | --- | --- |
| 登录 | `#/` 未登录时 | 邮箱默认填 `admin@objectos.ai`，输密码登录 |
| 订单交付 | `#/orders` | 状态页签带计数、关键词搜索；行内显示承诺交付日、剩余天数、状态、风险、审批四枚标签 |
| 订单详情 | `#/orders/<id>` | 承诺交付日大字块 + 三张动作卡：改交付日期、申请延期、补偿撤销改期；下方是相关生产计划与这张订单的执行回执 |
| 执行回执 | `#/receipts` | 状态页签（全部/成功/失败/已补偿）带计数，列出请求编号、订单、改前改后、外部回执号、尝试次数、补偿时间与原因 |
| 延期审批 | `#/approvals` | 待审批排前，展示当前承诺日、申请交付日、申请时写的原因，可直接填写意见后批准或驳回 |

动作卡调用的是平台动作接口 `POST /api/v1/actions/order_lab/order_lab_order/<action>/<id>`，请求体 `{"params": {...}}`，和接口直调完全同一条路径：按钮只负责收集参数，校验、门槛、权限、账本都在平台里。

## 接口形状里踩到的三点

1. 数据列表接口返回 `{ object, records, total, hasMore }`，动作接口返回 `{ success, data }`，审批接口返回 `{ data: [...] }`，三种外壳都在 `api.ts` 里统一解包，`success === false` 或非 2xx 一律抛 `ApiError`，文案优先取 `err.userMessage`
2. 脚本动作抛出的 `declaredCode`（如 `IDEMPOTENCY_KEY_REUSED`）在错误响应的 `error.code` 里，前端展示时把 `declaredCode || code || HTTP status` 和消息一起显示，页面上能直接看到「执行被拒 · 409 IDEMPOTENCY_KEY_REUSED」
3. 审批请求带 `payload` 字段，是发起时对订单做的快照。第一版审批卡片的「变更原因」读的是订单当前值，结果一条已驳回的延期申请，原因显示成了后来一次补偿改期的原因。改成 `payload.change_reason`（申请交付日同理由 `payload.requested_date` 取）后，历史申请显示的就是当时写的内容

## 怎么跑

```bash
# 前端依赖装好一次
cd order-lab/web && npm install

# 后端在 3000 跑着（npx --yes pnpm@10.20.0 dev）

# 开发：热更新，http://localhost:5173
npm run dev

# 构建后预览：http://localhost:4173
npm run build && npm run preview

# 只做类型检查
npm run typecheck
```

`web/node_modules` 与 `web/dist` 已被根目录 `.gitignore` 忽略，仓库里只提交源码与 `package-lock.json`。

## 浏览器实测

用系统 Chrome 无头跑完整流程（1440 宽，2 倍像素密度），截屏在 `../evidence/web/`：

| 步骤 | 操作 | 结果 |
| --- | --- | --- |
| 1 | 打开 4173，登录 `admin@objectos.ai` / `admin123` | 进入订单交付，7 张订单，侧栏回执计数 5 条、待审批徽标 1 条 |
| 2 | 点 `SO-2026-004` | 详情页显示承诺交付日 2027-02-10、审批已驳回、4 条历史回执 |
| 3 | 改交付日期：新编号 `REQ-WEB-20261217115424-8XBO`、日期 2027-02-11、写原因后提交 | 成功横幅显示 `idempotent: false`、`attempt: 1`、外部回执号 `RCPT-BF1BA80C91C1`；大字块变为 2027-02-11 |
| 4 | 补偿撤销：下拉选中刚生成的回执、写原因后提交 | 成功横幅 `already_compensated: false`、`undone_date: 2027-02-11`、`restored_date: 2027-02-10`；大字块回到 2027-02-10 |
| 5 | 打开执行回执页 | 8 行，新回执两条均为「已补偿」，时间与原因齐全 |
| 6 | 打开延期审批页 | 待审批 1 条排最前；已驳回的 SO-2026-004 显示申请时原因「内部排产冲突，想整体推后两个月」 |
| 7 | 全程收集 console | 无错误（登录前 `get-session` 的一次 401 属预期，已排除；favicon 404 已补图标） |

连着跑了三轮，每轮都完成「改期 → 补偿」并回到原承诺日，账本同步增长，没有残留脏状态。

## 还没做

- 没有前端测试（单测或组件测试），目前只有构建、类型检查和浏览器脚本验证
- 没有做审批通过/驳回的浏览器点击验证（接口侧已在第 12、13 章测过），页面按钮走的是同一个接口
- 没有做生产构建的部署配置（静态托管、反向代理同源），本机只验了 Vite 代理
- 没有把对象元数据拉出来动态生成表单，字段仍是按当前四个动作手写的
