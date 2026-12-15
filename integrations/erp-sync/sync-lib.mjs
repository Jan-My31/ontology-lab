// 增量同步的纯函数部分：CSV 解析、字段归一化、内容哈希。
// 不碰网络，方便单测；CLI（sync-orders.mjs）只负责取数和写入。

import { createHash } from 'node:crypto';

/**
 * 最小 CSV 解析：支持引号包裹、引号内逗号与 "" 转义。
 * ERP 导出的备注列可能带逗号，不能直接 split(',')。
 */
export function parseCsv(text) {
  const rows = [];
  let field = '';
  let row = [];
  let inQuotes = false;
  const src = text.replace(/^﻿/, '');

  for (let i = 0; i < src.length; i++) {
    const ch = src[i];
    if (inQuotes) {
      if (ch === '"') {
        if (src[i + 1] === '"') {
          field += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        field += ch;
      }
      continue;
    }
    if (ch === '"') {
      inQuotes = true;
    } else if (ch === ',') {
      row.push(field);
      field = '';
    } else if (ch === '\n') {
      row.push(field);
      rows.push(row);
      row = [];
      field = '';
    } else if (ch !== '\r') {
      field += ch;
    }
  }
  if (field.length > 0 || row.length > 0) {
    row.push(field);
    rows.push(row);
  }

  const nonEmpty = rows.filter((r) => r.some((c) => String(c).trim() !== ''));
  if (nonEmpty.length === 0) return { headers: [], records: [] };

  const headers = nonEmpty[0].map((h) => h.trim());
  const records = nonEmpty.slice(1).map((cells) => {
    const rec = {};
    headers.forEach((h, idx) => {
      rec[h] = (cells[idx] ?? '').trim();
    });
    return rec;
  });
  return { headers, records };
}

/** 参与“这行有没有变”的业务字段；updated_at 只做水位，不进哈希。 */
function hashMaterial(row) {
  return {
    customer: row.customerName,
    product: row.productName,
    quantity: row.quantity,
    risk: row.risk,
    promised_date: row.promised_date,
  };
}

/**
 * 把一行 ERP 数据转成平台字段。引用列保留名字，由 CLI 解析成 id；
 * status 不在这里：状态走平台自己的状态机，ERP 同步不直接改状态。
 */
export function normalizeRow(raw) {
  const name = raw.name?.trim();
  if (!name) throw new Error('缺少订单号 name');
  const quantity = Number(raw.quantity);
  if (!Number.isFinite(quantity) || quantity < 1) {
    throw new Error(`quantity 非法：${raw.quantity}`);
  }
  const promisedDate = raw.promised_date?.trim();
  if (!/^\d{4}-\d{2}-\d{2}$/.test(promisedDate ?? '')) {
    throw new Error(`promised_date 应为 YYYY-MM-DD：${promisedDate}`);
  }
  return {
    name,
    customerName: raw.customer?.trim(),
    productName: raw.product?.trim(),
    quantity,
    risk: raw.risk?.trim() || 'low',
    promised_date: promisedDate,
    source_updated_at: raw.updated_at?.trim() || null,
  };
}

/** 业务内容哈希：只有这些字段变了才写，updated_at 只做水位记录。 */
export function rowHash(row) {
  return createHash('sha256').update(JSON.stringify(hashMaterial(row))).digest('hex').slice(0, 16);
}

/**
 * 水位判断。哈希相同就跳过；哈希不同或从未同步过才写。
 * 单独留 source_updated_at，是为了以后接 ERP 的增量拉取（WHERE updated_at > ?）。
 */
export function planAction(row, state, { baseline }) {
  const hash = rowHash(row);
  const prev = state.rows?.[row.name];
  if (baseline) return { action: 'baseline', hash };
  if (!prev) return { action: 'create', hash };
  if (prev.hash === hash) return { action: 'skip', hash };
  return { action: 'update', hash, previousHash: prev.hash };
}
