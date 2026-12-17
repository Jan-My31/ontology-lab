# Rust 移植第一单：`buildNgl`（rust-anything 6.0.0）

目标：按 `rust-anything go` 的流程，把 `integrations/nebula-sync/graph-lib.mjs` 里最热的 `buildNgl` 移植到 Rust，用录制的真实调用做行为比对，直到 `gate` 通过。

## 流程与命令

```bash
# 1. 分析与剖析：找出最热、且可移植的函数
rust-anything analyze . --lang ts
rust-anything profile . --lang ts -- node integrations/nebula-sync/bench.mjs

# 2. 一键跑到「生成移植任务」这一步（剖析 → 桥接 → 录制 → 写 TASK.md）
rust-anything go . --lang ts -- node integrations/nebula-sync/bench.mjs

# 3. 补录边界用例（自动生成的 12 条 + 负载捕获 5 条不够 20 条下限）
rust-anything record rust/build-ngl-rs --inputs /tmp/ngl-inputs.jsonl

# 4. 写完 rust/build-ngl-rs/src/port.rs 后循环
rust-anything build rust/build-ngl-rs
rust-anything diff  rust/build-ngl-rs
rust-anything gate  rust/build-ngl-rs
rust-anything bench rust/build-ngl-rs --explain
rust-anything enable  rust/build-ngl-rs   # 运行时切换到 Rust
rust-anything disable rust/build-ngl-rs   # 切回原实现
```

`go` 在没有 `--agent` 时只生成 crate 与任务说明，移植代码要自己写：这里是手写的 `src/port.rs`，`build_ngl` 一个入口，内部把 `nqlString` / `nqlDate` / `personVid` / `orgVid` / `edgeRank` / `oneLine` 一并实现。

## 剖析结果

`node integrations/nebula-sync/bench.mjs`（300 人 / 80 机构 / 6000 条任职，5 轮）总耗时约 130–170 ms：

| 函数 | 占比 |
| --- | --- |
| `buildNgl` | 53–55% |
| `nqlString` | 18% |
| `oneLine` | 17% |
| `edgeStateOf` | 8% |
| `edgeRank` | 3% |
| `staleEdges` | 2% |

`go` 选了最外层、也是最热的 `buildNgl`，其余函数留在原语言。

## 移植要点

源文件 93 行 TS → 234 行 Rust（gate 的 `size` 项 2.5 倍，在允许范围内）。需要贴齐 JS 语义的地方：

- 顶层参数解构：`null` 抛 `TypeError`（录制里那 1 条报错用例）；数组、布尔、数字、字符串等原始值解构出的字段全是 `undefined`，走默认值
- `String(value)`：`undefined` → `"undefined"`、`null` → `"null"`、数组按逗号连接、对象 → `"[object Object]"`、数字按 JS 规则格式化（`1e21` → `1e+21`）
- 真值判断：`if (value)` 对空串、`0`、`false`、`null` 都为假，所以 `duty` / `source_doc` 空值落成 `""`，`valid_from` / `doc_date` 空值落成 `NULL`，`valid_to` 空值落成哨兵日期 `date("9999-12-31")`
- `edgeRank`：按码点遍历（emoji 按完整码点），`Math.imul(h, 0x01000193) >>> 0` 用 `i32::wrapping_mul` 再转 `u32`，最后 `% 2147483647`
- `oneLine`：`\s+` 折叠成单个空格并去首尾；JS 的 `\s` 比 Unicode White_Space 多一个 `U+FEFF`，单独补上
- `nqlString`：先转义反斜杠、再转义引号、最后把连续 `\r`/`\n` 折成一个空格

## 验证结果

| 环节 | 结果 |
| --- | --- |
| 录制用例 | 36 条（自动生成 12、负载捕获 5、手写边界 24 去重后），其中 1 条在原实现里就抛错 |
| 覆盖 | 录制用例跑过原文件 105 行中的 88 行（83%）；未覆盖的是 `edgeStateOf` / `staleEdges`（没被 `buildNgl` 调用） |
| `diff` | 36/36 精确一致；1 条报错用例只比错误类别，不比文案 |
| `gate` | 首次只有 `fmt` 不过，`cargo fmt` 后全部通过：clippy 无警告、`cargo test` 通过、`unsafe` 5 处均带 `// SAFETY:`（在生成的 `lib.rs` 里）、无 `unimplemented!`、无硬编码录制值、无 `unwrap`/`panic`、导出与原文件一致、行为 36/36 |

边界用例覆盖：空入参、非对象入参、中文与 emoji、姓名含引号与反斜杠、`duty` 含制表符与换行、`source_doc` 含 `\r\n`、日期为空串与 `null`、任职 id 为数字、缺 `person`/`org` 的行被跳过、`space` 为空串或含空格、删边 rank 为 0 与 int32 上界、多段任职同一人同一机构。

## 性能：门禁过了，但这一单不值得开

`bench` 在 36 条小用例上（机器负载 14.19，8 核，计时偏噪）：

| 函数 | 原实现 ns/次 | Rust 本体 ns/次 | 跨桥 ns/次 | 合计 | 结论 |
| --- | --- | --- | --- | --- | --- |
| `buildNgl` | 2974 | 972 | 2586 | 3558 | 整体慢 1.2 倍 |

Rust 本体快约 3.1 倍，但每次调用的「过桥」要 2586 ns，把收益吃掉了。真实负载更明显（同一脚本、同样输出 `checksum=5215480`）：

| 运行方式 | 耗时 |
| --- | --- |
| 原实现（Node） | 0.13–0.14 s |
| `enable` 后走 Rust | 0.43–0.46 s |

原因在桥接层：参数与返回值都要整包 JSON 编解码（`index.cjs` 还会深度遍历对象处理 `undefined`、日期等标记），6000 条任职的入参与 MB 级 nGQL 文本让这层开销远大于函数本身。

所以这一单的处置是：**保留 crate（行为已验证、`gate` 通过），运行时保持原实现**，没有 `enable`。要真正拿到收益，得让数据留在 Rust 一侧，下一步二选一：

1. 把整个同步脚本搬到 Rust（Rust 直接调平台 REST 取数 → 算水位 → 生成 nGQL → 执行），只过一次桥甚至不过桥
2. 换更细的单元：把纯字符串/哈希类小函数（`edgeRank`、`rowHash`）单独成批处理单元，用 `--batch` 一次过桥跑多组

## 目录

```
rust/build-ngl-rs/
  Cargo.toml / Cargo.lock / build.rs
  rust-anything.json     桥接元数据
  index.cjs              生成的 JS 侧绑定与编解码
  src/port.rs            手写移植
  src/lib.rs js.rs wire.rs utf16.rs   生成的绑定与传输层
  cases.jsonl            36 条录制用例
```

`target/`、`.node` 产物与 5 MB 的 `test-inputs.jsonl` 不入库，已写进 `.gitignore`。
