import { useEffect, useState } from 'react';
import { api } from '../../api.js';
import { ClosingOverridePrompt } from '../../components/ClosingOverridePrompt.js';
import { useQuestion } from '../../components/ConfirmDialog.js';
import { apiMessage, periodBlock, withOverride, type PeriodBlock } from '../../lib/wave11.js';

export function useBankData<T>(path: string, revision = 0) {
  const [data, setData] = useState<T>();
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let active = true;
    setData(undefined);
    setError('');
    void api.get<T>(path).then(result => { if (active) setData(result); })
      .catch(e => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [path, revision, retry]);
  const reload = () => setRetry(n => n + 1);
  const feedback = error ? <p role="alert" className="error">{error} <button type="button" className="btn sm" onClick={reload}>再試行</button></p>
    : !data && <p role="status">読み込み中…</p>;
  return { data, feedback, reload };
}

export const statuses = { staged: '承認待ち', confirmed: '確定済み', discarded: '破棄済み', voided: '取消済み' };
export interface ReviewItem {
  id: number; status: keyof typeof statuses; digest: string; balanced: boolean; voidReason?: string;
}

export function reviewRequest(base: string, item: ReviewItem, action: 'confirm' | 'discard' | 'void', reason = '') {
  const { id, digest } = item;
  if (action === 'confirm') {
    return base === '/api/platform-payouts'
      ? { path: base + '/' + id + '/confirm', body: { confirm: true, stageDigest: digest } }
      : { path: base + '/confirm', body: { confirm: true, items: [{ id, digest }] } };
  }
  return { path: base + '/' + id + '/' + action, body: action === 'void' ? { confirm: true, reason: reason.trim() } : {} };
}

export function ReviewActions({ base, item, label, blocked, onEdit, onChanged }: {
  base: string; item: ReviewItem; label: string; blocked?: boolean; onEdit: () => void; onChanged: () => void;
}) {
  const ask = useQuestion();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [reason, setReason] = useState('');
  const [block, setBlock] = useState<{ info: PeriodBlock; retry: (reason: string) => void }>();
  const payout = base === '/api/platform-payouts';
  async function run(action: 'confirm' | 'discard' | 'void', override?: string) {
    const verb = { confirm: '確定', discard: '破棄', void: '取消' }[action];
    const effect = action === 'discard' ? (payout ? '承認待ちから外します。' : '承認待ちから外します。登録済みの経費は残ります。')
      : payout ? '関連する入金・返金・手数料の記録も' + (action === 'void' ? '取り消します。' : '反映します。')
      : '外注支払や納付の状態も更新します。経費自体は削除されません。';
    if (!override && !await ask(label + 'を' + verb + 'しますか？ ' + effect, verb + 'する')) return;
    const { path, body } = reviewRequest(base, item, action, reason);
    setBusy(true); setBlock(undefined); setError('');
    try {
      await api.post(path, override ? withOverride(body, override) : body);
      onChanged();
    } catch (e) {
      const info = periodBlock(e);
      if (info) setBlock({ info, retry: value => void run(action, value) });
      else setError(apiMessage(e));
    } finally { setBusy(false); }
  }
  return <>
    {error && <p className="error" role="alert">{error}</p>}
    {block ? <ClosingOverridePrompt block={block.info} busy={busy} year={new Date().getFullYear()}
      onRetry={block.retry} onCancel={() => setBlock(undefined)} /> :
      <div className="actions">
        {item.status === 'staged' && <>
          <button className="btn primary" disabled={busy || blocked || !item.balanced} onClick={() => void run('confirm')}>承認して確定</button>
          <button className="btn" disabled={busy} onClick={onEdit}>再編集</button>
          <button className="btn danger" disabled={busy} onClick={() => void run('discard')}>破棄</button>
        </>}
        {item.status === 'confirmed' && <>
          <label className="field field-stack">取消理由（必須）<input maxLength={200} disabled={busy} value={reason} onChange={e => setReason(e.target.value)} /></label>
          <button className="btn danger" disabled={busy || !reason.trim()} onClick={() => void run('void')}>確定を取り消す</button>
        </>}
        {item.voidReason && <p>取消理由　{item.voidReason}</p>}
      </div>}
  </>;
}
