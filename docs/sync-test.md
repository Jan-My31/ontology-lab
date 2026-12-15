# ERP 增量同步实测

对应 `integrations/erp-sync/`。服务 `http://localhost:3002`，用管理员 API Key。

## 1. 基线接管

```
$ node sync-orders.mjs --file samples/erp-export-001.csv --baseline
[erp-export-001.csv] 总 6 · 新建 0 · 更新 0 · 跳过 0 · 基线 6 · 错误 0
```

再跑同一文件：

```
总 6 · 新建 0 · 更新 0 · 跳过 6 · 基线 0 · 错误 0
```

## 2. 增量

`erp-export-002.csv` 改了 SO-2026-004 的数量（80 → 96），并多了 SO-2026-103。
SO-103 在前一轮手工验证时已经建过，因此按业务键命中更新而不是新建：

```
总 7 · 新建 0 · 更新 2 · 跳过 5 · 错误 0
```

再跑：

```
总 7 · 跳过 7
```

远端核对：SO-2026-004 quantity=96，SO-2026-103 quantity=240。

## 3. 同步不绕审批与规则

`erp-export-003-bigslip.csv` 把 SO-2026-004 从 2027-02-10 推到 2027-06-15：

```
✗ SO-2026-004 VALIDATION_FAILED
  往后推超过 14 天要先走审批：订单 SO-2026-004 这一笔还没有获批。
```

进程退出码 2；该行不写水位，下一轮仍会重试；远端 promised_date 保持 2027-02-10。

另一次真实撞上的是审批锁：对审批中的 SO-2026-101 推数量变更，返回
`409 RECORD_LOCKED`（record is locked while an approval is in progress）。
审批结束锁释放后，下一轮同步自动成功——这正是“失败可重试 + 不绕过平台”的预期行为。

## 4. 单元测试

```
$ node --test integrations/erp-sync/sync-lib.test.mjs
# pass 4
```
