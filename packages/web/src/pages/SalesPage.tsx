import { useEffect, useMemo, useRef, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { ConfirmDialog } from '../components/ConfirmDialog.js';
import { Drawer } from '../components/Drawer.js';
import { EmptyState } from '../components/EmptyState.js';
import { useToast } from '../components/ToastProvider.js';
import {
  calcTaxIncludedInt,
  currentMonth,
  formatYen,
  orderStatusBadgeClass,
  orderStatusLabel,
  parseNonNegativeInt,
  todayStr,
  toJapaneseError,
} from '../lib/format.js';

interface Order {
  id?: string | number;
  orderNo?: string;
  orderedAt?: string;
  customerId?: number | null;
  productTitle?: string;
  amountTaxIncluded?: number;
  taxAmount?: number;
  withholdingTax?: number | null;
  status?: string;
  paymentStatus?: string;
  refundStatus?: string;
  unpaidAmount?: number;
  warnings?: string[];
  subtotalTaxIncluded?: number;
  [k: string]: unknown;
}

interface Customer {
  id: number;
  name: string;
}

interface SalesSummary {
  month: string;
  salesTaxIncluded: number;
  taxAmount: number;
  uncollectedAmount: number;
  refundAmount: number;
  unknownRefundCount?: number;
  orderCount: number;
}

interface WithholdingCalcResult {
  base: number;
  withholdingTax: number;
}

interface PaymentRecord {
  id: number;
  orderId: number;
  paidOn: string;
  amount: number;
  method: string | null;
  note: string | null;
  createdAt: string;
  feeAmount?: number;
  withholdingApplied?: number;
  feeExpenseId?: number | null;
}

interface PaymentSummary {
  orderId: number;
  orderTotal: number;
  paidTotal: number;
  settledTotal?: number;
  unpaidAmount: number;
  overpaidAmount?: number;
  warnings?: string[];
}

interface PaymentListResponse {
  payments: PaymentRecord[];
  summary: PaymentSummary;
}

const STATUS_OPTIONS = [
  { value: 'unpaid', label: '未入金' },
  { value: 'partial', label: '一部入金' },
  { value: 'paid', label: '入金済み' },
  { value: 'pending', label: '保留' },
  { value: 'refunded', label: '返金済み' },
  { value: 'cancelled', label: 'キャンセル' },
] as const;

type ScopeFilter = 'month' | 'all';
type StatusFilter = 'all' | 'unpaid' | 'paid' | 'refunded';
type SortKey = 'orderedAt' | 'amount';

function orderAmount(o: Order): number {
  if (typeof o.amountTaxIncluded === 'number') return o.amountTaxIncluded;
  if (typeof o.subtotalTaxIncluded === 'number') return o.subtotalTaxIncluded;
  return 0;
}

function orderStatus(o: Order): string {
  if (o.refundStatus === 'refunded') return 'refunded';
  if (typeof o.paymentStatus === 'string' && o.paymentStatus) return o.paymentStatus;
  if (typeof o.status === 'string' && o.status) return o.status;
  return 'unpaid';
}

export function SalesPage() {
  const desktop = isTauriDesktop();
  const toast = useToast();
  const [searchParams, setSearchParams] = useSearchParams();

  const month = searchParams.get('month') || currentMonth();
  const scope: ScopeFilter = searchParams.get('scope') === 'all' ? 'all' : 'month';
  const statusFilter: StatusFilter = ((): StatusFilter => {
    const raw = searchParams.get('status');
    if (raw === 'unpaid' || raw === 'paid' || raw === 'refunded') return raw;
    return 'all';
  })();
  const keyword = searchParams.get('q') || '';

  const [sortKey, setSortKey] = useState<SortKey>('orderedAt');
  const [sortAsc, setSortAsc] = useState(false);

  const [orders, setOrders] = useState<Order[]>([]);
  const [customers, setCustomers] = useState<Customer[]>([]);
  const [summary, setSummary] = useState<SalesSummary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const fileRef = useRef<HTMLInputElement>(null);

  // Order drawer state
  const [formOpen, setFormOpen] = useState(false);
  const [editId, setEditId] = useState<string | null>(null);
  const [formOrderedAt, setFormOrderedAt] = useState(todayStr());
  const [formCustomerId, setFormCustomerId] = useState('');
  const [formProductTitle, setFormProductTitle] = useState('');
  const [formAmount, setFormAmount] = useState('');
  const [formTaxAmount, setFormTaxAmount] = useState('');
  const [formWithholdingTax, setFormWithholdingTax] = useState('');
  const [formStatus, setFormStatus] = useState('unpaid');
  const [formError, setFormError] = useState<string | null>(null);
  const [formLoading, setFormLoading] = useState(false);
  const [calcLoading, setCalcLoading] = useState(false);

  // Payment drawer state (independent from order edit)
  const [paymentOrder, setPaymentOrder] = useState<Order | null>(null);
  const [payments, setPayments] = useState<PaymentRecord[]>([]);
  const [paymentSummary, setPaymentSummary] = useState<PaymentSummary | null>(null);
  const [paymentLoading, setPaymentLoading] = useState(false);
  const [paymentError, setPaymentError] = useState<string | null>(null);
  const [paymentReloadHint, setPaymentReloadHint] = useState<string | null>(null);
  const [paymentPaidOn, setPaymentPaidOn] = useState(todayStr());
  const [paymentAmount, setPaymentAmount] = useState('');
  const [paymentFee, setPaymentFee] = useState('');
  const [paymentWithholding, setPaymentWithholding] = useState('');
  const [paymentMethod, setPaymentMethod] = useState('');
  const [paymentNote, setPaymentNote] = useState('');
  const [paymentSaving, setPaymentSaving] = useState(false);

  // Confirm dialogs
  const [deleteOrderTarget, setDeleteOrderTarget] = useState<Order | null>(null);
  const [deletePaymentTarget, setDeletePaymentTarget] = useState<PaymentRecord | null>(null);
  const [deleting, setDeleting] = useState(false);

  const updateParam = (key: string, value: string | null) => {
    const next = new URLSearchParams(searchParams);
    if (!value) next.delete(key);
    else next.set(key, value);
    setSearchParams(next, { replace: true });
  };

  const load = () => {
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<Order[]>('/api/sales'),
      api.get<SalesSummary[]>(`/api/sales/summary?month=${month}`),
      api.get<Customer[]>('/api/customers').catch(() => [] as Customer[]),
    ])
      .then(([o, s, c]) => {
        setOrders(o);
        setSummary(s.find((row) => row.month === month) ?? null);
        setCustomers(c);
      })
      .catch((e: unknown) => setError(toJapaneseError(e)))
      .finally(() => setLoading(false));
  };

  useEffect(load, [month]);

  useEffect(() => {
    if (searchParams.get('new') === '1') {
      openCreate();
      updateParam('new', null);
    }
  }, [searchParams]);

  const customerMap = useMemo(() => {
    const map = new Map<number, string>();
    for (const c of customers) map.set(c.id, c.name);
    return map;
  }, [customers]);

  const filteredOrders = useMemo(() => {
    const q = keyword.trim().toLowerCase();
    const list = orders.filter((o) => {
      if (scope === 'month') {
        const d = String(o.orderedAt ?? '');
        if (!d.startsWith(month)) return false;
      }
      const st = orderStatus(o);
      if (statusFilter === 'unpaid' && (o.unpaidAmount == null ? !['unpaid', 'partial', 'pending'].includes(st) : o.unpaidAmount <= 0)) return false;
      if (statusFilter === 'paid' && st !== 'paid') return false;
      if (statusFilter === 'refunded' && st !== 'refunded' && st !== 'cancelled') return false;
      if (q) {
        const cname = o.customerId ? (customerMap.get(Number(o.customerId)) ?? '') : '';
        const hay = `${o.orderNo ?? ''} ${o.productTitle ?? ''} ${cname} ${o.orderedAt ?? ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    list.sort((a, b) => {
      const cmp = sortKey === 'amount'
        ? orderAmount(a) - orderAmount(b)
        : String(a.orderedAt ?? '').localeCompare(String(b.orderedAt ?? ''));
      return sortAsc ? cmp : -cmp;
    });
    return list;
  }, [orders, scope, month, statusFilter, keyword, customerMap, sortKey, sortAsc]);

  const filteredTotals = useMemo(() => {
    let amount = 0;
    let tax = 0;
    let withholding = 0;
    for (const o of filteredOrders) {
      amount += orderAmount(o);
      tax += typeof o.taxAmount === 'number' ? o.taxAmount : 0;
      withholding += typeof o.withholdingTax === 'number' ? o.withholdingTax : 0;
    }
    return { amount, tax, withholding };
  }, [filteredOrders]);

  const handleImport = async (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    try {
      const csv = await file.text();
      const data = await api.post<{ imported?: number; created?: number; updated?: number }>('/api/sales/import', { csv });
      const imported = typeof data.imported === 'number' ? data.imported : '?';
      const detail = [
        typeof data.created === 'number' ? `新規 ${data.created} 件` : null,
        typeof data.updated === 'number' ? `更新 ${data.updated} 件` : null,
      ].filter(Boolean).join('、');
      toast.success(`CSVインポート完了: ${imported} 件処理${detail ? `（${detail}）` : ''}`);
      load();
    } catch (err: unknown) {
      toast.error(`インポート失敗: ${toJapaneseError(err)}`);
    }
    if (fileRef.current) fileRef.current.value = '';
  };

  const openCreate = () => {
    setEditId(null);
    setFormOrderedAt(todayStr());
    setFormCustomerId('');
    setFormProductTitle('');
    setFormAmount('');
    setFormTaxAmount('');
    setFormWithholdingTax('');
    setFormStatus('unpaid');
    setFormError(null);
    setFormOpen(true);
  };

  const openEdit = (o: Order) => {
    setEditId(o.id != null ? String(o.id) : null);
    setFormOrderedAt(typeof o.orderedAt === 'string' && o.orderedAt ? o.orderedAt : todayStr());
    setFormCustomerId(o.customerId != null ? String(o.customerId) : '');
    setFormProductTitle(typeof o.productTitle === 'string' ? o.productTitle : '');
    const amt = orderAmount(o);
    setFormAmount(amt > 0 || o.amountTaxIncluded === 0 ? String(amt) : '');
    setFormTaxAmount(o.taxAmount != null ? String(o.taxAmount) : '');
    setFormWithholdingTax(o.withholdingTax != null ? String(o.withholdingTax) : '');
    setFormStatus(orderStatus(o));
    setFormError(null);
    setFormOpen(true);
  };

  const openDuplicate = (o: Order) => {
    setEditId(null);
    setFormOrderedAt(todayStr());
    setFormCustomerId(o.customerId != null ? String(o.customerId) : '');
    setFormProductTitle(typeof o.productTitle === 'string' ? o.productTitle : '');
    const amt = orderAmount(o);
    setFormAmount(amt > 0 ? String(amt) : '');
    setFormTaxAmount(o.taxAmount != null ? String(o.taxAmount) : '');
    setFormWithholdingTax(o.withholdingTax != null ? String(o.withholdingTax) : '');
    setFormStatus('unpaid');
    setFormError(null);
    setFormOpen(true);
    toast.info('注文内容を複製しました。日付を確認して登録してください。');
  };

  const resetPaymentForm = (defaultAmount = '') => {
    setPaymentPaidOn(todayStr());
    setPaymentAmount(defaultAmount);
    setPaymentFee('');
    setPaymentWithholding('');
    setPaymentMethod('');
    setPaymentNote('');
  };

  const loadPayments = async (orderId: string, prefillUnpaid = false) => {
    setPaymentLoading(true);
    setPaymentError(null);
    setPaymentReloadHint(null);
    try {
      const result = await api.get<PaymentListResponse>(`/api/payments?orderId=${orderId}`);
      setPayments(result.payments);
      setPaymentSummary(result.summary);
      if (prefillUnpaid && result.summary.unpaidAmount > 0) {
        setPaymentAmount(String(result.summary.unpaidAmount));
      }
    } catch (e: unknown) {
      setPaymentError(toJapaneseError(e));
    } finally {
      setPaymentLoading(false);
    }
  };

  const openPaymentsDrawer = (o: Order) => {
    if (o.id == null) return;
    setPaymentOrder(o);
    setPayments([]);
    setPaymentSummary(null);
    resetPaymentForm();
    void loadPayments(String(o.id), true);
  };

  const handleCalcTax = (rate: number) => {
    const amt = parseNonNegativeInt(formAmount);
    if (amt === null) {
      setFormError('消費税の逆算には税込金額（0以上の整数）を先に入力してください。');
      return;
    }
    setFormError(null);
    setFormTaxAmount(String(calcTaxIncludedInt(amt, rate)));
  };

  /** 自動計算: サーバーに base を渡して源泉税額を取得。自前計算しない。 */
  const handleCalcWithholding = async () => {
    const base = parseNonNegativeInt(formAmount);
    if (base === null) {
      setFormError('自動計算には税込金額（0以上の整数）を先に入力してください。');
      return;
    }
    setFormError(null);
    setCalcLoading(true);
    try {
      const result = await api.get<WithholdingCalcResult>(`/api/tax-report/withholding?base=${base}`);
      setFormWithholdingTax(String(result.withholdingTax));
    } catch (e: unknown) {
      setFormError(`源泉税額の自動計算に失敗しました: ${toJapaneseError(e)}`);
    } finally {
      setCalcLoading(false);
    }
  };

  const handleSubmit = async (ev: React.FormEvent) => {
    ev.preventDefault();
    setFormError(null);
    const amountParsed = formAmount.trim() ? parseNonNegativeInt(formAmount) : null;
    if (formAmount.trim() && amountParsed === null) {
      setFormError('税込金額は0以上の整数で入力してください。');
      return;
    }
    const taxParsed = formTaxAmount.trim() ? parseNonNegativeInt(formTaxAmount) : null;
    if (formTaxAmount.trim() && taxParsed === null) {
      setFormError('消費税は0以上の整数で入力してください。');
      return;
    }
    const whRaw = formWithholdingTax.trim();
    const whParsed = whRaw ? parseNonNegativeInt(whRaw) : null;
    if (whRaw && whParsed === null) {
      setFormError('源泉徴収税は0以上の整数で入力してください。');
      return;
    }

    setFormLoading(true);
    const body = {
      orderedAt: formOrderedAt || undefined,
      customerId: formCustomerId ? Number(formCustomerId) : undefined,
      productTitle: formProductTitle || undefined,
      amountTaxIncluded: amountParsed ?? undefined,
      taxAmount: taxParsed ?? undefined,
      withholdingTax: whRaw ? whParsed : null,
      paymentStatus: editId && orders.some(o => String(o.id) === editId && orderStatus(o) === formStatus)
        ? undefined : formStatus || undefined,
    };

    try {
      if (editId) {
        await api.put(`/api/sales/${editId}`, body);
        toast.success('注文を更新しました。');
      } else {
        await api.post('/api/sales', body);
        toast.success('注文を登録しました。');
      }
      setFormOpen(false);
      load();
    } catch (e: unknown) {
      setFormError(toJapaneseError(e));
    } finally {
      setFormLoading(false);
    }
  };

  const handleDeleteOrder = async () => {
    if (!deleteOrderTarget?.id) return;
    setDeleting(true);
    try {
      await api.del(`/api/sales/${deleteOrderTarget.id}`);
      toast.success('注文を削除しました（監査ログに記録済み）。');
      setDeleteOrderTarget(null);
      load();
    } catch (e: unknown) {
      toast.error(toJapaneseError(e));
    } finally {
      setDeleting(false);
    }
  };

  const handlePaymentSubmit = async (ev: React.FormEvent) => {
    ev.preventDefault();
    if (!paymentOrder?.id) return;
    const orderId = String(paymentOrder.id);
    setPaymentError(null);
    setPaymentReloadHint(null);

    const amount = parseNonNegativeInt(paymentAmount);
    const feeAmount = paymentFee.trim() ? parseNonNegativeInt(paymentFee) : 0;
    const withholdingApplied = paymentWithholding.trim() ? parseNonNegativeInt(paymentWithholding) : 0;
    if (amount === null || amount <= 0 || feeAmount === null || withholdingApplied === null) {
      setPaymentError('入金額は1円以上、振込手数料と源泉徴収額は0円以上の整数で入力してください。');
      return;
    }

    setPaymentSaving(true);
    // 1. 入金登録（保存）
    try {
      await api.post('/api/payments', {
        orderId: Number(orderId),
        paidOn: paymentPaidOn,
        amount,
        ...(desktop ? { feeAmount, withholdingApplied } : {}),
        method: paymentMethod || undefined,
        note: paymentNote || undefined,
      });
    } catch (e: unknown) {
      setPaymentError(toJapaneseError(e));
      setPaymentSaving(false);
      return;
    }

    // 2. 保存成功後の再取得（保存失敗と明確に分離し二重登録を防止）
    toast.success(`入金を記録しました（${formatYen(amount)}）。`);
    resetPaymentForm();
    try {
      await loadPayments(orderId, true);
      load();
    } catch {
      setPaymentReloadHint('入金の保存は完了しましたが、最新状態の再読み込みに失敗しました。');
    } finally {
      setPaymentSaving(false);
    }
  };

  const handlePaymentDeleteConfirm = async () => {
    if (!paymentOrder?.id || !deletePaymentTarget) return;
    const orderId = String(paymentOrder.id);
    setDeleting(true);
    setPaymentError(null);
    try {
      await api.del(`/api/payments/${deletePaymentTarget.id}`);
      toast.success('入金記録を削除しました。');
      setDeletePaymentTarget(null);
    } catch (e: unknown) {
      setPaymentError(toJapaneseError(e));
      setDeleting(false);
      return;
    }
    try {
      await loadPayments(orderId, true);
      load();
    } catch {
      setPaymentReloadHint('削除は完了しましたが、表示の再読み込みに失敗しました。');
    } finally {
      setDeleting(false);
    }
  };

  const toggleSort = (key: SortKey) => {
    if (sortKey === key) setSortAsc((v) => !v);
    else {
      setSortKey(key);
      setSortAsc(false);
    }
  };

  return (
    <div>
      <div className="page-header">
        <div>
          <h1>売上・請求管理</h1>
          <p className="lead">注文一覧・入金消込・月次集計・CSV入出力を管理します。</p>
        </div>
        <div className="actions">
          <button type="button" className="btn primary" onClick={openCreate}>+ 注文を追加</button>
          <label className="btn" style={{ cursor: 'pointer' }}>
            CSV取込
            <input ref={fileRef} type="file" accept=".csv" style={{ display: 'none' }} onChange={(e) => void handleImport(e)} />
          </label>
          <button
            type="button"
            className="btn"
            onClick={() =>
              void api
                .downloadCsv('/api/sales/export', 'sales.csv')
                .then((saved) => { if (saved) toast.success('全期間の売上CSVを出力しました。'); })
                .catch((e: unknown) => toast.error(toJapaneseError(e)))
            }
          >
            CSV出力（全期間 {orders.length}件）
          </button>
        </div>
      </div>

      {/* フィルタバー */}
      <div className="filter-bar">
        <label className="field">
          <span>集計対象月</span>
          <input
            type="month"
            value={month}
            onChange={(e) => updateParam('month', e.target.value)}
          />
        </label>
        <div className="chip-group" role="group" aria-label="表示期間">
          <button type="button" className={scope === 'month' ? 'chip active' : 'chip'} onClick={() => updateParam('scope', null)}>
            {month} のみ
          </button>
          <button type="button" className={scope === 'all' ? 'chip active' : 'chip'} onClick={() => updateParam('scope', 'all')}>
            全期間
          </button>
        </div>
        <div className="chip-group" role="group" aria-label="入金状態フィルタ">
          {([
            ['all', 'すべて'],
            ['unpaid', '未入金・一部'],
            ['paid', '入金済み'],
            ['refunded', '返金・取消'],
          ] as const).map(([val, label]) => (
            <button
              key={val}
              type="button"
              className={statusFilter === val ? 'chip active' : 'chip'}
              onClick={() => updateParam('status', val === 'all' ? null : val)}
            >
              {label}
            </button>
          ))}
        </div>
        <input
          type="search"
          className="input"
          style={{ maxWidth: 240 }}
          placeholder="商品名・顧客・注文番号で検索…"
          value={keyword}
          onChange={(e) => updateParam('q', e.target.value || null)}
        />
      </div>

      {error && <p className="error" role="alert" style={{ marginTop: 12 }}>{error}</p>}
      {loading && <p className="muted" style={{ marginTop: 12 }}>読み込み中…</p>}

      {orders.some(o => o.warnings?.includes('invalid_order_date')) &&
        <p role="status">受注日が不正な注文を集計から除外しています。</p>}
      {summary && (
        <div className="kpi-grid">
          <div className="kpi-card">
            <div className="kpi-label">{month} 売上合計</div>
            <div className="kpi-value">{formatYen(summary.salesTaxIncluded)}</div>
            <div className="kpi-sub">{summary.orderCount}件 / 消費税 {formatYen(summary.taxAmount)}</div>
          </div>
          <div className={`kpi-card ${summary.uncollectedAmount > 0 ? 'accent-warn' : ''}`}>
            <div className="kpi-label">{month} 未収合計</div>
            <div className="kpi-value">{formatYen(summary.uncollectedAmount)}</div>
          </div>
          <div className="kpi-card">
            <div className="kpi-label">{month} 返金合計</div>
            <div className="kpi-value">{formatYen(summary.refundAmount)}</div>
            {!!summary.unknownRefundCount && <p className="muted">返金額不明 {summary.unknownRefundCount}件を除く</p>}
          </div>
        </div>
      )}

      <section className="card">
        <div className="card-header">
          <h2>注文一覧（{scope === 'month' ? `${month}分` : '全期間'}・{filteredOrders.length}件）</h2>
        </div>

        {!loading && filteredOrders.length === 0 ? (
          <EmptyState
            message={orders.length === 0 ? 'まだ注文が登録されていません。' : '条件に一致する注文がありません。'}
            actionLabel={orders.length === 0 ? '+ 最初の注文を登録' : undefined}
            onAction={orders.length === 0 ? openCreate : undefined}
          />
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>
                    <button type="button" className="sort-btn" onClick={() => toggleSort('orderedAt')}>
                      注文日 {sortKey === 'orderedAt' ? (sortAsc ? '▲' : '▼') : ''}
                    </button>
                  </th>
                  <th>商品 / 顧客</th>
                  <th className="num">
                    <button type="button" className="sort-btn" onClick={() => toggleSort('amount')}>
                      税込金額 {sortKey === 'amount' ? (sortAsc ? '▲' : '▼') : ''}
                    </button>
                  </th>
                  <th className="num">消費税</th>
                  <th className="num">源泉徴収</th>
                  <th>状態</th>
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {filteredOrders.map((o, i) => {
                  const st = orderStatus(o);
                  const cname = o.customerId ? customerMap.get(Number(o.customerId)) : undefined;
                  return (
                    <tr key={o.id ?? i}>
                      <td style={{ whiteSpace: 'nowrap' }}>{String(o.orderedAt ?? '—')}</td>
                      <td>
                        <div style={{ fontWeight: 500 }}>{String(o.productTitle ?? '—')}</div>
                        {(cname || o.orderNo) && (
                          <div className="muted" style={{ fontSize: 12 }}>
                            {[cname, o.orderNo].filter(Boolean).join(' / ')}
                          </div>
                        )}
                      </td>
                      <td className="num">{formatYen(orderAmount(o))}</td>
                      <td className="num">{o.taxAmount != null ? formatYen(o.taxAmount) : '—'}</td>
                      <td className="num">{o.withholdingTax != null ? formatYen(o.withholdingTax) : '—'}</td>
                      <td>
                        <span className={orderStatusBadgeClass(st)}>{orderStatusLabel(st)}</span>
                        {o.unpaidAmount != null && o.unpaidAmount > 0 &&
                          <div className="muted">未収 {formatYen(o.unpaidAmount)}</div>}
                      </td>
                      <td>
                        <div className="actions" style={{ gap: 4 }}>
                          {o.id != null && st !== 'cancelled' && st !== 'refunded' && (
                            <button type="button" className="btn sm primary" onClick={() => openPaymentsDrawer(o)}>
                              入金
                            </button>
                          )}
                          <button type="button" className="btn sm" onClick={() => openEdit(o)}>編集</button>
                          <button type="button" className="btn sm" onClick={() => openDuplicate(o)}>複製</button>
                          {o.id != null && (
                            <>
                              <Link to={`/invoice/${o.id}`} className="btn sm">請求書</Link>
                              {desktop && (
                                <>
                                  <Link className="btn sm" to={`/receipt/${o.id}`}>領収書</Link>
                                  <Link className="btn sm" to={`/delivery-note/${o.id}`}>納品書</Link>
                                </>
                              )}
                              <button
                                type="button"
                                className="btn sm danger"
                                onClick={() => setDeleteOrderTarget(o)}
                              >
                                削除
                              </button>
                            </>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
              <tfoot>
                <tr>
                  <td colSpan={2}>表示中の合計（{filteredOrders.length}件）</td>
                  <td className="num">{formatYen(filteredTotals.amount)}</td>
                  <td className="num">{formatYen(filteredTotals.tax)}</td>
                  <td className="num">{formatYen(filteredTotals.withholding)}</td>
                  <td colSpan={2}></td>
                </tr>
              </tfoot>
            </table>
          </div>
        )}
      </section>

      {/* 注文作成・編集ドロワー */}
      <Drawer
        open={formOpen}
        title={editId ? '注文を編集' : '注文を追加'}
        onClose={() => setFormOpen(false)}
      >
        <form
          onSubmit={(ev) => void handleSubmit(ev)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !e.nativeEvent.isComposing) {
              e.preventDefault();
              e.currentTarget.requestSubmit();
            }
          }}
        >
          <label className="field field-stack">
            <span>注文日</span>
            <input type="date" value={formOrderedAt} onChange={(e) => setFormOrderedAt(e.target.value)} autoFocus />
          </label>
          <label className="field field-stack" style={{ marginTop: 12 }}>
            <span>顧客（任意）</span>
            <select value={formCustomerId} onChange={(e) => setFormCustomerId(e.target.value)}>
              <option value="">指定なし</option>
              {customers.map((c) => (
                <option key={c.id} value={c.id}>{c.name}</option>
              ))}
            </select>
          </label>
          <label className="field field-stack" style={{ marginTop: 12 }}>
            <span>商品名・サービス名</span>
            <input
              type="text"
              value={formProductTitle}
              onChange={(e) => setFormProductTitle(e.target.value)}
              placeholder="例: Webアプリ設計・開発"
            />
          </label>
          <label className="field field-stack" style={{ marginTop: 12 }}>
            <span>税込金額（円・整数）</span>
            <input
              type="text"
              inputMode="numeric"
              value={formAmount}
              onChange={(e) => setFormAmount(e.target.value)}
              placeholder="例: 110000（全角・カンマ可）"
            />
          </label>
          <div className="field field-stack" style={{ marginTop: 12 }}>
            <span>消費税（円・整数）</span>
            <div className="actions">
              <input
                type="text"
                inputMode="numeric"
                className="input"
                value={formTaxAmount}
                onChange={(e) => setFormTaxAmount(e.target.value)}
                placeholder="例: 10000"
              />
              <button type="button" className="btn sm" onClick={() => handleCalcTax(10)}>10%逆算</button>
              <button type="button" className="btn sm" onClick={() => handleCalcTax(8)}>8%逆算</button>
              <button type="button" className="btn sm" onClick={() => setFormTaxAmount('0')}>0円</button>
            </div>
          </div>
          <div className="field field-stack" style={{ marginTop: 12 }}>
            <span>源泉徴収税（円・任意）</span>
            <div className="actions">
              <input
                type="text"
                inputMode="numeric"
                className="input"
                value={formWithholdingTax}
                onChange={(e) => setFormWithholdingTax(e.target.value)}
                placeholder="空白で対象外"
              />
              <button
                type="button"
                className="btn sm"
                onClick={() => void handleCalcWithholding()}
                disabled={calcLoading}
              >
                {calcLoading ? '計算中…' : '自動計算'}
              </button>
            </div>
            <small className="muted">税込金額からサーバー側で算出（10.21% / 20.42%）</small>
          </div>
          <label className="field field-stack" style={{ marginTop: 12 }}>
            <span>入金状態</span>
            <select value={formStatus} onChange={(e) => setFormStatus(e.target.value)}>
              {STATUS_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>{opt.label}</option>
              ))}
            </select>
          </label>

          {formError && <p className="error" role="alert" style={{ marginTop: 12 }}>{formError}</p>}

          <div className="actions" style={{ marginTop: 18 }}>
            <button type="submit" className="btn primary" disabled={formLoading}>
              {formLoading ? '保存中…' : editId ? '更新する (Ctrl+Enter)' : '登録する (Ctrl+Enter)'}
            </button>
            <button type="button" className="btn" onClick={() => setFormOpen(false)}>
              キャンセル
            </button>
          </div>
        </form>
      </Drawer>

      {/* 入金消込ドロワー */}
      <Drawer
        open={paymentOrder !== null}
        title={`入金消込 — ${String(paymentOrder?.productTitle ?? paymentOrder?.orderNo ?? '')}`}
        onClose={() => setPaymentOrder(null)}
      >
        {!!paymentSummary?.warnings?.length && <p role="status">日付または返金額に不明な記録があります。残高は参考値です。</p>}
        {!!paymentSummary?.overpaidAmount && <p>過入金 {formatYen(paymentSummary.overpaidAmount)}</p>}
        {paymentSummary && (
          <ul className="kv" style={{ marginBottom: 14 }}>
            <li><span>注文税込合計</span><b>{formatYen(paymentSummary.orderTotal)}</b></li>
            <li><span>入金合計</span><b>{formatYen(paymentSummary.paidTotal)}</b></li>
            {desktop && paymentSummary.settledTotal !== undefined && (
              <li><span>消込合計（手数料・源泉含む）</span><b>{formatYen(paymentSummary.settledTotal)}</b></li>
            )}
            <li>
              <span>現在の未収残額</span>
              <b className={paymentSummary.unpaidAmount > 0 ? 'num-negative' : 'num-positive'}>
                {formatYen(paymentSummary.unpaidAmount)}
              </b>
            </li>
          </ul>
        )}

        {paymentLoading && <p className="muted">入金履歴を読み込み中…</p>}
        {paymentError && <p className="error" role="alert">{paymentError}</p>}
        {paymentReloadHint && (
          <div className="actions" style={{ marginBottom: 12 }}>
            <span className="error">{paymentReloadHint}</span>
            {paymentOrder?.id != null && (
              <button type="button" className="btn sm" onClick={() => void loadPayments(String(paymentOrder.id), true)}>
                再読み込み
              </button>
            )}
          </div>
        )}

        <form
          onSubmit={(ev) => void handlePaymentSubmit(ev)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !e.nativeEvent.isComposing) {
              e.preventDefault();
              e.currentTarget.requestSubmit();
            }
          }}
        >
          <div className="form-grid">
            <label className="field field-stack">
              <span>入金日 <span className="req">必須</span></span>
              <input type="date" value={paymentPaidOn} onChange={(e) => setPaymentPaidOn(e.target.value)} required />
            </label>
            <label className="field field-stack">
              <span>入金額（円）<span className="req">必須</span></span>
              <div className="actions">
                <input
                  type="text"
                  inputMode="numeric"
                  className="input"
                  value={paymentAmount}
                  onChange={(e) => setPaymentAmount(e.target.value)}
                  placeholder="例: 110000"
                  required
                  autoFocus
                />
                {paymentSummary && paymentSummary.unpaidAmount > 0 && (
                  <button
                    type="button"
                    className="btn sm"
                    onClick={() => setPaymentAmount(String(paymentSummary.unpaidAmount))}
                  >
                    残額入力
                  </button>
                )}
              </div>
            </label>
            {desktop && (
              <>
                <label className="field field-stack">
                  <span>振込手数料（円）</span>
                  <input type="text" inputMode="numeric" value={paymentFee} onChange={(e) => setPaymentFee(e.target.value)} placeholder="0" />
                </label>
                <label className="field field-stack">
                  <span>実際の源泉徴収額（円）</span>
                  <input type="text" inputMode="numeric" value={paymentWithholding} onChange={(e) => setPaymentWithholding(e.target.value)} placeholder="0" />
                </label>
              </>
            )}
            <label className="field field-stack">
              <span>入金方法</span>
              <input type="text" value={paymentMethod} onChange={(e) => setPaymentMethod(e.target.value)} placeholder="銀行振込 / クレカ等" />
            </label>
            <label className="field field-stack">
              <span>メモ</span>
              <input type="text" value={paymentNote} onChange={(e) => setPaymentNote(e.target.value)} placeholder="任意" />
            </label>
          </div>
          <div className="actions" style={{ marginTop: 14 }}>
            <button type="submit" className="btn primary" disabled={paymentSaving}>
              {paymentSaving ? '記録中…' : '入金を記録 (Ctrl+Enter)'}
            </button>
          </div>
        </form>

        <h3 style={{ marginTop: 22 }}>入金履歴</h3>
        {payments.length === 0 && !paymentLoading ? (
          <p className="muted">まだ入金記録がありません。</p>
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>入金日</th>
                  <th className="num">入金額</th>
                  {desktop && <><th className="num">手数料</th><th className="num">源泉</th></>}
                  <th>方法 / メモ</th>
                  <th></th>
                </tr>
              </thead>
              <tbody>
                {payments.map((p) => (
                  <tr key={p.id}>
                    <td style={{ whiteSpace: 'nowrap' }}>{p.paidOn}</td>
                    <td className="num">{formatYen(p.amount)}</td>
                    {desktop && (
                      <>
                        <td className="num">{formatYen(p.feeAmount ?? 0)}</td>
                        <td className="num">{formatYen(p.withholdingApplied ?? 0)}</td>
                      </>
                    )}
                    <td>{[p.method, p.note].filter(Boolean).join(' / ') || '—'}</td>
                    <td>
                      <button
                        type="button"
                        className="btn sm danger"
                        disabled={paymentSaving}
                        onClick={() => setDeletePaymentTarget(p)}
                      >
                        削除
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Drawer>

      {/* 注文削除確認 */}
      <ConfirmDialog
        open={deleteOrderTarget !== null}
        title="注文を削除しますか？"
        message="この操作は取り消せません。削除操作は監査ログに記録されます。"
        details={
          deleteOrderTarget
            ? [
                `商品名: ${String(deleteOrderTarget.productTitle ?? '—')}`,
                `注文日: ${String(deleteOrderTarget.orderedAt ?? '—')}`,
                `税込金額: ${formatYen(orderAmount(deleteOrderTarget))}`,
              ]
            : undefined
        }
        confirmLabel="削除する"
        danger
        busy={deleting}
        onConfirm={() => void handleDeleteOrder()}
        onCancel={() => setDeleteOrderTarget(null)}
      />

      {/* 入金削除確認 */}
      <ConfirmDialog
        open={deletePaymentTarget !== null}
        title="入金記録を削除しますか？"
        message="削除操作は監査ログに記録されます。"
        details={
          deletePaymentTarget
            ? [
                `入金日: ${deletePaymentTarget.paidOn}`,
                `入金額: ${formatYen(deletePaymentTarget.amount)}`,
                ...(deletePaymentTarget.feeExpenseId
                  ? ['連動して作成された支払手数料の経費レコードも同時に削除されます。']
                  : []),
              ]
            : undefined
        }
        confirmLabel="削除する"
        danger
        busy={deleting}
        onConfirm={() => void handlePaymentDeleteConfirm()}
        onCancel={() => setDeletePaymentTarget(null)}
      />
    </div>
  );
}
