// 把平台里的人员/机构/任职映射成 NebulaGraph nGQL。
// 纯函数，不发请求、不依赖 docker，方便单测和离线审查生成的语句。

export const SENTINEL_DATE = '9999-12-31';

// Nebula 字符串字面量转义：反斜杠、引号、换行。
export function nqlString(value) {
  if (value === null || value === undefined) return '""';
  const s = String(value)
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(/[\r\n]+/g, ' ');
  return `"${s}"`;
}

// 日期字段：空值按语义处理。valid_to 空 = 至今，用哨兵日期；
// 其它可空日期（如 doc_date）用 NULL。
export function nqlDate(value, { openEnded = false } = {}) {
  if (value) return `date("${value}")`;
  if (openEnded) return `date("${SENTINEL_DATE}")`;
  return 'NULL';
}

export function personVid(id) {
  return `p:${id}`;
}

export function orgVid(id) {
  return `o:${id}`;
}

// 边需要 rank 才能让同一个人在同一机构的多段任职共存。
// 用任职记录 id 的 FNV-1a 哈希得到稳定的非负 int64 下界内整数。
export function edgeRank(appointmentId) {
  let h = 0x811c9dc5;
  for (const ch of String(appointmentId)) {
    h ^= ch.codePointAt(0);
    // FNV prime 32 位乘法，再压到正整数范围
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h % 2147483647;
}

function oneLine(statement) {
  // console -f 逐行执行，一条语句必须在同一行。
  return statement.replace(/\s+/g, ' ').trim();
}

export function buildNgl({ persons = [], orgs = [], appointments = [], space = 'ontology_demo', staleEdges = [] }) {
  const lines = [`USE ${space};`];

  for (const p of persons) {
    lines.push(oneLine(
      `INSERT VERTEX person(name) VALUES ${nqlString(personVid(p.id))}:(${nqlString(p.name)});`,
    ));
  }
  for (const o of orgs) {
    lines.push(oneLine(
      `INSERT VERTEX org(name) VALUES ${nqlString(orgVid(o.id))}:(${nqlString(o.name)});`,
    ));
  }

  for (const a of appointments) {
    if (!a.person || !a.org) continue; // 引用不完整的行不进图，调用方应在报告里计数
    const rank = edgeRank(a.id);
    const values = [
      nqlString(a.duty || ''),
      nqlDate(a.valid_from),
      nqlDate(a.valid_to, { openEnded: true }),
      nqlString(a.source_doc || ''),
      nqlDate(a.doc_date),
    ].join(',');
    lines.push(oneLine(
      `INSERT EDGE serves(duty, valid_from, valid_to, source_doc, doc_date) ` +
      `VALUES ${nqlString(personVid(a.person))}->${nqlString(orgVid(a.org))}@${rank}:(${values});`,
    ));
  }

  // 平台里已删除/消失的任职，按上次水位里的 src/dst/rank 删边。
  for (const e of staleEdges) {
    lines.push(oneLine(
      `DELETE EDGE serves ${nqlString(e.src)}->${nqlString(e.dst)}@${e.rank};`,
    ));
  }

  return lines.join('\n') + '\n';
}

// 任职边的水位：appointmentId -> 定位一条边所需的三元组。
export function edgeStateOf(appointments) {
  const state = {};
  for (const a of appointments) {
    if (!a.person || !a.org) continue;
    state[a.id] = {
      src: personVid(a.person),
      dst: orgVid(a.org),
      rank: edgeRank(a.id),
    };
  }
  return state;
}

export function staleEdges(previousState = {}, nextState = {}) {
  const gone = [];
  for (const [id, loc] of Object.entries(previousState)) {
    if (!nextState[id]) gone.push({ appointmentId: id, ...loc });
  }
  return gone;
}

export const SCHEMA_NGL = `
CREATE SPACE IF NOT EXISTS ontology_demo (partition_num=1, replica_factor=1, vid_type=FIXED_STRING(64));
`;

// space 创建后要等心跳（约 20s）才能 USE，所以 tag/edge 单独一段。
export const SCHEMA_NGL_AFTER_WAIT = `
USE ontology_demo;
CREATE TAG IF NOT EXISTS person(name string);
CREATE TAG IF NOT EXISTS org(name string);
CREATE EDGE IF NOT EXISTS serves(duty string, valid_from date, valid_to date, source_doc string, doc_date date);
`;
