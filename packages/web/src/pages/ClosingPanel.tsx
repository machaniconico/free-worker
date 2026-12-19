import { useCallback, useEffect, useState } from 'react';
import { api } from '../api.js';
import { todayStr } from '../lib/format.js';
import {
  allowedActions, apiMessage, closeBody, needsPassphrase, periodLabel, PERIOD_STATUS_CLASS, PERIOD_STATUS_LABELS,
  reopenBody, validateReason,
  type ClosingAction, type ClosingPeriod, type ClosingPeriodsResponse,
} from '../lib/wave11.js';

const ACTION_LABELS: Record<ClosingAction, string> = { soft: '仮締め', hard: '確定締め', reopen: '解除' };

interface Pending { period: ClosingPeriod; action: ClosingAction }

/** 締め操作のフォーム。確定締めと解除は取り消しにくいので、内容を確認してから実行する。 */
export function ClosingActionForm({ pending, busy, error, onSubmit, onCancel }: {
  pending: Pending; busy: boolean; error: string;
  onSubmit: (input: { note: string; reason: string; passphrase: string }) => void; onCancel: () => void;
}) {
  const [note, setNote] = useState('');
  const [reason, setReason] = useState('');
  const [passphrase, setPassphrase] = useState('');
  const { period, action } = pending;
  const reopening = action === 'reopen';
  const pass = reopening && needsPassphrase(period);
  return <form className="card closing-form" aria-label={`${periodLabel(period.key)}の${ACTION_LABELS[action]}`}
    onSubmit={(e) => { e.preventDefault(); onSubmit({ note, reason, passphrase }); }}>
    <h3>{periodLabel(period.key)}を{ACTION_LABELS[action]}する</h3>
    {action === 'soft' && <p>仮締めすると、この期間の帳簿への書込みは理由を残した上書きが必要になります。</p>}
    {action === 'hard' && <p>確定締めすると、この期間の帳簿は変更できません。解除には理由が必要です{period.kind === 'year' ? '(年次の解除はバックアップも取ります)' : ''}。</p>}
    {!reopening && !!period.counts.unmatchedWithdrawals && <p className="notice notice-warn">未消込の出金が{period.counts.unmatchedWithdrawals}件あります。</p>}
    {reopening && <p>解除すると再び帳簿を変更できます。解除した事実と理由は監査ログに残ります。</p>}
    {error && <p className="error" role="alert">{error}</p>}
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      {reopening ? <label className="field field-stack"><span>解除の理由(必須・200文字まで)</span>
        <input value={reason} maxLength={200} onChange={(e) => setReason(e.target.value)} required /></label>
        : <label className="field field-stack"><span>メモ(任意)</span>
          <input value={note} maxLength={200} onChange={(e) => setNote(e.target.value)} /></label>}
      {pass && <label className="field field-stack"><span>バックアップのパスフレーズ(必須)</span>
        <input type="password" autoComplete="off" value={passphrase} onChange={(e) => setPassphrase(e.target.value)} required /></label>}
    </fieldset>
    <div className="actions">
      <button className={action === 'hard' || reopening ? 'btn danger-solid' : 'btn primary'} disabled={busy}>
        {ACTION_LABELS[action]}を実行</button>
      <button type="button" className="btn" disabled={busy} onClick={onCancel}>やめる</button>
    </div>
  </form>;
}

type Policy = { unmatchedWithdrawalsOnHardLock: 'warn' | 'block' };
const policyPath = '/api/settings/reconciliation-policy';

export function PeriodRow({ p, yearStatus, today, busy, start }: {
  p: ClosingPeriod; yearStatus: ClosingPeriod['status']; today: string; busy: boolean; start: (a: ClosingAction) => void;
}) {
  const actions = allowedActions(p, yearStatus, today);
  const withdrawals = p.counts.unmatchedWithdrawals ?? 0;
  const open = withdrawals + p.counts.unmatchedDeposits + p.counts.stagedReconciliations;
  const label = PERIOD_STATUS_LABELS[p.effectiveStatus];
  return <tr>
    <td>{periodLabel(p.key)}</td>
    <td><span className={PERIOD_STATUS_CLASS[p.effectiveStatus]}>{label}</span>
      {p.effectiveStatus !== p.status && <span className="muted">(年の締めによる)</span>}
      {p.reopenReason && <span className="muted"> 解除理由: {p.reopenReason}</span>}</td>
    <td className="num">{p.counts.unmatchedDeposits > 0
      ? <span className="badge badge-warn">{p.counts.unmatchedDeposits}</span> : '0'}</td>
    <td className="num">{withdrawals > 0 ? <span className="badge badge-warn">{withdrawals}</span> : '0'}</td>
    <td className="num">{p.counts.stagedReconciliations > 0
      ? <span className="badge badge-warn">{p.counts.stagedReconciliations}</span> : '0'}</td>
    <td><div className="actions">{actions.length === 0 ? <span className="muted">—</span> : actions.map((a) =>
      <button key={a} type="button" className={a === 'reopen' ? 'btn sm danger' : 'btn sm'} disabled={busy}
        title={open > 0 && a !== 'reopen' ? '未処理の消込があります' : undefined} onClick={() => start(a)}>{ACTION_LABELS[a]}</button>)}</div></td>
  </tr>;
}

export function ClosingPanel({ year, onChanged }: { year: number; onChanged?: () => void }) {
  const [data, setData] = useState<ClosingPeriodsResponse | null>(null);
  const [error, setError] = useState('');
  const [pending, setPending] = useState<Pending | null>(null);
  const [formError, setFormError] = useState('');
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState('');
  const [revision, setRevision] = useState(0);
  const [policy, setPolicy] = useState<Policy>();
  const [policyError, setPolicyError] = useState('');
  const today = todayStr();

  useEffect(() => {
    let active = true;
    setPolicyError('');
    void api.get<Policy>(policyPath).then(value => { if (active) setPolicy(value); })
      .catch(e => { if (active) setPolicyError(apiMessage(e)); });
    return () => { active = false; };
  }, [revision]);

  async function savePolicy(value: string) {
    setBusy(true); setPolicyError(''); setNotice('');
    try {
      setPolicy(await api.put<Policy>(policyPath, { unmatchedWithdrawalsOnHardLock: value }));
      setNotice('未消込出金の扱いを保存しました。');
    } catch (e) { setPolicyError(apiMessage(e)); }
    finally { setBusy(false); }
  }

  useEffect(() => {
    let active = true;
    setData(null); setError(''); setPending(null);
    void api.get<ClosingPeriodsResponse>(`/api/closing/periods?year=${year}`)
      .then((r) => { if (active) setData(r); })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [year, revision]);

  const start = useCallback((period: ClosingPeriod, action: ClosingAction) => {
    setPending({ period, action }); setFormError(''); setNotice('');
  }, []);

  const submit = async (input: { note: string; reason: string; passphrase: string }) => {
    if (!pending) return;
    const { period, action } = pending;
    let path: string; let body: object;
    if (action === 'reopen') {
      const checked = validateReason(input.reason);
      if (!checked.ok) { setFormError(checked.message); return; }
      if (needsPassphrase(period) && !input.passphrase) { setFormError('年次の確定締めの解除にはパスフレーズが必要です。'); return; }
      path = `/api/closing/periods/${period.key}/reopen`; body = reopenBody(checked.value, input.passphrase);
    } else {
      path = `/api/closing/periods/${period.key}/close`; body = closeBody(action, input.note);
    }
    setBusy(true); setFormError('');
    try {
      const res = await api.post<{ warnings?: string[] }>(path, body);
      const warn = (res.warnings?.includes('period_has_staged_work') ? ' ステージ中の消込が残っています。' : '')
        + (res.warnings?.includes('period_has_unmatched_withdrawals') ? ' 未消込の出金が残っています。' : '');
      setNotice(`${periodLabel(period.key)}を${ACTION_LABELS[action]}しました。${warn}`);
      setPending(null); setRevision((n) => n + 1); onChanged?.();
    } catch (e) { setFormError(apiMessage(e)); }
    finally { setBusy(false); }
  };

  return <section className="card" aria-label="月次・年次の締め">
    <h2>{year}年分の締め</h2>
    <p className="muted">仮締めは理由を残せば書込みできます。確定締めは解除するまで書込みできません。消込と仕訳の差分を片付けてから締めてください。</p>
    {error && <p className="error" role="alert">{error}</p>}
    <label className="field field-stack">未消込の出金がある場合の確定締め（月次・年次共通）
      <select value={policy?.unmatchedWithdrawalsOnHardLock ?? ''} disabled={busy || !policy || !!pending}
        onChange={e => void savePolicy(e.target.value)}>
        {!policy && <option value="">{policyError ? '取得できませんでした' : '読み込み中…'}</option>}
        <option value="warn">警告を表示して締める</option><option value="block">確定締めを禁止する</option>
      </select></label>
    {policyError && <p role="alert" className="error">{policyError} <button className="btn sm" disabled={busy} onClick={() => setRevision(n => n + 1)}>再読込</button></p>}
    {notice && <p className="saved" role="status">{notice}</p>}
    {!data && !error && <p role="status">読み込み中…</p>}
    {data && <div className="table-wrap">
      <table className="data-table closing-table"><caption className="sr-only">{year}年分の締め状況</caption>
        <thead><tr><th>期間</th><th>状態</th><th className="num">未消込の入金</th><th className="num">未消込の出金</th><th className="num">承認待ち</th><th>操作</th></tr></thead>
        <tbody>
          <PeriodRow p={data.year} yearStatus={data.year.status} today={today} busy={busy} start={(a) => start(data.year, a)} />
          {data.months.map((m) => <PeriodRow key={m.key} p={m} yearStatus={data.year.status} today={today} busy={busy}
            start={(a) => start(m, a)} />)}
        </tbody></table></div>}
    {pending && <ClosingActionForm key={pending.period.key + pending.action} pending={pending} busy={busy} error={formError}
      onSubmit={(i) => void submit(i)} onCancel={() => setPending(null)} />}
  </section>;
}
