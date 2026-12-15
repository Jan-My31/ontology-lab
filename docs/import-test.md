# CSV 导入实测

平台自带导入接口 `POST /api/v1/data/order_lab_order/import`。请求体形状由报错反推：
`{"format":"csv","csv":"...","dryRun":true}`；另有 `format:"json"` + `rows[]`、`format:"xlsx"` + `xlsxBase64`。

## 三行 CSV

字段名用 `name`（不是 `order_no`），客户与产品写名字，不写 id。

- 把客户写成订单号 → `field=customer code=reference_not_found`，整行拒
- 第 3 行 quantity 写 0 → `field=quantity code=min_value Quantity must be ≥ 1`
- 干跑：`total 3 / ok 2 / errors 1`
- 正式导入：`created 2`，订单从 4 条变 6 条，`days_left` 当场算成 21 / 67

## 结论

导入走的是同一套对象校验与引用解析，不是绕过。局限：一次性文件导入，没有增量同步，也没有 CDC。
