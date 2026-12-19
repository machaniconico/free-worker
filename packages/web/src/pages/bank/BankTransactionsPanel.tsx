import { useEffect, useState } from 'react';
import { api } from '../../api.js';
import { formatYen } from '../../lib/format.js';
import {
  apiMessage, BAND_CLASS, BAND_LABELS, describeSuggestion, exclusionRequest, EXCLUDE_REASON_LABELS, KIND_LABELS,
  MATCH_STATUS_LABELS, REASON_LABELS, SKIP_LABELS,
  type BankAccount, type BankTransaction, type BankTransactionsResponse, type Candidate,
  type CandidatesResponse, type Customer, type ExcludeReason, type StageSuggestedResponse,
} from '../../lib/wave11.js';

import { WithdrawalEditor } from './Withdrawals.js';

const PAGE = 50;

/** N:1 消込候補の提示。ステージするだけで、入金記録は承認まで作られない。 */
export function CandidatesCard({ transactionId, customers, onStaged, onClose }: {
  transactionId: number; customers: Customer[]; onStaged: () => void; onClose: () => void;
}) {
  const [data, setData] = useState<CandidatesResponse | null>(null);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let active = true;
    setData(null); setError('');
    void api.get<CandidatesResponse>(`/api/bank/transactions/${transactionId}/candidates?limit=10`)
      .then((r) => { if (active) setData(r); })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [transactionId]);

  const stage = async (c: Candidate) => {
    setBusy(true); setError('');
    try {
      await api.post('/api/bank/reconciliations', { bankTransactionId: transactionId, lines: c.lines });
      onStaged();
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };

  return <section className="card candidates-card" aria-label="消込候補">
    <div className="card-header"><h3>消込候補</h3>
      <button type="button" className="btn sm" onClick={onClose}>閉じる</button></div>
    {error && <p className="error" role="alert">{error}</p>}
    {!data && !error && <p role="status">候補を計算中…</p>}
    {data && <>
      <p>{data.transaction.bookedOn}　{data.transaction.description}　<b className="num">{formatYen(data.transaction.amount)}</b></p>
      {data.ruleSuggestion && <p className="badge badge-info">{describeSuggestion(data.ruleSuggestion, customers)}</p>}
      {data.possibleDuplicates.length > 0 && <p className="notice notice-warn" role="note">
        同額の入金記録が近い日付にあります(注文#{data.possibleDuplicates.map((d) => d.orderId).join('、#')})。
        手入力済みの入金と二重にならないか確認してください。</p>}
      {data.candidates.length === 0 ? <p>候補がありません。入金額が未収額と合う注文がないか、除外が必要な明細です。</p> :
        <ol className="candidate-list">
          {data.candidates.map((c) => <li key={c.rank} className="candidate">
            <div className="candidate-head">
              <span className={BAND_CLASS[c.band]}>確度 {BAND_LABELS[c.band]}</span>
              <span className="num">{c.score}点</span>
              {c.orders.length > 1 && <span className="badge badge-info">{c.orders.length}件まとめて入金</span>}
            </div>
            <ul className="candidate-reasons">{c.reasons.map((r) => <li key={r}>{REASON_LABELS[r]}</li>)}</ul>
            <table className="data-table"><caption className="sr-only">配分</caption>
              <thead><tr><th>注文</th><th>顧客</th><th className="num">未収</th><th>配分</th></tr></thead>
              <tbody>{c.orders.map((o) => <tr key={o.orderId}>
                <td>{o.orderNo}</td><td>{o.customerName ?? '—'}</td><td className="num">{formatYen(o.outstandingAmount)}</td>
                <td>{c.lines.filter((l) => l.orderId === o.orderId)
                  .map((l) => `${KIND_LABELS[l.kind]} ${formatYen(l.amount)}`).join(' / ')}</td></tr>)}</tbody>
            </table>
            <button type="button" className="btn" disabled={busy} onClick={() => void stage(c)}>この候補でステージする</button>
          </li>)}
        </ol>}
    </>}
  </section>;
}

function ExcludeForm({ tx, onDone, onCancel }: { tx: BankTransaction; onDone: () => void; onCancel: () => void }) {
  const including = tx.matchStatus === 'excluded';
  const [reason, setReason] = useState<ExcludeReason | ''>('');
  const [note, setNote] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    const request = exclusionRequest(tx.id, tx.matchStatus, reason, note);
    if (!request.ok) { setError(request.message); return; }
    setBusy(true); setError('');
    try {
      await api.post(request.path, request.body);
      onDone();
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  return <form className="card" onSubmit={(e) => { e.preventDefault(); void submit(); }}
    aria-label={including ? '明細の除外解除' : '明細の除外'}>
    <h3>{including ? 'この明細を消込の対象に戻す' : 'この明細を消込の対象から外す'}</h3>
    <p>{tx.bookedOn}　{tx.description}　{formatYen(tx.amount)}</p>
    <div className="form-grid">
      <label className="field field-stack"><span>{including ? '除外解除の理由' : '除外の理由'}(必須)</span>
        <select required disabled={busy} value={reason} onChange={(e) => setReason(e.target.value as ExcludeReason)}>
          <option value="">選択してください</option>
          {Object.entries(EXCLUDE_REASON_LABELS).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
      <label className="field field-stack"><span>メモ</span><input disabled={busy} required={reason === 'other'} value={note} onChange={(e) => setNote(e.target.value)} /></label>
    </div>
    {error && <p className="error" role="alert">{error}</p>}
    <div className="actions">
      <button type="submit" className="btn primary" disabled={busy}>{including ? '除外を解除する' : '除外する'}</button>
      <button type="button" className="btn" disabled={busy} onClick={onCancel}>やめる</button>
    </div>
  </form>;
}

export function BankTransactionsPanel({ accounts, customers, revision, onChanged, onMakeRule }: {
  accounts: BankAccount[]; customers: Customer[]; revision: number; onChanged: () => void;
  onMakeRule: (tx: BankTransaction) => void;
}) {
  const [accountId, setAccountId] = useState('');
  const [status, setStatus] = useState('unmatched');
  const [direction, setDirection] = useState('in');
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [offset, setOffset] = useState(0);
  const [data, setData] = useState<BankTransactionsResponse | null>(null);
  const [error, setError] = useState('');
  const [selected, setSelected] = useState<Set<number>>(new Set());
  const [candidateFor, setCandidateFor] = useState<number | null>(null);
  const [excluding, setExcluding] = useState<BankTransaction | null>(null);
  const [notice, setNotice] = useState('');
  const [staged, setStaged] = useState<{ staged: unknown[]; skipped: StageSuggestedResponse['skipped'] } | null>(null);
  const [busy, setBusy] = useState(false);

  const query = (() => {
    const p = new URLSearchParams();
    if (accountId) p.set('accountId', accountId);
    if (status) p.set('status', status);
    if (direction) p.set('direction', direction);
    if (from) p.set('from', from);
    if (to) p.set('to', to);
    p.set('offset', String(offset)); p.set('limit', String(PAGE));
    return p.toString();
  })();

  useEffect(() => {
    let active = true;
    setError(''); setExcluding(null); setCandidateFor(null); setData(null); setSelected(new Set());
    void api.get<BankTransactionsResponse>(`/api/bank/transactions?${query}`)
      .then((r) => { if (active) { setData(r); setSelected(new Set()); } })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [query, revision]);

  const selectable = (data?.items ?? []).filter((t) => t.matchStatus === 'unmatched');
  const selectedDirection = selectable.find(t => selected.has(t.id))?.direction;
  const withdrawal = data?.items.find(t => t.id === candidateFor && t.direction === 'out');
  const toggle = (id: number) => setSelected((prev) => {
    const next = new Set(prev); if (next.has(id)) next.delete(id); else next.add(id); return next;
  });
  const stageSuggested = async () => {
    setBusy(true); setError(''); setStaged(null); setNotice('');
    try {
      const transactionIds = [...selected].slice(0, 200);
      const res = selectedDirection === 'out'
        ? await api.post<{ staged: unknown[]; skipped: StageSuggestedResponse['skipped'] }>('/api/bank/withdrawals/stage-suggested', { transactionIds })
        : await api.post<StageSuggestedResponse>('/api/bank/reconciliations/stage-suggested', { transactionIds, minScore: 80 });
      setStaged(res); onChanged();
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const total = data?.total ?? 0;
  const accountName = (id: number) => accounts.find((a) => a.id === id)?.name ?? `#${id}`;

  return <div role="tabpanel" id="bank-panel-unmatched" aria-labelledby="bank-tab-unmatched">
    <section className="card" aria-label="明細の絞り込み">
      <div className="filter-bar">
        <label className="field field-stack"><span>口座</span>
          <select value={accountId} onChange={(e) => { setAccountId(e.target.value); setOffset(0); }}>
            <option value="">すべて</option>{accounts.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
        <label className="field field-stack"><span>状態</span>
          <select value={status} onChange={(e) => { setStatus(e.target.value); setOffset(0); }}>
            <option value="">すべて</option>
            {Object.entries(MATCH_STATUS_LABELS).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
        <label className="field field-stack"><span>入出金</span>
          <select value={direction} onChange={(e) => { setDirection(e.target.value); setOffset(0); }}>
            <option value="in">入金</option><option value="out">出金</option><option value="">すべて</option></select></label>
        <label className="field field-stack"><span>期間(から)</span><input type="date" value={from} onChange={(e) => { setFrom(e.target.value); setOffset(0); }} /></label>
        <label className="field field-stack"><span>期間(まで)</span><input type="date" value={to} onChange={(e) => { setTo(e.target.value); setOffset(0); }} /></label>
      </div>
    </section>

    {error && <p className="error" role="alert">{error}</p>}
    {notice && <p role="status" className="saved">{notice}</p>}
    {staged && <section className="card notice notice-info" role="status" aria-label="一括ステージの結果">
      <p><b>{staged.staged.length}件をステージしました。</b>「承認待ち」で内容を確認して承認してください。</p>
      {staged.skipped.length > 0 && <details open><summary>ステージしなかった明細 {staged.skipped.length}件</summary>
        <ul>{staged.skipped.map((s) => <li key={s.transactionId}>明細#{s.transactionId}: {SKIP_LABELS[s.code] ?? s.code}</li>)}</ul></details>}
    </section>}

    <section className="card" aria-label="銀行明細">
      <div className="card-header"><h2>銀行明細 <small>{total}件</small></h2>
        <button type="button" className="btn" disabled={busy || selected.size === 0} onClick={() => void stageSuggested()}>
          選択した{selected.size}件の{selectedDirection === 'out' ? '出金提案' : '最上位候補'}をステージ</button></div>
      <p className="muted">入金と出金は分けて選択してください。ステージした内容は「承認待ち」で確認してから承認します。</p>
      {!data && !error && <p role="status">読み込み中…</p>}
      {data && data.items.length === 0 && <p>該当する明細はありません。</p>}
      {data && data.items.length > 0 && <div className="table-wrap">
        <table className="data-table ledger-table"><caption className="sr-only">銀行明細一覧</caption>
          <thead><tr><th><span className="sr-only">選択</span></th><th>日付</th><th>口座</th><th>摘要</th>
            <th className="num">金額</th><th>状態</th><th>ルール提案</th><th>操作</th></tr></thead>
          <tbody>{data.items.map((t) => <tr key={t.id} aria-selected={selected.has(t.id)}>
            <td>{selectable.includes(t) && <input type="checkbox" aria-label={`${t.description}を選択`}
              disabled={busy || (!!selectedDirection && selectedDirection !== t.direction)} checked={selected.has(t.id)} onChange={() => toggle(t.id)} />}</td>
            <td>{t.bookedOn}</td><td>{accountName(t.bankAccountId)}</td><td>{t.description}</td>
            <td className={t.direction === 'in' ? 'num num-positive' : 'num'}>
              {t.direction === 'in' ? '' : '−'}{formatYen(t.amount)}</td>
            <td><span className={t.matchStatus === 'unmatched' ? 'badge badge-warn' : t.matchStatus === 'reconciled' ? 'badge badge-ok' : 'badge badge-muted'}>
              {MATCH_STATUS_LABELS[t.matchStatus]}</span></td>
            <td className="muted">{describeSuggestion(t.suggestion, customers)}</td>
            <td><div className="actions">
              {t.matchStatus === 'excluded' && <button type="button" className="btn sm"
                onClick={() => { setCandidateFor(null); setExcluding(t); }}>除外解除</button>}
              {t.matchStatus === 'unmatched' && <>
                <button type="button" className="btn sm" onClick={() => { setExcluding(null); setNotice(''); setStaged(null); setCandidateFor(t.id); }}>{t.direction === 'out' ? '出金消込' : '候補を見る'}</button>
                <button type="button" className="btn sm" onClick={() => { setCandidateFor(null); setExcluding(t); }}>除外</button>
                <button type="button" className="btn sm" onClick={() => onMakeRule(t)}>ルールにする</button></>}
            </div></td></tr>)}</tbody>
        </table></div>}
      {total > PAGE && <div className="actions">
        <button type="button" className="btn sm" disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE))}>前へ</button>
        <span className="muted">{offset + 1}〜{Math.min(offset + PAGE, total)} / {total}</span>
        <button type="button" className="btn sm" disabled={offset + PAGE >= total} onClick={() => setOffset(offset + PAGE)}>次へ</button></div>}
    </section>

    {withdrawal ? <WithdrawalEditor key={withdrawal.id} tx={withdrawal} onClose={() => setCandidateFor(null)}
      onDone={() => { setNotice('出金明細 #' + withdrawal.id + ' を承認待ちに追加しました。'); setCandidateFor(null); onChanged(); }} />
      : candidateFor !== null && <CandidatesCard transactionId={candidateFor} customers={customers}
      onClose={() => setCandidateFor(null)} onStaged={() => { setCandidateFor(null); onChanged(); }} />}
    {excluding && <ExcludeForm key={excluding.id} tx={excluding} onCancel={() => setExcluding(null)}
      onDone={() => { setExcluding(null); onChanged(); }} />}
  </div>;
}
