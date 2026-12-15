import { definePosition } from '@objectstack/spec';

/**
 * Delivery Head — one position that carries two things at once.
 *
 * A position is where the platform keeps "this job, whoever holds it": it
 * grants permission sets, and an approval node can name it as the approver. So
 * the same declaration answers both questions a real deployment asks — who may
 * move a promised date, and who signs off on moving it a month out.
 *
 * Nobody is named here. Who holds it is a row in `sys_user_position`, which is
 * what makes this survive a staff change: the flow does not know the person,
 * only the job.
 */
export const deliveryHeadPosition = definePosition({
  name: 'order_lab_delivery_head',
  label: '交付负责人',
  description: '对订单承诺负责：可改订单与生产计划，并审批超过两周的延期申请。',
  permissionSets: ['order_lab_delivery_owner'],
  // Someone can hand this on while on leave; the platform records the delegate.
  delegatable: true,
});

export default deliveryHeadPosition;
