// Copyright (c) 2026 ObjectStack. Licensed under the Apache-2.0 license.

import { defineSeed } from '@objectstack/spec/data';
import { Company } from '../objects/company.object.js';
import { Contact } from '../objects/contact.object.js';
import { order } from '../objects/order.object.js';
import { product } from '../objects/product.object.js';
import { productionLine } from '../objects/production_line.object.js';
import { productionPlan } from '../objects/production_plan.object.js';
import { articles } from './articles.js';
import { person } from '../objects/person.object.js';
import { org } from '../objects/org.object.js';
import { appointment } from '../objects/appointment.object.js';

// Sample data, so the menu, the boards and the dashboard have something to
// show on first open; the help articles are in `articles.ts`. Business data:
// no `mode`, so a replay (each boot, an install or upgrade) inserts a missing
// row and leaves an existing one as the organization left it. Delete the rows,
// or a seed and its export line below, when they are no longer wanted.
//
// Each seed is exported on its own: the config hands every export of this
// file to `data`, so a seed exported here is loaded.


// ── 时效实验：两个「当时最新」的文件，两位都叫行长 ──────────────────────
const orgs = defineSeed(org, {
  externalId: 'name',
  records: [
    { name: '济南城商银行', org_type: 'bank', city: '济南' },
  ],
});

const people = defineSeed(person, {
  externalId: 'name',
  records: [
    { name: '张维明', note: '2021 年起任行长' },
    { name: '李振国', note: '2026 年 9 月到任' },
    { name: '王琳', note: '分管零售' },
  ],
});

const appointments = defineSeed(appointment, {
  externalId: 'name',
  records: [
    {
      name: '张维明@济南城商银行 行长',
      person: '张维明', org: '济南城商银行', duty: '行长',
      valid_from: '2021-03-01',
      // 故意留空：卸任日期没人补，是这类知识库最常见的缺口
      valid_to: null,
      source_doc: '内部通讯录2024版.pdf', doc_date: '2024-06-30',
    },
    {
      name: '李振国@济南城商银行 行长',
      person: '李振国', org: '济南城商银行', duty: '行长',
      valid_from: '2026-09-01',
      valid_to: null,
      source_doc: '任职公告2026-09.html', doc_date: '2026-09-05',
    },
    {
      name: '王琳@济南城商银行 副行长',
      person: '王琳', org: '济南城商银行', duty: '副行长',
      valid_from: '2023-05-01', valid_to: '2025-12-31',
      source_doc: '2023年组织架构.docx', doc_date: '2023-05-10',
    },
  ],
});

const companies = defineSeed(Company, {
  externalId: 'name',
  records: [
    { name: 'Northwind Trading', type: 'customer', industry: 'retail', phone: '+1-555-0110', website: 'https://northwind.example' },
    { name: 'Blue Harbor Manufacturing', type: 'customer', industry: 'manufacturing', phone: '+1-555-0120', website: 'https://blueharbor.example' },
    { name: 'Summit Analytics', type: 'prospect', industry: 'technology', phone: '+1-555-0130', website: 'https://summit.example' },
    { name: 'Greenfield Clinic', type: 'prospect', industry: 'healthcare', phone: '+1-555-0140' },
    { name: 'Riverside Logistics', type: 'partner', industry: 'other', phone: '+1-555-0150', website: 'https://riverside.example' },
  ],
});

const contacts = defineSeed(Contact, {
  externalId: 'email',
  records: [
    { name: 'Olivia Chen', email: 'olivia@northwind.example', title: 'Purchasing Manager', influence: 'decision_maker', company: 'Northwind Trading', phone: '+1-555-0111' },
    { name: 'Daniel Park', email: 'daniel@northwind.example', title: 'Store Operations Lead', influence: 'user', company: 'Northwind Trading' },
    { name: 'Sophia Martin', email: 'sophia@blueharbor.example', title: 'Plant Director', influence: 'decision_maker', company: 'Blue Harbor Manufacturing', phone: '+1-555-0121' },
    { name: 'Liam Turner', email: 'liam@summit.example', title: 'CTO', influence: 'influencer', company: 'Summit Analytics' },
    { name: 'Emma Wilson', email: 'emma@greenfield.example', title: 'Office Manager', influence: 'other', company: 'Greenfield Clinic' },
    { name: 'Noah Garcia', email: 'noah@riverside.example', title: 'Partnership Manager', influence: 'decision_maker', company: 'Riverside Logistics', phone: '+1-555-0151' },
  ],
});

const products = defineSeed(product, {
  externalId: 'name',
  records: [
    { name: '工业阀门 A1', sku: 'VAL-A1', category: 'finished_goods', unit_price: 1280, lead_time_days: 14 },
    { name: '控制模块 B2', sku: 'CTL-B2', category: 'finished_goods', unit_price: 4600, lead_time_days: 21 },
    { name: '密封件 C3', sku: 'SEA-C3', category: 'component', unit_price: 45, lead_time_days: 7 },
  ],
});

const productionLines = defineSeed(productionLine, {
  externalId: 'name',
  records: [
    { name: '一号线', code: 'L1', status: 'running', daily_capacity: 120, site: '济南' },
    { name: '二号线', code: 'L2', status: 'maintenance', daily_capacity: 80, site: '济南' },
    { name: '三号线', code: 'L3', status: 'idle', daily_capacity: 60, site: '青岛' },
  ],
});

// Four orders, arranged so one of them is genuinely at risk: SO-2026-001
// promises 12-20 and its plan finishes 12-22. Nothing here marks it "high" by
// hand — the risk level on these rows is the business's own call, and the
// point of the lab is that the plan date is right there to disagree with it.
const orders = defineSeed(order, {
  externalId: 'name',
  records: [
    { name: 'SO-2026-001', customer: 'Northwind Trading', product: '工业阀门 A1', quantity: 300, promised_date: '2026-12-20', status: 'in_production', risk: 'high' },
    { name: 'SO-2026-002', customer: 'Blue Harbor Manufacturing', product: '控制模块 B2', quantity: 600, promised_date: '2027-01-10', status: 'in_production', risk: 'medium' },
    { name: 'SO-2026-003', customer: 'Summit Analytics', product: '工业阀门 A1', quantity: 150, promised_date: '2026-12-28', status: 'open', risk: 'low' },
    { name: 'SO-2026-004', customer: 'Riverside Logistics', product: '控制模块 B2', quantity: 80, promised_date: '2027-02-05', status: 'open', risk: 'low' },
  ],
});

const productionPlans = defineSeed(productionPlan, {
  externalId: 'name',
  records: [
    { name: 'PLAN-001', order: 'SO-2026-001', production_line: '一号线', planned_finish: '2026-12-22', quantity: 300, status: 'in_progress' },
    { name: 'PLAN-002', order: 'SO-2026-002', production_line: '二号线', planned_finish: '2027-01-12', quantity: 600, status: 'delayed' },
    { name: 'PLAN-003', order: 'SO-2026-003', production_line: '一号线', planned_finish: '2026-12-26', quantity: 150, status: 'planned' },
  ],
});

export { companies, contacts, products, productionLines, orders, productionPlans, articles };

export { orgs, people, appointments };
