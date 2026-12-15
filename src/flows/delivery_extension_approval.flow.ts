import { defineFlow } from '@objectstack/spec';

/**
 * Delivery Extension Approval — the only path that moves a promised date a
 * long way out.
 *
 * Shape of the bargain: the requester (a person, or an Agent through MCP)
 * writes `delivery_approval = pending` plus the date it wants. This flow picks
 * that up, parks on the approval node, and — only after a decision — writes the
 * promised date and the pass marker in one update. The object rule
 * `big_slip_needs_approval` refuses every other route into a big slip, so the
 * approver is not a convention, they are the only way through.
 */
export const deliveryExtensionApprovalFlow = defineFlow({
  name: 'order_lab_delivery_extension_approval',
  label: 'Delivery Extension Approval',
  description: '订单申请延期走后，等审批人决定；批了才改承诺日期。',
  type: 'record_change',
  status: 'active',
  nodes: [
    {
      id: 'start',
      type: 'start',
      label: 'On Order Update',
      position: { x: 0, y: 0 },
      // Launch only on the edge INTO pending, and only when a date was asked
      // for: without the second half, the write this flow makes (which stamps
      // `approved`) would launch it again.
      config: {
        objectName: 'order_lab_order',
        triggerType: 'record-after-update',
        condition: 'record.delivery_approval == "pending" && previous.delivery_approval != "pending" && record.requested_date != null',
      },
    },
    {
      id: 'delivery_review',
      type: 'approval',
      label: '交付负责人审批',
      position: { x: 0, y: 140 },
      config: {
        // One named approver, not a role: the fake-environment has one account.
        // A real deployment names a position and the directory resolves who
        // holds it today.
        approvers: [{ type: 'user', value: 'ZtVBchmnRrNXHpIZqJe1cMHa4d9QfeeA' }],
        behavior: 'first_response',
        lockRecord: true,
        // The plugin writes this field on approve / reject, so a reader (and
        // the object rule) can tell a passed request from a pending one.
        approvalStatusField: 'delivery_approval',
      },
    },
    {
      id: 'apply_date',
      type: 'update_record',
      label: '写入新的承诺日期',
      position: { x: -140, y: 300 },
      config: {
        objectName: 'order_lab_order',
        filter: { id: { dialect: 'cel', source: 'record.id' } },
        fields: {
          promised_date: { dialect: 'cel', source: 'record.requested_date' },
          delivery_approval: 'approved',
        },
      },
    },
    {
      id: 'mark_rejected',
      type: 'update_record',
      label: '标记为已拒绝',
      position: { x: 160, y: 300 },
      config: {
        objectName: 'order_lab_order',
        filter: { id: { dialect: 'cel', source: 'record.id' } },
        fields: { delivery_approval: 'rejected' },
      },
    },
    { id: 'approved_end', type: 'end', label: '已批准并写入' },
    { id: 'rejected_end', type: 'end', label: '已拒绝，日期不动' },
  ],
  edges: [
    { id: 'e1', source: 'start', target: 'delivery_review' },
    { id: 'e2', source: 'delivery_review', target: 'apply_date', label: 'approve' },
    { id: 'e3', source: 'delivery_review', target: 'mark_rejected', label: 'reject' },
    { id: 'e4', source: 'apply_date', target: 'approved_end' },
    { id: 'e5', source: 'mark_rejected', target: 'rejected_end' },
  ],
});

export default deliveryExtensionApprovalFlow;
