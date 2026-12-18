import { useState } from 'react';
import { Link } from 'react-router-dom';
import { periodLabel, validateReason, PERIOD_STATUS_LABELS, type PeriodBlock } from '../lib/wave11.js';

/**
 * 締め済み期間への書込みが拒否されたときの案内。
 * 仮締めは理由を付けた上書きで再実行できる(その期間は「解除済み」になり、監査ログに残る)。
 * 確定締めは上書きできないので、締め画面での解除へ誘導する。
 */
export function ClosingOverridePrompt({ block, busy, onRetry, onCancel, year }: {
  block: PeriodBlock; busy: boolean; year: number;
  onRetry: (reason: string) => void; onCancel: () => void;
}) {
  const lockedPeriod = block.periods.find((p) => p.status === 'hard_locked');
  const key = (lockedPeriod ?? block.periods[0])?.key ?? '';
  const closingYear = /^\d{4}(?:-\d{2})?$/.test(key) ? Number(key.slice(0, 4)) : year;
  const [reason, setReason] = useState('');
  const [error, setError] = useState('');
  const submit = () => {
    const checked = validateReason(reason);
    if (!checked.ok) { setError(checked.message); return; }
    setError('');
    onRetry(checked.value);
  };
  return <section className="card override-prompt" role="alert" aria-label="締め済み期間への書込み">
    <h3>{block.locked ? '確定締めの期間です' : '仮締めの期間です'}</h3>
    <ul className="override-periods">
      {block.periods.map((p) => <li key={p.kind + p.key}>
        {periodLabel(p.key)}　<span className="badge badge-warn">{PERIOD_STATUS_LABELS[p.status]}</span>
      </li>)}
    </ul>
    {block.locked || !block.overrideRequired ? <>
      <p>確定締めの期間は上書きできません。先に締めを解除してください。</p>
      <div className="actions">
        <Link className="btn" to={`/work/accounting/export?tab=closing&year=${closingYear}`}>締めの画面を開く</Link>
        <button type="button" className="btn" onClick={onCancel}>閉じる</button>
      </div>
    </> : <>
      <p>この期間への書込みは、理由を残した上で実行できます。実行するとその期間の仮締めは解除されます。</p>
      <label className="field field-stack"><span>理由(200文字まで)</span>
        <input value={reason} maxLength={200} disabled={busy} onChange={(e) => setReason(e.target.value)} /></label>
      {error && <p className="error" role="alert">{error}</p>}
      <div className="actions">
        <button type="button" className="btn danger" disabled={busy} onClick={submit}>理由を残して再実行</button>
        <button type="button" className="btn" disabled={busy} onClick={onCancel}>やめる</button>
      </div>
    </>}
  </section>;
}
