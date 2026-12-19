import { useState } from 'react';
import { api } from '../../api.js';
import { ERROR_CODE_MAP, formatYen } from '../../lib/format.js';
import { apiMessage, type BankTransactionsResponse } from '../../lib/wave11.js';
import { ReviewActions, statuses, useBankData, type ReviewItem } from './BankReview.js';

const base = '/api/platform-payouts';
const totals = {
  grossTotal: '総売上', feeTotal: '手数料', refundTotal: '返金', withholdingTotal: '源泉徴収', payoutAmount: '振込額',
};
type PayoutLine = { kind: 'sale' | 'refund'; orderNo: string; externalRef?: string; grossAmount: number; withholdingAmount: number };
export interface Payout extends ReviewItem, Record<keyof typeof totals, number> {
  platform: string; statementRef: string; periodStart: string; periodEnd: string;
  bankTransactionId: number | null; identityDiff: string; issues: string[]; lines: PayoutLine[];
  fee: { vendor?: string; invoiceStatus?: string; supplierInvoiceNo?: string; taxRateBps?: number };
}

export function PayoutSummary({ item }: { item: Payout }) {
  return <>
    <h3>{item.platform}　{item.statementRef}　<span className="badge badge-info">{statuses[item.status]}</span></h3>
    <p>{item.periodStart} 〜 {item.periodEnd}　{item.bankTransactionId ? '着金明細 #' + item.bankTransactionId : '着金明細なし'}</p>
    <p className="num">{Object.entries(totals).map(([k, label]) => label + ' ' + formatYen(item[k as keyof typeof totals])).join('　')}</p>
    {item.feeTotal > 0 && <p>手数料の支払先　{item.fee.vendor || item.platform}　
      {item.fee.invoiceStatus === 'qualified' ? '適格' : item.fee.invoiceStatus === 'non_qualified' ? '非適格' : '免税・対象外'}
      {item.fee.supplierInvoiceNo}</p>}
    <p className={item.balanced ? 'badge badge-ok' : 'badge badge-warn'}>
      {item.balanced ? '一致' : '不一致'}　恒等式差額 {BigInt(item.identityDiff).toLocaleString('ja-JP')}円</p>
    {item.issues.length > 0 && <ul className="notice notice-warn">{item.issues.map((code, i) =>
      <li key={i}>{ERROR_CODE_MAP[code] ?? code}</li>)}</ul>}
    <details><summary>精算明細 {item.lines.length}件</summary>
      <ol>{item.lines.map((l, i) => <li key={i}>{l.kind === 'sale' ? '売上' : '返金'}　{l.orderNo}　{formatYen(l.grossAmount)}　源泉徴収 {formatYen(l.withholdingAmount)}</li>)}</ol>
    </details>
  </>;
}

const max = 999999999999999;
function PayoutForm({ initial, done, cancel }: { initial?: Payout; done: () => void; cancel: () => void }) {
  const [offset, setOffset] = useState(0);
  const { data, feedback } = useBankData<BankTransactionsResponse>('/api/bank/transactions?direction=in&status=unmatched&limit=100&offset=' + offset);
  const [bank, setBank] = useState(initial?.bankTransactionId ?? 0);
  const [rows, setRows] = useState<{ key: number; line?: PayoutLine }[]>(() => initial?.lines.map((line, key) => ({ key, line })) ?? [{ key: 0, line: undefined }]);
  const [invoice, setInvoice] = useState(initial?.fee.invoiceStatus ?? '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  async function submit(form: FormData) {
    const read = (key: string) => String(form.get(key) ?? '').trim();
    const amount = (key: string) => Number(read(key));
    if (amount('feeTotal') && !invoice) { setError('手数料の請求書区分を選択してください。'); return; }
    const body = {
      platform: read('platform'), statementRef: read('statementRef'), periodStart: read('periodStart'), periodEnd: read('periodEnd'),
      ...Object.fromEntries(Object.keys(totals).map(k => [k, amount(k)])), bankTransactionId: bank || null,
      fee: { vendor: read('vendor') || null, invoiceStatus: invoice || null, supplierInvoiceNo: read('supplierInvoiceNo') || null,
        taxRateBps: read('taxRateBps') ? amount('taxRateBps') : null },
      lines: rows.map(({ key, line }) => ({
        kind: read('kind' + key), orderNo: read('order' + key), externalRef: line?.externalRef,
        grossAmount: amount('gross' + key), withholdingAmount: amount('held' + key),
      })),
    };
    setBusy(true); setError('');
    try {
      if (initial) await api.put(base + '/' + initial.id, body);
      else await api.post(base, body);
      done();
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  }

  return <form className="card" aria-label="精算バッチの編集" onSubmit={e => { e.preventDefault(); void submit(new FormData(e.currentTarget)); }}>
    <h3>{initial ? '精算バッチを再編集' : '精算バッチを作成'}</h3>
    <p>総売上 − 手数料 − 返金 − 源泉徴収 ＝ 振込額。差額や着金明細は保存後にも確認・修正できます。</p>
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      <label className="field field-stack">プラットフォーム名（半角小文字・数字・_・-）
        <input autoFocus name="platform" required maxLength={32} pattern="[a-z0-9][a-z0-9_\-]*" title="先頭は半角英小文字または数字" defaultValue={initial?.platform} /></label>
      <label className="field field-stack">精算書番号<input name="statementRef" required pattern=".*\S.*" maxLength={100} defaultValue={initial?.statementRef} /></label>
      <label className="field field-stack">開始日<input name="periodStart" type="date" required defaultValue={initial?.periodStart} /></label>
      <label className="field field-stack">終了日<input name="periodEnd" type="date" required defaultValue={initial?.periodEnd} /></label>
      {Object.entries(totals).map(([k, label]) => <label key={k} className="field field-stack">{label}（円）
        <input type="number" required name={k} min={k === 'payoutAmount' ? 1 : 0} max={max}
          defaultValue={initial?.[k as keyof typeof totals] ?? (k === 'grossTotal' || k === 'payoutAmount' ? '' : 0)} /></label>)}
    </fieldset>
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      <legend>手数料の経費</legend>
      <label className="field field-stack">支払先<input name="vendor" defaultValue={initial?.fee.vendor ?? ''} /></label>
      <label className="field field-stack">請求書区分（手数料がある場合は必須）
        <select value={invoice} onChange={e => setInvoice(e.target.value)}>
          <option value="">選択してください</option><option value="qualified">適格</option><option value="non_qualified">非適格</option>
          <option value="tax_exempt_or_out_of_scope">免税・対象外</option></select></label>
      {invoice === 'qualified' && <label className="field field-stack">登録番号（Tと数字13桁）
        <input required name="supplierInvoiceNo" pattern="T[0-9]{13}" defaultValue={initial?.fee.supplierInvoiceNo ?? ''} /></label>}
      <label className="field field-stack">税率<select name="taxRateBps" defaultValue={initial?.fee.taxRateBps ?? ''}>
        <option value="">既定</option><option value="1000">10%</option><option value="800">8%</option><option value="0">0%</option>
      </select></label>
    </fieldset>
    {rows.map(({ key, line }, index) => <fieldset key={key} className="form-grid bank-fieldset" disabled={busy}>
      <legend>精算明細 {index + 1}</legend>
      <label className="field field-stack">区分<select name={'kind' + key} defaultValue={line?.kind}>
        <option value="sale">売上</option><option value="refund">返金</option></select></label>
      <label className="field field-stack">注文番号<input required name={'order' + key} defaultValue={line?.orderNo ?? ''} /></label>
      <label className="field field-stack">金額（円）<input type="number" required min={1} max={max} name={'gross' + key} defaultValue={line?.grossAmount} /></label>
      <label className="field field-stack">源泉徴収（円・返金は0）<input type="number" required min={0} max={max} name={'held' + key} defaultValue={line?.withholdingAmount ?? 0} /></label>
      {rows.length > 1 && <button type="button" className="btn sm" onClick={() => setRows(rows.filter(r => r.key !== key))}>行を削除</button>}
    </fieldset>)}
    <button type="button" className="btn" disabled={busy || rows.length >= 500} onClick={() => setRows([...rows, { key: rows.at(-1)!.key + 1, line: undefined }])}>精算明細を追加</button>
    {feedback}
    <label className="field field-stack">着金明細
      <select disabled={busy} value={bank} onChange={e => setBank(Number(e.target.value))}>
        <option value={0}>後で選択</option>
        {bank > 0 && !data?.items.some(t => t.id === bank) && <option value={bank}>選択中 #{bank}</option>}
        {data?.items.map(t => <option key={t.id} value={t.id}>#{t.id}　{t.bookedOn}　{t.description}　{formatYen(t.amount)}</option>)}
      </select></label>
    {data && data.total > 100 && <div className="actions">
      <button type="button" className="btn sm" disabled={busy || !offset} onClick={() => setOffset(offset - 100)}>前の100件</button>
      <button type="button" className="btn sm" disabled={busy || offset + 100 >= data.total} onClick={() => setOffset(offset + 100)}>次の100件</button>
    </div>}
    {error && <p className="error" role="alert">{error}</p>}
    <div className="actions"><button className="btn primary" disabled={busy}>精算をステージ</button>
      <button type="button" className="btn" disabled={busy} onClick={cancel}>キャンセル</button></div>
  </form>;
}

function EditPayout({ id, done, cancel }: { id: number; done: () => void; cancel: () => void }) {
  const { data, feedback } = useBankData<Payout>(base + '/' + id);
  return data ? <PayoutForm initial={data} done={done} cancel={cancel} /> : <>{feedback}<button className="btn" onClick={cancel}>戻る</button></>;
}

export function PlatformPayoutsPanel({ revision, onChanged }: { revision: number; onChanged: () => void }) {
  const [status, setStatus] = useState('staged');
  const [notice, setNotice] = useState('');
  const [edit, setEdit] = useState<number | 'new'>();
  const { data, feedback, reload } = useBankData<{ items: Payout[] }>(base + (status ? '?status=' + status : ''), revision);
  const cancel = () => setEdit(undefined);
  const done = () => { cancel(); setNotice('精算バッチを承認待ちに保存しました。'); setStatus('staged'); onChanged(); };
  return <div role="tabpanel" id="bank-panel-payouts" aria-labelledby="bank-tab-payouts">
    {edit === 'new' ? <PayoutForm done={done} cancel={cancel} /> : edit ? <EditPayout id={edit} done={done} cancel={cancel} /> :
      <section className="card">
        <div className="card-header"><h2>プラットフォーム精算バッチ</h2>
          <button className="btn primary" onClick={() => setEdit('new')}>精算バッチを作成</button></div>
        <div className="filter-bar"><label className="field field-stack">状態<select value={status} onChange={e => { setNotice(''); setStatus(e.target.value); }}>
          <option value="">すべて</option>
          {Object.entries(statuses).map(([k, v]) => <option value={k} key={k}>{v}</option>)}</select></label>
          <button className="btn sm" onClick={reload}>再読込</button></div>
        {notice && <p role="status" className="saved">{notice}</p>}
        {feedback}
        {data?.items.length === 0 && <p>該当する精算バッチはありません。</p>}
        {data?.items.map(item => <article className="candidate" key={item.id}>
          <PayoutSummary item={item} />
          <ReviewActions base={base} item={item} blocked={item.issues.length > 0}
            onChanged={() => { setNotice('精算書 ' + item.statementRef + ' の状態を更新しました。'); onChanged(); }}
            label={item.platform + ' ' + item.statementRef + '（' + formatYen(item.payoutAmount) + '）'} onEdit={() => setEdit(item.id)} />
        </article>)}
      </section>}
  </div>;
}
