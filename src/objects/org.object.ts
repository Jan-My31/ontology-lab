import { ObjectSchema, Field } from '@objectstack/spec/data';

/** Org — 机构。任职关系的另一端。 */
export const org = ObjectSchema.create({
  name: 'order_lab_org',
  label: 'Organization',
  pluralLabel: 'Organizations',
  sharingModel: 'public_read_write',
  icon: 'building-2',
  color: 'purple',
  nameField: 'name',
  highlightFields: ['name', 'org_type', 'city'],

  fields: {
    name: Field.text({ label: '机构名称', required: true, searchable: true, maxLength: 120 }),
    org_type: Field.select({
      label: '类型',
      options: [
        { label: '银行', value: 'bank', default: true },
        { label: '分行', value: 'branch' },
        { label: '企业', value: 'company' },
      ],
    }),
    city: Field.text({ label: '城市', maxLength: 40 }),
  },

  fieldGroups: [{ key: 'basic', label: '基本信息', fields: ['name', 'org_type', 'city'] }],
});

export default org;
