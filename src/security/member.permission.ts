// Copyright (c) 2026 ObjectStack. Licensed under the Apache-2.0 license.

// What every member may do with the companies, contacts and help articles.
// One of two sets, because the platform keeps two decisions apart: what every
// member of the organization may do (this file), and who may take the data
// out (`permission-sets.ts`).
//
// The set's name carries this project's namespace, like the objects it grants:
// scaffolding renamed it from the template's own.

import { definePermissionSet } from '@objectstack/spec';

/**
 * What every signed-in member may do: read, add and edit companies, contacts
 * and help articles.
 *
 * `isDefault: true` gives this set to every signed-in member, so a colleague
 * the owner invites opens the companies and contacts with no grant of their
 * own. A project made from the Starter binds it when the app boots; an
 * environment that installs the Starter as a package asks the installer once
 * (on hosted ObjectOS, the install box that is checked by default) and binds
 * it then. Without it a member holds none of these objects: the menu shows
 * only the platform's Tasks and Notes, and opening a company answers that the
 * object does not exist or is not theirs to see.
 *
 * It grants no delete and no export: a set every member holds may not carry
 * either, and the platform refuses one that does. Deleting is left to the
 * built-in administrator sets; exporting is the set in `permission-sets.ts`.
 *
 * An object you add is not in this set until you add it here: `objectstack
 * generate object` prints the entry to add.
 */
export const StarterMemberPermissionSet = definePermissionSet({
  name: 'order_lab_member',
  label: 'Starter Member',
  description: 'Reads, adds and edits companies, contacts and help articles.',
  isDefault: true,
  objects: {
    order_lab_company: { allowRead: true, allowCreate: true, allowEdit: true },
    order_lab_contact: { allowRead: true, allowCreate: true, allowEdit: true },
    order_lab_article: { allowRead: true, allowCreate: true, allowEdit: true },
    // Moving a commitment is not what every member may do. Reading is: the
    // order list is the shared picture of what we promised. Editing needs the
    // Delivery Owner set, granted to a person (see delivery.permission.ts).
    order_lab_order: { allowRead: true, allowCreate: false, allowEdit: false },
    order_lab_product: { allowRead: true, allowCreate: false, allowEdit: false },
    order_lab_production_plan: { allowRead: true, allowCreate: false, allowEdit: false },
    order_lab_production_line: { allowRead: true, allowCreate: false, allowEdit: false },
    // The time-aware objects: reading them is what a member needs to answer
    // "who held this job in March"; editing is how a leaving date gets fixed.
    order_lab_person: { allowRead: true, allowCreate: true, allowEdit: true },
    order_lab_org: { allowRead: true, allowCreate: true, allowEdit: true },
    order_lab_appointment: { allowRead: true, allowCreate: true, allowEdit: true },
    // 执行回执是只读账本：谁能读订单谁就能读它；写入只由动作脚本做，
    // 人工改账本等于改审计结论。
    order_lab_action_receipt: { allowRead: true, allowCreate: false, allowEdit: false },
  },
});
