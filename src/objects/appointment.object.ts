import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * Appointment — 一次任职。这是「谁在什么时候是什么角色」的唯一出处。
 *
 * 文档只说「当时」是什么，所以文档进不了这个问题的答案。
 * 答案在这里：valid_from / valid_to 构成一个左闭右开的区间，
 * 查询带上一个 as-of 日期，落在这个区间里的那条才是当天的答案。
 */
export const appointment = ObjectSchema.create({
  name: 'order_lab_appointment',
  label: 'Appointment',
  pluralLabel: 'Appointments',
  sharingModel: 'public_read_write',
  icon: 'badge-check',
  color: 'amber',
  nameField: 'name',
  highlightFields: ['person', 'org', 'duty', 'valid_from', 'valid_to'],

  fields: {
    name: Field.text({ label: '任职标识', required: true, searchable: true, maxLength: 120 }),
    person: Field.lookup('order_lab_person', { label: '人' }),
    org: Field.lookup('order_lab_org', { label: '机构' }),
    duty: Field.text({ label: '职务', searchable: true, maxLength: 40 }),

    // 事实的有效期。valid_to 为空 = 仍在任。
    valid_from: Field.date({ label: '生效日' }),
    valid_to: Field.date({ label: '卸任日（空=在任）' }),

    // 仍在任的标记，交给运行时算，不靠人填。
    is_current: Field.formula({
      label: '在任',
      expression: 'record.valid_to == null',
      returnType: 'boolean',
    }),

    // 证据：这条事实是从哪份文件里读出来的，那份文件是哪天的说法。
    source_doc: Field.text({ label: '来源文件', maxLength: 200 }),
    doc_date: Field.date({ label: '文件成文日' }),
  },

  fieldGroups: [
    { key: 'who', label: '人与机构', fields: ['name', 'person', 'org', 'duty'] },
    { key: 'when', label: '有效期', fields: ['valid_from', 'valid_to', 'is_current'] },
    { key: 'evidence', label: '证据', fields: ['source_doc', 'doc_date'] },
  ],

  validations: [
    {
      name: 'valid_to_after_from',
      label: '卸任日必须晚于生效日',
      description: '区间反了就说明录错了，别让它进库。',
      type: 'script',
      events: ['insert', 'update'],
      severity: 'error',
      message: '{{ record.name }} 的卸任日不能早于生效日。',
      condition: 'record.valid_to != null && record.valid_from != null && record.valid_to < record.valid_from',
    },
  ],
});

export default appointment;
