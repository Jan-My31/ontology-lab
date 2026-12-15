# NebulaGraph 关系同步

平台仍是 SQLite 主存储，图库是外挂的关系查询层。这个目录把人员 / 机构 / 任职
（Person / Org / Appointment）可重复地同步到 NebulaGraph，而不是手工灌一次静态 seed。

## 映射

- `Person` → 顶点 `person`，VID `p:<平台id>`
- `Org` → 顶点 `org`，VID `o:<平台id>`
- `Appointment` → 边 `serves`，任职属性（职务、起止日期、来源文件、文件日期）都在边上
- 同一人在同一机构的多段任职用 `rank = FNV(任职id)` 共存；重跑覆盖同一条边
- `valid_to` 为空写成哨兵日期 `9999-12-31`
- 平台里消失的任职，按 `.graph-state.json` 水位生成 `DELETE EDGE`

## 用法

```bash
export OS_API_KEY=osk_...

# 只看将执行的 nGQL，不碰图库
node sync-graph.mjs

# 落文件
node sync-graph.mjs --out sync.ngql

# 通过一次性 nebula-console 容器真正执行（默认网络/地址见脚本头注释）
node sync-graph.mjs --apply
```

首次建图（CREATE SPACE 后要等约 20 秒心跳，再建 tag/edge）：

```bash
docker run --rm --network nebula-docker-compose_nebula-net \
  -v "$PWD/schema.ngql:/s.ngql:ro" vesoft/nebula-console:v3.8.0 \
  -addr graphd -port 9669 -u root -p nebula -f /s.ngql
sleep 20
# 同样方式执行 schema-after-wait.ngql
```

单元测试：`node --test`（6 例：转义、日期哨兵、rank 稳定、单行语句、删边水位、不完整引用）。

## 边界

- 这是轮询同步，不是事务内双写；平台提交和图库更新之间有秒级延迟，失败可重跑。
- 只同步任职关系；订单—客户—产品等其它关系要扩映射，模式相同。
- 人员改名、机构合并等主数据治理问题不在同步器内处理，VID 用平台稳定 id，不用显示名。
