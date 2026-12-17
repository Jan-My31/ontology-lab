import type {
  ApprovalRequest,
  NamedRecord,
  Order,
  ProductionPlan,
  Receipt,
  SessionUser,
} from './types';

export class ApiError extends Error {
  code?: string;
  declaredCode?: string;
  status: number;
  details?: unknown;

  constructor(message: string, status: number, declaredCode?: string, code?: string, details?: unknown) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.declaredCode = declaredCode;
    this.code = code;
    this.details = details;
  }
}

/**
 * 统一的 REST 调用。后端有三种外壳：
 *   - 动作成功：{ success: true, data: {...} }  → 解包 data
 *   - 动作失败：{ success: false, error: {...} } → 抛 ApiError（带 declaredCode）
 *   - 数据列表/详情与 /approvals：直接返回对象，不包 success
 */
export async function api<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(`/api/v1${path}`, {
    credentials: 'include',
    ...init,
    headers: { 'Content-Type': 'application/json', ...(init?.headers ?? {}) },
  });
  const text = await res.text();
  let body: any = null;
  try {
    body = text ? JSON.parse(text) : null;
  } catch {
    body = null;
  }
  if (!res.ok || (body && body.success === false)) {
    const err = body?.error ?? {};
    const message =
      err.userMessage || err.message || `请求失败（HTTP ${res.status}）`;
    throw new ApiError(
      message,
      res.status,
      err.declaredCode,
      err.code,
      err.details,
    );
  }
  if (body && typeof body === 'object' && body.success === true && 'data' in body) {
    return body.data as T;
  }
  return body as T;
}

export function getSession(): Promise<{ user?: SessionUser | null } | null> {
  return api<{ user?: SessionUser | null } | null>('/auth/get-session');
}

export async function signIn(email: string, password: string): Promise<SessionUser> {
  const res = await api<{ user: SessionUser }>('/auth/sign-in/email', {
    method: 'POST',
    body: JSON.stringify({ email, password }),
  });
  return res.user;
}

export async function signOut(): Promise<void> {
  try {
    await api('/auth/sign-out', { method: 'POST', body: '{}' });
  } catch {
    // 会话已经失效时，本地照样退出
  }
}

async function listRecords<T>(object: string, limit = 200): Promise<T[]> {
  const res = await api<{ records?: T[] }>(`/data/${object}?limit=${limit}`);
  return res?.records ?? [];
}

export const fetchOrders = () => listRecords<Order>('order_lab_order');
export const fetchReceipts = () => listRecords<Receipt>('order_lab_action_receipt');
export const fetchPlans = () => listRecords<ProductionPlan>('order_lab_production_plan');
export const fetchCompanies = () => listRecords<NamedRecord>('order_lab_company');
export const fetchProducts = () => listRecords<NamedRecord>('order_lab_product');
export const fetchLines = () => listRecords<NamedRecord>('order_lab_production_line');

export async function fetchApprovals(): Promise<ApprovalRequest[]> {
  const res = await api<{ data?: ApprovalRequest[] }>('/approvals/requests');
  return Array.isArray(res?.data) ? res.data : [];
}

export function runOrderAction<T = Record<string, unknown>>(
  action: string,
  orderId: string,
  params: Record<string, unknown>,
): Promise<T> {
  return api<T>(`/actions/order_lab/order_lab_order/${action}/${orderId}`, {
    method: 'POST',
    body: JSON.stringify({ params }),
  });
}

export function decideApproval(
  requestId: string,
  decision: 'approve' | 'reject',
  comment: string,
): Promise<unknown> {
  return api(`/approvals/requests/${requestId}/${decision}`, {
    method: 'POST',
    body: JSON.stringify({ comment }),
  });
}
