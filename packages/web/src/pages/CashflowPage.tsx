import { useQuestion } from '../components/ConfirmDialog.js';
import { useSearchParams } from 'react-router-dom';
import { missingTarget, useAgendaFocus } from '../lib/agenda.js';
import { useEffect, useState } from 'react';
import { api } from '../api.js';

interface Account {
  id: number; name: string; accountType: string; openingBalance: number; balanceAsOf: string;
  safetyBufferAmount: number; isActive: boolean; note: string | null;
}
interface Plan {
  id: number; cashAccountId: number | null; direction: string; category: string; title: string;
  expectedDate: string; amount: number; recurrence: string; status: string;
  linkedOrderId: number | null; linkedExpenseId: number | null; linkedObligationId: number | null; note: string | null;
}
export interface CashflowSummary {
  asOf: string; accountCount: number; cashOnHand: number; safetyBufferAmount: number; taxReserveNeeded: number | null; taxReserveFiscalYear?: number | null;
  unpaidSubcontract: number; usableCash: number; runwayX10: number | null;
  months: { month: string; openingBalance: number | null; inflow: number | null; outflow: number | null; closingBalance: number | null }[];
  entries: { expectedDate: string; direction: string; source: string; title: string; amount: number | null; referenceId: number }[];
  cashShortage: { date: string; balance: number; safetyBufferAmount: number } | null;
  warnings: string[];
}

const PREFIX = '/api/cashflow';
const TYPES = { bank: '銀行口座', cash: '現金', credit_card: 'クレジットカード', e_money: '電子マネー', other: 'その他' };
const DIRECTIONS = { inflow: '入金', outflow: '出金' };
const CYCLES = { once: '1回', monthly: '毎月', quarterly: '3か月ごと', yearly: '毎年' };
const STATES = { planned: '予定', settled: '入出金済み', cancelled: '取消' };
const SOURCES: Record<string, string> = { manual: '手入力', receivable: '未収受注', recurring_billing: '定期請求', subcontract: '外注支払', subcontract_withholding: '外注源泉の納付', tax_calendar: '納税期限' };
const TABS = { forecast: '月次予測', accounts: '口座・残高', schedules: '入出金予定' } as const;

function localDay() {
  const date = new Date();
  return [date.getFullYear(), String(date.getMonth() + 1).padStart(2, '0'), String(date.getDate()).padStart(2, '0')].join('-');
}
function yen(value: number | null) {
  return value === null ? '—' : '¥' + value.toLocaleString('ja-JP');
}
export function runwayLabel(value: number | null) {
  return value === null ? '—' : Math.trunc(value / 10) + '.' + value % 10 + 'か月';
}
function integer(value: string, label: string, signed = false) {
  const parsed = Number(value);
  if (!/^-?[0-9]+$/.test(value.trim()) || !Number.isSafeInteger(parsed) || (!signed && parsed < 0)) {
    throw new Error(label + 'を整数で入力してください。');
  }
  return parsed;
}
function message(problem: unknown) {
  if (problem && typeof problem === 'object' && 'data' in problem && problem.data
    && typeof problem.data === 'object' && 'message' in problem.data && typeof problem.data.message === 'string') {
    return problem.data.message;
  }
  return String(problem);
}

function accountDraft(account?: Account) {
  return {
    name: account?.name ?? '', accountType: account?.accountType ?? 'bank',
    openingBalance: String(account?.openingBalance ?? 0), balanceAsOf: account?.balanceAsOf ?? localDay(),
    safetyBufferAmount: String(account?.safetyBufferAmount ?? 0), isActive: account?.isActive ?? true, note: account?.note ?? '',
  };
}
function planDraft(plan?: Plan) {
  return {
    title: plan?.title ?? '', direction: plan?.direction ?? 'outflow', category: plan?.category ?? '',
    expectedDate: plan?.expectedDate ?? localDay(), amount: plan?.amount?.toString() ?? '',
    recurrence: plan?.recurrence ?? 'once', status: plan?.status ?? 'planned',
    cashAccountId: plan?.cashAccountId?.toString() ?? '',
    linkedOrderId: plan?.linkedOrderId?.toString() ?? '', linkedExpenseId: plan?.linkedExpenseId?.toString() ?? '',
    linkedObligationId: plan?.linkedObligationId?.toString() ?? '', note: plan?.note ?? '',
  };
}
type Edit = { kind: 'accounts'; id: number | null; form: ReturnType<typeof accountDraft> }
  | { kind: 'schedules'; id: number | null; form: ReturnType<typeof planDraft> };

export function CashflowPage() {
  const ask = useQuestion();
  const [tab, setTab] = useState<keyof typeof TABS>('forecast');
  const [from, setFrom] = useState(localDay().slice(0, 7));
  const [months, setMonths] = useState('12');
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [plans, setPlans] = useState<Plan[]>([]);
  const [summary, setSummary] = useState<CashflowSummary | null>(null);
  const [edit, setEdit] = useState<Edit | null>(null);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');
  const [params] = useSearchParams();
  const date = params.get('shortage');
  const match = date && summary?.cashShortage?.date === date;
  useEffect(() => { if (date) setTab('forecast'); }, [date]);
  useAgendaFocus(match ? 'cash-shortage' : null, tab === 'forecast' && !loading);
  const [revision, refresh] = useState(0);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError('');
    const load = async () => {
      if (tab === 'forecast') {
        if (!from) return;
        const data = await api.get<CashflowSummary>(PREFIX + '/summary?' + new URLSearchParams({ from, months }));
        if (active) setSummary(data);
      } else {
        const data = await api.get<Account[]>(PREFIX + '/accounts');
        if (active) setAccounts(data);
        if (tab === 'schedules') {
          const schedules = await api.get<Plan[]>(PREFIX + '/schedules');
          if (active) setPlans(schedules);
        }
      }
    };
    void load().catch((e: unknown) => { if (active) setError(message(e)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [tab, from, months, revision]);

  const run = async (action: () => Promise<unknown>) => {
    if (busy) return;
    setBusy(true);
    setError('');
    try {
      await action();
      setEdit(null);
      refresh((value) => value + 1);
    } catch (problem) {
      setError(message(problem));
    } finally {
      setBusy(false);
    }
  };
  const save = () => {
    if (!edit) return;
    void run(async () => {
      const id = (value: string) => value === '' ? null : integer(value, '紐付け先');
      const payload = edit.kind === 'accounts' ? {
        ...edit.form, openingBalance: integer(edit.form.openingBalance, '確認残高', true),
        safetyBufferAmount: integer(edit.form.safetyBufferAmount, '安全残高'),
      } : {
        ...edit.form, amount: integer(edit.form.amount, '金額'), cashAccountId: id(edit.form.cashAccountId),
        linkedOrderId: id(edit.form.linkedOrderId), linkedExpenseId: id(edit.form.linkedExpenseId),
        linkedObligationId: id(edit.form.linkedObligationId),
      };
      const path = PREFIX + '/' + edit.kind;
      if (edit.id === null) await api.post(path, payload);
      else await api.put(path + '/' + edit.id, payload);
    });
  };
  const remove = async (kind: Edit['kind'], id: number, title: string) => {
    if (await ask(title + 'を削除しますか？')) void run(() => api.del(PREFIX + '/' + kind + '/' + id));
  };
  return <div>
    <h1>資金繰り</h1>
    {(params.has('missing') || (date && summary && !loading && !match)) && <p role="status">{missingTarget}</p>}
    <div role="tablist" aria-label="資金繰り" style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
      {(Object.keys(TABS) as (keyof typeof TABS)[]).map((key) => <button type="button" role="tab" key={key}
        id={'cash-tab-' + key} aria-controls={'cash-panel-' + key} aria-selected={tab === key}
        className={tab === key ? 'btn primary' : 'btn'} disabled={busy}
        onClick={() => { setTab(key); setEdit(null); }}>{TABS[key]}</button>)}
    </div>
    {error && <p className="error" role="alert">{error}</p>}
    {loading && <p role="status">読み込み中…</p>}
    <div id={'cash-panel-' + tab} role="tabpanel" aria-labelledby={'cash-tab-' + tab}>
      {tab === 'forecast' && <>
        <div style={{ display: 'flex', gap: 20, flexWrap: 'wrap' }}>
          <label className="field"><span>開始月</span><input type="month" value={from} onChange={(e) => setFrom(e.target.value)} /></label>
          <label className="field"><span>予測期間</span><select value={months} onChange={(e) => setMonths(e.target.value)}>
            {[3, 6, 12, 24].map((n) => <option value={n} key={n}>{n}か月</option>)}
          </select></label>
        </div>
        {from && summary && !loading && !error && <ForecastView value={summary} />}
      </>}
      {tab === 'accounts' && <section className="card">
        <button type="button" className="btn primary" disabled={busy} onClick={() => setEdit({ kind: 'accounts', id: null, form: accountDraft() })}>口座を登録</button>
        {accounts.length ? <table className="data-table">
          <thead><tr><th>口座</th><th>確認日</th><th>確認残高</th><th>安全残高</th><th>操作</th></tr></thead>
          <tbody>{accounts.map((account) => <tr key={account.id}>
            <td>{account.name}<br /><small>{TYPES[account.accountType as keyof typeof TYPES]}{account.isActive ? '' : '（無効）'}</small></td>
            <td>{account.balanceAsOf}</td><td>{yen(account.openingBalance)}</td><td>{yen(account.safetyBufferAmount)}</td>
            <td><button type="button" className="btn" disabled={busy} onClick={() => setEdit({ kind: 'accounts', id: account.id, form: accountDraft(account) })}>編集</button>{' '}
              <button type="button" className="btn" disabled={busy} onClick={() => remove('accounts', account.id, account.name)}>削除</button></td>
          </tr>)}</tbody>
        </table> : !loading && <p>登録した口座はありません。</p>}
      </section>}
      {tab === 'schedules' && <section className="card">
        <button type="button" className="btn primary" disabled={busy} onClick={() => setEdit({ kind: 'schedules', id: null, form: planDraft() })}>予定を登録</button>
        {plans.length ? <table className="data-table">
          <thead><tr><th>予定名</th><th>予定日</th><th>金額</th><th>状態</th><th>操作</th></tr></thead>
          <tbody>{plans.map((plan) => <tr key={plan.id}>
            <td>{plan.title}<br /><small>{plan.category}・{CYCLES[plan.recurrence as keyof typeof CYCLES]}</small></td>
            <td>{plan.expectedDate}</td><td>{DIRECTIONS[plan.direction as keyof typeof DIRECTIONS]} {yen(plan.amount)}</td>
            <td>{STATES[plan.status as keyof typeof STATES]}</td>
            <td><button type="button" className="btn" disabled={busy} onClick={() => setEdit({ kind: 'schedules', id: plan.id, form: planDraft(plan) })}>編集</button>{' '}
              <button type="button" className="btn" disabled={busy} onClick={() => remove('schedules', plan.id, plan.title)}>削除</button></td>
          </tr>)}</tbody>
        </table> : !loading && <p>登録した入出金予定はありません。</p>}
      </section>}
      {edit && <CashEditor edit={edit} accounts={accounts} busy={busy} change={setEdit} save={save} cancel={() => setEdit(null)} />}
    </div>
  </div>;
}

type ReferenceChoices = {
  orders: Record<string, string>; expenses: Record<string, string>; obligations: Record<string, string>;
};

function CashEditor({ edit, accounts, busy, change, save, cancel }: {
  edit: Edit; accounts: Account[]; busy: boolean; change: (edit: Edit) => void; save: () => void; cancel: () => void;
}) {
  const [references, setReferences] = useState<ReferenceChoices>({ orders: {}, expenses: {}, obligations: {} });
  useEffect(() => {
    if (edit.kind !== 'schedules') return;
    let active = true;
    void Promise.allSettled([
      api.get<{ id: number; orderNo: string }[]>('/api/sales'),
      api.get<{ id: number; spentAt: string; vendor?: string; category: string }[]>('/api/expenses'),
      api.get<{ id: number; title: string; dueDate?: string }[]>('/api/obligations'),
    ]).then(([orders, expenses, obligations]) => {
      if (!active) return;
      setReferences({
        orders: orders.status === 'fulfilled' ? Object.fromEntries(orders.value.map((item) => [item.id, item.orderNo])) : {},
        expenses: expenses.status === 'fulfilled' ? Object.fromEntries(expenses.value.map((item) => [item.id, item.spentAt + ' ' + (item.vendor ?? item.category)])) : {},
        obligations: obligations.status === 'fulfilled' ? Object.fromEntries(obligations.value.map((item) => [item.id, (item.dueDate ?? '') + ' ' + item.title])) : {},
      });
    });
    return () => { active = false; };
  }, [edit.kind]);
  const input = (label: string, value: string, set: (newValue: string) => void, type = 'text', required = true) =>
    <label className="field"><span>{label}</span><input type={type} value={value} required={required} onChange={(e) => set(e.target.value)} /></label>;
  const select = (label: string, value: string, options: Record<string, string>, set: (newValue: string) => void, optional = false) =>
    <label className="field"><span>{label}</span><select value={value} onChange={(e) => set(e.target.value)}>
      {optional && <option value="">選択なし</option>}
      {value && !(value in options) && <option value={value}>登録済み（{value}）</option>}
      {Object.entries(options).map(([key, text]) => <option value={key} key={key}>{text}</option>)}
    </select></label>;
  return <section className="card">
    <h2>{edit.kind === 'accounts' ? '口座' : '入出金予定'}{edit.id === null ? 'の登録' : 'の編集'}</h2>
    <form onSubmit={(e) => { e.preventDefault(); save(); }}>
      <fieldset disabled={busy} style={{ border: 0, padding: 0, margin: 0 }}>
        {edit.kind === 'accounts' ? <>
          {input('口座名', edit.form.name, (name) => change({ ...edit, form: { ...edit.form, name } }))}
          {select('種類', edit.form.accountType, TYPES, (accountType) => change({ ...edit, form: { ...edit.form, accountType } }))}
          {input('確認日', edit.form.balanceAsOf, (balanceAsOf) => change({ ...edit, form: { ...edit.form, balanceAsOf } }), 'date')}
          {input('確認残高（円）', edit.form.openingBalance, (openingBalance) => change({ ...edit, form: { ...edit.form, openingBalance } }))}
          {input('安全残高（円）', edit.form.safetyBufferAmount, (safetyBufferAmount) => change({ ...edit, form: { ...edit.form, safetyBufferAmount } }))}
          <label className="field"><span>有効</span><input type="checkbox" checked={edit.form.isActive}
            onChange={(e) => change({ ...edit, form: { ...edit.form, isActive: e.target.checked } })} /></label>
          {input('備考', edit.form.note, (note) => change({ ...edit, form: { ...edit.form, note } }), 'text', false)}
        </> : <>
          {input('予定名', edit.form.title, (title) => change({ ...edit, form: { ...edit.form, title } }))}
          {input('区分', edit.form.category, (category) => change({ ...edit, form: { ...edit.form, category } }))}
          {select('入出金', edit.form.direction, DIRECTIONS, (direction) => change({ ...edit, form: {
            ...edit.form, direction, linkedOrderId: '', linkedExpenseId: '', linkedObligationId: '',
          } }))}
          {input('金額（円）', edit.form.amount, (amount) => change({ ...edit, form: { ...edit.form, amount } }))}
          {input('予定日', edit.form.expectedDate, (expectedDate) => change({ ...edit, form: { ...edit.form, expectedDate } }), 'date')}
          {select('繰り返し', edit.form.recurrence, CYCLES, (recurrence) => change({ ...edit, form: { ...edit.form, recurrence } }))}
          {select('状態', edit.form.status, STATES, (status) => change({ ...edit, form: { ...edit.form, status } }))}
          {select('口座', edit.form.cashAccountId, Object.fromEntries(accounts.map((item) => [item.id, item.name])),
            (cashAccountId) => change({ ...edit, form: { ...edit.form, cashAccountId } }), true)}
          {edit.form.direction === 'inflow'
            ? select('紐付ける受注', edit.form.linkedOrderId, references.orders, (linkedOrderId) => change({ ...edit, form: { ...edit.form, linkedOrderId } }), true)
            : <>
              {select('紐付ける経費', edit.form.linkedExpenseId, references.expenses, (linkedExpenseId) => change({ ...edit, form: { ...edit.form, linkedExpenseId } }), true)}
              {select('紐付ける期限', edit.form.linkedObligationId, references.obligations, (linkedObligationId) => change({ ...edit, form: { ...edit.form, linkedObligationId } }), true)}
            </>}
          {input('備考', edit.form.note, (note) => change({ ...edit, form: { ...edit.form, note } }), 'text', false)}
        </>}
        <button type="submit" className="btn primary">{busy ? '保存中…' : '保存'}</button>{' '}
        <button type="button" className="btn" onClick={cancel}>キャンセル</button>
      </fieldset>
    </form>
  </section>;
}

function ForecastView({ value }: { value: CashflowSummary }) {
  return <>
    <section className="card">
      <h2>{value.asOf} 時点の資金</h2>
      <ul className="kv">
        <li><span>現預金</span><b>{value.accountCount ? yen(value.cashOnHand) : '未登録'}</b></li>
        <li><span>納税積立必要額{value.taxReserveFiscalYear ? `（${value.taxReserveFiscalYear}年分）` : ""}</span><b>{yen(value.taxReserveNeeded)}</b></li>
        <li><span>未払いの外注費</span><b>{yen(value.unpaidSubcontract)}</b></li>
        <li><span>可処分キャッシュ</span><b>{value.accountCount ? yen(value.usableCash) : '—'}</b></li>
        <li><span>資金が持つ期間（ランウェイ）</span><b>{runwayLabel(value.runwayX10)}</b></li>
      </ul>
      {value.cashShortage && <p id="cash-shortage" tabIndex={-1} role="status" className="error">{value.cashShortage.date}に残高が{yen(value.cashShortage.balance)}となり、安全残高{yen(value.cashShortage.safetyBufferAmount)}を下回る見込みです。</p>}
      <ul>{value.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>
    </section>
    <section className="card">
      <h2>月次残高</h2>
      <div style={{ overflowX: 'auto' }}><table className="data-table">
        <thead><tr><th>月</th><th>開始残高</th><th>入金予定</th><th>出金予定</th><th>月末残高</th></tr></thead>
        <tbody>{value.months.map((month) => <tr key={month.month}>
          <th scope="row">{month.month}</th><td>{yen(month.openingBalance)}</td><td>{yen(month.inflow)}</td><td>{yen(month.outflow)}</td>
          <td style={{ color: month.closingBalance !== null && month.closingBalance < 0 ? 'var(--danger)' : undefined }}>{yen(month.closingBalance)}</td>
        </tr>)}</tbody>
      </table></div>
    </section>
    {value.entries.length > 0 && <section className="card">
      <h2>予測の内訳</h2>
      <div style={{ overflowX: 'auto' }}><table className="data-table">
        <thead><tr><th>予定日</th><th>内容</th><th>区分</th><th>金額</th></tr></thead>
        <tbody>{value.entries.map((entry) => <tr key={[entry.source, entry.referenceId, entry.expectedDate].join(':')}>
          <td>{entry.expectedDate}</td><td>{entry.title}<br /><small>{SOURCES[entry.source] ?? entry.source}</small></td>
          <td>{DIRECTIONS[entry.direction as keyof typeof DIRECTIONS]}</td>
          <td>{entry.amount === null ? '未確定' : yen(entry.amount)}</td>
        </tr>)}</tbody>
      </table></div>
    </section>}
  </>;
}
