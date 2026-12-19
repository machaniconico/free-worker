import { WithdrawalQueue } from './Withdrawals.js';
import { useEffect, useRef, useState } from 'react';
import { api } from '../../api.js';
import { ConfirmDialog } from '../../components/ConfirmDialog.js';
import { ClosingOverridePrompt } from '../../components/ClosingOverridePrompt.js';
import { formatYen } from '../../lib/format.js';
import {
  apiMessage, confirmSummary, KIND_LABELS, periodBlock, totalAmount, validateReason, withOverride,
  type BankTransaction, type PeriodBlock, type Reconciliation,
  type ReconciliationListItem,
} from '../../lib/wave11.js';

interface Row { recon: Reconciliation; tx: BankTransaction | undefined }

const PAGE = 200;

// Rust の一覧は全件配列。表示するページだけ詳細を取得する。
export async function loadRows(status: 'staged' | 'confirmed', offset = 0, limit = PAGE) {
  const list = await api.get<ReconciliationListItem[]>(`/api/bank/reconciliations?status=${status}`);
  const total = list.length;
  const start = Math.min(offset, Math.max(0, Math.ceil(total / limit) - 1) * limit);
  const details = await Promise.all(list.slice(start, start + limit).map((r) => api.get<Reconciliation>(`/api/bank/reconciliations/${r.id}`)));
  const ids = new Set(details.map((d) => d.bankTransactionId).filter((v): v is number => v !== null));
  const txs = ids.size === 0 ? [] : await Promise.all([...ids].map((id) => api.get<BankTransaction>(`/api/bank/transactions/${id}`)));
  const byId = new Map(txs.map((t) => [t.id, t]));
  const rows = details.map((recon) => ({ recon, tx: recon.bankTransactionId === null ? undefined : byId.get(recon.bankTransactionId) }));
  return { rows, total, offset: start };
}

function Lines({ recon }: { recon: Reconciliation }) {
  return <ul className="line-list">{recon.lines.map((l, i) => <li key={i}>
    {KIND_LABELS[l.kind]} 注文#{l.orderId ?? '—'} <span className="num">{formatYen(l.amount)}</span></li>)}</ul>;
}

export function BankStagingPanel({ revision, year, onChanged }: { revision: number; year: number; onChanged: () => void }) {
  const [staged, setStaged] = useState<Awaited<ReturnType<typeof loadRows>> | null>(null);
  const [stagedOffset, setStagedOffset] = useState(0);
  const [offset, setOffset] = useState(0);
  const [confirmed, setConfirmed] = useState<Awaited<ReturnType<typeof loadRows>> | null>(null);
  const generation = useRef(0);
  const [error, setError] = useState('');
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [block, setBlock] = useState<{ info: PeriodBlock; retry: (reason: string) => Promise<void> } | null>(null);
  const [voiding, setVoiding] = useState<Row | null>(null);
  const [voidReason, setVoidReason] = useState('');
  const [message, setMessage] = useState('');

  useEffect(() => {
    const current = ++generation.current;
    setError(''); setBlock(null); setAsking(false); setVoiding(null); setVoidReason('');
    setStaged(null); setConfirmed(null); setSelected(new Set());
    void Promise.all([loadRows('staged', stagedOffset), loadRows('confirmed', offset)])
      .then(([s, c]) => {
        if (current !== generation.current) return;
        if (s.offset !== stagedOffset || c.offset !== offset) {
          setStagedOffset(s.offset); setOffset(c.offset);
          return;
        }
        setStaged(s); setConfirmed(c);
      })
      .catch((e: unknown) => { if (current === generation.current) setError(apiMessage(e)); });
    return () => { generation.current++; };
  }, [stagedOffset, offset, revision]);

  const rows = staged?.rows ?? [];
  const chosen = rows.filter((r) => selected.has(r.recon.id));
  const chosenAmounts = chosen.map((r) => ({ amount: totalAmount(r.recon.lines.filter((l) => l.kind === 'receipt')) }));
  const select = (next: React.SetStateAction<Set<number>>) => {
    setBlock(null); setSelected(next);
  };
  const toggle = (id: number) => select((p) => { const n = new Set(p); if (n.has(id)) n.delete(id); else n.add(id); return n; });

  const confirmAll = async (override?: string) => {
    const current = generation.current;
    setBlock(null);
    setBusy(true); setError(''); setMessage('');
    const body = { confirm: true as const, items: chosen.map((r) => ({ id: r.recon.id, digest: r.recon.digest })) };
    try {
      await api.post('/api/bank/reconciliations/confirm', override ? withOverride(body, override) : body);
      setAsking(false); setBlock(null);
      setMessage(`${chosen.length}件を承認し、入金を記録しました。`);
      onChanged();
    } catch (e) {
      if (current !== generation.current) return;
      setAsking(false);
      const info = periodBlock(e);
      if (info) setBlock({ info, retry: (reason) => confirmAll(reason) });
      else setError(apiMessage(e));
    } finally { setBusy(false); }
  };
  const discard = async (row: Row) => {
    setBlock(null); setBusy(true); setError('');
    try { await api.post(`/api/bank/reconciliations/${row.recon.id}/discard`, {}); onChanged(); }
    catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const voidIt = async (row: Row, reason: string, override?: string) => {
    const current = generation.current;
    setBlock(null);
    setBusy(true); setError(''); setMessage('');
    const body = { confirm: true as const, reason };
    try {
      await api.post(`/api/bank/reconciliations/${row.recon.id}/void`, override ? withOverride(body, override) : body);
      setVoiding(null); setVoidReason(''); setBlock(null);
      setMessage('消込を取り消しました。入金記録も削除され、明細は未消込に戻ります。');
      onChanged();
    } catch (e) {
      if (current !== generation.current) return;
      const info = periodBlock(e);
      if (info) setBlock({ info, retry: (o) => voidIt(row, reason, o) });
      else setError(apiMessage(e));
    } finally { setBusy(false); }
  };

  return <div role="tabpanel" id="bank-panel-staged" aria-labelledby="bank-tab-staged">
    <WithdrawalQueue revision={revision} onChanged={onChanged} />
    {error && <p className="error" role="alert">{error}</p>}
    {message && <p className="saved" role="status">{message}</p>}
    {block && <ClosingOverridePrompt block={block.info} busy={busy} year={year}
      onRetry={(reason) => void block.retry(reason)} onCancel={() => setBlock(null)} />}

    <section className="card" aria-label="承認待ちの消込">
      <div className="card-header"><h2>承認待ち <small>{staged?.total ?? 0}件</small></h2>
        <button type="button" className="btn primary" disabled={busy || chosen.length === 0} onClick={() => { setBlock(null); setVoiding(null); setAsking(true); }}>
          選択した{chosen.length}件を承認</button></div>
      <p className="muted">承認すると入金記録が作られます。内容を確認し、承認する行を選んでください。</p>
      {!staged && !error && <p role="status">読み込み中…</p>}
      {staged && rows.length === 0 && <p>承認待ちの消込はありません。</p>}
      {rows.length > 0 && <div className="table-wrap">
        <table className="data-table ledger-table"><caption className="sr-only">承認待ちの消込</caption>
          <thead><tr>
            <th><input type="checkbox" disabled={busy} aria-label="すべて選択" checked={selected.size === rows.length}
              onChange={(e) => select(e.target.checked ? new Set(rows.map((r) => r.recon.id)) : new Set())} /></th>
            <th>明細</th><th className="num">入金額</th><th>配分</th><th>由来</th><th>操作</th></tr></thead>
          <tbody>{rows.map((r) => <tr key={r.recon.id} aria-selected={selected.has(r.recon.id)}>
            <td><input type="checkbox" disabled={busy} aria-label={`消込#${r.recon.id}を選択`} checked={selected.has(r.recon.id)} onChange={() => toggle(r.recon.id)} /></td>
            <td>{r.tx ? `${r.tx.bookedOn}　${r.tx.description}` : `明細#${r.recon.bankTransactionId}`}</td>
            <td className="num">{r.tx ? formatYen(r.tx.amount) : ''}</td>
            <td><Lines recon={r.recon} /></td>
            <td>{r.recon.origin === 'suggested' ? <span className="badge badge-info">自動提案</span> : <span className="badge badge-muted">手動</span>}</td>
            <td><button type="button" className="btn sm" disabled={busy} onClick={() => void discard(r)}>破棄</button></td>
          </tr>)}</tbody></table></div>}
      {staged && staged.total > PAGE && <div className="actions" role="group" aria-label="承認待ちのページ送り">
        <button type="button" className="btn sm" disabled={busy || stagedOffset === 0} onClick={() => setStagedOffset(stagedOffset - PAGE)}>前へ</button>
        <span className="muted" role="status">{stagedOffset + 1}〜{stagedOffset + rows.length} / {staged.total}</span>
        <button type="button" className="btn sm" disabled={busy || stagedOffset + PAGE >= staged.total} onClick={() => setStagedOffset(stagedOffset + PAGE)}>次へ</button>
      </div>}
    </section>

    <section className="card" aria-label="消込済み">
      <h2>消込済み <small>{confirmed?.total ?? 0}件</small></h2>
      {!confirmed && !error && <p role="status">読み込み中…</p>}
      {confirmed && confirmed.rows.length === 0 && <p>消込済みの明細はありません。</p>}
      {confirmed && confirmed.rows.length > 0 && <div className="table-wrap">
        <table className="data-table"><caption className="sr-only">消込済みの一覧</caption>
          <thead><tr><th>明細</th><th className="num">入金額</th><th>配分</th><th>承認日時</th><th>操作</th></tr></thead>
          <tbody>{confirmed.rows.map((r) => <tr key={r.recon.id}>
            <td>{r.tx ? `${r.tx.bookedOn}　${r.tx.description}` : `明細#${r.recon.bankTransactionId}`}</td>
            <td className="num">{r.tx ? formatYen(r.tx.amount) : ''}</td><td><Lines recon={r.recon} /></td>
            <td>{r.recon.confirmedAt ?? ''}</td>
            <td><button type="button" className="btn sm danger" disabled={busy} onClick={() => { setBlock(null); setVoiding(r); setVoidReason(''); }}>取消</button></td>
          </tr>)}</tbody></table></div>}
      {confirmed && confirmed.total > PAGE && <div className="actions">
        <button type="button" className="btn sm" disabled={busy || offset === 0} onClick={() => setOffset(offset - PAGE)}>前へ</button>
        <span className="muted" role="status">{offset + 1}〜{offset + confirmed.rows.length} / {confirmed.total}</span>
        <button type="button" className="btn sm" disabled={busy || offset + PAGE >= confirmed.total} onClick={() => setOffset(offset + PAGE)}>次へ</button>
      </div>}
    </section>

    {voiding && <section className="card" aria-label="消込の取消">
      <h3>消込#{voiding.recon.id}を取り消す</h3>
      <p>入金記録(振込手数料の経費を含む)も削除され、明細は未消込に戻ります。</p>
      <label className="field field-stack"><span>取消の理由(必須・200文字まで)</span>
        <input disabled={busy} value={voidReason} maxLength={200} onChange={(e) => { setBlock(null); setVoidReason(e.target.value); }} /></label>
      <div className="actions">
        <button type="button" className="btn danger-solid" disabled={busy} onClick={() => {
          const checked = validateReason(voidReason);
          if (!checked.ok) { setError(checked.message); return; }
          void voidIt(voiding, checked.value);
        }}>取り消す</button>
        <button type="button" className="btn" disabled={busy} onClick={() => { setBlock(null); setVoiding(null); }}>やめる</button>
      </div>
    </section>}

    <ConfirmDialog open={asking} title="選択した消込を承認します" busy={busy}
      message="承認すると入金記録が作成され、売上の入金状況が更新されます。"
      details={confirmSummary(chosenAmounts)} confirmLabel="承認する"
      onConfirm={() => void confirmAll()} onCancel={() => setAsking(false)} />
  </div>;
}
