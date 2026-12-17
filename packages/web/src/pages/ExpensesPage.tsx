import { useEffect, useMemo, useState } from 'react';
import { useSearchParams } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { ConfirmDialog } from '../components/ConfirmDialog.js';
import { Drawer } from '../components/Drawer.js';
import { EmptyState } from '../components/EmptyState.js';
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

interface Expense {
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
type SortKey = 'spentAt' | 'amount';

interface ExpenseFormState {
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

  const [sortKey, setSortKey] = useState<SortKey>('spentAt');
  const [sortAsc, setSortAsc] = useState(false);

  const [expenses, setExpenses] = useState<Expense[]>([]);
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
    if (!value) next.delete(key);
    else next.set(key, value);
    setSearchParams(next, { replace: true });
  };

  const load = () => {
    setLoading(true);
    setError(null);
    Promise.all([
      api.get<Expense[]>('/api/expenses'),
      api.get<ExpensesSummary[]>('/api/expenses/summary?month=' + month),
      desktop ? api.get<ApportionmentRule[]>(RULES_PATH) : Promise.resolve([]),
      desktop && month
        ? api.get<ApportionmentSummary>('/api/expenses/apportionment-summary?year=' + month.slice(0, 4))
        : Promise.resolve(null),
      desktop ? api.get<AttachmentOption[]>('/api/attachments').catch(() => [] as AttachmentOption[]) : Promise.resolve([]),
    ])
      .then(([rows, months, nextRules, nextAnnual, nextAtts]) => {
        setExpenses(rows);
        setSummary(months.find((row) => row.month === month) ?? null);
        setRules(nextRules);
        setAnnual(nextAnnual);
        setAttachments(nextAtts);
      })
      .catch((problem: unknown) => setError(toJapaneseError(problem)))
      .finally(() => setLoading(false));
  };

  useEffect(load, [month]);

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

  const categorySuggestions = useMemo(() => {
    const set = new Set<string>();
    for (const r of rules) if (r.category) set.add(r.category);
    for (const e of expenses) if (e.category) set.add(e.category);
    return [...set].sort();
  }, [expenses, rules]);

  const filteredExpenses = useMemo(() => {
    const q = keyword.trim().toLowerCase();
    const list = expenses.filter((row) => {
      if (scope === 'month' && !row.spentAt.startsWith(month)) return false;
      if (attFilter === 'missing' && row.attachmentId != null) return false;
      if (q) {
        const hay = `${row.vendor ?? ''} ${row.category} ${row.spentAt}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    list.sort((a, b) => {
      const cmp = sortKey === 'amount'
        ? a.amountTaxIncluded - b.amountTaxIncluded
        : a.spentAt.localeCompare(b.spentAt);
      return sortAsc ? cmp : -cmp;
    });
    return list;
  }, [expenses, scope, month, attFilter, keyword, sortKey, sortAsc]);

  const filteredTotal = useMemo(
    () => filteredExpenses.reduce((acc, row) => acc + row.amountTaxIncluded, 0),
    [filteredExpenses],
  );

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

  const openDuplicate = (row: Expense) => {
    setEditingId(null);
    setForm({
      spentAt: todayStr(),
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

  const saveExpense = async (ev: React.FormEvent) => {
    ev.preventDefault();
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
        await api.post<Expense>('/api/expenses', body);
        toast.success('経費を登録しました。');
      }
      setDrawerOpen(false);
      load();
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
      await api.del('/api/expenses/' + deleteExpenseTarget.id);
      toast.success('経費を削除しました（監査ログに記録済み）。');
      setDeleteExpenseTarget(null);
      load();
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
            CSV出力（全期間 {expenses.length}件）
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
        <input
          type="search"
          className="input"
          style={{ maxWidth: 240 }}
          placeholder="取引先・カテゴリで検索…"
          value={keyword}
          onChange={(e) => updateParam('q', e.target.value || null)}
        />
      </div>

      {error && <p className="error" role="alert" style={{ marginTop: 12 }}>{error}</p>}
      {loading && <p className="muted" style={{ marginTop: 12 }}>読み込み中…</p>}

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

      <section className="card">
        <div className="card-header">
          <h2>経費一覧（{scope === 'month' ? `${month}分` : '全期間'}・{filteredExpenses.length}件）</h2>
        </div>

        {!loading && filteredExpenses.length === 0 ? (
          <EmptyState
            message={expenses.length === 0 ? 'まだ経費が登録されていません。' : '条件に一致する経費がありません。'}
            actionLabel={expenses.length === 0 ? '+ 最初の経費を登録' : undefined}
            onAction={expenses.length === 0 ? openCreate : undefined}
          />
        ) : (
          <div className="table-wrap">
            <table className="data-table">
              <thead>
                <tr>
                  <th>
                    <button type="button" className="sort-btn" onClick={() => toggleSort('spentAt')}>
                      支出日 {sortKey === 'spentAt' ? (sortAsc ? '▲' : '▼') : ''}
                    </button>
                  </th>
                  <th>取引先</th>
                  <th>カテゴリ</th>
                  <th className="num">
                    <button type="button" className="sort-btn" onClick={() => toggleSort('amount')}>
                      税込金額 {sortKey === 'amount' ? (sortAsc ? '▲' : '▼') : ''}
                    </button>
                  </th>
                  {desktop && (
                    <>
                      <th>インボイス</th>
                      <th className="num">事業利用率</th>
                      <th>証憑</th>
                    </>
                  )}
                  <th>操作</th>
                </tr>
              </thead>
              <tbody>
                {filteredExpenses.map((row, i) => (
                  <tr key={row.id ?? i}>
                    <td style={{ whiteSpace: 'nowrap' }}>{row.spentAt}</td>
                    <td>{row.vendor || '—'}</td>
                    <td>{row.category}</td>
                    <td className="num">{formatYen(row.amountTaxIncluded)}</td>
                    {desktop && (
                      <>
                        <td>{INVOICE_LABELS[row.invoiceStatus ?? 'qualified']}</td>
                        <td className="num">{bpsToPercentStr(row.businessUseRatioBps ?? 10_000)}%</td>
                        <td>
                          {row.attachmentId != null ? (
                            <span className="badge badge-ok">紐付け済</span>
                          ) : (
                            <span className="badge badge-warn">証憑なし</span>
                          )}
                        </td>
                      </>
                    )}
                    <td>
                      <div className="actions" style={{ gap: 4 }}>
                        {row.id !== undefined && (
                          <button type="button" className="btn sm" onClick={() => openEdit(row)}>編集</button>
                        )}
                        <button type="button" className="btn sm" onClick={() => openDuplicate(row)}>複製</button>
                        {row.id !== undefined && (
                          <button type="button" className="btn sm danger" onClick={() => setDeleteExpenseTarget(row)}>削除</button>
                        )}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
              <tfoot>
                <tr>
                  <td colSpan={3}>表示中の合計（{filteredExpenses.length}件）</td>
                  <td className="num">{formatYen(filteredTotal)}</td>
                  <td colSpan={desktop ? 4 : 1}></td>
                </tr>
              </tfoot>
            </table>
          </div>
        )}
      </section>

      {desktop && (
        <section className="card">
          <h2>家事按分ルール</h2>
          {rules.length > 0 && (
            <div className="table-wrap" style={{ marginBottom: 16 }}>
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
                        <div className="actions" style={{ gap: 4 }}>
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
              <label className="field" style={{ marginTop: 10 }}>
                <span style={{ width: 'auto' }}>同じカテゴリの登録済み経費にも適用する</span>
                <input
                  type="checkbox"
                  checked={ruleForm.applyToExisting}
                  onChange={(e) => setRuleForm({ ...ruleForm, applyToExisting: e.target.checked })}
                />
              </label>
            )}
            <div className="actions" style={{ marginTop: 12 }}>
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
      <Drawer
        open={drawerOpen}
        title={editingId === null ? '経費を登録' : '経費を編集'}
        onClose={() => setDrawerOpen(false)}
      >
        <form
          onSubmit={(ev) => void saveExpense(ev)}
          onKeyDown={(e) => {
            if ((e.metaKey || e.ctrlKey) && e.key === 'Enter' && !e.nativeEvent.isComposing) {
              e.preventDefault();
              e.currentTarget.requestSubmit();
            }
          }}
        >
          <label className="field field-stack">
            <span>支出日 <span className="req">必須</span></span>
            <input type="date" value={form.spentAt} onChange={(e) => setForm({ ...form, spentAt: e.target.value })} required autoFocus />
          </label>
          <label className="field field-stack" style={{ marginTop: 12 }}>
            <span>取引先</span>
            <input type="text" value={form.vendor} onChange={(e) => setForm({ ...form, vendor: e.target.value })} placeholder="例: AWS / さくらインターネット" />
          </label>
          <label className="field field-stack" style={{ marginTop: 12 }}>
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
          <label className="field field-stack" style={{ marginTop: 12 }}>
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
          {desktop && (
            <>
              <label className="field field-stack" style={{ marginTop: 12 }}>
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
              <div className="form-grid" style={{ marginTop: 12 }}>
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
              <label className="field field-stack" style={{ marginTop: 12 }}>
                <span>取引先の登録番号（任意）</span>
                <input
                  type="text"
                  maxLength={14}
                  value={form.supplierInvoiceNo}
                  onChange={(e) => setForm({ ...form, supplierInvoiceNo: e.target.value })}
                  placeholder="例: T1234567890123"
                />
              </label>
              <label className="field field-stack" style={{ marginTop: 12 }}>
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

          {formError && <p className="error" role="alert" style={{ marginTop: 12 }}>{formError}</p>}

          <div className="actions" style={{ marginTop: 18 }}>
            <button type="submit" className="btn primary" disabled={saving}>
              {saving ? '保存中…' : editingId === null ? '登録する (Ctrl+Enter)' : '更新する (Ctrl+Enter)'}
            </button>
            <button type="button" className="btn" onClick={() => setDrawerOpen(false)}>
              キャンセル
            </button>
          </div>
        </form>
      </Drawer>

      <ConfirmDialog
        open={deleteExpenseTarget !== null}
        title="経費を削除しますか？"
        message="この操作は取り消せません。削除操作は監査ログに記録されます。"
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
