import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseCsv, normalizeRow, rowHash, planAction } from './sync-lib.mjs';

test('parseCsv 处理引号内逗号与转义引号', () => {
  const csv = 'name,note\nSO-1,"客户说,再等等"\nSO-2,"他说""加急"""\n';
  const { headers, records } = parseCsv(csv);
  assert.deepEqual(headers, ['name', 'note']);
  assert.equal(records[0].note, '客户说,再等等');
  assert.equal(records[1].note, '他说"加急"');
});

test('normalizeRow 拒绝缺单号、非法数量和坏日期', () => {
  assert.throws(() => normalizeRow({}), /订单号/);
  assert.throws(() => normalizeRow({ name: 'X', quantity: '0', promised_date: '2027-01-01' }), /quantity/);
  assert.throws(() => normalizeRow({ name: 'X', quantity: '2', promised_date: '1/1/2027' }), /promised_date/);
});

test('哈希只看业务字段，updated_at 变化不触发写入', () => {
  const a = normalizeRow({
    name: 'SO-1', customer: 'C', product: 'P', quantity: '2',
    risk: 'low', promised_date: '2027-01-01', updated_at: '2026-12-01T00:00:00Z',
  });
  const b = { ...a, source_updated_at: '2026-12-16T00:00:00Z' };
  assert.equal(rowHash(a), rowHash(b));
  const c = { ...a, quantity: 3 };
  assert.notEqual(rowHash(a), rowHash(c));
});

test('planAction：基线、新建、跳过、更新', () => {
  const row = normalizeRow({
    name: 'SO-1', customer: 'C', product: 'P', quantity: '2',
    risk: 'low', promised_date: '2027-01-01',
  });
  assert.equal(planAction(row, { rows: {} }, { baseline: true }).action, 'baseline');
  assert.equal(planAction(row, { rows: {} }, {}).action, 'create');
  const hash = rowHash(row);
  assert.equal(planAction(row, { rows: { 'SO-1': { hash } } }, {}).action, 'skip');
  assert.equal(
    planAction({ ...row, quantity: 9 }, { rows: { 'SO-1': { hash } } }, {}).action,
    'update',
  );
});
