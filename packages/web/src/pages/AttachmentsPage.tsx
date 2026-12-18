import { AttachmentInboxView } from './AttachmentInboxView.js';
import { missingTarget, useAgendaRow } from '../lib/agenda.js';
import { useEffect, useState, type FormEvent } from 'react';
import { Link } from 'react-router-dom';
import { api, invokeTauri, isTauriDesktop } from '../api.js';
import { formatYen } from '../lib/format.js';

const CATEGORIES: ReadonlyArray<readonly [string, string]> = [
  ['other', 'その他'], ['invoice_issued', '発行請求書'], ['invoice_received', '受領請求書'],
  ['receipt', '領収書'], ['quote', '見積書'], ['contract', '契約書'], ['delivery_note', '納品書'],
  ['purchase_order', '発注書'], ['bank_statement', '取引明細'], ['tax_certificate', '控除証明書'],
  ['withholding_slip', '源泉徴収票'],
];

interface Entry {
  id: number;
  transactionDate: string | null;
  amountTaxIncluded: number | null;
  counterparty: string | null;
  docCategory: string;
  label: string | null;
  originalFilename: string | null;
  managed: boolean;
}

interface MetadataFields {
  transactionDate: string;
  amount: string;
  counterparty: string;
  docCategory: string;
  label: string;
}

const EMPTY_METADATA: MetadataFields = {
  transactionDate: '', amount: '', counterparty: '', docCategory: 'other', label: '',
};

const CHECK_LABELS = {
  ok: 'SHA-256が一致しました。',
  missing: '保管ファイルが見つかりません。',
  mismatch: '保管ファイルのSHA-256またはサイズが一致しません。',
  unmanaged: 'この証憑には検証用の情報がありません。',
};

const FILTERS = [
  ['from', '取引日（開始）', 'date'], ['to', '取引日（終了）', 'date'],
  ['minAmount', '金額（下限）', 'text'], ['maxAmount', '金額（上限）', 'text'],
  ['counterparty', '取引先名', 'text'],
] as const;

function errorText(error: unknown): string {
  const data = error instanceof Error ? (error as Error & { data?: { message?: unknown } }).data : null;
  return typeof data?.message === 'string' ? data.message : String(error);
}

export function AttachmentsPage() {
  const [inbox, setInbox] = useState(false);
  if (!isTauriDesktop()) {
    return <><h1>証憑ストレージ</h1><p>証憑の取込と検証はデスクトップ版で利用できます。</p></>;
  }
  return <>
    <div className="attachment-tabs actions">
      <h1>証憑ストレージ</h1>
      <button className={inbox ? 'chip' : 'chip active'} aria-pressed={!inbox} onClick={() => setInbox(false)}>保管一覧</button>
      <button className={inbox ? 'chip active' : 'chip'} aria-pressed={inbox} onClick={() => setInbox(true)}>インボックス</button>
    </div>
    {inbox ? <AttachmentInboxView /> : <DesktopAttachments />}
  </>;
}

function DesktopAttachments() {
  const [rows, setRows] = useState<Entry[]>([]);
  const [filters, setFilters] = useState<Record<string, string>>({});
  const [query, setQuery] = useState('');
  const [metadata, setMetadata] = useState(EMPTY_METADATA);
  const [editing, setEditing] = useState<number | null>(null);
  const [deleteFor, setDeleteFor] = useState<Entry | null>(null);
  const [deletionReason, setDeletionReason] = useState('');
  const [busy, setBusy] = useState(true);
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');

  const target = useAgendaRow('attachmentId', rows, busy);
  async function load(queryText: string) {
    setRows(await api.get<Entry[]>(`/api/attachments${queryText}`));
  }

  useEffect(() => {
    setFilters({});
    setQuery('');
    setBusy(true);
    void load('').catch((err: unknown) => setError(errorText(err))).finally(() => setBusy(false));
  }, [target.id]);

  async function run(operation: () => Promise<string>) {
    setBusy(true);
    setStatus('');
    setError('');
    try {
      setStatus(await operation());
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  }

  function changeField<K extends keyof MetadataFields>(key: K, value: MetadataFields[K]) {
    setMetadata((current) => ({ ...current, [key]: value }));
  }

  function startEdit(row: Entry) {
    setEditing(row.id);
    document.getElementById('attachment-metadata')?.scrollIntoView({ block: 'start' });
    setMetadata({
      transactionDate: row.transactionDate ?? '', amount: row.amountTaxIncluded?.toString() ?? '',
      counterparty: row.counterparty ?? '', docCategory: row.docCategory, label: row.label ?? '',
    });
  }

  function submitMetadata(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const amountText = metadata.amount.normalize('NFKC').trim();
    const amount = Number(amountText);
    if (!/^\d+$/.test(amountText) || !Number.isSafeInteger(amount)) {
      setError('金額は入力可能な範囲の非負整数で入力してください。');
      return;
    }
    const input = {
      transactionDate: metadata.transactionDate, amountTaxIncluded: amount,
      counterparty: metadata.counterparty, docCategory: metadata.docCategory, label: metadata.label,
    };
    void run(async () => {
      if (editing === null) {
        const result = await invokeTauri<Entry | null>('import_attachment_file', { input });
        if (result === null) return '';
      } else {
        await api.put(`/api/attachments/${editing}`, input);
      }
      await load(query);
      setMetadata(EMPTY_METADATA);
      setEditing(null);
      return editing === null ? '証憑を取り込みました。' : '証憑の情報を更新しました。';
    });
  }

  function search(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const params = new URLSearchParams(
      Object.entries(filters).filter(([, value]) => value.trim()).map(([key, value]) => [key, key.endsWith('Amount') ? value.normalize('NFKC').trim() : value.trim()]),
    );
    const next = params.size ? `?${params.toString()}` : '';
    void run(async () => {
      await load(next);
      setQuery(next);
      return '';
    });
  }

  return (
    <>
      <p className="lead">添付ファイルをローカルに保管し、取引日・金額・取引先名で検索できます。</p>
      {target.missing && <p role="status">{missingTarget}</p>}
      {error && <p role="alert" className="error">{error}</p>}
      {status && <p role="status" className="saved">{status}</p>}

      <section className="card" id="attachment-metadata">
        <h2>{editing === null ? '証憑を取り込む' : '証憑の情報を編集'}</h2>
        <form onSubmit={submitMetadata}>
          <label className="field"><span>取引日</span>
            <input type="date" required value={metadata.transactionDate}
              onChange={(e) => changeField('transactionDate', e.target.value)} />
          </label>
          <label className="field"><span>税込金額（円）</span>
            <input type="text" inputMode="numeric" required value={metadata.amount}
              onChange={(e) => changeField('amount', e.target.value)} />
          </label>
          <label className="field"><span>取引先名</span>
            <input type="text" required maxLength={500} value={metadata.counterparty}
              onChange={(e) => changeField('counterparty', e.target.value)} />
          </label>
          <label className="field"><span>証憑の区分</span>
            <select value={metadata.docCategory} onChange={(e) => changeField('docCategory', e.target.value)}>
              {CATEGORIES.map(([id, label]) => <option key={id} value={id}>{label}</option>)}
            </select>
          </label>
          <label className="field"><span>ラベル（任意）</span>
            <input type="text" maxLength={500} value={metadata.label}
              onChange={(e) => changeField('label', e.target.value)} />
          </label>
          <button type="submit" className="btn primary" disabled={busy}>
            {editing === null ? 'ファイルを選択して取り込む' : '情報を保存'}
          </button>
          {editing !== null && (
            <button type="button" className="btn" disabled={busy}
              onClick={() => { setEditing(null); setMetadata(EMPTY_METADATA); }}>編集を取り消す</button>
          )}
        </form>
      </section>

      <section className="card" aria-busy={busy}>
        <h2>証憑を検索</h2>
        <form onSubmit={search}>
          {FILTERS.map(([key, label, type]) => (
            <label className="field" key={key}><span>{label}</span>
              <input type={type} inputMode={key.endsWith('Amount') ? 'numeric' : undefined}
                value={filters[key] ?? ''} onChange={(e) => setFilters({ ...filters, [key]: e.target.value })} />
            </label>
          ))}
          <button className="btn primary" type="submit" disabled={busy}>検索</button>{' '}
          <button className="btn" type="button" disabled={busy} onClick={() => void run(async () => {
            const saved = await api.downloadCsv(`/api/attachments/export${query}`, '証憑索引簿.csv');
            return saved ? '検索結果の索引簿を保存しました。' : '';
          })}>索引簿CSVを保存</button>
        </form>
        {rows.length === 0 ? <p className="muted">{busy ? '読み込み中…' : '該当する証憑はありません。'}</p> : (
          <div className="table-wrap">
            <table className="data-table">
              <thead><tr><th scope="col">証憑</th><th scope="col">取引日</th>
                <th scope="col" className="num">金額（円）</th><th scope="col">取引先</th><th scope="col">操作</th></tr></thead>
              <tbody>{rows.map((row) => {
                const prefill = new URLSearchParams({ prefill: '1', attachmentId: String(row.id) });
                if (row.transactionDate) prefill.set('spentAt', row.transactionDate);
                if (row.counterparty) prefill.set('vendor', row.counterparty);
                if (row.amountTaxIncluded != null) prefill.set('amount', String(row.amountTaxIncluded));
                return (
                  <tr key={row.id} id={'attachmentId-' + row.id} tabIndex={-1}>
                    <td>{row.label ?? row.originalFilename ?? `証憑 ${row.id}`}</td>
                    <td style={{ whiteSpace: 'nowrap' }}>{row.transactionDate ?? '—'}</td>
                    <td className="num">{row.amountTaxIncluded != null ? formatYen(row.amountTaxIncluded) : '—'}</td>
                    <td>{row.counterparty ?? '—'}</td>
                    <td>
                      <div className="actions" style={{ gap: 4 }}>
                        <Link className="btn sm primary" to={`/expenses?${prefill.toString()}`}>経費を作成</Link>
                        <button className="btn sm" type="button" disabled={busy || !row.managed}
                          onClick={() => void run(async () => {
                            await invokeTauri<void>('open_attachment_file', { id: row.id });
                            return '';
                          })}>開く</button>
                        <button className="btn sm" type="button" disabled={busy} onClick={() => void run(async () => {
                          const check = await api.get<{ status: keyof typeof CHECK_LABELS }>(`/api/attachments/${row.id}/verify`);
                          return CHECK_LABELS[check.status];
                        })}>検証</button>
                        <button className="btn sm" type="button" disabled={busy} onClick={() => startEdit(row)}>編集</button>
                        <button className="btn sm danger" type="button" disabled={busy}
                          onClick={() => { setDeleteFor(row); setDeletionReason(''); }}>論理削除</button>
                      </div>
                    </td>
                  </tr>
                );
              })}</tbody>
            </table>
          </div>
        )}
        {deleteFor && (
          <form onSubmit={(event) => {
            event.preventDefault();
            void run(async () => {
              await api.del(`/api/attachments/${deleteFor.id}`, { deletionReason });
              await load(query);
              setDeleteFor(null);
              return '証憑を論理削除しました。';
            });
          }}>
            <h3>{deleteFor.label ?? deleteFor.originalFilename ?? `証憑 ${deleteFor.id}`}の削除</h3>
            <label className="field"><span>削除理由</span>
              <input type="text" required maxLength={2000} value={deletionReason}
                onChange={(e) => setDeletionReason(e.target.value)} />
            </label>
            <button className="btn primary" type="submit" disabled={busy || !deletionReason.trim()}>論理削除を確定</button>{' '}
            <button className="btn" type="button" disabled={busy} onClick={() => setDeleteFor(null)}>取り消す</button>
          </form>
        )}
      </section>
    </>
  );
}
