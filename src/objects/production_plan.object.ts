import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * ProductionPlan — when one order's quantity comes off one line.
 *
 * The join between an order and the capacity behind it. Moving an order's
 * promised date is only safe if this row can move with it.
 */
export const productionPlan = ObjectSchema.create({
  name: 'order_lab_production_plan',
  label: 'Production Plan',
  pluralLabel: 'Production Plans',
  sharingModel: 'public_read_write',
  icon: 'calendar-clock',
  color: 'teal',
  nameField: 'name',
  highlightFields: ['order', 'production_line', 'planned_finish', 'status'],

  fields: {
    name: Field.text({ label: 'Plan Name', required: true, maxLength: 120 }),
    order: Field.lookup('order_lab_order', { label: 'Order' }),
    production_line: Field.lookup('order_lab_production_line', { label: 'Production Line' }),
    planned_finish: Field.date({ label: 'Planned Finish' }),
    quantity: Field.number({ label: 'Quantity', min: 0 }),
    status: Field.select({
      label: 'Status',
      options: [
        { label: 'Planned', value: 'planned', default: true, color: '#6B7280' },
        { label: 'In Progress', value: 'in_progress', color: '#3B82F6' },
        { label: 'Done', value: 'done', color: '#10B981' },
        { label: 'Delayed', value: 'delayed', color: '#EF4444' },
      ],
    }),
  },

  fieldGroups: [
    { key: 'basic', label: 'Basic', fields: ['name', 'order', 'production_line'] },
    { key: 'schedule', label: 'Schedule', fields: ['planned_finish', 'quantity', 'status'] },
  ],
});

export default productionPlan;
