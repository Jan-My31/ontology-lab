import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  nqlString, nqlDate, edgeRank, buildNgl, edgeStateOf, staleEdges,
  personVid, orgVid, SENTINEL_DATE,
} from './graph-lib.mjs';

test('字符串转义引号与换行', () => {
  assert.equal(nqlString('他说"加急"'), '"他说\\"加急\\""');
  assert.equal(nqlString('a\nb'), '"a b"');
});

test('日期：空 valid_to 用哨兵，其它空值用 NULL', () => {
  assert.equal(nqlDate('2026-09-01'), 'date("2026-09-01")');
  assert.equal(nqlDate(null, { openEnded: true }), `date("${SENTINEL_DATE}")`);
  assert.equal(nqlDate(null), 'NULL');
});

test('rank 稳定且同一任职多次计算一致，不同任职不同', () => {
  assert.equal(edgeRank('a1'), edgeRank('a1'));
  assert.notEqual(edgeRank('a1'), edgeRank('a2'));
});

test('生成的每条语句单行，任职边带 rank 与日期', () => {
  const ngl = buildNgl({
    persons: [{ id: 'p1', name: '张三' }],
    orgs: [{ id: 'o1', name: '某行' }],
    appointments: [{
      id: 'a1', person: 'p1', org: 'o1', duty: '行长',
      valid_from: '2021-03-01', valid_to: null, source_doc: 'x.pdf', doc_date: null,
    }],
  });
  const lines = ngl.trim().split('\n');
  assert.equal(lines[0], 'USE ontology_demo;');
  assert.ok(lines.some((l) => l.startsWith('INSERT VERTEX person')));
  const edge = lines.find((l) => l.startsWith('INSERT EDGE serves'));
  assert.ok(edge.includes(`"${personVid('p1')}"->"${orgVid('o1')}"@`));
  assert.ok(edge.includes(SENTINEL_DATE));
  assert.ok(!edge.includes('\n'));
});

test('消失的任职进入删边列表，仍在的不删', () => {
  const before = edgeStateOf([
    { id: 'a1', person: 'p1', org: 'o1' },
    { id: 'a2', person: 'p1', org: 'o1' },
  ]);
  const after = edgeStateOf([{ id: 'a2', person: 'p1', org: 'o1' }]);
  const gone = staleEdges(before, after);
  assert.equal(gone.length, 1);
  assert.equal(gone[0].appointmentId, 'a1');
});

test('引用不完整的任职不生成边', () => {
  const ngl = buildNgl({ appointments: [{ id: 'x', duty: '无引用' }] });
  assert.ok(!ngl.includes('INSERT EDGE'));
});
