# onto-api 实测：本体服务的 REST 接口

`onto/crates/onto-api` 把 `onto-store::Backend` 的四组能力暴露成 HTTP：本体定义（保存 / 读取 / 版本差异）、对象实例（增删改查）、关系（添加 / 按 as-of 遍历）、来源血缘。校验与唯一性仍由 `onto-core` / `onto-store` 负责，HTTP 层只做路由、参数解包和错误码映射，不复制业务规则。

## 怎么跑

```bash
cd onto
cargo test -p onto-api                       # 6 个接口测试（内存 SQLite + oneshot）
ONTO_DB=onto.db ONTO_ADDR=127.0.0.1:8787 cargo run -p onto-api
```

- `ONTO_DB` 默认 `onto.db`（当前目录），`ONTO_ADDR` 默认 `127.0.0.1:8787`
- 没有鉴权，只监听本机回环；服务端用 `Arc<Mutex<B>>` 串行化 SQLite 访问，`B` 可换成任意 `Backend` 实现

## 接口

| 方法 | 路径 | 说明 | 成功返回 |
| --- | --- | --- | --- |
| GET | `/health` | 健康检查 | `{"status":"ok"}` |
| GET | `/api/ontologies` | 本体列表 | `{total, ontologies:[{id,name,version,updated_at}]}` |
| GET | `/api/ontologies/{id}` | 读取本体（规范化后的完整定义） | 本体 JSON |
| PUT | `/api/ontologies/{id}` | 保存本体；结构校验有 error 不落库 | `{ontology, warnings:[]}` |
| POST | `/api/ontologies/{id}/diff` | 请求体是候选本体，与已存版本做差异 | `{from_version,to_version,changes[],breaking,impacted[]}` |
| GET | `/api/ontologies/{id}/records` | 列实例，`object_type` / `limit`（默认 50，上限 500）/ `offset` | `{count,limit,offset,records[]}` |
| POST | `/api/ontologies/{id}/records` | 建实例，请求体 `{object_type, data, provenance?}` | 201，记录 JSON |
| GET | `/api/ontologies/{id}/records/{rid}` | 读实例 | 记录 JSON |
| PATCH | `/api/ontologies/{id}/records/{rid}` | 局部更新，请求体 `{patch:{...}}`，合并后整体重校验 | 记录 JSON |
| DELETE | `/api/ontologies/{id}/records/{rid}` | 删实例，连带删关系与来源 | 204 |
| GET | `/api/ontologies/{id}/records/{rid}/provenance` | 来源血缘 | `{record_id,count,provenance[]}` |
| POST | `/api/ontologies/{id}/relations` | 建关系，请求体 `{relation_type,source_id,target_id,data?}` | 201，关系 JSON |
| GET | `/api/ontologies/{id}/records/{rid}/neighbors` | 关系遍历，`relation_type` / `direction`（out\|in\|both）/ `as_of` | `{count,neighbors[]}` |

与 qOntology 的对照：qOntology 把建模对象拆成多张后台 CRUD 资源（`/om/objectType`、`/om/objectTypeAttribute`、`/om/objectTypeRelation`、`/om/enumType`、`/om/term` 等），一次改动要跨多张表；`onto-api` 以「一份本体 JSON + 实例 + 关系 + 血缘」为资源边界，因为 `onto-core` 的模型就是聚合定义的，保存前整份校验、版本差异也按整份比。

## 错误外壳

所有错误都是 JSON：`{"error":{"code":"...","message":"...","issues":[...]}}`，`issues` 只在 422 时出现。

| 状态码 | `code` | 触发 |
| --- | --- | --- |
| 400 | `INVALID_JSON` | 请求体不是合法 JSON / 缺 `content-type: application/json` / 字段形状不对 |
| 400 | `INVALID_QUERY` | 查询参数无法解析（如 `limit=abc`） |
| 400 | `ONTOLOGY_ID_MISMATCH` | 路径 id 与请求体 `id` 不一致 |
| 400 | `INVALID_DIRECTION` | `direction` 不是 `out` / `in` / `both` |
| 404 | `NOT_FOUND` | 本体 / 实例不存在；删除不存在的实例、读已删除实例的来源 |
| 404 | `ROUTE_NOT_FOUND` | 没有这个路由 |
| 409 | `UNIQUE_VIOLATION` | 唯一属性跨记录冲突 |
| 409 | `RELATION_SOURCE_MISMATCH` / `RELATION_TARGET_MISMATCH` | 关系某一端的记录类型不符合关系定义 |
| 422 | `VALIDATION_FAILED` | 模型结构校验或记录字段校验有 error，`issues` 带全部问题 |
| 500 | `BACKEND_ERROR` / `STORE_POISONED` | 驱动错误、锁中毒 |

## 真实请求实测（2026-12-17）

服务：`target/debug/onto-api`，`ONTO_DB=/tmp/onto-api-verify.db ONTO_ADDR=127.0.0.1:18787`。26 步原始请求与响应在 `evidence/onto-api-flow.json`，重启后的读取在 `evidence/onto-api-restart.json`。

本体是「组织与任职」：`person`（`name` 必填唯一、`note` 可选）、`org`（`name` 必填）、关系 `serves`（person → org，属性 `duty` 必填、`valid_from` / `valid_to` 可选）。

| 步骤 | 请求 | 返回 |
| --- | --- | --- |
| 2 | `PUT /api/ontologies/onto_demo` 合法本体 | 200 `{ontology, warnings:[]}` |
| 3 | `PUT` 关系源指向不存在的 `ghost` | 422 `VALIDATION_FAILED`，`issues[].code = unknown_relation_source`，本体未入库（随后 GET 404） |
| 4 | `GET /api/ontologies/onto_demo` | 200，返回规范化后的完整定义 |
| 5 | `POST .../diff` 候选删除 `person.note` | 200 `breaking=true`，`impacted=["person"]`，`from_version=1.0.0 → to_version=2.0.0`，已存本体不变 |
| 6 | `POST .../records` 写张维明，带一条 `hr-doc` 来源 | 201 `rec_18f20ba264c3a4c00000` |
| 7 | 同名再写一次 | 409 `UNIQUE_VIOLATION` |
| 8 | 写只有 `note` 没有 `name` 的人员 | 422 `VALIDATION_FAILED`，`issues[].code = required_missing` |
| 9-10 | 写机构「济南城商银行」「齐鲁银行」 | 201 各一条 |
| 11 | `POST .../relations` 用 org 当 source | 409 `RELATION_SOURCE_MISMATCH` |
| 12 | 关系缺必填 `duty` | 422 `VALIDATION_FAILED` |
| 13-14 | 两段任职：2021-03-01→2026-08-31 济南城商银行；2026-09-01→（无 `valid_to`）齐鲁银行 | 201 各一条，`rel_...` |
| 15 | `neighbors?relation_type=serves&direction=out&as_of=2024-06-01` | 1 条：济南城商银行 |
| 16 | 同上 `as_of=2026-12-17` | 1 条：齐鲁银行 |
| 17 | 从齐鲁银行 `direction=in&as_of=2026-12-17` | 1 条：张维明 |
| 18 | `PATCH` 只传 `{note}` | 200，`name` 保留，`note` 更新 |
| 19 | `GET .../provenance` | 200，1 条，`source` 以 `hr-doc:` 开头、`batch_id=batch-20261217` |
| 20 | `GET .../records?object_type=person&limit=10` | 200，`count=1` |
| 21 | `DELETE` 齐鲁银行 | 204（无响应体） |
| 22 | 删除后 `GET` 该机构 | 404 `NOT_FOUND` |
| 23 | 删除后查张维明的 `neighbors?direction=out` | 200，只剩济南城商银行 1 条（关系被连带删除） |
| 24 | `POST` 空请求体 | 400 `INVALID_JSON` |
| 25 | `GET .../records?limit=abc` | 400 `INVALID_QUERY` |
| 26 | `GET /api/does-not-exist` | 404 `ROUTE_NOT_FOUND` |

持久化：停掉进程后用同一个 SQLite 文件重启，`GET /api/ontologies` 仍列出 `onto_demo`，`object_type=person` 仍返回张维明（`note` 为更新后的值），`neighbors?direction=out` 仍返回 2021–2026 那一段任职。

## 这一层没做的事

- 没有鉴权、租户与权限：任何能连上端口的人都能读写；只监听 `127.0.0.1` 是当前唯一的边界
- 没有分页总数（只返回本页条数），没有过滤表达式（`object_type` 之外不能按字段筛）
- 没有 MCP 适配，也没有 Action / 审批 / 审计（属 `onto-exec` / `onto-auth`）
- `Arc<Mutex<B>>` 把全部请求串行化，只在 SQLite 上验过，没压测
- PostgreSQL / MySQL / NebulaGraph 的后端实现编译通过，但没有通过本服务连过真实实例
- React 工作台还没切到这套接口：工作台的订单、动作、回执、审批仍在 ObjectStack 平台上，等 `onto-exec` 补齐后才能整体迁移
