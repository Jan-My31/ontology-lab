import * as UI from '@objectstack/spec/ui';

/**
 * Record Delivery Change — 幂等改期动作（脚本动作 + 执行账本）。
 *
 * 与 `order_lab_update_delivery_date` 的差别：那条是声明式动作，平台替你做一次
 * update，重试保护只靠订单上的 `last_request_key` 规则——同一请求第二次进来会
 * 被当成「重复写入」拒绝，调用方拿不到原回执，也说不清上次到底成没成。
 *
 * 这条把「一次请求」当成一个可追踪的执行单元，参考 qOntology 执行中心的形状：
 *
 *   1. 先按 `request_key` 查账本 `order_lab_action_receipt`；
 *      - 已成功：同日期重试直接返回原回执，**不再写订单**（真正幂等，而不是被拒）；
 *        同一编号拿来做另一笔不同日期的改期则拒绝（编号被复用），避免静默吞掉新请求；
 *      - 已补偿：拒绝，一个被撤销的请求不能借同一个编号复活；
 *      - 执行中：若订单上已是这次请求的值（上次写完订单但回执没落），修账本后返回；
 *        否则说明另一个调用正在执行，拒绝并发重入。
 *   2. 没有账本就先落一条 `running` 回执，再走 `ctx.api.object('order_lab_order').update`
 *      写订单——写路径仍受对象校验（关闭锁定、14 天审批门槛、状态机）与权限约束。
 *   3. 写成功把回执置 `succeeded`，写失败置 `failed` 并保留失败原因后把原错误抛出。
 *      失败回执不放进事务里，因为失败留痕本身就是要留下来的东西。
 *
 * 回执号 `external_ref` 由 `crypto.uuid` 生成。本期没有真实 ERP 回调，这个字段
 * 占的是「外部副作用必须留一个能对账的编号」的位置。
 */
const recordDeliveryChangeAction: UI.Action = {
  name: 'order_lab_record_delivery_change',
  label: '改交付日期（幂等回执）',
  objectName: 'order_lab_order',
  type: 'script',
  locations: ['record_page', 'record'],
  visible: 'record.status != "closed"',
  params: [
    {
      name: 'request_key',
      type: 'text',
      label: '请求编号',
      required: true,
      placeholder: '一次改期一个唯一值；重试沿用同一个值会返回原回执，不会再写一次',
    },
    {
      name: 'promised_date',
      type: 'date',
      label: '新的交付日期',
      required: true,
    },
    {
      name: 'change_reason',
      type: 'textarea',
      label: '变更原因',
      required: true,
      placeholder: '写清客户或产能上的原因，这条会留在订单与回执里',
    },
  ],
  description:
    '确定把「{{record.name}}」的交付日期改掉？每次请求都会在执行回执里留一条账本。',
  submitText: '确认修改',
  body: {
    language: 'js',
    capabilities: ['api.read', 'api.write', 'log', 'crypto.uuid'],
    timeoutMs: 15000,
    source: `
const params = ctx.input || {};
const key = String(params.request_key == null ? '' : params.request_key).trim();
const newDate = String(params.promised_date == null ? '' : params.promised_date).trim();
const reason = String(params.change_reason == null ? '' : params.change_reason).trim();
const orderId = ctx.recordId || params.recordId;

const refuse = (code, message, status) => Object.assign(new Error(message), {
  code: code,
  status: status,
  statusCode: status,
  userMessage: message,
});

if (!key) throw refuse('VALIDATION_ERROR', '缺少请求编号 request_key。', 400);
if (key.length > 64) throw refuse('VALIDATION_ERROR', '请求编号不能超过 64 个字符。', 400);
if (!/^\\d{4}-\\d{2}-\\d{2}$/.test(newDate)) {
  throw refuse('VALIDATION_ERROR', '交付日期必须是 YYYY-MM-DD 格式。', 400);
}
if (!reason) throw refuse('VALIDATION_ERROR', '缺少变更原因 change_reason。', 400);
if (!orderId) throw refuse('VALIDATION_ERROR', '这个动作必须针对一张订单记录调用。', 400);

const receipts = ctx.api.object('order_lab_action_receipt');
const orders = ctx.api.object('order_lab_order');
const asDate = (v) => (v == null ? null : String(v).slice(0, 10));

const answerFromReceipt = (receipt, idempotent) => ({
  ok: true,
  idempotent: idempotent,
  receipt_id: receipt.id,
  request_key: receipt.request_key,
  external_ref: receipt.external_ref || null,
  order_name: receipt.order_name || null,
  before_date: asDate(receipt.before_date),
  after_date: asDate(receipt.after_date),
  attempt: receipt.attempt || 1,
  status: receipt.status,
});

let existing = await receipts.findOne({ where: { request_key: key } });

if (existing) {
  // 同一个编号只能代表同一次改期。日期对不上就是编号被拿去做了另一笔请求，
  // 不能悄悄返回旧回执把新请求吞掉，也不能拿旧编号再写一次。
  if (asDate(existing.after_date) !== newDate) {
    throw refuse('IDEMPOTENCY_KEY_REUSED',
      '请求编号 ' + key + ' 已经用于交付日 ' + (asDate(existing.after_date) || '(空)')
        + '，与这次请求的 ' + newDate + ' 不一致；同一个编号只能代表同一次改期，请换一个新的请求编号。', 409);
  }
  if (existing.status === 'succeeded') {
    ctx.log.info('idempotent replay returns original receipt', { request_key: key });
    return answerFromReceipt(existing, true);
  }
  if (existing.status === 'compensated') {
    throw refuse('REQUEST_KEY_COMPENSATED',
      '请求 ' + key + ' 已经被补偿撤销，不能用同一个编号再执行一次；请换一个新的请求编号。', 409);
  }
  if (existing.status === 'running') {
    const probe = await orders.findOne({ where: { id: existing.order_ref || orderId } });
    if (probe && probe.last_request_key === key && asDate(probe.promised_date) === asDate(existing.after_date)) {
      await receipts.update({ id: existing.id, status: 'succeeded', error: null });
      ctx.log.warn('repaired stale running receipt after a previous partial write', { request_key: key });
      return answerFromReceipt(Object.assign({}, existing, { status: 'succeeded', error: null }), true);
    }
    throw refuse('REQUEST_IN_PROGRESS',
      '请求 ' + key + ' 正在执行中，等它结束或稍后用同一个编号重试。', 409);
  }
}

const order = await orders.findOne({ where: { id: orderId } });
if (!order) throw refuse('ORDER_NOT_FOUND', '找不到订单记录 ' + orderId + '。', 404);
if (order.status === 'closed') {
  throw refuse('ORDER_CLOSED', '订单 ' + order.name + ' 已经关闭，交付日期不能再改。', 409);
}

const beforeDate = asDate(order.promised_date);
const externalRef = 'RCPT-' + ctx.crypto.randomUUID().replace(/-/g, '').slice(0, 12).toUpperCase();
const actionName = 'order_lab_record_delivery_change';

let receiptId;
let attempt = 1;

if (existing) {
  attempt = (Number(existing.attempt) || 1) + 1;
  await receipts.update({
    id: existing.id,
    status: 'running',
    error: null,
    attempt: attempt,
    order_ref: orderId,
    order_name: order.name,
    before_date: beforeDate,
    after_date: newDate,
    change_reason: reason,
    external_ref: externalRef,
  });
  receiptId = existing.id;
} else {
  try {
    const created = await receipts.insert({
      request_key: key,
      action_name: actionName,
      order_ref: orderId,
      order_name: order.name,
      status: 'running',
      before_date: beforeDate,
      after_date: newDate,
      change_reason: reason,
      external_ref: externalRef,
      attempt: 1,
    });
    receiptId = created && (created.id || created._id || (created.record && created.record.id));
  } catch (insertErr) {
    // 并发下两个请求都走到了 insert：唯一索引只会放一个进去。
    // 输掉的一方读回赢家的回执，如果对方已成功就按幂等返回。
    const raced = await receipts.findOne({ where: { request_key: key } });
    if (raced && raced.status === 'succeeded') return answerFromReceipt(raced, true);
    throw insertErr;
  }
}

if (!receiptId) {
  const reread = await receipts.findOne({ where: { request_key: key } });
  receiptId = reread && reread.id;
}
if (!receiptId) throw refuse('RECEIPT_NOT_RECORDED', '动作回执没有落库，未写订单。', 500);

try {
  await orders.update({
    id: orderId,
    promised_date: newDate,
    change_reason: reason,
    last_request_key: key,
  });
} catch (writeErr) {
  const message = writeErr && writeErr.message ? String(writeErr.message) : String(writeErr);
  try {
    await receipts.update({ id: receiptId, status: 'failed', error: message });
  } catch (_) {
    // 回执落失败原因本身失败时，保留原写错误给调用方。
  }
  ctx.log.warn('delivery change refused, receipt marked failed', { request_key: key, error: message });
  throw writeErr;
}

const summary = '订单 ' + order.name + ' 交付日 ' + (beforeDate || '(空)') + ' -> ' + newDate
  + '，回执 ' + externalRef + (attempt > 1 ? '（第 ' + attempt + ' 次尝试）' : '');
try {
  await receipts.update({ id: receiptId, status: 'succeeded', result: summary, error: null });
} catch (_) {
  // 订单已经写入成功；回执留在 running，下一次重放会走自修复分支把它改成 succeeded。
  ctx.log.warn('order written but receipt not marked succeeded', { request_key: key, receipt_id: receiptId });
}

return {
  ok: true,
  idempotent: false,
  receipt_id: receiptId,
  request_key: key,
  external_ref: externalRef,
  order_name: order.name,
  before_date: beforeDate,
  after_date: newDate,
  attempt: attempt,
  status: 'succeeded',
};
`,
  },
  ai: {
    exposed: true,
    category: 'action',
    requiresConfirmation: true,
    description:
      '幂等改期：把一个订单的承诺交付日期改成新日期并写变更原因。每次调用必须带唯一的 request_key；用同一个 request_key 重试会返回首次执行的回执，不会重复写订单。超过 14 天的顺延仍会被审批门槛拒绝。',
    paramHints: {
      request_key: {
        description: '这次改期的幂等键（唯一值）。重试沿用原值会返回原回执而不是再写一次',
      },
      promised_date: { description: '新的承诺交付日期，ISO 日期 YYYY-MM-DD' },
      change_reason: { description: '变更原因，写清客户侧或产能侧的依据' },
    },
  },
};

export default recordDeliveryChangeAction;
