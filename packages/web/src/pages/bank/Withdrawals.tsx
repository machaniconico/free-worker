import { useState } from 'react';
import { api } from '../../api.js';
import { ClosingOverridePrompt } from '../../components/ClosingOverridePrompt.js';
import { useQuestion } from '../../components/ConfirmDialog.js';
import { formatYen } from '../../lib/format.js';
import { apiMessage, periodBlock, withOverride, type PeriodBlock, type BankTransaction } from '../../lib/wave11.js';
import { ReviewActions, statuses, useBankData, type ReviewItem } from './BankReview.js';

const base = '/api/bank/withdrawal-reconciliations';
export const kinds = { expense: '経費', subcontract_payment: '外注支払', tax_remittance: '納税・源泉納付', owner_draw: '事業主貸', transfer: '口座間振替' };
type Kind = keyof typeof kinds;
type Line = { kind: Kind; amount: number; expenseId?: number; subcontractOrderId?: number; note?: string };
interface Withdrawal extends ReviewItem {
  bankTransactionId: number; transactionAmount: number; bookedOn: string; unallocatedAmount: number; lines: Line[]; note?: string;
}
type Expense = { id: number; vendor: string; category: string; spentAt: string; amountTaxIncluded: number };
type Order = { id: number; orderNo: string; title: string };
type Candidates = {
  expenses: Expense[]; subcontractOrders: (Order & { netPayable: number })[];
  withholdingRemittances: (Order & { withholdingTax: number })[];
};
type Proposal = {
  previewDigest: string; duplicateCandidates: Expense[];
  draft: Omit<Expense, 'id'> & { purpose: string; taxAmount: number; invoiceStatus: string; supplierInvoiceNo: string | null; taxRateBps: number };
};

function expenseName(e: Expense) {
  return '#' + e.id + '　' + [e.spentAt, e.vendor, e.category, formatYen(e.amountTaxIncluded)].filter(Boolean).join('　');
}

function ExpenseProposal({ id, onDone }: { id: number; onDone: () => void }) {
  const path = '/api/bank/withdrawals/' + id + '/expense-proposal';
  const { data, feedback, reload } = useBankData<Proposal>(path);
  const ask = useQuestion();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [existing, setExisting] = useState('');
  const [ack, setAck] = useState(false);
  const [block, setBlock] = useState<{ info: PeriodBlock; retry: (reason: string) => void }>();
  if (!data) return feedback;
  const { draft, duplicateCandidates, previewDigest } = data;
  async function approve(form: FormData, override?: string) {
    const create = !existing;
    if (!override && !await ask(create ? '経費を新規登録し、消込を承認待ちにします。消込を破棄しても経費は残ります。'
      : '経費 #' + existing + ' に紐づけ、消込を承認待ちにします。', '提案を承認')) return;
    setBusy(true); setError('');
    try {
      const body = { confirm: true, previewDigest, ...(create
        ? { resolution: 'create', acknowledgeDuplicates: ack, overrides: Object.fromEntries(form) }
        : { resolution: 'link_existing', expenseId: Number(existing) }) };
      await api.post(path + '/confirm', override ? withOverride(body, override) : body);
      onDone();
    } catch (e) {
      const info = periodBlock(e);
      if (info) setBlock({ info, retry: reason => void approve(form, reason) });
      else { setBlock(undefined); setError(apiMessage(e)); }
    } finally { setBusy(false); }
  }
  return <form onSubmit={e => { e.preventDefault(); void approve(new FormData(e.currentTarget)); }}>
    <h4>経費提案プレビュー</h4>
    {error && <p role="alert" className="error">{error}</p>}
    {block && <ClosingOverridePrompt block={block.info} year={new Date().getFullYear()} busy={busy}
      onRetry={block.retry} onCancel={() => setBlock(undefined)} />}
    <fieldset className="form-grid bank-fieldset" disabled={busy || !!block}>
      {duplicateCandidates.length > 0 && <label className="field field-stack">同額の経費
        <select value={existing} onChange={e => { setExisting(e.target.value); setAck(false); }}>
          <option value="">新しい経費を登録</option>
          {duplicateCandidates.map(x => <option value={x.id} key={x.id}>{expenseName(x)}</option>)}
        </select></label>}
      {!existing && <>
        <label className="field field-stack">支払先<input name="vendor" defaultValue={draft.vendor ?? ''} /></label>
        <label className="field field-stack">経費科目<input name="category" required defaultValue={draft.category ?? ''} /></label>
        <label className="field field-stack">用途<input name="purpose" defaultValue={draft.purpose} /></label>
        <p>{draft.spentAt}　{formatYen(draft.amountTaxIncluded)}（内税 {formatYen(draft.taxAmount)}）
          {draft.invoiceStatus === 'qualified' ? '適格' : draft.invoiceStatus === 'non_qualified' ? '非適格' : '免税・対象外'} {draft.supplierInvoiceNo}</p>
        {duplicateCandidates.length > 0 && <label className="check-row"><input type="checkbox" required checked={ack}
          onChange={e => setAck(e.target.checked)} />同額の経費と重複しないことを確認しました</label>}
      </>}
    </fieldset>
    <div className="actions">
      <button className="btn primary" disabled={busy || !!block}>提案を承認してステージ</button>
      <button type="button" className="btn" disabled={busy || !!block} onClick={() => { setAck(false); setExisting(''); setError(''); reload(); }}>再取得</button>
    </div>
  </form>;
}

type EditorProps = { tx: Pick<BankTransaction, 'id' | 'amount' | 'bookedOn' | 'description'>; initial?: Withdrawal; onDone: () => void; onClose: () => void };
export function WithdrawalEditor({ tx, initial, onDone, onClose }: EditorProps) {
  const { data, feedback } = useBankData<Candidates>('/api/bank/withdrawals/' + tx.id + '/candidates');
  const [lines, setLines] = useState<Line[]>(initial?.lines ?? [{ kind: 'expense', amount: 0 }]);
  const [proposal, setProposal] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const remaining = lines.reduce((sum, line) => sum - BigInt(line.amount), BigInt(tx.amount));
  const save = async () => {
    setBusy(true); setError('');
    const body = { bankTransactionId: tx.id, note: initial?.note,
      lines: lines.map(({ kind, amount, expenseId, subcontractOrderId, note }) => ({ kind, amount, expenseId, subcontractOrderId, note })) };
    try {
      if (initial) await api.put(base + '/' + initial.id, body);
      else await api.post(base, body);
      onDone();
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  return <section className="card candidates-card" aria-label="出金消込">
    <div className="card-header"><h3>出金消込　#{tx.id}　{tx.bookedOn}　{tx.description}　{formatYen(tx.amount)}</h3>
      <button className="btn sm" autoFocus disabled={busy} onClick={onClose}>閉じる</button></div>
    {!initial && <button className="btn" disabled={busy} aria-expanded={proposal} onClick={() => setProposal(!proposal)}>
      {proposal ? '手動で充当する' : '経費提案を見る'}</button>}
    {proposal ? <ExpenseProposal id={tx.id} onDone={onDone} /> : <form onSubmit={e => { e.preventDefault(); void save(); }}>
      {feedback}
      {error && <p role="alert" className="error">{error}</p>}
      {data && lines.map((line, i) => {
        const change = (next: Line) => setLines(lines.map((v, j) => i === j ? next : v));
        const tax = line.kind === 'tax_remittance';
        const options = line.kind === 'expense' ? data.expenses.map(x => ({ id: x.id, amount: x.amountTaxIncluded, label: expenseName(x) }))
          : tax ? data.withholdingRemittances.map(x => ({ id: x.id, amount: x.withholdingTax, label: x.orderNo + ' ' + x.title + ' ' + formatYen(x.withholdingTax) }))
          : line.kind === 'subcontract_payment' ? data.subcontractOrders.map(x => ({ id: x.id, amount: x.netPayable, label: x.orderNo + ' ' + x.title + ' ' + formatYen(x.netPayable) })) : null;
        const target = line.expenseId ?? line.subcontractOrderId;
        return <fieldset className="form-grid bank-fieldset" disabled={busy} key={i}>
          <legend>充当 {i + 1}</legend>
          <label className="field field-stack">区分<select value={line.kind} onChange={e => change({ kind: e.target.value as Kind, amount: 0 })}>
            {Object.entries(kinds).map(([k, v]) => <option value={k} key={k}>{v}</option>)}</select></label>
          {options && <label className="field field-stack">充当先<select required={!tax} value={target ?? ''} onChange={e => {
            const chosen = options.find(x => x.id === Number(e.target.value));
            change({ kind: line.kind, amount: chosen?.amount ?? 0, note: line.note,
              ...(line.kind === 'expense' ? { expenseId: chosen?.id } : { subcontractOrderId: chosen?.id }) });
          }}>
            <option value="">{tax ? 'その他の納税（メモ必須）' : options.length ? '選択してください' : '候補なし'}</option>
            {target && !options.some(x => x.id === target) && <option value={target}>現在の充当先 #{target}</option>}
            {options.map(o => <option key={o.id} value={o.id}>{o.label}</option>)}</select></label>}
          <label className="field field-stack">充当額（円）<input type="number" required min={1} max={tx.amount} readOnly={!!target}
            value={line.amount || ''} onChange={e => change({ ...line, amount: Number.isSafeInteger(e.target.valueAsNumber) ? e.target.valueAsNumber : 0 })} /></label>
          <label className="field field-stack">メモ<input required={tax && !target} maxLength={1000} value={line.note ?? ''} onChange={e => change({ ...line, note: e.target.value })} /></label>
          {lines.length > 1 && <button type="button" className="btn sm" onClick={() => setLines(lines.filter((_, j) => i !== j))}>行を削除</button>}
        </fieldset>;
      })}
      <p role="status" className="num">未充当額　{remaining.toLocaleString('ja-JP')}円（全額充当すると確定できます）</p>
      <div className="actions">
        <button type="button" className="btn" disabled={busy || lines.length >= 100} onClick={() => setLines([...lines, { kind: 'expense', amount: 0 }])}>充当行を追加</button>
        <button className="btn primary" disabled={busy || !data || remaining < 0n}>出金消込をステージ</button>
      </div>
    </form>}
  </section>;
}

function EditWithdrawal({ id, onDone, onClose }: { id: number; onDone: () => void; onClose: () => void }) {
  const { data, feedback } = useBankData<Withdrawal>(base + '/' + id);
  return data ? <WithdrawalEditor initial={data} tx={{ id: data.bankTransactionId, amount: data.transactionAmount, bookedOn: data.bookedOn, description: data.note ?? '' }}
    onDone={onDone} onClose={onClose} /> : feedback;
}

export function WithdrawalQueue({ revision, onChanged }: { revision: number; onChanged: () => void }) {
  const [status, setStatus] = useState('staged');
  const { data, feedback, reload } = useBankData<{ items: Withdrawal[] }>(base + '?status=' + status, revision);
  const [edit, setEdit] = useState<number>();
  const [notice, setNotice] = useState('');
  return <section className="card" aria-label="出金消込の一覧">
    <div className="card-header"><h2>出金消込</h2>
      <label className="field">状態<select value={status} onChange={e => { setEdit(undefined); setNotice(''); setStatus(e.target.value); }}>
        {Object.entries(statuses).map(([k, v]) => <option key={k} value={k}>{v}</option>)}</select></label>
      <button className="btn sm" onClick={reload}>再読込</button></div>
    {notice && <p role="status" className="saved">{notice}</p>}
    {feedback}
    {data?.items.length === 0 && <p>該当する出金消込はありません。</p>}
    {data?.items.map(r => <article key={r.id} className="candidate">
      <h3>{r.bookedOn}　出金明細 #{r.bankTransactionId}　{formatYen(r.transactionAmount)}　{statuses[r.status]}</h3>
      <ul className="line-list">{r.lines.map((l, i) => <li key={i}>{kinds[l.kind]} {l.expenseId || l.subcontractOrderId ? '#' + (l.expenseId ?? l.subcontractOrderId) : ''}　{formatYen(l.amount)}　{l.note}</li>)}</ul>
      {!r.balanced && <p className="notice notice-warn">未充当額　{formatYen(r.unallocatedAmount)}</p>}
      {edit === r.id ? <EditWithdrawal id={r.id} onClose={() => setEdit(undefined)} onDone={() => { setEdit(undefined); onChanged(); }} />
        : <ReviewActions base={base} item={r} label={`出金明細 #${r.bankTransactionId}（${formatYen(r.transactionAmount)}）`} onEdit={() => setEdit(r.id)}
          onChanged={() => { setNotice('出金明細 #' + r.bankTransactionId + ' の消込状態を更新しました。'); onChanged(); }} />}
    </article>)}
  </section>;
}
