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
    // The idempotency key of the LAST change that touched this order. The
    // action asks the caller for one; a retry that reuses it is refused below.
    last_request_key: Field.text({ label: 'Last Request Key', maxLength: 64 }),
    // A big slip is not a write, it is a request. The date asked for lands
    // here first; the promised date only moves once somebody approves, and the
    // flow — not the caller — makes that write.
    requested_date: Field.date({ label: 'Requested Delivery' }),
    delivery_approval: Field.select({
      label: 'Approval',
      options: [
        { label: 'None', value: 'none', default: true, color: '#6B7280' },
        { label: 'Pending', value: 'pending', color: '#F59E0B' },
        { label: 'Approved', value: 'approved', color: '#10B981' },
        { label: 'Rejected', value: 'rejected', color: '#EF4444' },
      ],
    }),
  },

  fieldGroups: [
    { key: 'basic', label: 'Basic', fields: ['name', 'customer', 'product', 'quantity'] },
    { key: 'delivery', label: 'Delivery', fields: ['promised_date', 'status', 'risk', 'days_left'] },
    { key: 'audit', label: 'Change', fields: ['change_reason', 'last_request_key'] },
    { key: 'approval', label: 'Approval', fields: ['requested_date', 'delivery_approval'] },
  ],

  // A rule the engine runs on every update, whoever writes: the Console, the
  // action, a REST call, an Agent through MCP. An action's `visible` only hides
  // a button; this is what actually refuses the write.
  validations: [
    {
      name: 'order_status_lifecycle',
      label: 'Order Status Lifecycle',
      description: 'A settled order stays settled: closed is final, and nothing skips the line.',
      type: 'state_machine',
      field: 'status',
      message: '订单 {{ record.name }} 的状态不能从当前状态改成 {{ record.status }}。',
      // Initial states gate INSERT. Transitions gate every update, whoever
      // writes it.
      initialStates: ['open', 'in_production'],
      transitions: {
        open: ['in_production', 'closed'],
        in_production: ['shipped', 'closed'],
        shipped: ['closed'],
        closed: [],
      },
    },
    {
      // Retry protection on the write path. A caller that repeats a change
      // carries the same key; the record already holds it, so the second
      // write is refused instead of applied twice.
      name: 'delivery_change_is_idempotent',
      label: 'One delivery change per request key',
      description: 'Repeating a change with a key the record already carries is refused.',
      type: 'script',
      events: ['update'],
      severity: 'error',
      message: '这次改期已经提交过（request_key 重复），不会重复执行。',
      condition: 'record.promised_date != previous.promised_date'
        + ' && record.last_request_key != null'
        + ' && record.last_request_key == previous.last_request_key',
    },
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
    {
      // The line the platform draws for a large slip: no approval, no write.
      // Each hop stays cheap (a week of re-planning), each leap is a decision
      // somebody signs. `delivery_approval` is the pass the flow writes only
      // after an approver says yes.
      name: 'big_slip_needs_approval',
      label: 'Over two weeks needs approval',
      description: 'A promised date moved more than 14 days later needs an approved request.',
      type: 'script',
      events: ['update'],
      severity: 'error',
      message: '往后推超过 14 天要先走审批：订单 {{ record.name }} 这一笔还没有获批。',
      condition: 'record.promised_date != previous.promised_date'
        + ' && record.promised_date != null'
        + ' && previous.promised_date != null'
        + ' && daysBetween(previous.promised_date, record.promised_date) > 14'
        + ' && record.delivery_approval != "approved"',
    },
  ],

  // An order's record page lists the plans behind it — the relation the
  // delivery-risk question actually walks.
  relatedLists: [
    { list: 'order_lab_production_plan', columns: ['name', 'production_line', 'planned_finish', 'status'] },
  ],
});

export default order;
