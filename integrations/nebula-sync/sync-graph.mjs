#!/usr/bin/env node
// 从 ObjectStack REST 拉人员/机构/任职，幂等同步到 NebulaGraph。
// 默认只打印 nGQL（安全）；加 --apply 才通过 nebula-console 容器执行。
//
//   node sync-graph.mjs                      # 拉数据，打印将执行的 nGQL
//   node sync-graph.mjs --out sync.ngql      # 同时落文件
//   node sync-graph.mjs --apply              # 调 docker console 执行
//
// 环境变量：
//   OS_BASE_URL（默认 http://localhost:3002）、OS_API_KEY（必填）
//   NEBULA_NETWORK（默认 nebula-docker-compose_nebula-net）
//   NEBULA_ADDR（默认 graphd）、NEBULA_PORT（9669）
//   NEBULA_USER（root）、NEBULA_PASSWORD（nebula）
//   NEBULA_CONSOLE_IMAGE（vesoft/nebula-console:v3.8.0）

import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
  buildNgl, edgeStateOf, staleEdges,
} from './graph-lib.mjs';

const BASE = process.env.OS_BASE_URL || 'http://localhost:3002';
const KEY = process.env.OS_API_KEY;
const STATE_FILE = new URL('./.graph-state.json', import.meta.url).pathname;

function arg(name, fallback) {
  const i = process.argv.indexOf(`--${name}`);
  if (i === -1) return fallback;
  return process.argv[i + 1] && !process.argv[i + 1].startsWith('--')
    ? process.argv[i + 1]
    : true;
}
const APPLY = process.argv.includes('--apply');
const OUT = arg('out', null);

async function listAll(object) {
  const rows = [];
  let offset = 0;
  const limit = 500;
  for (;;) {
    const res = await fetch(`${BASE}/api/v1/data/${object}?limit=${limit}&offset=${offset}`, {
      headers: { Authorization: `Bearer ${KEY}` },
    });
    if (!res.ok) throw new Error(`${object} GET ${res.status}: ${(await res.text()).slice(0, 300)}`);
    const data = await res.json();
    const batch = data.records || data.data || [];
    rows.push(...batch);
    if (batch.length < limit) break;
    offset += limit;
  }
  return rows;
}

function readState() {
  if (!existsSync(STATE_FILE)) return {};
  try {
    return JSON.parse(readFileSync(STATE_FILE, 'utf8')).edges || {};
  } catch {
    return {};
  }
}

function applyViaDocker(ngl) {
  const dir = mkdtempSync(join(tmpdir(), 'nebula-sync-'));
  const file = join(dir, 'sync.ngql');
  writeFileSync(file, ngl);
  const network = process.env.NEBULA_NETWORK || 'nebula-docker-compose_nebula-net';
  const addr = process.env.NEBULA_ADDR || 'graphd';
  const port = process.env.NEBULA_PORT || '9669';
  const user = process.env.NEBULA_USER || 'root';
  const pass = process.env.NEBULA_PASSWORD || 'nebula';
  const image = process.env.NEBULA_CONSOLE_IMAGE || 'vesoft/nebula-console:v3.8.0';
  // 把 nGQL 挂进一次性 console 容器，-f 逐行执行（语句已压成单行）。
  const args = [
    'run', '--rm', '--network', network,
    '-v', `${file}:/sync.ngql:ro`,
    image,
    '-addr', addr, '-port', port,
    '-u', user, '-p', pass,
    '-f', '/sync.ngql',
  ];
  const out = execFileSync('docker', args, { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  return out;
}

async function main() {
  if (!KEY) {
    console.error('缺少 OS_API_KEY');
    process.exit(1);
  }
  const [persons, orgs, appointments] = await Promise.all([
    listAll('order_lab_person'),
    listAll('order_lab_org'),
    listAll('order_lab_appointment'),
  ]);

  const previous = readState();
  const next = edgeStateOf(appointments);
  const removed = staleEdges(previous, next);
  const incomplete = appointments.filter((a) => !a.person || !a.org).length;

  const ngl = buildNgl({
    persons, orgs, appointments, staleEdges: removed,
  });

  if (OUT) writeFileSync(OUT, ngl);

  console.log(`人员 ${persons.length} · 机构 ${orgs.length} · 任职 ${appointments.length}` +
    ` · 删边 ${removed.length} · 引用不完整跳过 ${incomplete}`);

  if (!APPLY) {
    console.log('--- nGQL 预览（加 --apply 执行，或 --out 落文件）---');
    console.log(ngl);
    return;
  }

  const log = applyViaDocker(ngl);
  if (/ERROR|SyntaxError|failed/i.test(log)) {
    console.error(log);
    console.error('图数据库返回错误，水位未更新，修好后重跑即可（upsert 幂等）。');
    process.exit(2);
  }
  writeFileSync(STATE_FILE, JSON.stringify({ updated_at: new Date().toISOString(), edges: next }, null, 2));
  console.log(log.split('\n').filter(Boolean).slice(-5).join('\n'));
  console.log(`已同步并更新水位 ${STATE_FILE}`);
}

main().catch((e) => {
  console.error(e.message);
  process.exit(1);
});
