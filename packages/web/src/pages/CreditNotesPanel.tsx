import { useEffect, useRef, useState, type FormEvent } from 'react';
import { Link } from 'react-router-dom';
import { api } from '../api.js';
import { ClosingOverridePrompt } from '../components/ClosingOverridePrompt.js';
import { useQuestion } from '../components/ConfirmDialog.js';
import { validId } from '../lib/agenda.js';
import { formatYenPrint, parseNonNegativeInt, todayStr, toJapaneseError } from '../lib/format.js';
import { periodBlock, withOverride, type PeriodBlock } from '../lib/wave11.js';

const routes = { credit_note: '/api/credit-notes', corrected_invoice: '/api/corrected-invoices' };
type Kind = keyof typeof routes;
type Input = Record<string, string | number>;
type Blocker = { code: string; message: string };
interface Refund {
  refundEventId: number;
  effectiveOn: string;
  returnAmountTaxIncluded: number | null;
  canIssue: boolean;
  blockers: Blocker[];
  issued: { documentId: number; docNo: string; issuedOn: string } | null;
}
interface Entry {
  documentId: number;
  docNo: string;
  docType: Kind | 'receipt' | 'delivery_note';
  issuedOn: string;
}
interface Credit {
  docType: 'credit_note';
  issuer: { name: string | null; invoiceRegistrationNumber: string | null };
  buyer: { name: string | null };
  originalTransactionDate: string;
  returnedOn: string;
  description: string;
  totalReturnTaxIncluded: number | null;
  totalTaxAmount: number;
  taxRateBreakdown: { taxRate: number; returnAmountTaxIncluded: number; taxAmount: number }[];
  exemptionNote: string | null;
  nonQualifiedNote: string | null;
}
interface CorrectedSale {
  issuerName: string | null;
  buyerName: string | null;
  qualifiedInvoice: { registrationNo: string | null };
  transactionDate: string;
  amountTaxIncluded: number;
  taxAmount: number | null;
  items: { productTitle: string; quantity: number; taxRate: number; subtotalTaxIncluded: number }[];
  perRate: { taxRate: number; taxableAmountTaxIncluded: number; taxAmount: number }[];
}
interface Correction {
  docType: 'corrected_invoice';
  reason: string;
  correctionSeq: number;
  corrections: { field: string; before: string | number | null; after: string | number | null }[];
  corrected: Credit | CorrectedSale;
}
type DocumentView = (Credit | Correction) & {
  title: string;
  docNo: string | null;
  original: Entry;
  issuedOn: string;
  deliveryChannel: string;
  qualified: boolean;
  canIssue: boolean;
  blockers: Blocker[];
  disclaimer: string;
  sources: string[];
  sourceCheckedOn: Record<string, string>;
};

const labels = { receipt: '領収書', delivery_note: '納品書', credit_note: '返還文書', corrected_invoice: '訂正インボイス' };
const fields: Record<string, string> = {
  issuerName: '発行者名', issuerRegistrationNumber: '登録番号', buyerName: '宛名',
  transactionDate: '取引日', totalTaxIncluded: '税込合計',
  'perRate[10].taxableAmountTaxIncluded': '10%対象額', 'perRate[10].taxAmount': '10%消費税額',
  'perRate[8].taxableAmountTaxIncluded': '8%対象額', 'perRate[8].taxAmount': '8%消費税額',
};
const amount = (n: number | null) => n == null ? '未確定' : formatYenPrint(n);

// 発行履歴を候補に使い、元文書の有効性はプレビューと発行時に Rust で検証する。
export async function loadDocuments(orderId: number) {
  const [logs, { items }] = await Promise.all([
    api.get<{ entityId: string | null; afterJson: string | null }[]>('/api/audit?entityType=issued_documents&action=issue_document'),
    api.get<{ items: Refund[] }>(routes.credit_note + '?orderId=' + orderId),
  ]);
  const entries = new Map<number, Entry>();
  for (const log of logs) {
    if (!validId(log.entityId) || !log.afterJson) continue;
    try {
      const doc = JSON.parse(log.afterJson);
      if (doc?.orderId !== orderId || !Object.hasOwn(labels, doc.docType) ||
          typeof doc.docNo !== 'string' || typeof doc.issuedOn !== 'string') continue;
      const documentId = Number(log.entityId);
      entries.set(documentId, { documentId, docType: doc.docType, docNo: doc.docNo, issuedOn: doc.issuedOn });
    } catch { continue; }
  }
  for (const { issued } of items) {
    if (issued) entries.set(issued.documentId, { ...issued, docType: 'credit_note' });
  }
  return { entries: [...entries.values()], refunds: items };
}

export function previewDocument(kind: Kind, input: Input) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(input)) query.set(key, String(value));
  return api.get<DocumentView>(routes[kind] + '/preview?' + query);
}

export function issueDocument(kind: Kind, input: Input, override?: string) {
  return api.post<DocumentView>(routes[kind], override ? withOverride(input, override) : input);
}

export function DocumentSheet({ view }: { view: DocumentView }) {
  const data = view.docType === 'credit_note' ? view : view.corrected;
  const credit = 'returnedOn' in data;
  const registration = credit ? data.issuer.invoiceRegistrationNumber : data.qualifiedInvoice.registrationNo;
  const rates = credit ? data.taxRateBreakdown : data.perRate;
  const tax = credit ? (rates.length ? data.totalTaxAmount : null) : data.taxAmount;
  const display = (value: string | number | null) => typeof value === 'number' ? amount(value) : value ?? '記載なし';
  return <article className="invoice-body paper-sheet u-overflow-wrap-anywhere">
    <h2 className="invoice-title">{view.title}　{view.docNo ?? 'プレビュー（未発行）'}</h2>
    <div className="invoice-meta">
      <div className="invoice-meta-left">
        <p className="invoice-to">{(credit ? data.buyer.name : data.buyerName) || '宛名未設定'} 御中</p>
        <p>元文書　{view.original.docNo}（{view.original.issuedOn} 発行）</p>
        <p>取引日　{credit ? data.originalTransactionDate : data.transactionDate}</p>
      </div>
      <div className="invoice-meta-right">
        発行日　{view.issuedOn}（{view.deliveryChannel === 'paper' ? '紙' : '電子'}）<br />
        発行者　{(credit ? data.issuer.name : data.issuerName) || '未設定'}
        {view.qualified && registration && <div>登録番号　{registration}</div>}
      </div>
    </div>
    {!view.qualified && <p><strong>非適格</strong>　{(credit && data.nonQualifiedNote) || '適格請求書としては扱えません。'}</p>}
    {view.docType === 'corrected_invoice' && <>
      <h3>訂正内容（第{view.correctionSeq}回）</h3>
      <p>訂正理由　{view.reason}</p>
      <ul>{view.corrections.map(change => <li key={change.field}>
        {fields[change.field] ?? change.field}　{display(change.before)} → {display(change.after)}
      </li>)}</ul>
      <h3>訂正後の明細</h3>
    </>}
    {credit ? <>
      <p>返還日　{data.returnedOn}　{data.description}</p>
      {data.exemptionNote && <p><strong>交付義務免除</strong>　{data.exemptionNote}</p>}
    </> : <ul>{data.items.map((item, index) => <li key={index}>
      {item.productTitle} × {item.quantity}（{item.taxRate}%）　{amount(item.subtotalTaxIncluded)}
    </li>)}</ul>}
    <div className="invoice-breakdown">
      {rates.map(row => <div className="invoice-breakdown-row" key={row.taxRate}>
        <span>{row.taxRate}%対象　{amount('returnAmountTaxIncluded' in row ? row.returnAmountTaxIncluded : row.taxableAmountTaxIncluded)}</span>
        <span>内消費税　{amount(row.taxAmount)}</span>
      </div>)}
    </div>
    <div className="invoice-total u-wrap">
      <span>{credit ? '返還額' : '合計'}（税込）</span>
      <strong>{amount(credit ? data.totalReturnTaxIncluded : data.amountTaxIncluded)}</strong>
    </div>
    <p>内消費税　{amount(tax)}</p>
    <p className="u-fs-13">{view.disclaimer}</p>
    <p className="u-fs-13">出典　{view.sources.map(id => `${id}（確認日 ${view.sourceCheckedOn[id]}）`).join('、')}</p>
  </article>;
}

export function CreditNotesPanel({ orderId, backTo }: { orderId: number; backTo: string }) {
  const ask = useQuestion();
  const [kind, setKind] = useState<Kind>('credit_note');
  const [list, setList] = useState<Awaited<ReturnType<typeof loadDocuments>>>();
  const [revision, setRevision] = useState(0);
  const [listError, setListError] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [block, setBlock] = useState<PeriodBlock | null>(null);
  const [result, setResult] = useState<{ view: DocumentView; input?: Input }>();
  const heading = useRef<HTMLHeadingElement>(null);
  const output = useRef<HTMLDivElement>(null);
  const feedback = useRef<HTMLDivElement>(null);
  const credit = kind === 'credit_note';
  const originals = list?.entries.filter(row => row.docType === 'receipt' || row.docType === 'delivery_note' ||
    (!credit && row.docType === 'credit_note')) ?? [];
  const refunds = list?.refunds.filter(row => row.canIssue) ?? [];
  const history = list?.entries.filter((row): row is Entry & { docType: Kind } =>
    row.docType === 'credit_note' || row.docType === 'corrected_invoice') ?? [];

  useEffect(() => { heading.current?.focus(); }, []);
  useEffect(() => {
    let active = true;
    setListError('');
    void loadDocuments(orderId).then(data => {
      if (active) setList(data);
    }).catch(() => {
      if (active) setListError('発行履歴と返金を読み込めませんでした。');
    });
    return () => { active = false; };
  }, [orderId, revision]);
  useEffect(() => {
    if (result) output.current?.focus();
  }, [result]);

  useEffect(() => {
    if (block || error) feedback.current?.focus();
  }, [block, error]);

  function reset() {
    setError('');
    setBlock(null);
    setResult(undefined);
  }

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError('');
    try {
      await action();
    } catch (err) {
      const period = periodBlock(err);
      if (period) setBlock(period);
      else setError(toJapaneseError(err));
    } finally {
      setBusy(false);
    }
  }

  function preview(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    reset();
    const form = new FormData(event.currentTarget);
    const input: Input = {
      originalDocumentId: Number(form.get('originalDocumentId')),
      issuedOn: String(form.get('issuedOn')),
      deliveryChannel: String(form.get('deliveryChannel')),
    };
    if (credit) {
      input.refundEventId = Number(form.get('refundEventId'));
      const description = String(form.get('description')).trim();
      if (description) input.description = description;
      for (const key of ['allocationStandard', 'allocationReduced']) {
        const raw = String(form.get(key) ?? '').trim();
        if (!raw) continue;
        const value = parseNonNegativeInt(raw);
        if (value === null) {
          setError('税率別の返還額は0以上の整数で入力してください。');
          return;
        }
        input[key] = value;
      }
    } else {
      input.reason = String(form.get('reason')).trim();
      if (!input.reason) {
        setError('訂正理由を入力してください。');
        return;
      }
    }
    void run(async () => setResult({ view: await previewDocument(kind, input), input }));
  }

  async function issue(override?: string) {
    if (!result?.input || !result.view.canIssue || result.view.docNo || busy) return;
    const { view, input } = result;
    if (!override && !await ask(`元文書 ${view.original.docNo} に対して「${view.title}」を採番し、発行しますか？`, '発行する')) return;
    await run(async () => {
      const issued = await issueDocument(view.docType, input, override);
      setResult({ view: issued });
      setBlock(null);
      setList(undefined);
      setRevision(n => n + 1);
    });
  }

  return <div className="invoice-wrap">
    <div className="invoice-screen-header">
      <div className="u-flex-1 u-min-width-0">
        <Link to={backTo}>注文一覧に戻る</Link>
        <h1 ref={heading} tabIndex={-1}>返還・訂正（注文 ID {orderId}）</h1>
        {listError && <p role="alert" className="error">{listError}</p>}
        {!list && !listError && <p role="status">発行履歴と返金を読み込み中…</p>}
        {(list || listError) && <section className="card">
          <div className="card-header">
            <h2>発行履歴</h2>
            <button className="btn" disabled={busy} onClick={() => {
              reset();
              setList(undefined);
              setRevision(n => n + 1);
            }}>再読み込み</button>
          </div>
          {list && !history.length && <p className="muted">返還・訂正文書はまだありません。</p>}
          <div className="actions">{history.map(row => <button className="btn" disabled={busy} key={row.documentId}
            onClick={() => {
              reset();
              void run(async () => {
                const view = await api.get<DocumentView>(routes[row.docType] + '/' + row.documentId);
                if (view.docNo !== row.docNo) throw new Error('文書番号が一致しません。履歴を再読み込みしてください。');
                setResult({ view });
              });
            }}>{row.issuedOn}　{labels[row.docType]} {row.docNo}</button>)}</div>
        </section>}
        {list && <form className="card" onSubmit={preview} onChange={reset}>
          <h2>新規発行</h2>
          <fieldset disabled={busy} className="u-border-0 u-margin-0 u-padding-0 u-min-width-0 u-d-flex u-flex-direction-column u-gap-12">
            <label className="field field-stack"><span>文書の種類</span>
              <select value={kind} onChange={e => setKind(e.target.value as Kind)}>
                <option value="credit_note">適格返還請求書・返金明細書</option>
                <option value="corrected_invoice">訂正インボイス・訂正書</option>
              </select>
            </label>
            {originals.length ? <label className="field field-stack"><span>元文書</span>
              <select key={kind} name="originalDocumentId" required>
                {originals.map(row => <option key={row.documentId} value={row.documentId}>
                  {labels[row.docType]}　{row.docNo}（{row.issuedOn}）
                </option>)}
              </select>
            </label> : <p>先に <Link to={'/receipt/' + orderId}>領収書</Link> または <Link to={'/delivery-note/' + orderId}>納品書</Link> を発行してください。</p>}
            {credit ? <>
              {!list.refunds.length && <p>この注文に返金の記録はありません。</p>}
              {list.refunds.filter(r => !r.canIssue).map(r => <p key={r.refundEventId}>
                {r.effectiveOn}　{amount(r.returnAmountTaxIncluded)}　{r.blockers.map(b => b.message).join(' ')}
              </p>)}
              {!!refunds.length && <>
                <label className="field field-stack"><span>返金日・返還額（税込）</span>
                  <select required name="refundEventId">
                    {refunds.map(row => <option key={row.refundEventId} value={row.refundEventId}>
                      {row.effectiveOn}　{amount(row.returnAmountTaxIncluded)}（ID {row.refundEventId}）
                    </option>)}
                  </select>
                </label>
                <label className="field field-stack"><span>返還内容（任意）</span>
                  <input name="description" maxLength={200} placeholder="対価の返還（返金・値引き）" />
                </label>
                <p>複数税率の注文は両方の返還額を入力してください。該当しない分は0円です。</p>
                <div className="form-grid">
                  <label className="field field-stack"><span>10%対象（税込・円）</span><input name="allocationStandard" inputMode="numeric" /></label>
                  <label className="field field-stack"><span>8%対象（税込・円）</span><input name="allocationReduced" inputMode="numeric" /></label>
                </div>
              </>}
            </> : <label className="field field-stack"><span>訂正理由（必須・200文字まで）</span>
              <input required name="reason" maxLength={200} />
            </label>}
            <div className="form-grid">
              <label className="field field-stack"><span>発行日</span><input required type="date" name="issuedOn" defaultValue={todayStr()} max={todayStr()} /></label>
              <label className="field field-stack"><span>交付方法</span><select name="deliveryChannel">
                <option value="electronic">電子</option><option value="paper">紙</option>
              </select></label>
            </div>
            <button className="btn" disabled={!originals.length || (credit && !refunds.length)}>プレビュー（採番なし）</button>
          </fieldset>
        </form>}
        {busy && <p role="status">処理中…</p>}
        {(error || block) && <div ref={feedback} tabIndex={-1}>
          {error && <p role="alert" className="error">{error}</p>}
          {block && <ClosingOverridePrompt block={block} busy={busy} year={Number(result?.view.issuedOn.slice(0, 4))}
            onRetry={reason => void issue(reason)} onCancel={() => setBlock(null)} />}
        </div>}
      </div>
    </div>
    {result && <div ref={output} tabIndex={-1}>
      <div className="invoice-screen-header">
        <strong role="status">{result.view.docNo ? '発行済み　' + result.view.docNo : 'プレビュー'}</strong>
        {result.view.blockers.map(b => <p className="error" key={b.code}>{b.message}</p>)}
        {result.view.docNo ? <button className="btn primary" disabled={busy}
          onClick={() => void run(api.printCurrentView)}>印刷 / PDF保存</button>
          : <button className="btn primary" disabled={busy || !result.view.canIssue || !!block}
            onClick={() => void issue()}>発行する</button>}
      </div>
      <DocumentSheet view={result.view} />
    </div>}
  </div>;
}
