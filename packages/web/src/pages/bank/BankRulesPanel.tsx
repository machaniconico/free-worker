import { useEffect, useState } from 'react';
import { api } from '../../api.js';
import { ConfirmDialog } from '../../components/ConfirmDialog.js';
import {
  apiMessage, buildRuleBody, EXCLUDE_REASON_LABELS, ruleToForm,
  type BankAccount, type ClassificationRule, type Customer, type RuleForm,
} from '../../lib/wave11.js';

const MATCH_LABELS = { contains: '含む', prefix: '前方一致', exact: '完全一致' } as const;
const DIRECTION_LABELS = { in: '入金', out: '出金', any: '入出金とも' } as const;

export function RuleEditor({ initial, accounts, customers, busy, error, onSubmit, onCancel }: {
  initial: RuleForm; accounts: BankAccount[]; customers: Customer[]; busy: boolean; error: string;
  onSubmit: (form: RuleForm) => void; onCancel: () => void;
}) {
  const [form, setForm] = useState<RuleForm>(initial);
  const set = <K extends keyof RuleForm>(key: K, value: RuleForm[K]) => setForm((f) => ({ ...f, [key]: value }));
  return <form className="card" aria-label="分類ルールの編集" onSubmit={(e) => { e.preventDefault(); onSubmit(form); }}>
    <h3>分類ルール</h3>
    <p className="muted">ルールは「提案」を出すだけです。明細・消込・入金を自動で書き換えることはありません。</p>
    {error && <p className="error" role="alert">{error}</p>}
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      <label className="field field-stack"><span>ルール名</span><input value={form.name} onChange={(e) => set('name', e.target.value)} required /></label>
      <label className="field field-stack"><span>摘要に含まれる文字列(2文字以上)</span>
        <input value={form.pattern} onChange={(e) => set('pattern', e.target.value)} required /></label>
      <label className="field field-stack"><span>照合方法</span>
        <select value={form.matchType} onChange={(e) => set('matchType', e.target.value)}>
          {Object.entries(MATCH_LABELS).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
      <label className="field field-stack"><span>対象</span>
        <select value={form.direction} onChange={(e) => set('direction', e.target.value)}>
          {Object.entries(DIRECTION_LABELS).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
      <label className="field field-stack"><span>口座</span>
        <select value={form.bankAccountId} onChange={(e) => set('bankAccountId', e.target.value)}>
          <option value="">すべての口座</option>{accounts.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
      <label className="field field-stack"><span>優先度(小さいほど先)</span>
        <input type="number" min={0} max={9999} value={form.priority} onChange={(e) => set('priority', e.target.value)} /></label>
      <label className="field field-stack"><span>金額の下限(円・任意)</span>
        <input type="number" min={0} value={form.amountMin} onChange={(e) => set('amountMin', e.target.value)} /></label>
      <label className="field field-stack"><span>金額の上限(円・任意)</span>
        <input type="number" min={0} value={form.amountMax} onChange={(e) => set('amountMax', e.target.value)} /></label>
      <label className="field field-stack"><span>提案する内容</span>
        <select value={form.action} onChange={(e) => set('action', e.target.value as RuleForm['action'])}>
          <option value="customer">この顧客からの入金</option><option value="exclude">消込の対象から外す</option></select></label>
      {form.action === 'customer' ? <label className="field field-stack"><span>顧客</span>
        <select value={form.customerId} onChange={(e) => set('customerId', e.target.value)}>
          <option value="">選択してください</option>
          {customers.map((c) => <option key={c.id} value={c.id}>{c.displayName}</option>)}</select></label>
        : <label className="field field-stack"><span>除外の理由</span>
          <select value={form.excludeReason} onChange={(e) => set('excludeReason', e.target.value)}>
            <option value="">選択してください</option>
            {Object.entries(EXCLUDE_REASON_LABELS).filter(([v]) => v !== 'other').map(([v, l]) => <option key={v} value={v}>{l}</option>)}
            <option value="other">その他</option></select></label>}
    </fieldset>
    <label className="check-row"><input type="checkbox" checked={form.enabled} onChange={(e) => set('enabled', e.target.checked)} />有効にする</label>
    <div className="actions">
      <button className="btn primary" disabled={busy}>保存</button>
      <button type="button" className="btn" disabled={busy} onClick={onCancel}>キャンセル</button>
    </div>
  </form>;
}

export function BankRulesPanel({ accounts, customers, prefill, onPrefillUsed }: {
  accounts: BankAccount[]; customers: Customer[]; prefill: string | null; onPrefillUsed: () => void;
}) {
  const [rules, setRules] = useState<ClassificationRule[] | null>(null);
  const [edit, setEdit] = useState<ClassificationRule | 'new' | null>(prefill ? 'new' : null);
  const [deleteTarget, setDeleteTarget] = useState<ClassificationRule | null>(null);
  const [initialPattern, setInitialPattern] = useState(prefill ?? '');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);

  useEffect(() => { if (prefill) { setInitialPattern(prefill); setEdit('new'); onPrefillUsed(); } }, [prefill, onPrefillUsed]);
  useEffect(() => {
    let active = true;
    void api.get<ClassificationRule[]>('/api/bank/rules')
      .then((r) => { if (active) setRules(r); })
      .catch((e: unknown) => { if (active) setError(apiMessage(e)); });
    return () => { active = false; };
  }, [revision]);

  const save = async (form: RuleForm) => {
    const built = buildRuleBody(form);
    if (!built.ok) { setError(built.message); return; }
    setBusy(true); setError('');
    try {
      if (edit && edit !== 'new') await api.put(`/api/bank/rules/${edit.id}`, built.body);
      else await api.post('/api/bank/rules', built.body);
      setEdit(null); setRevision((n) => n + 1);
    } catch (e) { setError(apiMessage(e)); }
    finally { setBusy(false); }
  };
  const remove = async (r: ClassificationRule) => {
    setBusy(true); setError('');
    try {
      await api.del(`/api/bank/rules/${r.id}`);
      setEdit((current) => current && current !== 'new' && current.id === r.id ? null : current);
      setRevision((n) => n + 1);
    }
    catch (e) { setError(apiMessage(e)); }
    finally { setDeleteTarget(null); setBusy(false); }
  };
  const customerName = (id: number | null) => customers.find((c) => c.id === id)?.displayName ?? `#${id}`;

  return <div role="tabpanel" id="bank-panel-rules" aria-labelledby="bank-tab-rules">
    <section className="card" aria-label="分類ルール一覧">
      <div className="card-header"><h2>分類ルール</h2>
        <button type="button" className="btn primary" disabled={busy} onClick={() => { setInitialPattern(''); setError(''); setEdit('new'); }}>ルールを追加</button></div>
      {error && !edit && <p className="error" role="alert">{error}</p>}
      {rules && rules.length === 0 && <p>ルールはまだありません。明細の「ルールにする」からも作れます。</p>}
      {rules && rules.length > 0 && <div className="table-wrap">
        <table className="data-table"><caption className="sr-only">分類ルール</caption>
          <thead><tr><th className="num">優先</th><th>名前</th><th>条件</th><th>提案</th><th>状態</th><th>操作</th></tr></thead>
          <tbody>{rules.map((r) => <tr key={r.id}>
            <td className="num">{r.priority}</td><td>{r.name}</td>
            <td>{DIRECTION_LABELS[r.direction]}・摘要が「{r.pattern}」{MATCH_LABELS[r.matchType]}</td>
            <td>{r.action === 'customer' ? `顧客: ${customerName(r.customerId)}` : `除外: ${r.excludeReason ? EXCLUDE_REASON_LABELS[r.excludeReason] : ''}`}</td>
            <td>{r.enabled ? <span className="badge badge-ok">有効</span> : <span className="badge badge-muted">無効</span>}</td>
            <td><div className="actions">
              <button type="button" className="btn sm" disabled={busy} onClick={() => { setError(''); setEdit(r); }}>編集</button>
              <button type="button" className="btn sm danger" disabled={busy} onClick={() => setDeleteTarget(r)}>削除</button></div></td>
          </tr>)}</tbody></table></div>}
    </section>
    {edit && <RuleEditor key={edit === 'new' ? `new:${initialPattern}` : edit.id}
      initial={ruleToForm(edit === 'new' ? null : edit, initialPattern)} accounts={accounts} customers={customers}
      busy={busy} error={error} onSubmit={(f) => void save(f)} onCancel={() => { setEdit(null); setError(''); }} />}
    {deleteTarget && <ConfirmDialog open title={`分類ルール「${deleteTarget.name}」を削除しますか？`}
      message="削除した分類ルールは今後の提案に使われなくなります。" confirmLabel="削除する" danger busy={busy}
      onConfirm={() => void remove(deleteTarget)} onCancel={() => setDeleteTarget(null)} />}
  </div>;
}
