import * as UI from '@objectstack/spec/ui';

/**
 * Compensate Delivery Change — 补偿动作。
 *
 * 参考 qOntology 执行中心的「补偿/回滚」语义：一条成功回执可以按 `request_key`
 * 被撤销，把订单的承诺日恢复成回执里的改前值，并在账本上留下补偿时间与原因。
 *
 * 三条约束，缺一条就不是补偿而是覆盖：
 *
 *   1. 只有 `succeeded` 的回执能补偿；`compensated` 再点一次按幂等返回，`failed`
 *      本身没写成，没有可回滚的东西。
 *   2. 订单当前的 `promised_date` 必须仍等于回执的 `after_date`。如果之后又有人
 *      改过日期，说明这次补偿会和更新的承诺打架，拒绝并让人先处理新变更。
 *   3. 回滚写入同样走订单对象校验。关闭的订单会拒绝改期，超过 14 天的反向调整
 *      若没有审批通过也会被门槛拦住——补偿不是绕过规则的旁路。
 *
 * 回滚时 `last_request_key` 写成 `<key>:undo`，这样订单自身的重复保护规则
 * （同一 key 不能再改日期）不会把回滚误判为重复请求，同时留下回滚来源。
 */
const compensateDeliveryChangeAction: UI.Action = {
  name: 'order_lab_compensate_delivery_change',
  label: '补偿撤销改期',
  objectName: 'order_lab_order',
  type: 'script',
  locations: ['record_page'],
  visible: 'record.status != "closed"',
  params: [
    {
      name: 'request_key',
      type: 'text',
      label: '要补偿的请求编号',
      required: true,
      placeholder: '失败回执上的 request_key；成功的改期才能补偿',
    },
    {
      name: 'compensation_reason',
      type: 'textarea',
      label: '补偿原因',
      required: true,
      placeholder: '写清为什么要撤销这次改期，这条会留在回执里',
    },
  ],
  description: '确定撤销「{{record.name}}」上一次改期？订单承诺日会恢复成改前日期。',
  submitText: '确认补偿',
  body: {
    language: 'js',
    capabilities: ['api.read', 'api.write', 'log'],
    timeoutMs: 15000,
    source: `
const params = ctx.input || {};
const key = String(params.request_key == null ? '' : params.request_key).trim();
const reason = String(params.compensation_reason == null ? '' : params.compensation_reason).trim();

const refuse = (code, message, status) => Object.assign(new Error(message), {
  code: code,
  status: status,
  statusCode: status,
  userMessage: message,
});

if (!key) throw refuse('VALIDATION_ERROR', '缺少要补偿的请求编号 request_key。', 400);
if (!reason) throw refuse('VALIDATION_ERROR', '缺少补偿原因 compensation_reason。', 400);

const receipts = ctx.api.object('order_lab_action_receipt');
const orders = ctx.api.object('order_lab_order');
const asDate = (v) => (v == null ? null : String(v).slice(0, 10));

const receipt = await receipts.findOne({ where: { request_key: key } });
if (!receipt) {
  throw refuse('RECEIPT_NOT_FOUND', '找不到请求 ' + key + ' 的执行回执，不能补偿没有记录的改动。', 404);
}
if (receipt.status === 'compensated') {
  return {
    ok: true,
    already_compensated: true,
    receipt_id: receipt.id,
    request_key: key,
    restored_date: asDate(receipt.before_date),
    compensated_at: receipt.compensated_at || null,
  };
}
if (receipt.status !== 'succeeded') {
  throw refuse('RECEIPT_NOT_COMPENSABLE',
    '请求 ' + key + ' 当前状态是 ' + receipt.status + '，只有执行成功的改期才能补偿。', 409);
}
if (receipt.action_name !== 'order_lab_record_delivery_change') {
  throw refuse('RECEIPT_NOT_COMPENSABLE',
    '请求 ' + key + ' 来自动作 ' + receipt.action_name + '，这个补偿动作只处理改期回执。', 409);
}

const order = await orders.findOne({ where: { id: receipt.order_ref } });
if (!order) {
  throw refuse('ORDER_NOT_FOUND', '回执指向的订单记录不存在，无法回滚。', 404);
}
if (order.status === 'closed') {
  throw refuse('ORDER_CLOSED', '订单 ' + order.name + ' 已经关闭，不能补偿改期。', 409);
}

const current = asDate(order.promised_date);
const applied = asDate(receipt.after_date);
if (current !== applied) {
  throw refuse('COMPENSATION_CONFLICT',
    '订单 ' + order.name + ' 当前承诺日是 ' + (current || '(空)') + '，不是这次改期写入的 '
      + (applied || '(空)') + '，说明之后还有更新的变更；请先处理更新的承诺，再决定是否补偿。', 409);
}

const restoreTo = asDate(receipt.before_date);
const undoKey = key + ':undo';
await orders.update({
  id: order.id,
  promised_date: restoreTo,
  change_reason: '补偿撤销改期（原请求 ' + key + '）：' + reason,
  last_request_key: undoKey,
});

const compensatedAt = new Date().toISOString();
const summary = '撤销订单 ' + order.name + ' 的改期，交付日 ' + applied + ' -> ' + (restoreTo || '(空)');
try {
  await receipts.update({
    id: receipt.id,
    status: 'compensated',
    compensated_at: compensatedAt,
    compensation_reason: reason,
    result: summary,
  });
} catch (receiptErr) {
  const message = receiptErr && receiptErr.message ? String(receiptErr.message) : String(receiptErr);
  ctx.log.error('order restored but receipt not marked compensated', { request_key: key, error: message });
  throw refuse('RECEIPT_NOT_UPDATED',
    '订单已恢复到 ' + (restoreTo || '(空)') + '，但回执标记补偿失败：' + message, 500);
}

return {
  ok: true,
  already_compensated: false,
  receipt_id: receipt.id,
  request_key: key,
  order_name: order.name,
  undone_date: applied,
  restored_date: restoreTo,
  compensated_at: compensatedAt,
};
`,
  },
  ai: {
    exposed: true,
    category: 'action',
    requiresConfirmation: true,
    description:
      '补偿撤销一次已经成功的改期：按 request_key 找到执行回执，把订单承诺交付日恢复成改前值，并在回执上记录补偿时间与原因。只有订单当前日期仍等于该次改期写入的日期时才允许。',
    paramHints: {
      request_key: { description: '要撤销的那次改期的幂等键（原回执上的 request_key）' },
      compensation_reason: { description: '补偿原因，写清为什么撤销这次改期' },
    },
  },
};

export default compensateDeliveryChangeAction;
