import { useEffect, useMemo, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { ConfirmDialog } from '../components/ConfirmDialog.js';
import { METHODS } from './FixedAssetsPage.js';
import { Drawer, EntryDrawer } from '../components/Drawer.js';
import { DataTable } from '../components/DataTable.js';
import { type LedgerRow, useLedgerDetail, yen } from '../lib/ledgerList.js';
import { useToast } from '../components/ToastProvider.js';
import {
  bpsToPercentStr,
  currentMonth,
  formatYen,
  parseNonNegativeInt,
  percentStrToBps,
  todayStr,
  toJapaneseError,
} from '../lib/format.js';

const INVOICE_LABELS = {
  qualified: '適格',
  non_qualified: '非適格',
  tax_exempt_or_out_of_scope: '非課税・対象外',
} as const;
type InvoiceStatus = keyof typeof INVOICE_LABELS;

interface ExpenseRow extends LedgerRow {
  spentAt: string;
  vendor: string | null;
  category: string;
  invoiceStatus: InvoiceStatus;
  businessUseRatioBps: number;
  hasAttachment: boolean;
}

interface Expense {
  paymentMethod?: string | null;
  id?: number;
  spentAt: string;
  vendor?: string | null;
  category: string;
  amountTaxIncluded: number;
  attachmentId?: number | null;
  invoiceStatus?: InvoiceStatus;
  supplierInvoiceNo?: string | null;
  taxRateBps?: number;
  businessUseRatioBps?: number;
  deductibleAmountTaxIncluded?: number | null;
}

interface AttachmentOption {
  id: number;
  transactionDate: string | null;
  amountTaxIncluded: number | null;
  counterparty: string | null;
  label: string | null;
  originalFilename: string | null;
}

interface ExpensesSummary {
  month: string;
  amountTaxIncluded: number;
}

interface ApportionmentRule {
  id: number;
  category: string;
  businessUseRatioBps: number;
  basisNote: string | null;
}

interface ApportionmentSummary {
  year: number;
  grossTotal: number;
  deductibleTotal: number;
  ownerDrawTotal: number;
  deductibleTaxTotal: number;
}

type ScopeFilter = 'month' | 'all';
type AttachmentFilter = 'all' | 'missing';


interface ExpenseFormState {
  paymentMethod: string;
  spentAt: string;
  vendor: string;
  category: string;
  amountText: string;
  attachmentId: string;
  invoiceStatus: InvoiceStatus;
  supplierInvoiceNo: string;
  taxRateBps: number;
  ratioPercent: string;
}

const makeEmptyForm = (): ExpenseFormState => ({
  spentAt: todayStr(),
  paymentMethod: '',
  vendor: '',
  category: '',
  amountText: '',
  attachmentId: '',
  invoiceStatus: 'qualified',
  supplierInvoiceNo: '',
  taxRateBps: 1000,
  ratioPercent: '',
});

const EMPTY_RULE = { category: '', ratioPercent: '100', basisNote: '', applyToExisting: false };
const RULES_PATH = '/api/expenses/apportionment-rules';

export function ExpensesPage() {
  const desktop = isTauriDesktop();
  const toast = useToast();
  const [searchParams, setSearchParams] = useSearchParams();

  const month = searchParams.get('month') || currentMonth();
  const scope: ScopeFilter = searchParams.get('scope') === 'all' ? 'all' : 'month';
  const attFilter: AttachmentFilter = searchParams.get('att') === 'missing' ? 'missing' : 'all';
  const keyword = searchParams.get('q') || '';

  const [revision, setRevision] = useState(0);
  const [attachments, setAttachments] = useState<AttachmentOption[]>([]);
  const [summary, setSummary] = useState<ExpensesSummary | null>(null);
  const [rules, setRules] = useState<ApportionmentRule[]>([]);
  const [annual, setAnnual] = useState<ApportionmentSummary | null>(null);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [editingId, setEditingId] = useState<number | null>(null);
  const [form, setForm] = useState<ExpenseFormState>(makeEmptyForm);
  const [formError, setFormError] = useState<string | null>(null);

  const [ruleForm, setRuleForm] = useState(EMPTY_RULE);
  const [ruleId, setRuleId] = useState<number | null>(null);

  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);

  const [deleteExpenseTarget, setDeleteExpenseTarget] = useState<Expense | null>(null);
  const [deleteRuleTarget, setDeleteRuleTarget] = useState<ApportionmentRule | null>(null);

  const updateParam = (key: string, value: string | null) => {
    const next = new URLSearchParams(searchParams);
    next.delete('expenseId');
    if (!value) next.delete(key);
    else next.set(key, value);
    setSearchParams(next, { replace: true });
  };

  const loadSummary = () => {
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<ExpensesSummary[]>('/api/expenses/summary?month=' + month),
      desktop ? api.get<ApportionmentRule[]>(RULES_PATH) : Promise.resolve([]),
      desktop && month
        ? api.get<ApportionmentSummary>('/api/expenses/apportionment-summary?year=' + month.slice(0, 4))
        : Promise.resolve(null),
      desktop ? api.get<AttachmentOption[]>('/api/attachments').catch(() => [] as AttachmentOption[]) : Promise.resolve([]),
    ])
      .then(([months, nextRules, nextAnnual, nextAtts]) => {
        setSummary(months.find((row) => row.month === month) ?? null);
        setRules(nextRules);
        setAnnual(nextAnnual);
        setAttachments(nextAtts);
      })
      .catch((problem: unknown) => setError(toJapaneseError(problem)))
      .finally(() => setLoading(false));
  };

  useEffect(loadSummary, [month, toast.deletionRevision.expense]);
  const load = () => {
    setRevision(v => v + 1);
    loadSummary();
  };

  // Support ?new=1 or prefill from AttachmentsPage
  useEffect(() => {
    if (searchParams.get('new') === '1' || searchParams.get('prefill') === '1') {
      const next = makeEmptyForm();
      if (searchParams.get('spentAt')) next.spentAt = searchParams.get('spentAt')!;
      if (searchParams.get('vendor')) next.vendor = searchParams.get('vendor')!;
      if (searchParams.get('amount')) next.amountText = searchParams.get('amount')!;
      if (searchParams.get('attachmentId')) next.attachmentId = searchParams.get('attachmentId')!;
      setEditingId(null);
      setForm(next);
      setFormError(null);
      setDrawerOpen(true);

      const cleaned = new URLSearchParams(searchParams);
      for (const k of ['new', 'prefill', 'spentAt', 'vendor', 'amount', 'attachmentId']) cleaned.delete(k);
      setSearchParams(cleaned, { replace: true });
    }
  }, [searchParams]);

  const [categories, setCategories] = useState<string[]>([]);
  const categorySuggestions = useMemo(() => {
    const set = new Set<string>();
    for (const r of rules) if (r.category) set.add(r.category);
    for (const name of categories) set.add(name);
    return [...set].sort();
  }, [categories, rules]);

  const openCreate = () => {
    setEditingId(null);
    setForm(makeEmptyForm());
    setFormError(null);
    setDrawerOpen(true);
  };

  const openEdit = (row: Expense) => {
    setEditingId(row.id ?? null);
    setForm({
      spentAt: row.spentAt || todayStr(),
      paymentMethod: row.paymentMethod ?? '',
      vendor: row.vendor ?? '',
      category: row.category,
      amountText: String(row.amountTaxIncluded),
      attachmentId: row.attachmentId != null ? String(row.attachmentId) : '',
      invoiceStatus: row.invoiceStatus ?? 'qualified',
      supplierInvoiceNo: row.supplierInvoiceNo ?? '',
      taxRateBps: row.taxRateBps ?? 1000,
      ratioPercent: row.businessUseRatioBps != null ? bpsToPercentStr(row.businessUseRatioBps) : '',
    });
    setFormError(null);
    setDrawerOpen(true);
  };

  const detail = useLedgerDetail<Expense>('expenses', openEdit, setError);

  const openDuplicate = (row: Expense) => {
    setEditingId(null);
    setForm({
      spentAt: todayStr(),
      paymentMethod: row.paymentMethod ?? '',
      vendor: row.vendor ?? '',
      category: row.category,
      amountText: String(row.amountTaxIncluded),
      attachmentId: '', // 証憑は引き継がない
      invoiceStatus: row.invoiceStatus ?? 'qualified',
      supplierInvoiceNo: row.supplierInvoiceNo ?? '',
      taxRateBps: row.taxRateBps ?? 1000,
      ratioPercent: row.businessUseRatioBps != null ? bpsToPercentStr(row.businessUseRatioBps) : '',
    });
    setFormError(null);
    setDrawerOpen(true);
    toast.info('経費を複製しました。日付・金額・証憑を確認して登録してください。');
  };

  const saveExpense = async (idempotencyKey: string) => {
    setFormError(null);
    if (!form.spentAt.trim() || !form.category.trim()) {
      setFormError('支出日とカテゴリを入力してください。');
      return;
    }
    const amount = parseNonNegativeInt(form.amountText);
    if (amount === null) {
      setFormError('税込金額は0以上の整数で入力してください。');
      return;
    }
    let ratioBps: number | undefined = undefined;
    if (desktop && form.ratioPercent.trim()) {
      const parsed = percentStrToBps(form.ratioPercent);
      if (parsed === null) {
        setFormError('事業利用率は 0〜100（小数第2位まで）で入力してください。');
        return;
      }
      ratioBps = parsed;
    }

    const body: Record<string, unknown> = {
      spentAt: form.spentAt,
      paymentMethod: form.paymentMethod.trim() || null,
      vendor: form.vendor.trim() || null,
      category: form.category.trim(),
      amountTaxIncluded: amount,
    };
    if (desktop) {
      body.invoiceStatus = form.invoiceStatus;
      body.supplierInvoiceNo = form.supplierInvoiceNo.trim() || null;
      body.taxRateBps = form.taxRateBps;
      if (ratioBps !== undefined) body.businessUseRatioBps = ratioBps;
      if (form.attachmentId) body.attachmentId = Number(form.attachmentId);
      else if (editingId !== null) body.attachmentId = null;
    }

    setSaving(true);
    try {
      if (editingId !== null) {
        await api.put<Expense>('/api/expenses/' + editingId, body);
        toast.success('経費を更新しました。');
      } else {
        await api.post<Expense>('/api/expenses', {...body, idempotencyKey});
        toast.success('経費を登録しました。');
      }
      load();
      return true;
    } catch (problem: unknown) {
      setFormError(toJapaneseError(problem));
    } finally {
      setSaving(false);
    }
  };

  const confirmDeleteExpense = async () => {
    if (!deleteExpenseTarget?.id) return;
    setSaving(true);
    try {
      await toast.schedule('expense', Number(deleteExpenseTarget.id));
      setDeleteExpenseTarget(null);
    } catch (problem: unknown) {
      toast.error(toJapaneseError(problem));
    } finally {
      setSaving(false);
    }
  };

  const saveRule = async (ev: React.FormEvent) => {
    ev.preventDefault();
    const bps = percentStrToBps(ruleForm.ratioPercent);
    if (!ruleForm.category.trim() || bps === null) {
      setError('カテゴリと 0〜100% の事業利用率を入力してください。');
      return;
    }
    setSaving(true);
    setError(null);
    const payload = {
      category: ruleForm.category.trim(),
      businessUseRatioBps: bps,
      basisNote: ruleForm.basisNote.trim(),
      applyToExisting: ruleForm.applyToExisting,
    };
    try {
      if (ruleId === null) {
        await api.post<ApportionmentRule>(RULES_PATH, payload);
        toast.success('家事按分ルールを追加しました。');
      } else {
        await api.put<ApportionmentRule>(RULES_PATH + '/' + ruleId, payload);
        toast.success('家事按分ルールを更新しました。');
      }
      setRuleForm(EMPTY_RULE);
      setRuleId(null);
      load();
    } catch (problem: unknown) {
      setError(toJapaneseError(problem));
    } finally {
      setSaving(false);
    }
  };

  const confirmDeleteRule = async () => {
    if (!deleteRuleTarget) return;
    setSaving(true);
    try {
      await api.del(RULES_PATH + '/' + deleteRuleTarget.id);
      if (ruleId === deleteRuleTarget.id) {
        setRuleId(null);
        setRuleForm(EMPTY_RULE);
      }
      toast.success('家事按分ルールを削除しました。');
      setDeleteRuleTarget(null);
      load();
    } catch (problem: unknown) {
      toast.error(toJapaneseError(problem));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div>
      <div className="page-header">
        <div>
          <h1>経費管理</h1>
          <p className="lead">経費の登録・家事按分・証憑紐付け・CSV出力を行います。</p>
        </div>
        <div className="actions">
          <button type="button" className="btn primary" onClick={openCreate}>+ 経費を登録</button>
          <button
            type="button"
            className="btn"
            onClick={() =>
              void api
                .downloadCsv('/api/expenses/export', 'expenses.csv')
                .then((saved) => { if (saved) toast.success('全期間の経費CSVを出力しました。'); })
                .catch((problem: unknown) => toast.error(toJapaneseError(problem)))
            }
          >
            CSV出力（全期間）
          </button>
        </div>
      </div>

      {/* フィルタバー */}
      <div className="filter-bar">
        <label className="field">
          <span>集計対象月</span>
          <input type="month" value={month} onChange={(e) => updateParam('month', e.target.value)} />
        </label>
        <div className="chip-group" role="group" aria-label="表示期間">
          <button type="button" className={scope === 'month' ? 'chip active' : 'chip'} onClick={() => updateParam('scope', null)}>
            {month} のみ
          </button>
          <button type="button" className={scope === 'all' ? 'chip active' : 'chip'} onClick={() => updateParam('scope', 'all')}>
            全期間
          </button>
        </div>
        {desktop && (
          <div className="chip-group" role="group" aria-label="証憑フィルタ">
            <button type="button" className={attFilter === 'all' ? 'chip active' : 'chip'} onClick={() => updateParam('att', null)}>
              すべて
            </button>
            <button type="button" className={attFilter === 'missing' ? 'chip active' : 'chip'} onClick={() => updateParam('att', 'missing')}>
              証憑なしのみ
            </button>
          </div>
        )}
        <input list="expense-categories" aria-label="カテゴリ絞り込み" placeholder="カテゴリ（完全一致）"
          value={searchParams.get('category') ?? ''} onChange={e => updateParam('category', e.target.value)} />
        <input
          type="search"
          className="input u-max-width-240"
          placeholder="取引先・カテゴリで検索…"
          value={keyword}
          onChange={(e) => updateParam('q', e.target.value || null)}
        />
      </div>

      {error && <p className="error u-mt-12" role="alert">{error}</p>}
      {loading && <p className="muted u-mt-12">読み込み中…</p>}

      <div className="kpi-grid">
        {summary && (
          <div className="kpi-card">
            <div className="kpi-label">{month} 経費合計</div>
            <div className="kpi-value">{formatYen(summary.amountTaxIncluded)}</div>
          </div>
        )}
        {annual && (
          <>
            <div className="kpi-card">
              <div className="kpi-label">{annual.year}年 事業分の経費</div>
              <div className="kpi-value">{formatYen(annual.deductibleTotal)}</div>
              <div className="kpi-sub">按分前 {formatYen(annual.grossTotal)}</div>
            </div>
            <div className="kpi-card">
              <div className="kpi-label">{annual.year}年 事業主貸</div>
              <div className="kpi-value">{formatYen(annual.ownerDrawTotal)}</div>
              <div className="kpi-sub">按分後消費税 {formatYen(annual.deductibleTaxTotal)}</div>
            </div>
          </>
        )}
      </div>

      {desktop && <Promotions key={month.slice(0,4)} year={month.slice(0,4)}
        revision={revision + toast.deletionRevision.expense} changed={load} />}

      <section className="card">
        <div className="card-header">
          <h2>経費一覧（{scope === 'month' ? `${month}分` : '全期間'}）</h2>
        </div>
        <DataTable<ExpenseRow> kind="expenses" revision={revision + toast.deletionRevision.expense} reload={load} onCategories={setCategories}
          filters={new URLSearchParams({scope, month, q: keyword, att: attFilter, category: searchParams.get('category') ?? ''}).toString()}
          columns={['支出日', '取引先', 'カテゴリ', '税込金額', '消費税', 'インボイス', '事業利用率', '証憑', '操作']}
          cells={row => <>
            <td>{row.spentAt}</td>
            <td>{row.vendor || '—'}</td>
            <td>{row.category}</td>
            <td className="num">{yen(row.amountTaxIncluded)}</td>
            <td className="num">{yen(row.taxAmount)}</td>
            <td>{INVOICE_LABELS[row.invoiceStatus]}</td>
            <td className="num">{bpsToPercentStr(row.businessUseRatioBps)}%</td>
            <td>{row.hasAttachment ? <span className="badge badge-ok">紐付け済</span> : <span className="badge badge-warn">証憑なし</span>}</td>
            <td><div className="actions">
              <button className="btn sm" onClick={() => detail(row.id, openEdit)}>編集</button>
              <button className="btn sm" onClick={() => detail(row.id, openDuplicate)}>複製</button>
              <button className="btn sm danger" onClick={() => detail(row.id, setDeleteExpenseTarget)}>削除</button>
            </div></td>
          </>} />
      </section>

      {desktop && (
        <section className="card">
          <h2>家事按分ルール</h2>
          {rules.length > 0 && (
            <div className="table-wrap u-mb-16">
              <table className="data-table">
                <thead>
                  <tr>
                    <th>カテゴリ</th>
                    <th className="num">事業利用率</th>
                    <th>根拠メモ</th>
                    <th>操作</th>
                  </tr>
                </thead>
                <tbody>
                  {rules.map((rule) => (
                    <tr key={rule.id}>
                      <td>{rule.category}</td>
                      <td className="num">{bpsToPercentStr(rule.businessUseRatioBps)}%</td>
                      <td>{rule.basisNote || '—'}</td>
                      <td>
                        <div className="actions u-gap-4">
                          <button
                            type="button"
                            className="btn sm"
                            onClick={() => {
                              setRuleId(rule.id);
                              setRuleForm({
                                category: rule.category,
                                ratioPercent: bpsToPercentStr(rule.businessUseRatioBps),
                                basisNote: rule.basisNote ?? '',
                                applyToExisting: false,
                              });
                            }}
                          >
                            編集
                          </button>
                          <button type="button" className="btn sm danger" disabled={saving} onClick={() => setDeleteRuleTarget(rule)}>
                            削除
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
          <form onSubmit={(ev) => void saveRule(ev)}>
            <div className="form-grid">
              <label className="field field-stack">
                <span>ルールのカテゴリ <span className="req">必須</span></span>
                <input
                  type="text"
                  list="expense-categories"
                  value={ruleForm.category}
                  onChange={(e) => setRuleForm({ ...ruleForm, category: e.target.value })}
                  required
                />
              </label>
              <label className="field field-stack">
                <span>既定の事業利用率（%）<span className="req">必須</span></span>
                <input
                  type="text"
                  inputMode="decimal"
                  value={ruleForm.ratioPercent}
                  onChange={(e) => setRuleForm({ ...ruleForm, ratioPercent: e.target.value })}
                  placeholder="例: 50 または 33.33"
                  required
                />
              </label>
              <label className="field field-stack">
                <span>按分の根拠メモ</span>
                <input
                  type="text"
                  value={ruleForm.basisNote}
                  onChange={(e) => setRuleForm({ ...ruleForm, basisNote: e.target.value })}
                  placeholder="例: 床面積比 20㎡ / 60㎡"
                />
              </label>
            </div>
            {ruleId !== null && (
              <label className="field u-mt-10">
                <span className="u-width-auto">同じカテゴリの登録済み経費にも適用する</span>
                <input
                  type="checkbox"
                  checked={ruleForm.applyToExisting}
                  onChange={(e) => setRuleForm({ ...ruleForm, applyToExisting: e.target.checked })}
                />
              </label>
            )}
            <div className="actions u-mt-12">
              <button type="submit" className="btn primary" disabled={saving}>
                {ruleId === null ? 'ルールを追加' : 'ルールを更新'}
              </button>
              {ruleId !== null && (
                <button type="button" className="btn" onClick={() => { setRuleId(null); setRuleForm(EMPTY_RULE); }}>
                  キャンセル
                </button>
              )}
            </div>
          </form>
        </section>
      )}

      <datalist id="expense-categories">
        {categorySuggestions.map((cat) => (
          <option key={cat} value={cat} />
        ))}
      </datalist>

      {/* 経費登録・編集ドロワー */}
      {drawerOpen && <EntryDrawer kind="expense" editing={editingId !== null} save={saveExpense}
        value={form} restore={setForm}
        next={() => ({...makeEmptyForm(), spentAt: form.spentAt, category: form.category, paymentMethod: form.paymentMethod})}
        title={editingId === null ? '経費を登録' : '経費を編集'}
        onClose={() => setDrawerOpen(false)}
      >
          <label className="field field-stack">
            <span>支出日 <span className="req">必須</span></span>
            <input type="date" value={form.spentAt} onChange={(e) => setForm({ ...form, spentAt: e.target.value })} required autoFocus />
          </label>
          <label className="field field-stack u-mt-12">
            <span>取引先</span>
            <input type="text" data-entry-focus value={form.vendor} onChange={(e) => setForm({ ...form, vendor: e.target.value })} placeholder="例: AWS / さくらインターネット" />
          </label>
          <label className="field field-stack u-mt-12">
            <span>カテゴリ <span className="req">必須</span></span>
            <input
              type="text"
              list="expense-categories"
              value={form.category}
              onChange={(e) => setForm({ ...form, category: e.target.value })}
              placeholder="例: 通信費 / 消耗品費 / ソフトウェア利用料"
              required
            />
          </label>
          <label className="field field-stack u-mt-12">
            <span>税込金額（円・整数）<span className="req">必須</span></span>
            <input
              type="text"
              inputMode="numeric"
              value={form.amountText}
              onChange={(e) => setForm({ ...form, amountText: e.target.value })}
              placeholder="例: 12800（全角・カンマ可）"
              required
            />
          </label>
          <label className="field field-stack entry-gap"><span>支払方法</span>
            <input value={form.paymentMethod} onChange={e => setForm({...form, paymentMethod: e.target.value})} />
          </label>
          {desktop && (
            <>
              <label className="field field-stack u-mt-12">
                <span>証憑（任意）</span>
                <select value={form.attachmentId} onChange={(e) => setForm({ ...form, attachmentId: e.target.value })}>
                  <option value="">未紐付け</option>
                  {attachments.map((a) => (
                    <option key={a.id} value={a.id}>
                      {[a.transactionDate, a.counterparty, a.amountTaxIncluded != null ? formatYen(a.amountTaxIncluded) : null, a.label ?? a.originalFilename]
                        .filter(Boolean)
                        .join(' / ')}
                    </option>
                  ))}
                </select>
              </label>
              <div className="form-grid u-mt-12">
                <label className="field field-stack">
                  <span>インボイス区分</span>
                  <select value={form.invoiceStatus} onChange={(e) => setForm({ ...form, invoiceStatus: e.target.value as InvoiceStatus })}>
                    {Object.entries(INVOICE_LABELS).map(([value, label]) => (
                      <option key={value} value={value}>{label}</option>
                    ))}
                  </select>
                </label>
                <label className="field field-stack">
                  <span>消費税率</span>
                  <select value={form.taxRateBps} onChange={(e) => setForm({ ...form, taxRateBps: Number(e.target.value) })}>
                    <option value={1000}>10%</option>
                    <option value={800}>8%</option>
                    <option value={0}>0%</option>
                  </select>
                </label>
              </div>
              <label className="field field-stack u-mt-12">
                <span>取引先の登録番号（任意）</span>
                <input
                  type="text"
                  maxLength={14}
                  value={form.supplierInvoiceNo}
                  onChange={(e) => setForm({ ...form, supplierInvoiceNo: e.target.value })}
                  placeholder="例: T1234567890123"
                />
              </label>
              <label className="field field-stack u-mt-12">
                <span>事業利用率（%・空白でカテゴリ既定値）</span>
                <input
                  type="text"
                  inputMode="decimal"
                  value={form.ratioPercent}
                  onChange={(e) => setForm({ ...form, ratioPercent: e.target.value })}
                  placeholder="例: 100 / 50 / 33.33"
                />
              </label>
            </>
          )}

          {formError && <p className="error u-mt-12" role="alert">{formError}</p>}

      </EntryDrawer>}

      <ConfirmDialog
        open={deleteExpenseTarget !== null}
        title="経費を削除しますか？"
        message="削除待ちに登録します。10秒以内は通知から元に戻せます。"
        details={
          deleteExpenseTarget
            ? [
                `支出日: ${deleteExpenseTarget.spentAt}`,
                `取引先 / カテゴリ: ${deleteExpenseTarget.vendor || '—'} / ${deleteExpenseTarget.category}`,
                `税込金額: ${formatYen(deleteExpenseTarget.amountTaxIncluded)}`,
              ]
            : undefined
        }
        confirmLabel="削除する"
        danger
        busy={saving}
        onConfirm={() => void confirmDeleteExpense()}
        onCancel={() => setDeleteExpenseTarget(null)}
      />

      <ConfirmDialog
        open={deleteRuleTarget !== null}
        title="家事按分ルールを削除しますか？"
        message="既存の経費データ自体は削除されませんが、新規登録時の既定値が適用されなくなります。"
        details={
          deleteRuleTarget
            ? [`カテゴリ: ${deleteRuleTarget.category}（${bpsToPercentStr(deleteRuleTarget.businessUseRatioBps)}%）`]
            : undefined
        }
        confirmLabel="削除する"
        danger
        busy={saving}
        onConfirm={() => void confirmDeleteRule()}
        onCancel={() => setDeleteRuleTarget(null)}
      />
    </div>
  );
}

type AssetMethod = Exclude<keyof typeof METHODS, 'immediate_expense'>;
interface Candidate {
  expenseId: number; vendor: string | null; purpose: string | null; category: string;
  spentAt: string; amountTaxIncluded: number; defaultMethod: AssetMethod;
  options: { method: AssetMethod; available: boolean }[];
}
interface Guidance { sourceIds: string[]; sourcesCheckedOn: string; disclaimer: string }
type Preview = Guidance & { candidate: Candidate | null };
const promotionPath = (id: number) => '/api/expenses/'+id+'/asset-promotion';

export function Sources({ data }: { data: Guidance }) {
  return <p className="muted">出典 {data.sourceIds.join('・')}　確認日 {data.sourcesCheckedOn}<br />{data.disclaimer}</p>;
}

export function Promotions({ year, revision, changed }: { year: string; revision: number; changed: () => void }) {
  const [list, setList] = useState<Guidance & { candidates: Candidate[] }>();
  const [preview, setPreview] = useState<Preview>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  useEffect(() => {
    let active = true;
    setError(''); setList(undefined); setPreview(undefined);
    api.get<Guidance & { candidates: Candidate[] }>('/api/fixed-assets/promotion-candidates?year='+year)
      .then(data => { if (active) setList(data); })
      .catch(e => { if (active) setError(toJapaneseError(e)); });
    return () => { active = false; };
  }, [year, revision]);
  async function open(id: number) {
    setError(''); setBusy(true); setNotice('');
    try { setPreview(await api.get<Preview>(promotionPath(id))); }
    catch (e) { setError(toJapaneseError(e)); }
    finally { setBusy(false); }
  }
  return <section className="card">
    <h2>{year}年の固定資産への昇格候補</h2>
    {notice && <p role="status">{notice}</p>}
    {error && <p role="alert">{error}</p>}
    {(!list && !error || busy) && <p role="status">読み込み中…</p>}
    {list && (!list.candidates.length ? <p>該当なし</p> : <>
      <Sources data={list} />
      {list.candidates.map(c => <p key={c.expenseId}>
        {c.spentAt}　{c.vendor || c.category}　{c.purpose}　{formatYen(c.amountTaxIncluded)}　
        <button className="btn" disabled={busy} onClick={()=>void open(c.expenseId)}>昇格内容を確認</button>
      </p>)}
    </>)}
    {preview && <Drawer open title="固定資産への昇格" onClose={()=>{ if (!busy) setPreview(undefined); }}>
      <Sources data={preview} />
      {preview.candidate ? <PromotionForm key={preview.candidate.expenseId} candidate={preview.candidate} busy={busy} save={async body=>{
        setBusy(true);
        try {
          await api.post(promotionPath(preview.candidate!.expenseId), body);
          setPreview(undefined); setNotice('固定資産台帳に登録しました。'); changed();
        } finally { setBusy(false); }
      }} /> : <p>現在、この経費は昇格対象外です。</p>}
    </Drawer>}
  </section>;
}

export function PromotionForm({ candidate, busy, save }: {
  candidate: Candidate; busy: boolean; save: (body: object) => Promise<void>;
}) {
  const [method, setMethod] = useState(candidate.defaultMethod);
  const [error, setError] = useState('');
  return <form onSubmit={e=>{
    e.preventDefault();
    const form = new FormData(e.currentTarget);
    setError('');
    void save({ assetCode: form.get('assetCode'), name: form.get('name'), method,
      ...(method === 'straight_line' ? { usefulLifeYears: Number(form.get('years')) } : {}) })
      .catch(e=>setError(toJapaneseError(e)));
  }}>
    <p>取得・供用日 {candidate.spentAt}　{candidate.vendor}　{formatYen(candidate.amountTaxIncluded)}</p>
    <fieldset className="ledger-fields" disabled={busy}>
      <legend>資産台帳の登録内容</legend>
      <label>資産コード<input required name="assetCode" defaultValue={'EXP-'+candidate.expenseId} /></label>
      <label>資産名<input required name="name" defaultValue={candidate.purpose || candidate.category} /></label>
      <label>償却方法<select value={method} onChange={e=>setMethod(e.target.value as AssetMethod)}>
        {candidate.options.map(o=><option key={o.method} value={o.method} disabled={!o.available}>{METHODS[o.method]}{!o.available && '（対象外）'}</option>)}
      </select></label>
      {method==='straight_line' && <label>耐用年数（年）<input name="years" type="number" required min={1} /></label>}
      <button className="btn primary">{busy ? '登録中…' : '固定資産に昇格'}</button>
    </fieldset>
    {error && <p role="alert">{error}</p>}
  </form>;
}
