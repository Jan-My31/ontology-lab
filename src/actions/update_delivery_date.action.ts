import * as UI from '@objectstack/spec/ui';

/**
 * Update Delivery Date — the one write an AI is allowed to make on an order,
 * and only inside the bounds below.
 *
 * The smallest honest version of controlled execution: a precondition the
 * platform evaluates (`visible`), a dialog that asks for the new date and a
 * reason (`params`), a confirmation sentence the user must accept
 * (`confirmText`), and the platform writing the record as the signed-in user —
 * so object validation and the caller's own permissions apply exactly as they
 * do to a manual edit. No handler, no shell around the database.
 */
const updateDeliveryDateAction: UI.Action = {
  name: 'order_lab_update_delivery_date',
  label: '改交付日期',
  objectName: 'order_lab_order',
  operation: 'update',
  params: [
    { field: 'promised_date', label: '新的交付日期', required: true },
    {
      field: 'change_reason',
      label: '变更原因',
      required: true,
      placeholder: '写清客户或产能上的原因，这条会留在记录里',
    },
  ],
  // A closed order has nothing to move: the platform hides the action instead
  // of refusing it after the click, so an Agent never sees an action it cannot
  // complete.
  visible: 'record.status != "closed"',
  // With params, the dialog is the confirmation: the question belongs in
  // `description` (it renders under the dialog's title). A `confirmText` here
  // would stack a second dialog for one decision, and `validate` refuses it.
  description: '确定把「{{record.name}}」的交付日期改掉？客户与生产计划都会看到这次变更。',
  submitText: '确认修改',
  // The AGENT-facing contract, and the switch that puts the action on the MCP
  // server's tool list. An action an app declares is not exposed to AI callers
  // until it says so here — the platform's default is "human clicks only".
  ai: {
    exposed: true,
    category: 'action',
    requiresConfirmation: true,
    description:
      '把某一个订单的承诺交付日期改成新日期，并写明变更原因。只在客户已确认、或产能可以支撑时才调用；不要用它绕开审批。',
    paramHints: {
      promised_date: { description: '新的承诺交付日期，ISO 日期，不能早于今天' },
      change_reason: { description: '变更原因，写清客户侧或产能侧的依据' },
    },
  },
  locations: ['record_page', 'record'],
};

export default updateDeliveryDateAction;
