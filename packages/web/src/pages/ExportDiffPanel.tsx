import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { api } from '../api.js';
import { formatYen } from '../lib/format.js';
import {
  apiMessage, DIFF_STATUS_CLASS, DIFF_STATUS_LABELS, diffPending, validateReason, yearRange,
  type CreateExportBatchResponse, type DiffStatus, type ExportBatch, type ExportDiffResponse, type ExportFormat,
} from '../lib/wave11.js';

const SOURCE_LABELS: Record<string, string> = {
  sale: '売上', payment: '入金', expense: '経費', subcontract: '外注支払', depreciation: '減価償却',
};
const STATUS_ORDER: DiffStatus[] = ['changed', 'removed', 'unexported', 'exported'];

export function DiffSummary({ diff }: { diff: ExportDiffResponse }) {
  return <ul className="diff-summary" aria-label="差分の内訳">
    {STATUS_ORDER.map((s) => <li key={s}><span className={DIFF_STATUS_CLASS[s]}>{DIFF_STATUS_LABELS[s]}</span>
      <b className="num">{diff.summary[s]}</b></li>)}
  </ul>;
}

export function DiffTable({ diff, showExported }: { diff: ExportDiffResponse; showExported: boolean }) {
  const rows = diff.journals.filter((j) => showExported || j.status !== 'exported');
  if (rows.length === 0) return <p>出力が必要な仕訳はありません。</p>;
  return <div className="table-wrap"><table className="data-table"><caption className="sr-only">仕訳の差分</caption>
    <thead><tr><th>状態</th><th>日付</th><th>元データ</th><th>摘要</th><th className="num">金額</th></tr></thead>
    <tbody>{rows.slice(0, 200).map((j) => <tr key={j.journalKey}>
      <td><span className={DIFF_STATUS_CLASS[j.status]}>{DIFF_STATUS_LABELS[j.status]}</span></td>
      <td>{j.date}</td><td>{SOURCE_LABELS[j.source] ?? j.source} #{j.sourceId}</td><td>{j.memo}</td>
      <td className="num">{formatYen(j.amount)}</td></tr>)}</tbody></table>
    {rows.length > 200 && <p className="muted">先頭200件を表示しています。</p>}
  </div>;
}

export function ExportDiffPanel({ year, format }: { year: number; format: ExportFormat }) {
  const range = yearRange(year);
  const [from, setFrom] = useState(range.from);
  const [to, setTo] = useState(range.to);
  const [diff, setDiff] = useState<ExportDiffResponse | null>(null);
  const [batches, setBatches] = useState<ExportBatch[] | null>(null);
  const [created, setCreated] = useState<(CreateExportBatchResponse & { saved: boolean }) | null>(null);
  const generation = useRef(0);
  const [showExported, setShowExported] = useState(false);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  const [voiding, setVoiding] = useState<ExportBatch | null>(null);
  const [voidReason, setVoidReason] = useState('');

  useLayoutEffect(() => {
    const r = yearRange(year);
    setFrom(r.from); setTo(r.to);
  }, [year]);
  useLayoutEffect(() => {
    setDiff(null); setError('');
    return () => { generation.current++; };
  }, [year, format, from, to]);
  useLayoutEffect(() => {
    setCreated(null); setBatches(null); setVoiding(null);
  }, [year, format]);
  useEffect(() => {
    let active = true;
    void api.get<ExportBatch[]>(`/api/accounting-export/batches?format=${format}&year=${year}`)
      .then((r) => { if (active) setBatches(r); })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [format, year, revision]);

  const loadDiff = async () => {
    const request = ++generation.current;
    setBusy(true); setError(''); setCreated(null); setDiff(null);
    try {
      const result = await api.get<ExportDiffResponse>(`/api/accounting-export/diff?format=${format}&from=${from}&to=${to}`);
      if (generation.current === request) setDiff(result);
    } catch (e) { if (generation.current === request) setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const issue = async (mode: 'diff' | 'full') => {
    if (!diff || busy || diff.format !== format || diff.from !== from || diff.to !== to) return;
    const request = ++generation.current;
    setBusy(true); setError('');
    try {
      const res = await api.post<CreateExportBatchResponse>('/api/accounting-export/batches',
        { format, from: diff.from, to: diff.to, mode, digest: diff.digest, confirm: true });
      setRevision((n) => n + 1);
      if (generation.current !== request) return;
      setDiff(null);
      let saved = false;
      try { saved = await api.exportTextFile(res.batch.filename, res.csv, 'utf8') !== null; }
      finally { if (generation.current === request) setCreated({ ...res, saved }); }
    } catch (e) { if (generation.current === request) setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const redownload = async (b: ExportBatch) => {
    setBusy(true); setError('');
    try {
      const path = await api.downloadCsv(`/api/accounting-export/batches/${b.id}/csv`, b.filename);
      if (path && created?.batch.id === b.id) setCreated({ ...created, saved: true });
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const voidBatch = async () => {
    if (!voiding) return;
    const checked = validateReason(voidReason);
    if (!checked.ok) { setError(checked.message); return; }
    setBusy(true); setError('');
    try {
      await api.post(`/api/accounting-export/batches/${voiding.id}/void`, { confirm: true, reason: checked.value });
      if (created?.batch.id === voiding.id) setCreated(null);
      setVoiding(null); setVoidReason(''); setDiff(null); setRevision((n) => n + 1);
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };

  const pending = diff ? diffPending(diff.summary) : 0;
  return <div>
    <section className="card" aria-label="未出力差分">
      <h2>未出力の差分だけ出力</h2>
      <p className="muted">会計ソフトに出力済みの仕訳は含めません。変更・取消になった仕訳は、会計ソフト側で手動の訂正が必要です。</p>
      <div className="filter-bar">
        <label className="field field-stack"><span>期間(から)</span>
          <input type="date" value={from} min={`${year}-01-01`} max={`${year}-12-31`} onChange={(e) => setFrom(e.target.value)} /></label>
        <label className="field field-stack"><span>期間(まで)</span>
          <input type="date" value={to} min={`${year}-01-01`} max={`${year}-12-31`} onChange={(e) => setTo(e.target.value)} /></label>
        <button type="button" className="btn" disabled={busy || !from || !to || from > to} onClick={() => void loadDiff()}>差分を確認</button>
      </div>
      {error && <p className="error" role="alert">{error}</p>}
      {diff && <>
        <DiffSummary diff={diff} />
        {diff.warnings.length > 0 && <details><summary>確認が必要な仕訳 {diff.warnings.length}件</summary>
          <ul>{diff.warnings.map((w, i) => <li key={i}>{w.message}</li>)}</ul></details>}
        <label className="check-row"><input type="checkbox" checked={showExported} onChange={(e) => setShowExported(e.target.checked)} />
          出力済みの仕訳も表示する</label>
        <DiffTable diff={diff} showExported={showExported} />
        <div className="actions">
          <button type="button" className="btn primary" disabled={busy || pending === 0} onClick={() => void issue('diff')}>
            未出力差分のみ出力({pending}件)</button>
          <button type="button" className="btn" disabled={busy} onClick={() => void issue('full')}>期間内をすべて出力</button>
        </div>
      </>}
      {created && <div className={created.saved ? 'notice notice-info' : 'notice notice-warn'} role="status">
        {created.saved ? <p><b>{created.batch.journalCount}伝票を出力しました</b>({created.batch.filename})</p>
          : <p>バッチ#{created.batch.id}は作成済みです。ファイルは保存されていません。出力履歴の「CSV再保存」から保存してください。</p>}
        {created.manualActions.length > 0 && <>
          <p><b>会計ソフトで手動の訂正が必要な仕訳 {created.manualActions.length}件</b></p>
          <ul>{created.manualActions.map((m) => <li key={m.journalKey}>
            <span className={DIFF_STATUS_CLASS[m.kind]}>{m.kind === 'changed' ? '内容を訂正' : '削除'}</span>
            {' '}{m.date}　{m.memo}　{formatYen(m.amount)}</li>)}</ul></>}
      </div>}
    </section>

    <section className="card" aria-label="出力バッチ履歴">
      <h2>出力履歴</h2>
      {!batches && !error && <p role="status">読み込み中…</p>}
      {batches && batches.length === 0 && <p>この年分の出力履歴はありません。</p>}
      {batches && batches.length > 0 && <div className="table-wrap"><table className="data-table">
        <caption className="sr-only">出力バッチ</caption>
        <thead><tr><th>出力日時</th><th>期間</th><th>方式</th><th className="num">伝票数</th><th className="num">借方合計</th><th>状態</th><th>操作</th></tr></thead>
        <tbody>{batches.map((b) => <tr key={b.id}>
          <td>{b.createdAt}</td><td>{b.periodFrom}〜{b.periodTo}</td><td>{b.mode === 'diff' ? '差分のみ' : '全件'}</td>
          <td className="num">{b.journalCount}</td><td className="num">{formatYen(b.debitTotal)}</td>
          <td>{b.status === 'voided' ? <span className="badge badge-muted" title={b.voidReason ?? ''}>取消済み</span> : <span className="badge badge-ok">有効</span>}</td>
          <td><div className="actions">
            <button type="button" className="btn sm" disabled={busy} onClick={() => void redownload(b)}>CSV再保存</button>
            {b.status === 'issued' && <button type="button" className="btn sm danger" disabled={busy}
              onClick={() => { setVoiding(b); setVoidReason(''); }}>取消</button>}</div></td></tr>)}</tbody>
      </table></div>}
      {voiding && <div className="card" aria-label="バッチの取消">
        <h3>出力#{voiding.id}を取り消す</h3>
        <p>取り消すと、このバッチの仕訳は再び「未出力」に戻ります。</p>
        <label className="field field-stack"><span>理由(必須・200文字まで)</span>
          <input value={voidReason} maxLength={200} onChange={(e) => setVoidReason(e.target.value)} /></label>
        <div className="actions">
          <button type="button" className="btn danger-solid" disabled={busy} onClick={() => void voidBatch()}>取り消す</button>
          <button type="button" className="btn" disabled={busy} onClick={() => setVoiding(null)}>やめる</button></div>
      </div>}
    </section>
  </div>;
}
