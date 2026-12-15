# Nebula 同步实测（2026-12-16）

服务：ObjectStack `localhost:3002`；Nebula 复用本机 `nebula-docker-compose`
（graphd:9669，网络 `nebula-docker-compose_nebula-net`，console v3.8.0）。

## 1. 生成

```
$ node sync-graph.mjs
人员 3 · 机构 1 · 任职 3 · 删边 0 · 引用不完整跳过 0
```

任职边示例（单行，空 valid_to 用 9999 哨兵）：

```ngql
INSERT EDGE serves(duty, valid_from, valid_to, source_doc, doc_date)
VALUES "p:bfoMWVXPq23p6LBZ"->"o:lJ6EvAQQaJ7yHKvc"@157927687:
("行长",date("2026-09-01"),date("9999-12-31"),"任职公告2026-09.html",date("2026-09-05"));
```

## 2. 执行与幂等

`--apply` 经一次性 console 容器执行，三条顶点 + 三条边全部
`Execution succeeded`，写入 `.graph-state.json` 水位。立即重跑一次，同样成功，
不产生重复边（固定 VID + rank 的覆盖写）。

## 3. as-of 查询

```ngql
GO FROM "o:lJ6EvAQQaJ7yHKvc" OVER serves REVERSELY
WHERE serves.valid_from <= date("2024-06-01")
  AND serves.valid_to   >= date("2024-06-01")
YIELD src(edge), serves.duty, serves.valid_from, serves.valid_to;
```

| 时点 | 结果 |
| --- | --- |
| 2024-06-01 | 2 行：张维明（行长 2021-03-01→2026-08-31）、王琳（副行长 2023-05-01→2025-12-31） |
| 2026-12-16 | 1 行：李振国（行长 2026-09-01→9999-12-31） |

与平台 `is_current` 公式字段和任职记录页一致。

## 4. 故障恢复备注

实测前 graphd 曾因存储层心跳异常重启、9669 短暂 connection refused；
`docker restart` metad/storaged/graphd 并等待约 30 秒后恢复。space 与历史数据在
挂载卷上保留。同步器本身无状态破坏：图不可用时不写水位，恢复后重跑即可。
