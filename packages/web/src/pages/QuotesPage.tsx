import { TaxRateField, fillProduct } from './ProductsPage.js';
import { useEffect, useMemo, useState } from 'react';
import { Link, useSearchParams } from 'react-router-dom';
import { api } from '../api.js';
import { ConfirmDialog } from '../components/ConfirmDialog.js';
import { Drawer } from '../components/Drawer.js';
import { EmptyState } from '../components/EmptyState.js';
import { useToast } from '../components/ToastProvider.js';
import { formatYen, parseNonNegativeInt, todayStr, toJapaneseError } from '../lib/format.js';

type QuoteStatus = 'draft' | 'sent' | 'accepted' | 'declined' | 'expired' | 'converted';

interface QuoteItem {
  id?: string;
  productId?: string | number | null;
  description?: string | null;
  quantity: number;
  unitPriceTaxIncluded: number;
  taxRateBps?: number | null;
  subtotalTaxIncluded?: number;
}

interface Quote {
  id: string;
  quoteNo: string;
  customerId?: string | number | null;
  issuedAt: string;
  validUntil?: string | null;
  status: QuoteStatus;
  subtotalTaxIncluded: number;
  taxAmount?: number | null;
  note?: string | null;
  convertedOrderId?: string | null;
  createdAt: string;
  items: QuoteItem[];
}

interface Customer {
  id: number;
  name: string;
}

interface Product {
  id: number | string;
  title?: string;
  name?: string;
  priceTaxIncluded?: number;
  taxRateBps?: number | null;
}

interface ConvertResult {
  quote: Quote;
  order: { id: string; orderNo?: string; [k: string]: unknown };
}

const STATUS_LABELS: Record<QuoteStatus, string> = {
  draft: '下書き',
  sent: '送付済',
  accepted: '承認済',
  declined: '辞退',
  expired: '期限切',
  converted: '注文変換済',
};

const STATUS_BADGE: Record<QuoteStatus, string> = {
  draft: 'badge badge-default',
  sent: 'badge badge-info',
  accepted: 'badge badge-ok',
  declined: 'badge badge-danger',
  expired: 'badge badge-muted',
  converted: 'badge badge-converted',
};

interface FormItem {
  manual: {price: boolean; rate: boolean};
  productId: string;
  description: string;
  quantity: string;
  unitPriceTaxIncluded: string;
  taxRateBps: string;
}

function emptyFormItem(): FormItem {
  return { manual: {price: false, rate: false}, productId: '', description: '', quantity: '1', unitPriceTaxIncluded: '', taxRateBps: '' };
}

function calcClientTotal(items: FormItem[]): number {
  return items.reduce((sum, it) => {
    const qty = parseNonNegativeInt(it.quantity) ?? 0;
    const unit = parseNonNegativeInt(it.unitPriceTaxIncluded) ?? 0;
    return sum + qty * unit;
  }, 0);
}

export function QuotesPage() {
  const toast = useToast();
  const [searchParams, setSearchParams] = useSearchParams();

  const [quotes, setQuotes] = useState<Quote[]>([]);
  const [customers, setCustomers] = useState<Customer[]>([]);
  const [products, setProducts] = useState<Product[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [formOpen, setFormOpen] = useState(false);
  const [editId, setEditId] = useState<string | null>(null);
  const [formQuoteNo, setFormQuoteNo] = useState('');
  const [formIssuedAt, setFormIssuedAt] = useState(todayStr());
  const [formValidUntil, setFormValidUntil] = useState('');
  const [formCustomerId, setFormCustomerId] = useState('');
  const [formNote, setFormNote] = useState('');
  const [formStatus, setFormStatus] = useState<QuoteStatus>('draft');
  const [formItems, setFormItems] = useState<FormItem[]>([emptyFormItem()]);
  const [formError, setFormError] = useState<string | null>(null);
  const [formLoading, setFormLoading] = useState(false);

  const [statusLoading, setStatusLoading] = useState<Record<string, boolean>>({});
  const [convertLoading, setConvertLoading] = useState<Record<string, boolean>>({});
  const [convertMsg, setConvertMsg] = useState<Record<string, { orderId: string; text: string }>>({});
  const [actionError, setActionError] = useState<Record<string, string>>({});
  const [deleteTarget, setDeleteTarget] = useState<Quote | null>(null);
  const [deleting, setDeleting] = useState(false);

  const load = () => {
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<Quote[]>('/api/quotes'),
      api.get<Customer[]>('/api/customers').catch(() => [] as Customer[]),
      api.get<Product[]>('/api/products').catch(() => [] as Product[]),
    ])
      .then(([qs, cs, ps]) => {
        setQuotes(qs);
        setCustomers(cs);
        setProducts(ps);
      })
      .catch((e: unknown) => setError(toJapaneseError(e)))
      .finally(() => setLoading(false));
  };

  useEffect(load, []);

  useEffect(() => {
    if (searchParams.get('new') === '1') {
      openCreate();
      const next = new URLSearchParams(searchParams);
      next.delete('new');
      setSearchParams(next, { replace: true });
    }
  }, [searchParams]);

  const customerMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const c of customers) m.set(String(c.id), c.name);
    return m;
  }, [customers]);

  const productMap = useMemo(() => {
    const m = new Map<string, Product>();
    for (const p of products) m.set(String(p.id), p);
    return m;
  }, [products]);

  const openCreate = () => {
    setEditId(null);
    setFormQuoteNo('');
    setFormIssuedAt(todayStr());
    setFormValidUntil('');
    setFormCustomerId('');
    setFormNote('');
    setFormStatus('draft');
    setFormItems([emptyFormItem()]);
    setFormError(null);
    setFormOpen(true);
  };

  const openEdit = (q: Quote) => {
    setEditId(q.id);
    setFormQuoteNo(q.quoteNo);
    setFormIssuedAt(q.issuedAt);
    setFormValidUntil(q.validUntil ?? '');
    setFormCustomerId(q.customerId != null ? String(q.customerId) : '');
    setFormNote(q.note ?? '');
    setFormStatus(q.status);
    setFormItems(
      q.items.length > 0
        ? q.items.map((it) => ({
            manual: {price: false, rate: false},
            productId: it.productId != null ? String(it.productId) : '',
            description: it.description ?? '',
            quantity: String(it.quantity),
            unitPriceTaxIncluded: String(it.unitPriceTaxIncluded),
            taxRateBps: String(it.taxRateBps ?? ''),
          }))
        : [emptyFormItem()],
    );
    setFormError(null);
    setFormOpen(true);
  };

  const openDuplicate = (q: Quote) => {
    setEditId(null);
    setFormQuoteNo(`${q.quoteNo}-COPY`);
    setFormIssuedAt(todayStr());
    setFormValidUntil('');
    setFormCustomerId(q.customerId != null ? String(q.customerId) : '');
    setFormNote(q.note ?? '');
    setFormStatus('draft');
    setFormItems(
      q.items.length > 0
        ? q.items.map((it) => ({
            manual: {price: false, rate: false},
            productId: it.productId != null ? String(it.productId) : '',
            description: it.description ?? '',
            quantity: String(it.quantity),
            unitPriceTaxIncluded: String(it.unitPriceTaxIncluded),
            taxRateBps: String(it.taxRateBps ?? ''),
          }))
        : [emptyFormItem()],
    );
    setFormError(null);
    setFormOpen(true);
    toast.info('見積書を複製しました。見積番号と発行日を確認してください。');
  };

  const addFormItem = () => setFormItems((prev) => [...prev, emptyFormItem()]);

  const removeFormItem = (idx: number) =>
    setFormItems((prev) => prev.filter((_, i) => i !== idx));

  const updateFormItem = (idx: number, field: Exclude<keyof FormItem, 'manual'>, value: string) => {
    setFormItems((prev) =>
      prev.map((it, i) => {
        if (i !== idx) return it;
        if (field === 'productId') {
          const prod = productMap.get(value);
          if (prod) {
            return {
              ...it,
              productId: value,
              description: it.description && it.description !== productMap.get(it.productId)?.title
                ? it.description : prod.title ?? prod.name ?? '',
              ...fillProduct(it.unitPriceTaxIncluded, it.taxRateBps, prod, it.manual),
            };
          }
        }
        const manual = {...it.manual};
        if (field === 'unitPriceTaxIncluded') manual.price = !!value.trim();
        if (field === 'taxRateBps') manual.rate = value !== '';
        return { ...it, manual, [field]: value };
      }),
    );
  };

  const handleSubmit = async (ev: React.FormEvent) => {
    ev.preventDefault();
    setFormError(null);
    setFormLoading(true);

    const items = formItems
      .filter((it) => it.description.trim() || it.unitPriceTaxIncluded.trim() || it.productId.trim())
      .map((it) => ({
        productId: it.productId ? Number(it.productId) : undefined,
        taxRateBps: it.taxRateBps ? Number(it.taxRateBps) : null,
        description: it.description.trim() || undefined,
        quantity: parseNonNegativeInt(it.quantity) || 1,
        unitPriceTaxIncluded: parseNonNegativeInt(it.unitPriceTaxIncluded) ?? 0,
      }));

    const body = {
      quoteNo: formQuoteNo,
      issuedAt: formIssuedAt,
      validUntil: formValidUntil || undefined,
      customerId: formCustomerId ? Number(formCustomerId) : undefined,
      status: formStatus,
      note: formNote || undefined,
      items,
    };

    try {
      if (editId) {
        await api.put(`/api/quotes/${editId}`, body);
        toast.success('見積書を更新しました。');
      } else {
        await api.post('/api/quotes', body);
        toast.success('見積書を作成しました。');
      }
      setFormOpen(false);
      load();
    } catch (e: unknown) {
      setFormError(toJapaneseError(e));
    } finally {
      setFormLoading(false);
    }
  };

  const handleStatusChange = async (id: string, status: QuoteStatus) => {
    setStatusLoading((prev) => ({ ...prev, [id]: true }));
    setActionError((prev) => ({ ...prev, [id]: '' }));
    try {
      const updated = await api.post<Quote>(`/api/quotes/${id}/status`, { status });
      setQuotes((prev) => prev.map((q) => (q.id === id ? updated : q)));
      toast.success(`ステータスを「${STATUS_LABELS[status]}」に変更しました。`);
    } catch (e: unknown) {
      setActionError((prev) => ({ ...prev, [id]: toJapaneseError(e) }));
    } finally {
      setStatusLoading((prev) => ({ ...prev, [id]: false }));
    }
  };

  const handleConvert = async (id: string) => {
    setConvertLoading((prev) => ({ ...prev, [id]: true }));
    setActionError((prev) => ({ ...prev, [id]: '' }));
    try {
      const result = await api.post<ConvertResult>(`/api/quotes/${id}/convert`);
      const orderNo = result.order.orderNo ?? result.order.id;
      setConvertMsg((prev) => ({
        ...prev,
        [id]: { orderId: String(result.order.id), text: `注文へ変換しました（注文番号: ${String(orderNo)}）` },
      }));
      setQuotes((prev) => prev.map((q) => (q.id === id ? result.quote : q)));
      toast.success(`見積書を注文へ変換しました（${String(orderNo)}）。`);
    } catch (e: unknown) {
      const err = e as { data?: { error?: string; message?: string } };
      if (err?.data?.error === 'cannot_convert') {
        setActionError((prev) => ({
          ...prev,
          [id]: `変換不可: ${err.data?.message ?? '変換済み、または商品未選択の行が含まれています'}`,
        }));
      } else {
        setActionError((prev) => ({ ...prev, [id]: toJapaneseError(e) }));
      }
    } finally {
      setConvertLoading((prev) => ({ ...prev, [id]: false }));
    }
  };

  const confirmDelete = async () => {
    if (!deleteTarget) return;
    setDeleting(true);
    try {
      await api.del(`/api/quotes/${deleteTarget.id}`);
      setQuotes((prev) => prev.filter((q) => q.id !== deleteTarget.id));
      toast.success(`見積書「${deleteTarget.quoteNo}」を削除しました。`);
      setDeleteTarget(null);
    } catch (e: unknown) {
      toast.error(toJapaneseError(e));
    } finally {
      setDeleting(false);
    }
  };

  const clientTotal = calcClientTotal(formItems);
  const hasUnlinkedItem = formItems.some((it) => (it.description.trim() || it.unitPriceTaxIncluded.trim()) && !it.productId);

  return (
    <div>
      <div className="page-header">
        <div>
          <h1>見積書管理</h1>
          <p className="lead">見積書の作成・送付・承認・注文変換を管理します。</p>
        </div>
        <div className="actions">
          <button type="button" className="btn primary" onClick={openCreate}>+ 見積書を作成</button>
        </div>
      </div>

      {error && <p className="error" role="alert">{error}</p>}
      {loading && <p className="muted">読み込み中…</p>}

      <section className="card">
        <h2>見積一覧（{quotes.length}件）</h2>
        {!loading && quotes.length === 0 ? (
          <EmptyState
            message="まだ見積書がありません。"
            actionLabel="+ 最初の見積書を作成"
            onAction={openCreate}
          />
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>見積番号 / 顧客</th>
                  <th>発行日</th>
                  <th>有効期限</th>
                  <th>状態</th>
                  <th className="num">税込合計</th>
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {quotes.map((q) => (
                  <tr key={q.id}>
                    <td>
                      <div style={{ fontWeight: 600 }}>{q.quoteNo}</div>
                      {q.customerId != null && customerMap.get(String(q.customerId)) && (
                        <div className="muted" style={{ fontSize: 12 }}>{customerMap.get(String(q.customerId))}</div>
                      )}
                    </td>
                    <td style={{ whiteSpace: 'nowrap' }}>{q.issuedAt}</td>
                    <td style={{ whiteSpace: 'nowrap' }}>{q.validUntil ?? '—'}</td>
                    <td>
                      <span className={STATUS_BADGE[q.status] ?? 'badge badge-default'}>
                        {STATUS_LABELS[q.status] ?? q.status}
                      </span>
                    </td>
                    <td className="num">{formatYen(q.subtotalTaxIncluded)}</td>
                    <td>
                      <div className="actions" style={{ gap: 4 }}>
                        <select
                          aria-label={`${q.quoteNo} の状態`}
                          className="input"
                          style={{ padding: '4px 6px', fontSize: 12, flex: 'none', width: 'auto' }}
                          value={q.status}
                          disabled={statusLoading[q.id]}
                          onChange={(e) => void handleStatusChange(q.id, e.target.value as QuoteStatus)}
                        >
                          {(Object.keys(STATUS_LABELS) as QuoteStatus[]).map((s) => (
                            <option key={s} value={s}>{STATUS_LABELS[s]}</option>
                          ))}
                        </select>
                        <button type="button" className="btn sm" onClick={() => openEdit(q)}>編集</button>
                        <button type="button" className="btn sm" onClick={() => openDuplicate(q)}>複製</button>
                        <Link className="btn sm" to={`/quotes/${q.id}/print`}>印刷</Link>
                        {q.status === 'accepted' && (
                          <button
                            type="button"
                            className="btn sm primary"
                            disabled={convertLoading[q.id]}
                            onClick={() => void handleConvert(q.id)}
                          >
                            {convertLoading[q.id] ? '変換中…' : '注文へ変換'}
                          </button>
                        )}
                        <button type="button" className="btn sm danger" onClick={() => setDeleteTarget(q)}>
                          削除
                        </button>
                      </div>
                      {convertMsg[q.id] && (
                        <div className="saved" style={{ marginTop: 4, fontSize: 12 }}>
                          {convertMsg[q.id]!.text}{' '}
                          <Link to="/sales">売上・請求を開く →</Link>
                        </div>
                      )}
                      {actionError[q.id] && (
                        <div className="error" style={{ marginTop: 4, fontSize: 12 }}>{actionError[q.id]}</div>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <Drawer
        open={formOpen}
        title={editId ? '見積書を編集' : '見積書を作成'}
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
          <div className="form-grid">
            <label className="field field-stack">
              <span>見積番号 <span className="req">必須</span></span>
              <input
                type="text"
                value={formQuoteNo}
                onChange={(e) => setFormQuoteNo(e.target.value)}
                placeholder="例: QUO-2026-001"
                required
                autoFocus
              />
            </label>
            <label className="field field-stack">
              <span>状態</span>
              <select value={formStatus} onChange={(e) => setFormStatus(e.target.value as QuoteStatus)}>
                {(Object.keys(STATUS_LABELS) as QuoteStatus[]).map((s) => (
                  <option key={s} value={s}>{STATUS_LABELS[s]}</option>
                ))}
              </select>
            </label>
            <label className="field field-stack">
              <span>発行日 <span className="req">必須</span></span>
              <input type="date" value={formIssuedAt} onChange={(e) => setFormIssuedAt(e.target.value)} required />
            </label>
            <label className="field field-stack">
              <span>有効期限</span>
              <input type="date" value={formValidUntil} onChange={(e) => setFormValidUntil(e.target.value)} />
            </label>
          </div>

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
            <span>備考</span>
            <textarea value={formNote} onChange={(e) => setFormNote(e.target.value)} rows={2} placeholder="任意" />
          </label>

          <div style={{ marginTop: 16 }}>
            <div className="card-header">
              <h3>明細行</h3>
              <button type="button" className="btn sm" onClick={addFormItem}>+ 行追加</button>
            </div>
            {hasUnlinkedItem && (
              <p className="muted" style={{ margin: '0 0 8px', color: 'var(--warn)' }}>
                ※ 商品未選択の自由記述行を含む見積書は「注文へ変換」できません。
              </p>
            )}
            <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              {formItems.map((it, idx) => {
                const qty = parseNonNegativeInt(it.quantity) ?? 0;
                const unit = parseNonNegativeInt(it.unitPriceTaxIncluded) ?? 0;
                const sub = qty * unit;
                return (
                  <div
                    key={idx}
                    style={{
                      padding: 10,
                      borderRadius: 8,
                      border: '1px solid var(--border)',
                      background: 'var(--panel-2)',
                    }}
                  >
                    <div className="form-grid">
                      <label className="field field-stack">
                        <span>商品（選択で単価自動入力）</span>
                        <select value={it.productId} onChange={(e) => updateFormItem(idx, 'productId', e.target.value)}>
                          <option value="">自由記述（変換不可）</option>
                          {products.map((p) => (
                            <option key={p.id} value={String(p.id)}>
                              {p.title ?? p.name ?? `商品 #${p.id}`}
                              {p.priceTaxIncluded != null ? ` (${formatYen(p.priceTaxIncluded)})` : ''}
                            </option>
                          ))}
                        </select>
                      </label>
                      <label className="field field-stack">
                        <span>説明</span>
                        <input
                          type="text"
                          value={it.description}
                          onChange={(e) => updateFormItem(idx, 'description', e.target.value)}
                          placeholder="品目・作業内容"
                        />
                      </label>
                      <label className="field field-stack">
                        <span>数量</span>
                        <input
                          type="text"
                          inputMode="numeric"
                          value={it.quantity}
                          onChange={(e) => updateFormItem(idx, 'quantity', e.target.value)}
                        />
                      </label>
                      <label className="field field-stack">
                        <span>単価（税込・円）</span>
                        <input
                          type="text"
                          inputMode="numeric"
                          value={it.unitPriceTaxIncluded}
                          onChange={(e) => updateFormItem(idx, 'unitPriceTaxIncluded', e.target.value)}
                          placeholder="0"
                        />
                      </label>
                      <TaxRateField value={it.taxRateBps} change={v => updateFormItem(idx, 'taxRateBps', v)} />
                    </div>
                    <div className="actions" style={{ justifyContent: 'space-between', marginTop: 8 }}>
                      <span className="muted">小計: <strong className="num">{formatYen(sub)}</strong></span>
                      <button
                        type="button"
                        className="btn sm danger"
                        onClick={() => removeFormItem(idx)}
                        disabled={formItems.length === 1}
                      >
                        行を削除
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
            <div style={{ display: 'flex', justifyContent: 'space-between', marginTop: 12, paddingTop: 10, borderTop: '1px solid var(--border)' }}>
              <span className="muted">税込合計（クライアント表示）</span>
              <strong className="num" style={{ fontSize: 16 }}>{formatYen(clientTotal)}</strong>
            </div>
          </div>

          {formError && <p className="error" role="alert" style={{ marginTop: 12 }}>{formError}</p>}

          <div className="actions" style={{ marginTop: 18 }}>
            <button type="submit" className="btn primary" disabled={formLoading}>
              {formLoading ? '保存中…' : editId ? '更新する (Ctrl+Enter)' : '登録する (Ctrl+Enter)'}
            </button>
            <button type="button" className="btn" onClick={() => setFormOpen(false)}>キャンセル</button>
          </div>
        </form>
      </Drawer>

      <ConfirmDialog
        open={deleteTarget !== null}
        title="見積書を削除しますか？"
        message="この操作は取り消せません。削除操作は監査ログに記録されます。"
        details={
          deleteTarget
            ? [`見積番号: ${deleteTarget.quoteNo}`, `税込合計: ${formatYen(deleteTarget.subtotalTaxIncluded)}`]
            : undefined
        }
        confirmLabel="削除する"
        danger
        busy={deleting}
        onConfirm={() => void confirmDelete()}
        onCancel={() => setDeleteTarget(null)}
      />
    </div>
  );
}
