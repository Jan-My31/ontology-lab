import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * Action Receipt — 一次业务动作的执行回执。
 *
 * 参考 qOntology 的「执行中心」形状：每次动作执行落一条账本，记录请求编号、
 * 动作、对象、改前/改后值、外部回执号、状态与失败原因。幂等键在 write 之前
 * 先查这张表：同一个 request_key 第二次进来直接返回原回执，不会再写一次订单。
 *
 * 状态机：running → succeeded → compensated；running → failed。
 * 失败也留痕，是这张表和审计日志的分工：审计回答「谁改了什么」，账本回答
 * 「这次请求执行到哪一步、能不能重试、有没有被补偿」。
 */
export const actionReceipt = ObjectSchema.create({
  name: 'order_lab_action_receipt',
  label: 'Action Receipt',
  pluralLabel: 'Action Receipts',
  sharingModel: 'public_read_write',
  icon: 'scroll-text',
  color: 'gray',
  nameField: 'request_key',
  highlightFields: ['request_key', 'action_name', 'order_name', 'status', 'after_date'],

  fields: {
    // 幂等键：全局唯一。一次意图一个编号，重试沿用同一个编号。
    request_key: Field.text({
      label: '请求编号',
      required: true,
      unique: true,
      searchable: true,
      maxLength: 64,
    }),
    action_name: Field.text({ label: '动作', required: true, maxLength: 100 }),
    order_ref: Field.text({ label: '订单记录 ID', maxLength: 64 }),
    order_name: Field.text({ label: '订单号', maxLength: 64, searchable: true }),

    status: Field.select({
      label: '执行状态',
      options: [
        { label: '执行中', value: 'running', default: true, color: '#6B7280' },
        { label: '已成功', value: 'succeeded', color: '#10B981' },
        { label: '已失败', value: 'failed', color: '#EF4444' },
        { label: '已补偿', value: 'compensated', color: '#F59E0B' },
      ],
    }),

    before_date: Field.date({ label: '改前承诺日' }),
    after_date: Field.date({ label: '改后承诺日' }),
    change_reason: Field.textarea({ label: '变更原因' }),

    // 外部系统回执号。本期没有真实 ERP 回调，回执号由脚本按请求编号生成，
    // 用来演示「动作有外部副作用时，回执必须留在能重放的地方」。
    external_ref: Field.text({ label: '外部回执号', maxLength: 80 }),
    result: Field.textarea({ label: '执行结果' }),
    error: Field.textarea({ label: '失败原因' }),
    attempt: Field.number({ label: '尝试次数', min: 1 }),

    compensated_at: Field.datetime({ label: '补偿时间' }),
    compensation_reason: Field.textarea({ label: '补偿原因' }),
  },

  fieldGroups: [
    { key: 'identity', label: '请求', fields: ['request_key', 'action_name', 'order_name', 'status'] },
    { key: 'change', label: '改期内容', fields: ['before_date', 'after_date', 'change_reason'] },
    { key: 'execution', label: '执行回执', fields: ['external_ref', 'result', 'error', 'attempt'] },
    { key: 'compensation', label: '补偿', fields: ['compensated_at', 'compensation_reason'] },
  ],

  validations: [
    {
      // 补偿记录必须同时有时间和原因，不留半个补偿态。
      name: 'compensation_is_complete',
      label: '补偿要写全',
      description: '状态是 compensated 时，补偿时间与原因都不能为空。',
      type: 'script',
      events: ['update'],
      severity: 'error',
      message: '标记为已补偿时必须填写补偿原因与补偿时间。',
      condition:
        'record.status == "compensated" && (record.compensated_at == null || record.compensation_reason == null)',
    },
  ],
});

export default actionReceipt;
