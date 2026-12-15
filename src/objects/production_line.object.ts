import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * ProductionLine — the capacity a plan draws on.
 *
 * `daily_capacity` is what makes "调一下生产计划能不能把风险压下去" a
 * calculation instead of an opinion: a plan moved later must still fit.
 */
export const productionLine = ObjectSchema.create({
  name: 'order_lab_production_line',
  label: 'Production Line',
  pluralLabel: 'Production Lines',
  sharingModel: 'public_read_write',
  icon: 'factory',
  color: 'orange',
  nameField: 'name',
  highlightFields: ['code', 'status', 'daily_capacity'],

  fields: {
    name: Field.text({ label: 'Line Name', required: true, searchable: true, maxLength: 120 }),
    code: Field.text({ label: 'Line Code', searchable: true, maxLength: 32 }),
    status: Field.select({
      label: 'Status',
      options: [
        { label: 'Running', value: 'running', default: true, color: '#10B981' },
        { label: 'Idle', value: 'idle', color: '#6B7280' },
        { label: 'Maintenance', value: 'maintenance', color: '#EF4444' },
      ],
    }),
    daily_capacity: Field.number({ label: 'Daily Capacity (units)', min: 0 }),
    site: Field.text({ label: 'Site', maxLength: 120 }),
  },

  fieldGroups: [
    { key: 'basic', label: 'Basic', fields: ['name', 'code', 'site'] },
    { key: 'capacity', label: 'Capacity', fields: ['status', 'daily_capacity'] },
  ],
});

export default productionLine;
