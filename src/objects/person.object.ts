import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * Person — 一个自然人，不带任何职务。
 * 职务放在 Appointment 上，因为同一个人在不同时间、不同机构担任的角色不同。
 */
export const person = ObjectSchema.create({
  name: 'order_lab_person',
  label: 'Person',
  pluralLabel: 'People',
  sharingModel: 'public_read_write',
  icon: 'user',
  color: 'teal',
  nameField: 'name',
  highlightFields: ['name', 'note'],

  fields: {
    name: Field.text({ label: '姓名', required: true, searchable: true, maxLength: 64 }),
    note: Field.text({ label: '备注', maxLength: 200 }),
  },

  fieldGroups: [{ key: 'basic', label: '基本信息', fields: ['name', 'note'] }],
});

export default person;
