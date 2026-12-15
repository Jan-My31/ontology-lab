import * as UI from '@objectstack/spec/ui';

/**
 * Request Delivery Extension — what an AI is allowed to do about a big slip.
 *
 * The write this action makes is small on purpose: it records the date being
 * asked for and marks the order `pending`. It does NOT move the promised date.
 * The promised date can only move with `delivery_approval == 'approved'`, and
 * only the approval flow writes that — so the Agent can raise a request and
 * has no path to grant it.
 */
const requestDeliveryExtensionAction: UI.Action = {
  name: 'order_lab_request_delivery_extension',
  label: '申请延期',
  objectName: 'order_lab_order',
  operation: 'update',
  // Record page next to the record it asks about; `visible` hides it on a
  // closed order the same way the direct edit is hidden.
  locations: ['record_page'],
  params: [
    { field: 'requested_date', label: '申请的新交付日', required: true },
    {
      field: 'change_reason',
      label: '延期原因',
      required: true,
      placeholder: '写明客户侧或产能侧的依据，审批人只看这一段',
    },
  ],
  // The pass marker is not a param: a caller that could set it could approve
  // itself. The action stamps `pending`, the flow stamps the rest.
  patch: { delivery_approval: 'pending' },
  visible: 'record.status != "closed"',
  description: '提交后交给审批人，批下来承诺日期才会改。',
  submitText: '提交审批',
  ai: {
    exposed: true,
    category: 'action',
    requiresConfirmation: true,
    description:
      '为某一个订单申请把承诺交付日往后推，并写明原因。只会生成一条待审批的申请，不会直接改承诺日期；审批通过后由流程写入。',
    paramHints: {
      requested_date: { description: '希望改到的新交付日，ISO 日期' },
      change_reason: { description: '延期原因，写清客户侧或产能侧的依据' },
    },
  },
};

export default requestDeliveryExtensionAction;
