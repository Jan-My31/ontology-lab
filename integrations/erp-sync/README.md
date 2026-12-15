# ERP CSV 增量同步

一次性导入（`POST /data/.../import`）解决的是「文件进库」；这个目录解决的是「ERP 每天导出一份，怎么重复同步」。

## 它做什么

- 按订单号 `name` 做业务键，存在则改、不存在则建，重复跑不产生重复单。
- `.sync-state.json` 记每行内容哈希和源端 `updated_at`；内容没变就不发写请求，`updated_at` 留作以后接增量拉取的水位。
- 客户、产品按名字解析成引用 id；解析不到整行进错误报告，不猜。
- 不直接写 `status`：状态只能走平台状态机。
- 平台的对象规则、审批锁、权限矩阵对同步器同样生效。ERP 推来的大跨度改期一样收 `400 VALIDATION_FAILED`，审批中的单一样收 `409 RECORD_LOCKED`；失败行不写水位，下轮继续重试。
- 每次运行在 `reports/` 落一份 JSON：新建、更新、跳过、基线、错误明细。

## 用法

```bash
export OS_BASE_URL=http://localhost:3002
export OS_API_KEY=osk_...

# 首次接管已有数据：只记哈希，不制造更新
node sync-orders.mjs --file samples/erp-export-001.csv --baseline

# 之后每次 ERP 导出新文件直接跑
node sync-orders.mjs --file /path/to/erp-export-$(date +%F).csv

# 或监听一个目录（每 60 秒扫一次，按文件名排序）
node sync-orders.mjs --dir inbox --watch 60
```

退出码：有行失败为 `2`，全部成功为 `0`，可直接接 cron / launchd / CI。

定时示例（crontab，工作日每小时）：

```cron
0 9-18 * * 1-5 cd /path/to/integrations/erp-sync && \
  OS_API_KEY=osk_xxx /usr/local/bin/node sync-orders.mjs --dir inbox >> sync.log 2>&1
```

## 实测序列（2026-12-16）

| 运行 | 结果 |
| --- | --- |
| `--baseline`（6 行） | 基线 6，错误 0 |
| 增量文件（数量变更 + 新单） | 更新 2（其中新单在库里已存在，按 upsert 走更新），跳过 5 |
| 同一文件再跑一次 | 跳过 7，零写入 |
| 把承诺日一次推后四个月 | 错误 1：`400 VALIDATION_FAILED`「往后推超过 14 天要先走审批」，远端日期不变 |

单元测试：`node --test`，4 个用例覆盖 CSV 引号转义、行校验、哈希水位、动作判定。

## 边界

- 仍是文件落地档，不是实时 CDC；ERP 改了但没导出，这边不会动。
- 没有删除同步：ERP 删单不会反向删平台记录，删除必须在平台侧走有权限的人。
- 引用解析按名字精确匹配，客户改名会被当成新客户；生产应对接 ERP 主键而不是显示名。
- 分页按 500 拉全量，订单量上来后要改分页或增量查询。
