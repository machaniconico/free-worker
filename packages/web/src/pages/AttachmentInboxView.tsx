import { useCallback, useEffect, useRef, useState } from 'react';
import { api, inbox, listenInboxDrop, type InboxItem } from '../api.js';
import { normalizeNumericInput, parseNonNegativeInt, todayStr, toJapaneseError } from '../lib/format.js';
import { type LedgerPage, type LedgerRow, yen } from '../lib/ledgerList.js';
import { validId } from '../lib/agenda.js';

type Queue = Awaited<ReturnType<typeof inbox.list>>;
type Preview = Awaited<ReturnType<typeof inbox.preview>>;
const destinations = {
  linkExpense: ['既存経費', 'expenseId', 'receipt'],
  createExpense: ['新規経費', 'expense', 'receipt'],
  linkDeduction: ['控除証明書', 'deductionId', 'tax_certificate'],
  linkInvoice: ['発行済み請求書', 'orderId', 'invoice_issued'],
  linkReceipt: ['領収書控え', 'issuedDocumentId', 'receipt'],
} as const;
type Destination = keyof typeof destinations;
const blank = { transactionDate: '', amountTaxIncluded: '', counterparty: '' };
type Metadata = typeof blank;
export function applyCandidate(fields: Metadata, kind: 'dates' | 'amounts', value: string) {
  return {...fields, [kind === 'dates' ? 'transactionDate' : 'amountTaxIncluded']: value};
}

type Field = keyof Metadata | 'category' | 'target';

function filingAmountError(type: Destination, raw: string) {
  if (!/^\d{1,19}$/.test(raw) || BigInt(raw) > 9223372036854775807n) {
    return '税込金額は0以上の整数で入力してください。';
  } else if (type === 'createExpense' && parseNonNegativeInt(raw) === null) {
    return '新規経費の金額が入力上限を超えています。';
  }
}

export function filingErrors(type: Destination, fields: Metadata, target: string, category: string) {
  const errors: Partial<Record<Field, string>> = {};
  if (type === 'createExpense') {
    if (!category.trim()) errors.category = '経費カテゴリを入力してください。';
  } else if (!validId(target)) {
    errors.target = type === 'linkReceipt' ? '文書IDを正の整数で入力してください。' : '仕分け先を選択してください。';
  }
  const date = fields.transactionDate;
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date) || !Number.isFinite(Date.parse(date)) ||
      !new Date(date).toISOString().startsWith(date)) errors.transactionDate = '正しい取引日を入力してください。';
  const amountError = filingAmountError(type, normalizeNumericInput(fields.amountTaxIncluded));
  if (amountError) errors.amountTaxIncluded = amountError;
  if (!fields.counterparty.trim()) errors.counterparty = '取引先を入力してください。';
  return errors;
}

export function filingAction(type: Destination, fields: Metadata, target: string, category: string) {
  const [, field, docCategory] = destinations[type];
  const raw = normalizeNumericInput(fields.amountTaxIncluded);
  const amountError = filingAmountError(type, raw);
  if (amountError) throw Error(amountError);
  const metadata = {...fields, amountTaxIncluded: BigInt(raw).toString(), docCategory};
  if (type === 'createExpense') {
    const amount = Number(raw);
    return {type, metadata, expense: {spentAt: fields.transactionDate, vendor: fields.counterparty,
      category, amountTaxIncluded: amount}};
  }
  if (!validId(target)) throw Error('仕分け先を指定してください。');
  return {type, metadata, [field]: Number(target)};
}

function LocalPreview({item}: {item: InboxItem}) {
  const [page, setPage] = useState(1);
  const [zoom, setZoom] = useState(1);
  const [turns, setTurns] = useState(0);
  const [view, setView] = useState<Preview>();
  const [error, setError] = useState('');
  useEffect(() => {
    let active = true;
    setError('');
    setView(undefined);
    inbox.preview(item.id, page).then(v => { if (active) setView(v); })
      .catch(e => { if (active) setError(toJapaneseError(e)); });
    return () => { active = false; };
  }, [item.id, page]);
  return <section className="inbox-preview" aria-label="ローカルプレビュー">
    <div className="actions">
      <button className="btn sm" disabled={zoom === 0} onClick={() => setZoom(zoom - 1)}>縮小</button>
      <span>{[75, 100, 125, 150, 200][zoom]}%</span>
      <button className="btn sm" disabled={zoom === 4} onClick={() => setZoom(zoom + 1)}>拡大</button>
      <button className="btn sm" onClick={() => setTurns((turns + 1) % 4)}>90° 回転</button>
      <button className="btn sm" disabled={page <= 1} onClick={() => setPage(page - 1)}>前頁</button>
      <span>{page} / {view?.pageCount ?? '…'}</span>
      <button className="btn sm" disabled={!view || page >= view.pageCount} onClick={() => setPage(page + 1)}>次頁</button>
    </div>
    <strong title={item.originalFilename}>{item.originalFilename}</strong>
    <div className="preview-scroll" tabIndex={0}>
      {error ? <p className="error" role="alert">{error}</p> : !view ? <p role="status">読み込み中…</p> :
        <div className={'preview-sheet zoom-' + zoom + ' turn-' + turns}>
          {view.dataBase64 ? <img alt={item.originalFilename} src={'data:' + view.mimeType + ';base64,' + view.dataBase64} /> :
            view.text ? <pre>{view.text}{view.truncated && '\n（以降省略）'}</pre> :
              <p>{view.tooLarge ? '画像サイズが上限を超えています。' : '表示できるテキストがありません。'}右欄に手入力できます。</p>}
        </div>}
    </div>
  </section>;
}

interface Expense extends LedgerRow {spentAt: string; vendor: string | null}
interface Deduction {id: number; label: string; attachmentId?: number}
interface Sale {id: number; invoice?: {invoiceNo: string; buyerName?: string; attachmentId?: number}}
interface Option {id: number; label: string; row?: Expense}

async function loadOptions(type: Destination, query: string, year: string): Promise<Option[]> {
  if (type === 'linkExpense') {
    const params = new URLSearchParams({scope: 'all', att: 'missing', q: query, sort: 'date', dir: 'desc'});
    const page = await api.get<LedgerPage<Expense>>('/api/expenses/list?' + params);
    return page.items.map(row => ({id: row.id, label: [row.spentAt, row.vendor, row.category, yen(row.amountTaxIncluded)].join(' / '), row}));
  }
  if (type === 'linkDeduction') {
    const rows = await api.get<Deduction[]>('/api/tax-reserve/deductions?year=' + year);
    return rows.filter(r => !r.attachmentId).map(r => ({id: r.id, label: r.label}));
  }
  if (type === 'linkInvoice') {
    const rows = await api.get<Sale[]>('/api/sales');
    return rows.flatMap(r => r.invoice && !r.invoice.attachmentId
      ? [{id: r.id, label: [r.invoice.invoiceNo, r.invoice.buyerName].join(' / ')}] : []);
  }
  if (type === 'linkReceipt') {
    // Issuance history supplies suggestions. Resolve rechecks current status and attachment conflicts.
    const records = await api.get<{entityId: string; afterJson: string | null}[]>(
      '/api/audit?entityType=issued_documents&action=issue_document');
    return records.flatMap(record => {
      if (!validId(record.entityId) || !record.afterJson) return [];
      try {
        const doc = JSON.parse(record.afterJson);
        return doc?.docType === 'receipt'
          ? [{id: Number(record.entityId), label: [doc.docNo, doc.issuedOn].join(' / ')}] : [];
      } catch { return []; }
    });
  }
  return [];
}

export function FilingForm({item, busy, resolve}: {
  item: InboxItem; busy: boolean; resolve: (action: object) => void;
}) {
  const [type, setType] = useState<Destination>('linkExpense');
  const [fields, setFields] = useState(blank);
  const [category, setCategory] = useState('');
  const [query, setQuery] = useState('');
  const [target, setTarget] = useState('');
  const [options, setOptions] = useState<Option[]>();
  const [error, setError] = useState('');
  const prefix = 'inbox-' + item.id + '-';
  const form = useRef<HTMLFormElement>(null);
  const [attempt, setAttempt] = useState(0);
  const errors = attempt ? filingErrors(type, fields, target, category) : {};
  function validation(key: Field) {
    return errors[key] ? { 'aria-invalid': true, 'aria-describedby': prefix + key } : {};
  }
  function feedback(key: Field) {
    return errors[key] && <span className="error" id={prefix + key}>{errors[key]}</span>;
  }
  useEffect(() => {
    if (attempt) form.current?.querySelector<HTMLElement>('[aria-invalid="true"]:enabled')?.focus();
  }, [attempt]);
  const destination = useRef<HTMLSelectElement>(null);
  const focused = useRef(false);
  useEffect(() => {
    if (busy || focused.current) return;
    destination.current?.focus({ preventScroll: true });
    focused.current = true;
  }, [busy]);
  const year = type === 'linkDeduction' ? (fields.transactionDate || todayStr()).slice(0, 4) : '';
  useEffect(() => {
    let active = true;
    setOptions(undefined);
    setTarget('');
    setError('');
    const timer = setTimeout(() => {
      loadOptions(type, query, year).then(rows => { if (active) setOptions(rows); })
        .catch(e => { if (active) setError(toJapaneseError(e)); });
    }, 150);
    return () => { active = false; clearTimeout(timer); };
  }, [type, query, year]);
  return <form ref={form} noValidate className="filing-form" onSubmit={e => {
    e.preventDefault();
    if (Object.keys(filingErrors(type, fields, target, category)).length) {
      setAttempt(n => n + 1);
      return;
    }
    resolve(filingAction(type, fields, target, category));
  }}>
    <fieldset className="entry-fields filing-fields" disabled={busy}>
      <label className="field field-stack"><span>仕分け先</span>
        <select ref={destination} value={type} onChange={e => { setType(e.target.value as Destination); setTarget(''); }}>
          {Object.entries(destinations).map(([id, [name]]) => <option key={id} value={id}>{name}</option>)}
        </select>
      </label>
      {type === 'linkExpense' && <label className="field field-stack"><span>証憑のない経費を検索</span>
        <input type="search" value={query} onChange={e => setQuery(e.target.value)} placeholder="取引先・カテゴリ" />
      </label>}
      {type === 'createExpense' ? <label className="field field-stack"><span>経費カテゴリ</span>
        <input {...validation('category')} required value={category} onChange={e => setCategory(e.target.value)} />
        {feedback('category')}
      </label> : type === 'linkReceipt' ? <label className="field field-stack"><span>発行済み領収書の文書ID</span>
        <datalist id="issued-receipts">{options?.map(o => <option key={o.id} value={o.id}>{o.label}</option>)}</datalist>
        <input {...validation('target')} list="issued-receipts" required inputMode="numeric" pattern="[1-9][0-9]*" value={target} onChange={e => setTarget(e.target.value)} />
        {feedback('target')}
      </label> : <label className="field field-stack"><span>{destinations[type][0]}を選択 {type === 'linkDeduction' && year + '年'}</span>
        <select {...validation('target')} required value={target} aria-busy={!options} onChange={e => {
          setTarget(e.target.value);
          const row = options?.find(o => String(o.id) === e.target.value)?.row;
          if (row) setFields({transactionDate: row.spentAt, amountTaxIncluded: row.amountTaxIncluded, counterparty: row.vendor ?? ''});
        }}>
          <option value="">{!options ? '検索中…' : options.length ? '選択してください' : '対象がありません'}</option>
          {options?.map(o => <option value={o.id} key={o.id}>#{o.id} {o.label}</option>)}
        </select>
        {feedback('target')}
      </label>}
      <div className="form-grid">
        <label className="field field-stack"><span>取引日</span>
          <input {...validation('transactionDate')} type="date" required value={fields.transactionDate} onChange={e => setFields({...fields, transactionDate: e.target.value})} />
          {feedback('transactionDate')}
        </label>
        <div className="field field-stack">
          <label htmlFor={prefix + 'amount'}>税込金額（円）</label>
          <input id={prefix + 'amount'} {...validation('amountTaxIncluded')} inputMode="numeric" required value={fields.amountTaxIncluded} onChange={e => setFields({...fields, amountTaxIncluded: e.target.value})} />
          {errors.amountTaxIncluded && <p className="error u-margin-0" id={prefix + 'amountTaxIncluded'}>{errors.amountTaxIncluded}</p>}
        </div>
      </div>
      <div className="actions">
        {(['dates', 'amounts'] as const).map(kind => item.candidates[kind].map(c =>
          <button type="button" className="chip" key={kind + c.value + c.source}
            onClick={() => setFields(applyCandidate(fields, kind, c.value))}>
            {kind === 'dates' ? c.value : yen(c.value)}（{c.source === 'filename' ? 'ファイル名' : '本文'}）
          </button>))}
      </div>
      <label className="field field-stack"><span>取引先</span>
        <input {...validation('counterparty')} required maxLength={500} value={fields.counterparty} onChange={e => setFields({...fields, counterparty: e.target.value})} />
        {feedback('counterparty')}
      </label>
      {error && <p role="alert" className="error">{error}</p>}
    </fieldset>
    <div className="actions">
      <button type="submit" className="btn primary" disabled={busy}>{busy ? '処理中…' : '確定して次へ'}</button>
      <button type="button" className="btn" disabled={busy} onClick={() => resolve({type: 'skip'})}>保留する</button>
    </div>
  </form>;
}

export function AttachmentInboxView() {
  const [queue, setQueue] = useState<Queue>();
  const [status, setStatus] = useState<'pending'|'skipped'>('pending');
  const [selected, setSelected] = useState<number>();
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [imports, setImports] = useState(0);
  const seq = useRef(0);
  const request = useRef({body: '', key: ''});
  const queueRef = useRef<HTMLElement>(null);
  const current = queue?.items.find(row => row.id === selected) ?? queue?.items[0];
  const load = useCallback(async (cursor?: number) => {
    const revision = ++seq.current;
    try {
      const result = await inbox.list(status, cursor);
      if (revision === seq.current) setQueue(prev => cursor && prev
        ? {...result, items: [...prev.items, ...result.items]} : result);
    } catch (e) { if (revision === seq.current) setError(toJapaneseError(e)); }
  }, [status]);
  useEffect(() => {
    void load();
    return () => { seq.current++; };
  }, [load]);
  const importFiles = useCallback(async (token?: string) => {
    setImports(n => n + 1);
    setError('');
    try {
      const batch = await (token ? inbox.drop(token) : inbox.pick());
      if (!batch.results.length) return;
      const details = batch.results.filter(r => r.outcome !== 'added').map(r =>
        r.filename + '（' + (r.deleted ? '削除済み' : r.reopened ? '保留から再開' : r.reason ?? '重複') + '）');
      setNotice('追加 ' + batch.added + '件、重複 ' + batch.duplicate + '件、拒否 ' + batch.rejected + '件 ' + details.join('、'));
      setStatus('pending');
      await load();
    } catch (e) {
      setError(e instanceof Error ? toJapaneseError(e) : '取込に失敗しました。件数とファイル形式を確認してください。');
    }
    finally { setImports(n => n - 1); }
  }, [load]);
  useEffect(() => listenInboxDrop(token => void importFiles(token), e => setError(toJapaneseError(e))), [importFiles]);
  useEffect(() => {
    queueRef.current?.querySelector('[aria-current="true"]')?.scrollIntoView({block: 'nearest', inline: 'nearest'});
  }, [current?.id]);
  async function resolve(action: object) {
    if (!queue || !current || busy) return;
    setBusy(true);
    setError('');
    const body = JSON.stringify([current.id, action]);
    if (request.current.body !== body) request.current = {body, key: crypto.randomUUID()};
    try {
      await inbox.resolve(current.id, request.current.key, action);
      const index = queue.items.indexOf(current);
      const remaining = queue.items.filter(row => row.id !== current.id);
      setSelected(remaining[index]?.id ?? remaining[0]?.id);
      const counts = {...queue.counts};
      counts[status]--;
      if ('type' in action && action.type === 'skip') counts.skipped++;
      if (status === 'skipped') counts.pending++;
      setQueue({...queue, items: remaining, counts});
      setNotice(current.originalFilename + ' を処理しました。');
      if (!remaining.length || status === 'skipped') await load();
    } catch (e) { setError(toJapaneseError(e)); }
    finally { setBusy(false); }
  }
  return <div className="inbox">
    <div className="actions inbox-drop">
      <button className="btn primary" disabled={imports > 0 || busy} onClick={() => void importFiles()}>
        {imports ? '取込中…' : 'ファイルを選択'}
      </button>
      <span>またはここにドロップ（最大50件）</span>
      {(['pending', 'skipped'] as const).map(key =>
        <button key={key} className={'chip' + (key === status ? ' active' : '')} aria-pressed={key === status}
          disabled={busy || imports > 0} onClick={() => {
            setError(''); setNotice('');
            if (key === status) void load();
            else { setQueue(undefined); setStatus(key); setSelected(undefined); }
          }}>{key === 'pending' ? '未仕分け' : '保留'} {queue?.counts[key]}</button>)}
    </div>
    {error ? <p role="alert" className="error">{error}</p> : <div role="status">{notice}</div>}
    {current ? <div className="inbox-split">
      <LocalPreview key={'preview-' + current.id} item={current} />
      {status === 'pending' ? <FilingForm key={current.id} item={current} busy={busy} resolve={resolve} /> :
        <div className="actions"><button className="btn" disabled={busy} onClick={() => void resolve({type: 'reopen'})}>未仕分けに戻す</button></div>}
    </div> : <p className="muted">{queue ? '待ち行列は空です。' : !error && '読み込み中…'}</p>}
    <nav ref={queueRef} className="inbox-queue" aria-label="証憑の待ち行列">
      {queue?.items.map(item => <button key={item.id} className="btn" disabled={busy}
        aria-current={current?.id === item.id} title={item.originalFilename} onClick={() => setSelected(item.id)}>
        {item.originalFilename}
      </button>)}
      {queue?.nextCursor && <button className="btn" disabled={busy} onClick={() => void load(queue.nextCursor!)}>続きを表示</button>}
    </nav>
  </div>;
}
