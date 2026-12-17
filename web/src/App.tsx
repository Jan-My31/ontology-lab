import { useCallback, useEffect, useMemo, useState } from 'react';
import {
  ApiError,
  decideApproval,
  fetchApprovals,
  fetchCompanies,
  fetchLines,
  fetchOrders,
  fetchPlans,
  fetchProducts,
  fetchReceipts,
  getSession,
  runOrderAction,
  signIn,
  signOut,
} from './api';
import type {
  ApprovalRequest,
  NamedRecord,
  Order,
  ProductionPlan,
  Receipt,
  SessionUser,
} from './types';

/* ------------------------------------------------------------------ */
/* 路由与显示口径                                                      */
/* ------------------------------------------------------------------ */

type Route =
  | { page: 'orders' }
  | { page: 'order'; id: string }
  | { page: 'receipts' }
  | { page: 'approvals' };

function parseHash(): Route {
  const raw = window.location.hash.replace(/^#\/?/, '');
  const [head, id] = raw.split('/');
  if (head === 'orders' && id) return { page: 'order', id };
  if (head === 'receipts') return { page: 'receipts' };
  if (head === 'approvals') return { page: 'approvals' };
  return { page: 'orders' };
}

function useHashRoute(): [Route, (route: Route) => void] {
  const [route, setRoute] = useState<Route>(parseHash);
  useEffect(() => {
    const onChange = () => setRoute(parseHash());
    window.addEventListener('hashchange', onChange);
    return () => window.removeEventListener('hashchange', onChange);
  }, []);
  const go = useCallback((next: Route) => {
    window.location.hash =
      next.page === 'order' ? `#/orders/${next.id}` : `#/${next.page}`;
  }, []);
  return [route, go];
}

const ORDER_STATUS: Record<string, string> = {
  open: '待排产',
  in_production: '生产中',
  shipped: '已发货',
  closed: '已关闭',
};
const RISK: Record<string, string> = { low: '低风险', medium: '中风险', high: '高风险' };
const APPROVAL: Record<string, string> = {
  none: '未申请',
  pending: '待审批',
  approved: '已批准',
  rejected: '已驳回',
};
const RECEIPT_STATUS: Record<string, string> = {
  running: '执行中',
  succeeded: '已成功',
  failed: '已失败',
  compensated: '已补偿',
};
const PLAN_STATUS: Record<string, string> = {
  planned: '已计划',
  in_progress: '进行中',
  done: '已完成',
  delayed: '延期',
};
const REQUEST_STATUS: Record<string, string> = {
  pending: '待审批',
  approved: '已批准',
  rejected: '已驳回',
  cancelled: '已撤回',
};

function fmtDateTime(value?: string | null): string {
  if (!value) return '—';
  const d = new Date(value);
  if (Number.isNaN(d.getTime())) return value;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function newRequestKey(): string {
  const stamp = new Date().toISOString().replace(/[-:TZ.]/g, '').slice(0, 14);
  const rand = Math.random().toString(36).slice(2, 6).toUpperCase();
  return `REQ-WEB-${stamp}-${rand}`;
}

/** 表单反馈：成功给出解包后的回执，失败给出业务码与原话。 */
interface Outcome {
  kind: 'ok' | 'err';
  title: string;
  detail?: string;
  data?: unknown;
}

function errorToOutcome(err: unknown): Outcome {
  if (err instanceof ApiError) {
    const code = err.declaredCode || err.code || `HTTP ${err.status}`;
    return { kind: 'err', title: `${code} · HTTP ${err.status}`, detail: err.message };
  }
  return {
    kind: 'err',
    title: '请求失败',
    detail: err instanceof Error ? err.message : String(err),
  };
}

async function actionOutcome(
  title: string,
  run: () => Promise<unknown>,
  onDone: () => Promise<void>,
): Promise<Outcome> {
  try {
    const data = await run();
    await onDone();
    return { kind: 'ok', title, data };
  } catch (err) {
    return errorToOutcome(err);
  }
}

/* ------------------------------------------------------------------ */
/* 小组件                                                              */
/* ------------------------------------------------------------------ */

function Pill({ tone, children }: { tone: string; children: React.ReactNode }) {
  return <span className={`pill pill-${tone}`}>{children}</span>;
}

function orderTone(status?: string | null): string {
  return (
    { open: 'gray', in_production: 'blue', shipped: 'green', closed: 'ink' }[
      status ?? ''
    ] ?? 'gray'
  );
}
function riskTone(risk?: string | null): string {
  return { low: 'green', medium: 'amber', high: 'red' }[risk ?? ''] ?? 'gray';
}
function approvalTone(v?: string | null): string {
  return (
    { none: 'gray', pending: 'amber', approved: 'green', rejected: 'red' }[v ?? ''] ??
    'gray'
  );
}
function receiptTone(status?: string | null): string {
  return (
    { running: 'gray', succeeded: 'green', failed: 'red', compensated: 'amber' }[
      status ?? ''
    ] ?? 'gray'
  );
}

function OutcomeBanner({ outcome }: { outcome: Outcome | null }) {
  if (!outcome) return null;
  return (
    <div className={`outcome outcome-${outcome.kind}`} role="status">
      <div className="outcome-title">
        {outcome.kind === 'ok' ? '执行成功' : '执行被拒'} · {outcome.title}
      </div>
      {outcome.detail && <div className="outcome-detail">{outcome.detail}</div>}
      {outcome.data != null && (
        <pre className="outcome-json">{JSON.stringify(outcome.data, null, 2)}</pre>
      )}
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* 登录                                                                */
/* ------------------------------------------------------------------ */

function LoginPage({ onSignedIn }: { onSignedIn: (user: SessionUser) => void }) {
  const [email, setEmail] = useState('admin@objectos.ai');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (!email.trim() || !password) {
      setError('请输入邮箱与密码。');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const user = await signIn(email.trim(), password);
      onSignedIn(user);
    } catch (err) {
      setError(err instanceof ApiError ? err.message : '登录失败，请检查服务是否在运行。');
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="login-wrap">
      <form className="login-card" onSubmit={submit}>
        <div className="login-brand">
          <div className="brand-mark">OL</div>
          <div>
            <div className="login-title">Order Lab 交付工作台</div>
            <div className="login-sub">订单承诺 · 受控动作 · 执行回执</div>
          </div>
        </div>
        <label className="field">
          <span>邮箱</span>
          <input
            type="email"
            value={email}
            autoComplete="username"
            onChange={(e) => setEmail(e.target.value)}
          />
        </label>
        <label className="field">
          <span>密码</span>
          <input
            type="password"
            value={password}
            autoComplete="current-password"
            placeholder="输入密码"
            onChange={(e) => setPassword(e.target.value)}
          />
        </label>
        {error && <div className="form-error">{error}</div>}
        <button className="btn btn-primary btn-block" disabled={busy}>
          {busy ? '正在登录…' : '登录'}
        </button>
        <p className="login-hint">
          本机开发环境管理员：admin@objectos.ai / admin123（仅开发种子账号）。
        </p>
      </form>
    </div>
  );
}

/* ------------------------------------------------------------------ */
/* 订单列表                                                            */
/* ------------------------------------------------------------------ */

interface ListsProps {
  orders: Order[];
  receipts: Receipt[];
  plans: ProductionPlan[];
  companies: NamedRecord[];
  products: NamedRecord[];
  lines: NamedRecord[];
}

function OrdersPage({
  data,
  onOpen,
}: {
  data: ListsProps;
  onOpen: (id: string) => void;
}) {
  const [keyword, setKeyword] = useState('');
  const [status, setStatus] = useState('all');

  const nameOf = (list: NamedRecord[], id?: string | null) =>
    (id && list.find((x) => x.id === id)?.name) || (id ? id.slice(0, 8) : '—');

  const filtered = useMemo(() => {
    const kw = keyword.trim().toLowerCase();
    return data.orders
      .filter((o) => (status === 'all' ? true : (o.status ?? '') === status))
      .filter((o) => {
        if (!kw) return true;
        const hay = [
          o.name,
          nameOf(data.companies, o.customer),
          nameOf(data.products, o.product),
          o.last_request_key ?? '',
        ]
          .join(' ')
          .toLowerCase();
        return hay.includes(kw);
      })
      .sort((a, b) => a.name.localeCompare(b.name));
  }, [data.orders, data.companies, data.products, keyword, status]);

  const counts = useMemo(() => {
    const m: Record<string, number> = { all: data.orders.length };
    for (const o of data.orders) m[o.status ?? 'unknown'] = (m[o.status ?? 'unknown'] ?? 0) + 1;
    return m;
  }, [data.orders]);

  return (
    <>
      <header className="page-head">
        <div>
          <h1>订单交付</h1>
          <p className="page-sub">
            承诺日期是订单对客户的承诺；改期、延期与补偿都从这里发起，每次执行都留回执。
          </p>
        </div>
        <div className="head-stats">
          <div className="stat">
            <span className="stat-num">{data.orders.length}</span>
            <span className="stat-label">订单</span>
          </div>
          <div className="stat">
            <span className="stat-num">{data.receipts.length}</span>
            <span className="stat-label">执行回执</span>
          </div>
        </div>
      </header>

      <div className="toolbar">
        <div className="tabs">
          {[
            ['all', '全部'],
            ['in_production', '生产中'],
            ['open', '待排产'],
            ['closed', '已关闭'],
          ].map(([val, label]) => (
            <button
              key={val}
              className={`tab ${status === val ? 'tab-active' : ''}`}
              onClick={() => setStatus(val)}
            >
              {label}
              {counts[val] != null && <span className="tab-count">{counts[val]}</span>}
            </button>
          ))}
        </div>
        <input
          className="search"
          placeholder="搜订单号、客户、产品、请求编号"
          value={keyword}
          onChange={(e) => setKeyword(e.target.value)}
        />
      </div>

      <div className="card table-card">
        <table className="table">
          <thead>
            <tr>
              <th>订单号</th>
              <th>客户</th>
              <th>产品</th>
              <th>数量</th>
              <th>承诺交付日</th>
              <th>剩余天数</th>
              <th>状态</th>
              <th>风险</th>
              <th>审批</th>
            </tr>
          </thead>
          <tbody>
            {filtered.map((o) => (
              <tr key={o.id} className="row-click" onClick={() => onOpen(o.id)}>
                <td className="mono strong">{o.name}</td>
                <td>{nameOf(data.companies, o.customer)}</td>
                <td>{nameOf(data.products, o.product)}</td>
                <td>{o.quantity ?? '—'}</td>
                <td className="mono">{o.promised_date ?? '—'}</td>
                <td>
                  <span
                    className={`days ${(o.days_left ?? 999) <= 14 && (o.status ?? '') !== 'closed' ? 'days-near' : ''}`}
                  >
                    {o.days_left ?? '—'}
                  </span>
                </td>
                <td>
                  <Pill tone={orderTone(o.status)}>{ORDER_STATUS[o.status ?? ''] ?? o.status}</Pill>
                </td>
                <td>
                  <Pill tone={riskTone(o.risk)}>{RISK[o.risk ?? ''] ?? o.risk}</Pill>
                </td>
                <td>
                  <Pill tone={approvalTone(o.delivery_approval)}>
                    {APPROVAL[o.delivery_approval ?? 'none'] ?? o.delivery_approval}
                  </Pill>
                </td>
              </tr>
            ))}
            {filtered.length === 0 && (
              <tr>
                <td colSpan={9} className="empty">
                  没有符合条件的订单
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </>
  );
}

/* ------------------------------------------------------------------ */
/* 订单详情                                                            */
/* ------------------------------------------------------------------ */

function OrderDetailPage({
  order,
  data,
  onRefresh,
  onBack,
}: {
  order: Order;
  data: ListsProps;
  onRefresh: () => Promise<void>;
  onBack: () => void;
}) {
  const nameOf = (list: NamedRecord[], id?: string | null) =>
    (id && list.find((x) => x.id === id)?.name) || (id ? id.slice(0, 8) : '—');

  const plans = data.plans.filter((p) => p.order === order.id);
  const receipts = data.receipts
    .filter((r) => r.order_ref === order.id)
    .sort((a, b) => (b.created_at ?? '').localeCompare(a.created_at ?? ''));
  const compensable = receipts.filter((r) => r.status === 'succeeded');

  const isClosed = order.status === 'closed';

  /* 幂等改期 */
  const [changeKey, setChangeKey] = useState(() => newRequestKey());
  const [changeDate, setChangeDate] = useState(order.promised_date ?? '');
  const [changeReason, setChangeReason] = useState('');
  const [changeBusy, setChangeBusy] = useState(false);
  const [changeOutcome, setChangeOutcome] = useState<Outcome | null>(null);

  /* 服务端承诺日变化（改期/补偿/审批通过）后，让输入框回到当前值 */
  useEffect(() => {
    setChangeDate(order.promised_date ?? '');
  }, [order.promised_date, order.id]);

  /* 申请延期 */
  const [extDate, setExtDate] = useState(order.requested_date ?? '');
  const [extReason, setExtReason] = useState('');
  const [extBusy, setExtBusy] = useState(false);
  const [extOutcome, setExtOutcome] = useState<Outcome | null>(null);

  /* 补偿 */
  const [compKey, setCompKey] = useState('');
  const [compReason, setCompReason] = useState('');
  const [compBusy, setCompBusy] = useState(false);
  const [compOutcome, setCompOutcome] = useState<Outcome | null>(null);

  /* 选中的回执已补偿或被别处撤销时，清掉选择，避免重复提交旧编号 */
  const compensableKeys = compensable.map((r) => r.request_key).join('|');
  useEffect(() => {
    setCompKey((k) => (k && !compensableKeys.split('|').includes(k) ? '' : k));
  }, [compensableKeys]);

  async function submitChange(e: React.FormEvent) {
    e.preventDefault();
    setChangeBusy(true);
    setChangeOutcome(null);
    const outcome = await actionOutcome(
      '改交付日期',
      () =>
        runOrderAction('order_lab_record_delivery_change', order.id, {
          request_key: changeKey.trim(),
          promised_date: changeDate,
          change_reason: changeReason.trim(),
        }),
      onRefresh,
    );
    setChangeOutcome(outcome);
    if (outcome.kind === 'ok') {
      setChangeReason('');
      setChangeKey(newRequestKey());
    }
    setChangeBusy(false);
  }

  async function submitExtension(e: React.FormEvent) {
    e.preventDefault();
    setExtBusy(true);
    setExtOutcome(null);
    const outcome = await actionOutcome(
      '申请延期',
      () =>
        runOrderAction('order_lab_request_delivery_extension', order.id, {
          requested_date: extDate,
          change_reason: extReason.trim(),
        }),
      onRefresh,
    );
    setExtOutcome(outcome);
    if (outcome.kind === 'ok') setExtReason('');
    setExtBusy(false);
  }

  async function submitCompensate(e: React.FormEvent) {
    e.preventDefault();
    setCompBusy(true);
    setCompOutcome(null);
    const outcome = await actionOutcome(
      '补偿撤销改期',
      () =>
        runOrderAction('order_lab_compensate_delivery_change', order.id, {
          request_key: compKey.trim(),
          compensation_reason: compReason.trim(),
        }),
      onRefresh,
    );
    setCompOutcome(outcome);
    if (outcome.kind === 'ok') setCompReason('');
    setCompBusy(false);
  }

  return (
    <>
      <div className="breadcrumb">
        <button className="link" onClick={onBack}>
          ← 订单交付
        </button>
        <span>/</span>
        <span className="mono">{order.name}</span>
      </div>

      <header className="page-head detail-head">
        <div>
          <h1 className="mono">{order.name}</h1>
          <div className="chips">
            <Pill tone={orderTone(order.status)}>{ORDER_STATUS[order.status ?? ''] ?? order.status}</Pill>
            <Pill tone={riskTone(order.risk)}>{RISK[order.risk ?? ''] ?? order.risk}</Pill>
            <Pill tone={approvalTone(order.delivery_approval)}>
              审批：{APPROVAL[order.delivery_approval ?? 'none'] ?? order.delivery_approval}
            </Pill>
            {isClosed && <span className="closed-note">已关闭：交付日期不可再改</span>}
          </div>
        </div>
        <div className="big-date">
          <span className="big-date-label">承诺交付日</span>
          <span className="big-date-value mono">{order.promised_date ?? '未设置'}</span>
          <span className="big-date-sub">剩余 {order.days_left ?? '—'} 天</span>
        </div>
      </header>

      <section className="card kv-card">
        <div className="kv">
          <span>客户</span>
          <strong>{nameOf(data.companies, order.customer)}</strong>
        </div>
        <div className="kv">
          <span>产品</span>
          <strong>{nameOf(data.products, order.product)}</strong>
        </div>
        <div className="kv">
          <span>数量</span>
          <strong>{order.quantity ?? '—'}</strong>
        </div>
        <div className="kv">
          <span>最近变更原因</span>
          <strong>{order.change_reason || '—'}</strong>
        </div>
        <div className="kv">
          <span>最近请求编号</span>
          <strong className="mono">{order.last_request_key || '—'}</strong>
        </div>
        <div className="kv">
          <span>申请的交付日</span>
          <strong className="mono">{order.requested_date || '—'}</strong>
        </div>
      </section>

      <div className="action-grid">
        {/* 1. 幂等改期 */}
        <section className="card action-card">
          <div className="card-title">
            <h2>改交付日期（幂等回执）</h2>
            <code>order_lab_record_delivery_change</code>
          </div>
          <p className="card-desc">
            每次改期带一个唯一请求编号。同编号同日期重试会返回首次回执、不再写订单；超过 14 天的顺延会被审批门槛拦下。
          </p>
          <form onSubmit={submitChange} className="form">
            <label className="field">
              <span>请求编号 request_key</span>
              <div className="input-row">
                <input
                  className="mono"
                  value={changeKey}
                  onChange={(e) => setChangeKey(e.target.value)}
                  disabled={isClosed}
                />
                <button
                  type="button"
                  className="btn btn-ghost"
                  onClick={() => setChangeKey(newRequestKey())}
                  disabled={isClosed}
                >
                  新编号
                </button>
              </div>
            </label>
            <div className="field-2">
              <label className="field">
                <span>新的交付日期</span>
                <input
                  type="date"
                  value={changeDate}
                  onChange={(e) => setChangeDate(e.target.value)}
                  disabled={isClosed}
                />
              </label>
              <label className="field">
                <span>变更原因</span>
                <input
                  placeholder="例如：客户确认可提前一周"
                  value={changeReason}
                  onChange={(e) => setChangeReason(e.target.value)}
                  disabled={isClosed}
                />
              </label>
            </div>
            <button className="btn btn-primary" disabled={isClosed || changeBusy}>
              {changeBusy ? '正在执行…' : '提交改期'}
            </button>
          </form>
          <OutcomeBanner outcome={changeOutcome} />
        </section>

        {/* 2. 申请延期 */}
        <section className="card action-card">
          <div className="card-title">
            <h2>申请延期</h2>
            <code>order_lab_request_delivery_extension</code>
          </div>
          <p className="card-desc">
            大跨度顺延不走直接改期：这里只生成一条待审批申请，承诺日期要等审批通过后由流程写入。
          </p>
          <form onSubmit={submitExtension} className="form">
            <div className="field-2">
              <label className="field">
                <span>申请的新交付日</span>
                <input
                  type="date"
                  value={extDate}
                  onChange={(e) => setExtDate(e.target.value)}
                  disabled={isClosed}
                />
              </label>
              <label className="field">
                <span>延期原因</span>
                <input
                  placeholder="审批人只看这一段"
                  value={extReason}
                  onChange={(e) => setExtReason(e.target.value)}
                  disabled={isClosed}
                />
              </label>
            </div>
            <button className="btn btn-secondary" disabled={isClosed || extBusy}>
              {extBusy ? '正在提交…' : '提交审批申请'}
            </button>
          </form>
          <OutcomeBanner outcome={extOutcome} />
        </section>

        {/* 3. 补偿 */}
        <section className="card action-card">
          <div className="card-title">
            <h2>补偿撤销改期</h2>
            <code>order_lab_compensate_delivery_change</code>
          </div>
          <p className="card-desc">
            按请求编号撤销一次已成功的改期：订单恢复改前承诺日，回执标记已补偿。订单当前日期必须仍等于那次改期写入的日期。
          </p>
          {compensable.length === 0 ? (
            <div className="empty-hint">这张订单没有可补偿的成功回执。</div>
          ) : (
            <form onSubmit={submitCompensate} className="form">
              <label className="field">
                <span>要补偿的请求编号</span>
                <select
                  value={compKey}
                  onChange={(e) => setCompKey(e.target.value)}
                  disabled={isClosed}
                >
                  <option value="">选择一条成功的改期回执</option>
                  {compensable.map((r) => (
                    <option key={r.id} value={r.request_key}>
                      {r.request_key} · {r.before_date} → {r.after_date}
                    </option>
                  ))}
                </select>
              </label>
              <label className="field">
                <span>补偿原因</span>
                <input
                  placeholder="例如：客户反悔，恢复原承诺日"
                  value={compReason}
                  onChange={(e) => setCompReason(e.target.value)}
                  disabled={isClosed}
                />
              </label>
              <button className="btn btn-secondary" disabled={isClosed || compBusy || !compKey}>
                {compBusy ? '正在补偿…' : '提交补偿'}
              </button>
            </form>
          )}
          <OutcomeBanner outcome={compOutcome} />
        </section>
      </div>

      <section className="card">
        <div className="card-title">
          <h2>相关生产计划</h2>
          <span className="count">{plans.length} 条</span>
        </div>
        {plans.length === 0 ? (
          <div className="empty-hint">没有关联的计划。</div>
        ) : (
          <table className="table table-compact">
            <thead>
              <tr>
                <th>计划</th>
                <th>产线</th>
                <th>计划完成日</th>
                <th>数量</th>
                <th>状态</th>
              </tr>
            </thead>
            <tbody>
              {plans.map((p) => (
                <tr key={p.id}>
                  <td className="mono">{p.name}</td>
                  <td>{nameOf(data.lines, p.production_line)}</td>
                  <td className="mono">{p.planned_finish ?? '—'}</td>
                  <td>{p.quantity ?? '—'}</td>
                  <td>{PLAN_STATUS[p.status ?? ''] ?? p.status ?? '—'}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <h2>这张订单的执行回执</h2>
          <span className="count">{receipts.length} 条</span>
        </div>
        {receipts.length === 0 ? (
          <div className="empty-hint">还没有动作回执。提交一次改期后这里会出现记录。</div>
        ) : (
          <table className="table table-compact">
            <thead>
              <tr>
                <th>请求编号</th>
                <th>状态</th>
                <th>改前 → 改后</th>
                <th>外部回执号</th>
                <th>尝试</th>
                <th>说明</th>
              </tr>
            </thead>
            <tbody>
              {receipts.map((r) => (
                <tr key={r.id}>
                  <td className="mono">{r.request_key}</td>
                  <td>
                    <Pill tone={receiptTone(r.status)}>
                      {RECEIPT_STATUS[r.status ?? ''] ?? r.status}
                    </Pill>
                  </td>
                  <td className="mono">
                    {r.before_date ?? '—'} → {r.after_date ?? '—'}
                  </td>
                  <td className="mono small">{r.external_ref || '—'}</td>
                  <td>{r.attempt ?? 1}</td>
                  <td className="small muted">
                    {r.status === 'failed' && (r.error || '执行失败')}
                    {r.status === 'compensated' &&
                      `已补偿：${r.compensation_reason || ''}（${fmtDateTime(r.compensated_at)}）`}
                    {r.status === 'succeeded' && (r.result || '执行成功')}
                    {r.status === 'running' && '执行中'}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </>
  );
}

/* ------------------------------------------------------------------ */
/* 执行回执                                                            */
/* ------------------------------------------------------------------ */

function ReceiptsPage({ receipts }: { receipts: Receipt[] }) {
  const [status, setStatus] = useState('all');
  const filtered = useMemo(
    () =>
      receipts
        .filter((r) => (status === 'all' ? true : r.status === status))
        .sort((a, b) => (b.created_at ?? '').localeCompare(a.created_at ?? '')),
    [receipts, status],
  );

  return (
    <>
      <header className="page-head">
        <div>
          <h1>执行回执</h1>
          <p className="page-sub">
            每次受控动作的执行账本：请求编号、改前改后值、外部回执号、失败原因与补偿记录。
          </p>
        </div>
      </header>

      <div className="toolbar">
        <div className="tabs">
          {[
            ['all', '全部'],
            ['succeeded', '已成功'],
            ['failed', '已失败'],
            ['compensated', '已补偿'],
          ].map(([val, label]) => (
            <button
              key={val}
              className={`tab ${status === val ? 'tab-active' : ''}`}
              onClick={() => setStatus(val)}
            >
              {label}
              <span className="tab-count">
                {val === 'all' ? receipts.length : receipts.filter((r) => r.status === val).length}
              </span>
            </button>
          ))}
        </div>
      </div>

      <div className="card table-card">
        <table className="table">
          <thead>
            <tr>
              <th>请求编号</th>
              <th>状态</th>
              <th>动作</th>
              <th>订单</th>
              <th>改前 → 改后</th>
              <th>外部回执号</th>
              <th>尝试</th>
              <th>失败 / 补偿说明</th>
              <th>时间</th>
            </tr>
          </thead>
          <tbody>
            {filtered.map((r) => (
              <tr key={r.id}>
                <td className="mono strong">{r.request_key}</td>
                <td>
                  <Pill tone={receiptTone(r.status)}>
                    {RECEIPT_STATUS[r.status ?? ''] ?? r.status}
                  </Pill>
                </td>
                <td className="small">{r.action_name || '—'}</td>
                <td className="mono">{r.order_name || '—'}</td>
                <td className="mono">
                  {r.before_date ?? '—'} → {r.after_date ?? '—'}
                </td>
                <td className="mono small">{r.external_ref || '—'}</td>
                <td>{r.attempt ?? 1}</td>
                <td className="small muted">
                  {r.status === 'failed' && (r.error || '—')}
                  {r.status === 'compensated' &&
                    `${r.compensation_reason || '—'}（${fmtDateTime(r.compensated_at)}）`}
                  {(r.status === 'succeeded' || r.status === 'running') && (r.result || '—')}
                </td>
                <td className="small muted">{fmtDateTime(r.created_at)}</td>
              </tr>
            ))}
            {filtered.length === 0 && (
              <tr>
                <td colSpan={9} className="empty">
                  暂无回执
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>
    </>
  );
}

/* ------------------------------------------------------------------ */
/* 审批                                                                */
/* ------------------------------------------------------------------ */

function ApprovalsPage({
  approvals,
  orders,
  onRefresh,
}: {
  approvals: ApprovalRequest[];
  orders: Order[];
  onRefresh: () => Promise<void>;
}) {
  const [comments, setComments] = useState<Record<string, string>>({});
  const [busyId, setBusyId] = useState<string | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);

  const sorted = useMemo(
    () =>
      [...approvals].sort((a, b) => {
        const order = { pending: 0, approved: 1, rejected: 2 } as Record<string, number>;
        return (order[a.status ?? ''] ?? 9) - (order[b.status ?? ''] ?? 9);
      }),
    [approvals],
  );

  async function decide(req: ApprovalRequest, decision: 'approve' | 'reject') {
    setBusyId(req.id);
    setOutcome(null);
    const label = decision === 'approve' ? '批准' : '驳回';
    const res = await actionOutcome(
      `${label}审批`,
      () => decideApproval(req.id, decision, comments[req.id]?.trim() || `从交付工作台${label}`),
      onRefresh,
    );
    setOutcome(res);
    setBusyId(null);
  }

  return (
    <>
      <header className="page-head">
        <div>
          <h1>延期审批</h1>
          <p className="page-sub">
            超过 14 天的顺延要走审批：申请只写申请日；批准后流程才把承诺日期改掉，驳回则保持原承诺。
          </p>
        </div>
      </header>

      <OutcomeBanner outcome={outcome} />

      <div className="approval-list">
        {sorted.map((req) => {
          const order = orders.find((o) => o.id === req.record_id);
          const pending = req.status === 'pending';
          return (
            <section key={req.id} className="card approval-card">
              <div className="approval-head">
                <div>
                  <div className="mono strong">{order?.name ?? req.record_id ?? '未知订单'}</div>
                  <div className="small muted">
                    当前步骤 {req.current_step || '—'} · 发起于 {fmtDateTime(req.created_at)}
                  </div>
                </div>
                <Pill
                  tone={
                    req.status === 'approved' ? 'green' : req.status === 'rejected' ? 'red' : 'amber'
                  }
                >
                  {REQUEST_STATUS[req.status ?? ''] ?? req.status}
                </Pill>
              </div>
              {(order || req.payload) && (
                <div className="approval-compare">
                  <div>
                    <span>当前承诺日</span>
                    <strong className="mono">
                      {order?.promised_date ?? req.payload?.promised_date ?? '—'}
                    </strong>
                  </div>
                  <div>
                    <span>申请交付日</span>
                    <strong className="mono">
                      {req.payload?.requested_date ?? order?.requested_date ?? '—'}
                    </strong>
                  </div>
                  <div>
                    <span>变更原因（申请时）</span>
                    <strong>
                      {req.payload?.change_reason || order?.change_reason || '—'}
                    </strong>
                  </div>
                </div>
              )}
              {pending && (
                <div className="approval-actions">
                  <input
                    placeholder="审批意见（可选）"
                    value={comments[req.id] ?? ''}
                    onChange={(e) =>
                      setComments((prev) => ({ ...prev, [req.id]: e.target.value }))
                    }
                    disabled={busyId === req.id}
                  />
                  <button
                    className="btn btn-primary"
                    disabled={busyId === req.id}
                    onClick={() => decide(req, 'approve')}
                  >
                    批准
                  </button>
                  <button
                    className="btn btn-danger-ghost"
                    disabled={busyId === req.id}
                    onClick={() => decide(req, 'reject')}
                  >
                    驳回
                  </button>
                </div>
              )}
            </section>
          );
        })}
        {sorted.length === 0 && <div className="card empty">没有审批请求</div>}
      </div>
    </>
  );
}

/* ------------------------------------------------------------------ */
/* 主应用                                                              */
/* ------------------------------------------------------------------ */

interface DataBundle {
  orders: Order[];
  receipts: Receipt[];
  plans: ProductionPlan[];
  companies: NamedRecord[];
  products: NamedRecord[];
  lines: NamedRecord[];
  approvals: ApprovalRequest[];
}

function App() {
  const [route, go] = useHashRoute();
  const [session, setSession] = useState<SessionUser | null | undefined>(undefined);
  const [data, setData] = useState<DataBundle | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  useEffect(() => {
    getSession()
      .then((res) => setSession(res?.user ?? null))
      .catch(() => setSession(null));
  }, []);

  const refresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const [orders, receipts, plans, companies, products, lines, approvals] = await Promise.all([
        fetchOrders(),
        fetchReceipts(),
        fetchPlans(),
        fetchCompanies(),
        fetchProducts(),
        fetchLines(),
        fetchApprovals(),
      ]);
      setData({ orders, receipts, plans, companies, products, lines, approvals });
      setLoadError(null);
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setSession(null);
      } else {
        setLoadError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      setRefreshing(false);
    }
  }, []);

  useEffect(() => {
    if (session) void refresh();
  }, [session, refresh]);

  async function handleSignOut() {
    await signOut();
    setSession(null);
    setData(null);
  }

  if (session === undefined) {
    return <div className="boot-screen">正在检查登录状态…</div>;
  }
  if (session === null) {
    return <LoginPage onSignedIn={(user) => setSession(user)} />;
  }
  if (!data) {
    return (
      <div className="boot-screen">
        {loadError ? (
          <>
            <div>加载数据失败：{loadError}</div>
            <button className="btn btn-primary" onClick={() => void refresh()}>
              重试
            </button>
          </>
        ) : (
          '正在加载交付数据…'
        )}
      </div>
    );
  }

  const pendingApprovals = data.approvals.filter((a) => a.status === 'pending').length;
  const currentOrder =
    route.page === 'order' ? data.orders.find((o) => o.id === route.id) ?? null : null;

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark">OL</div>
          <div>
            <div className="brand-name">Order Lab</div>
            <div className="brand-sub">交付工作台</div>
          </div>
        </div>
        <nav className="nav">
          <button
            className={`nav-item ${route.page === 'orders' || route.page === 'order' ? 'nav-active' : ''}`}
            onClick={() => go({ page: 'orders' })}
          >
            订单交付
          </button>
          <button
            className={`nav-item ${route.page === 'receipts' ? 'nav-active' : ''}`}
            onClick={() => go({ page: 'receipts' })}
          >
            执行回执
          </button>
          <button
            className={`nav-item ${route.page === 'approvals' ? 'nav-active' : ''}`}
            onClick={() => go({ page: 'approvals' })}
          >
            延期审批
            {pendingApprovals > 0 && <span className="nav-badge">{pendingApprovals}</span>}
          </button>
        </nav>
        <div className="sidebar-foot">
          <div className="user-name">{session.name || session.email}</div>
          <div className="user-mail">{session.email}</div>
          <button className="link" onClick={() => void handleSignOut()}>
            退出登录
          </button>
        </div>
      </aside>

      <main className="main">
        {loadError && (
          <div className="outcome outcome-err">
            <div className="outcome-title">刷新失败</div>
            <div className="outcome-detail">{loadError}</div>
          </div>
        )}
        {route.page === 'orders' && (
          <OrdersPage data={data} onOpen={(id) => go({ page: 'order', id })} />
        )}
        {route.page === 'order' &&
          (currentOrder ? (
            <OrderDetailPage
              key={currentOrder.id}
              order={currentOrder}
              data={data}
              onRefresh={refresh}
              onBack={() => go({ page: 'orders' })}
            />
          ) : (
            <div className="card empty">
              找不到订单 <span className="mono">{route.id}</span>
              <div>
                <button className="btn btn-ghost" onClick={() => go({ page: 'orders' })}>
                  返回订单列表
                </button>
              </div>
            </div>
          ))}
        {route.page === 'receipts' && <ReceiptsPage receipts={data.receipts} />}
        {route.page === 'approvals' && (
          <ApprovalsPage approvals={data.approvals} orders={data.orders} onRefresh={refresh} />
        )}
        <footer className="foot">
          <span>Order Lab · 本机本体平台实验台</span>
          <span className={refreshing ? '' : 'muted'}>
            {refreshing ? '正在同步…' : '数据来自 ObjectStack REST API'}
          </span>
        </footer>
      </main>
    </div>
  );
}

export default App;
