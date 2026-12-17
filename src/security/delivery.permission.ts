import { definePermissionSet } from '@objectstack/spec';

/**
 * Delivery Owner — the set that may change a commitment.
 *
 * Until now every member held `allowEdit` on every object, which is fine for a
 * demo and a hole in anything real: the person who answers the phone should not
 * move a promised date. This set is the grant that says who may.
 *
 * Split by consequence, not by screen:
 *
 * - Order and Production Plan: a person who owns delivery edits both. Moving a
 *   date and re-scheduling a line is the same decision.
 * - Production Line and Product: read only. Changing capacity is a plant
 *   decision, not a delivery one, and it silently rewrites every plan that
 *   reads it.
 * - Person / Org / Appointment: read only. The appointment history is what the
 *   platform answers "who was in charge in March" from; letting the same person
 *   edit it would let them edit the answer.
 *
 * No `allowDelete` anywhere: a set that hands out delete is how a fake
 * environment becomes a lost one.
 */
export const DeliveryOwnerPermissionSet = definePermissionSet({
  name: 'order_lab_delivery_owner',
  label: 'Delivery Owner',
  description: '交付负责人：订单与计划可改，产品、产线、人事实体只读。',
  objects: {
    order_lab_order: {
      allowRead: true,
      allowCreate: true,
      allowEdit: true,
      allowDelete: false,
    },
    order_lab_production_plan: {
      allowRead: true,
      allowCreate: true,
      allowEdit: true,
      allowDelete: false,
    },
    order_lab_production_line: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_product: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_person: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_org: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_appointment: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_company: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_contact: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    order_lab_article: {
      allowRead: true,
      allowCreate: false,
      allowEdit: false,
      allowDelete: false,
    },
    // 动作账本：能改承诺日期的人可以让自己的动作留下回执、也能补偿它，
    // 但没有删除权——回执是证据，不是便签。
    order_lab_action_receipt: {
      allowRead: true,
      allowCreate: true,
      allowEdit: true,
      allowDelete: false,
    },
  },
});

export default DeliveryOwnerPermissionSet;
