import { ObjectSchema, Field } from '@objectstack/spec/data';

/**
 * Order — one commitment to deliver a product to a customer by a date.
 *
 * The object every other layer reads: the list a salesperson opens, the row
 * an Agent queries, the record the risk formula reads, and the record the
 * delivery-date action writes. Same object in all four places, on purpose.
 */
export const order = ObjectSchema.create({
  name: 'order_lab_order',
  label: 'Order',
  pluralLabel: 'Orders',
  sharingModel: 'public_read_write',
  icon: 'shopping-cart',
  color: 'blue',
  nameField: 'name',
  highlightFields: ['customer', 'product', 'promised_date', 'status', 'risk'],

  fields: {
    name: Field.text({ label: 'Order No.', required: true, searchable: true, maxLength: 64 }),
    customer: Field.lookup('order_lab_company', { label: 'Customer' }),
    product: Field.lookup('order_lab_product', { label: 'Product' }),
    quantity: Field.number({ label: 'Quantity', min: 1 }),
    promised_date: Field.date({ label: 'Promised Delivery' }),
    status: Field.select({
      label: 'Status',
      options: [
        { label: 'Open', value: 'open', default: true, color: '#6B7280' },
        { label: 'In Production', value: 'in_production', color: '#3B82F6' },
        { label: 'Shipped', value: 'shipped', color: '#10B981' },
        { label: 'Closed', value: 'closed', color: '#111827' },
      ],
    }),
    risk: Field.select({
      label: 'Delivery Risk',
      options: [
        { label: 'Low', value: 'low', default: true, color: '#10B981' },
        { label: 'Medium', value: 'medium', color: '#F59E0B' },
        { label: 'High', value: 'high', color: '#EF4444' },
      ],
    }),
    // The one calculation this object owns: how many days are left before
    // the promise. A formula, not an Agent guess, because it is arithmetic.
    days_left: Field.formula({
      label: 'Days to Promise',
      expression: 'daysBetween(today(), record.promised_date)',
      returnType: 'number',
    }),
    // A declarative action's params are object fields, not free-form dialog
    // keys — asking for a reason in the dialog means the object keeps one.
    change_reason: Field.textarea({ label: 'Last Change Reason' }),
  },

  fieldGroups: [
    { key: 'basic', label: 'Basic', fields: ['name', 'customer', 'product', 'quantity'] },
    { key: 'delivery', label: 'Delivery', fields: ['promised_date', 'status', 'risk', 'days_left'] },
    { key: 'audit', label: 'Change', fields: ['change_reason'] },
  ],

  // A rule the engine runs on every update, whoever writes: the Console, the
  // action, a REST call, an Agent through MCP. An action's `visible` only hides
  // a button; this is what actually refuses the write.
  validations: [
    {
      name: 'closed_order_delivery_locked',
      label: 'Closed order keeps its date',
      description: 'A closed order is a settled commitment: no write may move its promised date.',
      type: 'script',
      events: ['update'],
      severity: 'error',
      message: '订单 {{ record.name }} 已经关闭，交付日期不能再改。',
      condition: 'record.status == "closed" && record.promised_date != previous.promised_date',
    },
  ],

  // An order's record page lists the plans behind it — the relation the
  // delivery-risk question actually walks.
  relatedLists: [
    { list: 'order_lab_production_plan', columns: ['name', 'production_line', 'planned_finish', 'status'] },
  ],
});

export default order;
