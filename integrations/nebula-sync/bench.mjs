// 压测/剖析工作负载：用合成的任职数据反复生成 nGQL。
// 只调用 graph-lib.mjs 的纯函数，不发网络请求，供 rust-anything profile / go 取样：
//   node integrations/nebula-sync/bench.mjs
//   rust-anything profile . --lang ts -- node integrations/nebula-sync/bench.mjs

import { buildNgl, edgeStateOf, staleEdges } from './graph-lib.mjs';

const N = Number(process.argv[2] ?? 6000);

const persons = [];
const orgs = [];
const appointments = [];

for (let i = 0; i < 300; i++) persons.push({ id: `p-${i}`, name: `员工${i}` });
for (let i = 0; i < 80; i++) orgs.push({ id: `o-${i}`, name: `机构-${i}` });

for (let i = 0; i < N; i++) {
  appointments.push({
    id: `appt-${i}`,
    person: i % 300 < 290 ? `p-${i % 300}` : null,
    org: `o-${i % 80}`,
    duty: i % 7 === 0 ? '负责人 "兼" 行长' : '行长',
    valid_from: `20${10 + (i % 15)}-0${1 + (i % 9)}-01`,
    valid_to: i % 3 === 0 ? null : '2026-12-31',
    source_doc: i % 5 === 0 ? '任免文件\n附件' : '任免文件.pdf',
    doc_date: i % 4 === 0 ? null : '2026-01-01',
  });
}

const prevState = edgeStateOf(appointments.slice(0, N / 2));
let checksum = 0;

for (let round = 0; round < 5; round++) {
  const cur = appointments.slice(round * 100);
  const state = edgeStateOf(cur);
  const gone = staleEdges(prevState, state);
  const ngl = buildNgl({ persons, orgs, appointments: cur, staleEdges: gone });
  checksum += ngl.length + Object.keys(state).length + gone.length;
}

console.log(`appointments=${N} checksum=${checksum}`);
