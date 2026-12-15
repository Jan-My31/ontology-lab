#!/usr/bin/env node
// ERP 导出 → ObjectStack 订单的增量同步器。
//
// 设计取舍（和 docs/import-test.md 里那次一次性导入的区别）：
// - 按订单号 name 做业务键 upsert，重复跑不产生重复单；
// - 本地状态文件记每行内容哈希与源端 updated_at，没变就不写；
// - 引用（客户/产品）按名字解析，解析不到整行失败，不猜 id；
// - 平台的对象规则、状态机、审批锁照样生效：ERP 推来的大跨度改期一样收 400，
//   同步器只记录错误，不绕过校验；
// - 这是文件落地档（ERP 定时导出 CSV 到目录），不是实时 CDC。
//
// 用法：
//   OS_BASE_URL=http://localhost:3002 \
//   OS_API_KEY=osk_... \
//   node sync-orders.mjs --file samples/erp-export-001.csv --baseline
//   node sync-orders.mjs --file samples/erp-export-002.csv
//   node sync-orders.mjs --dir inbox --watch 60

import { readFileSync, writeFileSync, existsSync, mkdirSync, readdirSync } from 'node:fs';
import { join, basename } from 'node:path';
import { fileURLToPath } from 'node:url';
import { dirname } from 'node:path';
import { parseCsv, normalizeRow, rowHash, planAction } from './sync-lib.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const STATE_PATH = join(HERE, '.sync-state.json');
const REPORT_DIR = join(HERE, 'reports');

const args = process.argv.slice(2);
const opt = (key, fallback) => {
  const i = args.indexOf(`--${key}`);
  return i >= 0 ? args[i + 1] : fallback;
};
const has = (key) => args.includes(`--${key}`);

const BASE = (process.env.OS_BASE_URL || 'http://localhost:3002').replace(/\/$/, '');
const KEY = process.env.OS_API_KEY;
const OBJECT = 'order_lab_order';

if (!KEY) {
  console.error('缺少 OS_API_KEY（控制台建一个 API Key，或用管理员会话换）');
  process.exit(1);
}

function loadState() {
  if (!existsSync(STATE_PATH)) return { version: 1, rows: {} };
  try {
    return JSON.parse(readFileSync(STATE_PATH, 'utf8'));
  } catch {
    return { version: 1, rows: {} };
  }
}

function saveState(state) {
  writeFileSync(STATE_PATH, JSON.stringify(state, null, 2) + '\n');
}

async function api(method, path, body) {
  const res = await fetch(`${BASE}${path}`, {
    method,
    headers: {
      Authorization: `Bearer ${KEY}`,
      'Content-Type': 'application/json',
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = { raw: text.slice(0, 300) };
  }
  return { status: res.status, json };
}

function errCode(json) {
  return json?.error?.code || json?.code || 'UNKNOWN';
}
function errMessage(json) {
  return json?.error?.message || json?.message || JSON.stringify(json).slice(0, 200);
}

async function buildRefMap(object) {
  const map = new Map();
  // 本机数据量小，一次拉满；真实部署按分页循环。
  const { status, json } = await api('GET', `/api/v1/data/order_lab_${object}?limit=500`);
  if (status !== 200) throw new Error(`读取 ${object} 失败 ${status}: ${errMessage(json)}`);
  for (const r of json.records ?? []) map.set(r.name, r.id);
  return map;
}

async function existingOrders() {
  const { status, json } = await api('GET', `/api/v1/data/${OBJECT}?limit=500`);
  if (status !== 200) throw new Error(`读取订单失败 ${status}: ${errMessage(json)}`);
  const byName = new Map();
  for (const r of json.records ?? []) byName.set(r.name, r);
  return byName;
}

async function syncFile(file, { baseline }) {
  const csv = readFileSync(file, 'utf8');
  const { records } = parseCsv(csv);
  const state = loadState();
  const [customers, products, orders] = await Promise.all([
    buildRefMap('company'),
    buildRefMap('product'),
    existingOrders(),
  ]);

  const report = {
    file: basename(file),
    startedAt: new Date().toISOString(),
    baseline,
    total: records.length,
    created: 0,
    updated: 0,
    skipped: 0,
    baselineMarked: 0,
    errors: [],
    changes: [],
  };

  for (const raw of records) {
    let row;
    try {
      row = normalizeRow(raw);
    } catch (e) {
      report.errors.push({ order: raw.name || '?', stage: 'parse', message: e.message });
      continue;
    }

    const customerId = customers.get(row.customerName);
    const productId = products.get(row.productName);
    if (!customerId || !productId) {
      report.errors.push({
        order: row.name,
        stage: 'reference',
        code: 'reference_not_found',
        message: `客户或产品按名字解析不到：${row.customerName} / ${row.productName}`,
      });
      continue;
    }

    const plan = planAction(row, state, { baseline });
    const remote = orders.get(row.name);

    if (plan.action === 'skip') {
      report.skipped++;
      continue;
    }

    if (plan.action === 'baseline') {
      // 首次接管：只记哈希，不制造一堆无意义的更新和审计行。
      // 但平台里根本没有的单不能假装接管成功，否则后面只会 PATCH 一个不存在的 id。
      if (!remote) {
        report.errors.push({
          order: row.name,
          stage: 'baseline',
          code: 'not_found',
          message: '平台里没有这张单；去掉 --baseline 跑一次以新建，或先导入历史数据。',
        });
        continue;
      }
      state.rows[row.name] = {
        hash: plan.hash,
        updated_at: row.source_updated_at,
        synced_at: new Date().toISOString(),
      };
      report.baselineMarked++;
      report.changes.push({ order: row.name, action: 'baseline' });
      continue;
    }

    if (plan.action === 'create') {
      if (remote) {
        // 远端已有但本地没水位：按更新处理，避免 POST 撞唯一键。
        plan.action = 'update';
      } else {
        const body = {
          name: row.name,
          customer: customerId,
          product: productId,
          quantity: row.quantity,
          risk: row.risk,
          promised_date: row.promised_date,
          status: 'open',
        };
        const { status, json } = await api('POST', `/api/v1/data/${OBJECT}`, body);
        if (status >= 200 && status < 300) {
          report.created++;
          state.rows[row.name] = { hash: plan.hash, updated_at: row.source_updated_at, synced_at: new Date().toISOString() };
          report.changes.push({ order: row.name, action: 'created' });
        } else {
          report.errors.push({ order: row.name, stage: 'create', status, code: errCode(json), message: errMessage(json) });
        }
        continue;
      }
    }

    if (plan.action === 'update') {
      if (!remote) {
        report.errors.push({ order: row.name, stage: 'update', code: 'not_found', message: '平台里没有这张单，且创建分支未命中' });
        continue;
      }
      const body = {
        customer: customerId,
        product: productId,
        quantity: row.quantity,
        risk: row.risk,
        promised_date: row.promised_date,
      };
      const { status, json } = await api('PATCH', `/api/v1/data/${OBJECT}/${remote.id}`, body);
      if (status >= 200 && status < 300) {
        report.updated++;
        state.rows[row.name] = {
          hash: plan.hash,
          updated_at: row.source_updated_at,
          synced_at: new Date().toISOString(),
          previousHash: plan.previousHash,
        };
        report.changes.push({ order: row.name, action: 'updated' });
      } else {
        // 关键：校验/审批/锁返回的 4xx 原样落报告，不写水位，下轮还能重试。
        report.errors.push({
          order: row.name,
          stage: 'update',
          status,
          code: errCode(json),
          message: errMessage(json),
        });
      }
    }
  }

  report.finishedAt = new Date().toISOString();
  saveState(state);

  mkdirSync(REPORT_DIR, { recursive: true });
  const stamp = report.startedAt.replace(/[:.]/g, '-');
  const reportPath = join(REPORT_DIR, `sync-${stamp}.json`);
  writeFileSync(reportPath, JSON.stringify(report, null, 2) + '\n');

  console.log(
    `[${basename(file)}] 总 ${report.total} · 新建 ${report.created} · 更新 ${report.updated} · ` +
    `跳过 ${report.skipped} · 基线 ${report.baselineMarked} · 错误 ${report.errors.length}`,
  );
  for (const e of report.errors) {
    console.log(`  ✗ ${e.order} ${e.code || ''} ${e.message}`.slice(0, 240));
  }
  console.log(`  报告：${reportPath}`);
  return report;
}

async function main() {
  const baseline = has('baseline');
  const file = opt('file');
  const dir = opt('dir');

  if (has('watch')) {
    const seconds = Number(opt('watch', '60'));
    const tick = async () => {
      const target = file || dir;
      if (!target) return console.error('watch 需要 --file 或 --dir');
      try {
        if (file) await syncFile(file, { baseline: false });
        else {
          const files = readdirSync(dir).filter((f) => f.endsWith('.csv')).sort();
          for (const f of files) await syncFile(join(dir, f), { baseline: false });
        }
      } catch (e) {
        console.error('本轮同步异常：', e.message);
      }
    };
    await tick();
    setInterval(tick, seconds * 1000);
    return;
  }

  if (dir) {
    const files = readdirSync(dir).filter((f) => f.endsWith('.csv')).sort();
    let failed = 0;
    for (const f of files) {
      const r = await syncFile(join(dir, f), { baseline });
      failed += r.errors.length;
    }
    process.exit(failed ? 2 : 0);
  } else if (file) {
    const r = await syncFile(file, { baseline });
    process.exit(r.errors.length ? 2 : 0);
  } else {
    console.error('用法：--file <csv> | --dir <目录> [--baseline] [--watch 秒]');
    process.exit(1);
  }
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
