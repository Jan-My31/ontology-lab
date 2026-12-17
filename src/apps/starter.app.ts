// Copyright (c) 2026 ObjectStack. Licensed under the Apache-2.0 license.

import { App } from '@objectstack/spec/ui';

/**
 * The starter's menu: the package's companies, contacts and help articles,
 * then the platform's tasks and notes, then the overview dashboard.
 *
 * Tasks and notes are the platform objects `sys_task` and `sys_note`, which
 * every environment carries; the package declares no copy of them, so
 * uninstalling it leaves every task and note in place. No entry carries a
 * label: each shows the current, localized label of what it opens.
 *
 * A package whose manifest type is 'app' holds at most one app, so this is
 * the one: to put another object in the Console, add a navigation entry for it
 * below (a 'group' entry with children nests them) rather than a second app,
 * and give it a list view — `objectstack generate view OBJECT` writes one.
 */
export const StarterApp = App.create({
  name: 'order_lab_app',
  label: 'Starter',
  icon: 'rocket',
  branding: {
    primaryColor: '#2563EB',
  },

  navigation: [
    // The five objects of the order-delivery domain, in the order a question
    // walks them: an order, the plans behind it, the capacity those plans use,
    // and the product and customer each row names.
    {
      id: 'nav_delivery',
      type: 'group',
      label: '订单交付',
      icon: 'truck',
      children: [
        { id: 'nav_orders', type: 'object', objectName: 'order_lab_order', icon: 'shopping-cart' },
        { id: 'nav_plans', type: 'object', objectName: 'order_lab_production_plan', icon: 'calendar-clock' },
        { id: 'nav_products', type: 'object', objectName: 'order_lab_product', icon: 'package' },
        { id: 'nav_lines', type: 'object', objectName: 'order_lab_production_line', icon: 'factory' },
        // 执行账本放在业务对象之后：它不是主数据，是「动作执行到哪一步」的对照表。
        { id: 'nav_receipts', type: 'object', objectName: 'order_lab_action_receipt', icon: 'scroll-text' },
      ],
    },
    {
      id: 'nav_org',
      type: 'group',
      label: '组织与任职',
      icon: 'badge-check',
      children: [
        { id: 'nav_appointments', type: 'object', objectName: 'order_lab_appointment', icon: 'badge-check' },
        { id: 'nav_persons', type: 'object', objectName: 'order_lab_person', icon: 'user' },
        { id: 'nav_orgs', type: 'object', objectName: 'order_lab_org', icon: 'building-2' },
      ],
    },
    { id: 'nav_companies', type: 'object', objectName: 'order_lab_company', icon: 'building-2' },
    { id: 'nav_contacts', type: 'object', objectName: 'order_lab_contact', icon: 'contact' },
    { id: 'nav_articles', type: 'object', objectName: 'order_lab_article', icon: 'book-open' },
    // `requiresObject` names the object again because `defineStack` refuses a
    // menu entry for an object the stack does not declare unless the entry
    // says the object comes from elsewhere — here, the platform.
    { id: 'nav_tasks', type: 'object', objectName: 'sys_task', requiresObject: 'sys_task', icon: 'square-check' },
    { id: 'nav_notes', type: 'object', objectName: 'sys_note', requiresObject: 'sys_note', icon: 'notebook-pen' },
    { id: 'nav_overview', type: 'dashboard', dashboardName: 'order_lab_overview_dashboard', icon: 'layout-dashboard' },
  ],
});
