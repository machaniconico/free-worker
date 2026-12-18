import { useLayoutEffect, useRef, useState, type FormEvent } from 'react';
import { api } from '../../api.js';
import { ConfirmDialog } from '../../components/ConfirmDialog.js';
import {
  accountToForm, apiMessage, buildAccountBody, fileToBase64,
  type AccountForm, type BankAccount, type BankImportResponse,
} from '../../lib/wave11.js';
import { formatYen } from '../../lib/format.js';

const ACCOUNT_TYPES = { ordinary: '普通', checking: '当座', savings: '貯蓄', other: 'その他' } as const;

export function AccountEditor({ account, busy, error, onSubmit, onCancel }: {
  account: BankAccount | null; busy: boolean; error: string;
  onSubmit: (form: AccountForm) => void; onCancel: () => void;
}) {
  const [mode, setMode] = useState<AccountForm['amountMode']>(accountToForm(account).amountMode);
  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const fd = new FormData(event.currentTarget);
    const get = (k: string) => String(fd.get(k) ?? '');
    onSubmit({
      name: get('name'), bankName: get('bankName'), branchName: get('branchName'), accountType: get('accountType'),
      accountLast4: get('accountLast4'), headerRow: get('headerRow'), encoding: get('encoding'), amountMode: mode,
      bookedOn: get('bookedOn'), description: get('description'), deposit: get('deposit'),
      withdrawal: get('withdrawal'), signedAmount: get('signedAmount'), balance: get('balance'),
    });
  };
  const d = accountToForm(account);
  return <form className="card" onSubmit={submit} aria-label={account ? '口座の編集' : '口座の追加'}>
    <h3>{account ? `${account.name}を編集` : '口座を追加'}</h3>
    {error && <p className="error" role="alert">{error}</p>}
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      <label className="field field-stack"><span>口座名(表示用)</span><input name="name" required defaultValue={d.name} /></label>
      <label className="field field-stack"><span>金融機関</span><input name="bankName" defaultValue={d.bankName} /></label>
      <label className="field field-stack"><span>支店</span><input name="branchName" defaultValue={d.branchName} /></label>
      <label className="field field-stack"><span>種別</span><select name="accountType" defaultValue={d.accountType}>
        {Object.entries(ACCOUNT_TYPES).map(([v, l]) => <option key={v} value={v}>{l}</option>)}</select></label>
      <label className="field field-stack"><span>口座番号の下4桁</span>
        <input name="accountLast4" inputMode="numeric" maxLength={4} defaultValue={d.accountLast4} /></label>
    </fieldset>
    <h4>CSVの列の対応</h4>
    <p className="hint hint-flush">銀行のCSVにある見出し名をそのまま入力します。入出金の列が分かれていない銀行は「符号付き金額」を選びます。</p>
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      <label className="field field-stack"><span>見出し行(1〜100行目)</span>
        <input name="headerRow" type="number" min={1} max={100} defaultValue={d.headerRow} /></label>
      <label className="field field-stack"><span>文字コード</span><select name="encoding" defaultValue={d.encoding}>
        <option value="auto">自動判定</option><option value="utf-8">UTF-8</option><option value="cp932">Shift_JIS(CP932)</option></select></label>
      <label className="field field-stack"><span>日付の列</span><input name="bookedOn" defaultValue={d.bookedOn} /></label>
      <label className="field field-stack"><span>摘要の列</span><input name="description" defaultValue={d.description} /></label>
      <label className="field field-stack"><span>残高の列(任意)</span><input name="balance" defaultValue={d.balance} /></label>
    </fieldset>
    <div className="chip-group" role="radiogroup" aria-label="金額の列の方式">
      <button type="button" role="radio" aria-checked={mode === 'split'} className={mode === 'split' ? 'chip active' : 'chip'}
        onClick={() => setMode('split')}>入金・出金の列が別</button>
      <button type="button" role="radio" aria-checked={mode === 'signed'} className={mode === 'signed' ? 'chip active' : 'chip'}
        onClick={() => setMode('signed')}>符号付き金額(出金は先頭が -)</button>
    </div>
    <fieldset className="form-grid bank-fieldset" disabled={busy}>
      {mode === 'split' ? <>
        <label className="field field-stack"><span>入金の列</span><input name="deposit" defaultValue={d.deposit} /></label>
        <label className="field field-stack"><span>出金の列</span><input name="withdrawal" defaultValue={d.withdrawal} /></label>
      </> : <label className="field field-stack"><span>符号付き金額の列</span>
        <input name="signedAmount" defaultValue={d.signedAmount} /></label>}
    </fieldset>
    <div className="actions">
      <button className="btn primary" disabled={busy}>保存</button>
      <button type="button" className="btn" disabled={busy} onClick={onCancel}>キャンセル</button>
    </div>
  </form>;
}

export function ImportCard({ accounts, onDone }: { accounts: BankAccount[]; onDone: () => void }) {
  const active = accounts.filter((a) => !a.archived);
  const [accountId, setAccountId] = useState('');
  const fileInput = useRef<HTMLInputElement>(null);
  const [file, setFile] = useState<File | null>(null);
  const [allowDup, setAllowDup] = useState(false);
  const [preview, setPreview] = useState<(BankImportResponse & { contentBase64: string }) | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [done, setDone] = useState('');
  const account = active.find((a) => String(a.id) === accountId) ?? active[0];
  const target = account ? String(account.id) : '';
  const profile = JSON.stringify(account?.csvProfile);
  const generation = useRef(0);
  const currentTarget = useRef(target);

  useLayoutEffect(() => {
    currentTarget.current = target;
    setPreview(null); setError(''); setBusy(false);
    return () => { generation.current++; };
  }, [target, profile, file, allowDup]);

  const run = async (dryRun: boolean) => {
    if (!file || !account || busy || (!dryRun && !preview)) return;
    const request = ++generation.current;
    const current = () => request === generation.current && target === currentTarget.current;
    setBusy(true); setError(''); setDone('');
    if (dryRun) setPreview(null);
    try {
      const contentBase64 = !dryRun && preview ? preview.contentBase64 : await fileToBase64(file);
      if (!current()) return;
      const res = await api.post<BankImportResponse>(`/api/bank/accounts/${target}/import`,
        { fileName: file.name, contentBase64, encoding: account.csvProfile.encoding, dryRun, allowDuplicateFile: allowDup });
      if (!current()) return;
      if (dryRun) setPreview({ ...res, contentBase64 });
      else {
        if (fileInput.current) fileInput.current.value = '';
        setFile(null);
        setDone(`${res.inserted}件を取り込みました(重複 ${res.duplicates}件は除外)。消込はまだ行われていません。`);
        onDone();
      }
    } catch (err) { if (current()) setError(apiMessage(err)); }
    finally { if (current()) setBusy(false); }
  };

  return <section className="card" aria-label="銀行明細CSVの取込">
    <h3>銀行明細CSVを取り込む</h3>
    <p className="muted">取込は明細を保存するだけです。入金の記録や消込は、承認するまで行いません。</p>
    {active.length === 0 ? <p>先に口座を追加してください。</p> : <>
      <div className="form-grid">
        <label className="field field-stack"><span>取込先の口座</span>
          <select disabled={busy && !!preview} value={target} onChange={(e) => { setAccountId(e.target.value); setDone(''); }}>
            {active.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}</select></label>
        <label className="field field-stack"><span>CSVファイル</span>
          <input ref={fileInput} type="file" accept=".csv,text/csv" disabled={busy && !!preview} onChange={(e) => {
            setFile(e.target.files?.[0] ?? null); setDone('');
          }} /></label>
      </div>
      <label className="check-row"><input type="checkbox" disabled={busy && !!preview} checked={allowDup} onChange={(e) => setAllowDup(e.target.checked)} />
        同一ファイルも取り込む(行単位の重複は除外されます)</label>
      <div className="actions">
        <button type="button" className="btn" disabled={!file || busy} onClick={() => void run(true)}>内容を確認(取り込まない)</button>
        <button type="button" className="btn primary" disabled={!file || busy || !preview} onClick={() => void run(false)}>この内容で取り込む</button>
      </div>
    </>}
    {error && <p className="error" role="alert">{error}</p>}
    {busy && <p role="status">{preview ? '取込中…' : '確認中…'}</p>}
    {done && <p className="saved" role="status">{done}</p>}
    {preview && <div className="table-wrap">
      <p>{preview.rows?.length ?? 0}行を読み取りました。うち重複 {preview.duplicates}件は取り込まれません。</p>
      <table className="data-table"><caption className="sr-only">取込プレビュー</caption>
        <thead><tr><th>行</th><th>日付</th><th>区分</th><th>摘要</th><th className="num">金額</th><th>重複</th></tr></thead>
        <tbody>{(preview.rows ?? []).slice(0, 30).map((r) => <tr key={r.rowNo}>
          <td>{r.rowNo}</td><td>{r.bookedOn}</td><td>{r.direction === 'in' ? '入金' : '出金'}</td><td>{r.description}</td>
          <td className="num">{formatYen(r.amount)}</td>
          <td>{r.duplicate ? <span className="badge badge-muted">取込済み</span> : ''}</td></tr>)}</tbody>
      </table>
      {(preview.rows?.length ?? 0) > 30 && <p className="muted">先頭30行を表示しています。</p>}
    </div>}
  </section>;
}

export function BankAccountsPanel({ accounts, reload }: { accounts: BankAccount[]; reload: () => void }) {
  const [edit, setEdit] = useState<BankAccount | 'new' | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<BankAccount | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  const save = async (form: AccountForm) => {
    const built = buildAccountBody(form, edit && edit !== 'new' ? edit.archived : undefined);
    if (!built.ok) { setError(built.message); return; }
    setBusy(true); setError('');
    try {
      if (edit && edit !== 'new') await api.put(`/api/bank/accounts/${edit.id}`, built.body);
      else await api.post('/api/bank/accounts', built.body);
      setEdit(null); reload();
    } catch (err) { setError(apiMessage(err)); }
    finally { setBusy(false); }
  };
  const toggleArchive = async (a: BankAccount) => {
    setBusy(true); setError('');
    const form = accountToForm(a);
    const built = buildAccountBody(form, !a.archived);
    try {
      if (!built.ok) throw new Error(built.message);
      await api.put(`/api/bank/accounts/${a.id}`, built.body); reload();
    } catch (err) { setError(apiMessage(err)); }
    finally { setBusy(false); }
  };
  const remove = async (a: BankAccount) => {
    setBusy(true); setError('');
    try {
      await api.del(`/api/bank/accounts/${a.id}`);
      setEdit((current) => current && current !== 'new' && current.id === a.id ? null : current);
      reload();
    }
    catch (err) { setError(apiMessage(err)); }
    finally { setDeleteTarget(null); setBusy(false); }
  };

  return <div role="tabpanel" id="bank-panel-accounts" aria-labelledby="bank-tab-accounts">
    <section className="card" aria-label="口座一覧">
      <div className="card-header"><h2>口座</h2>
        <button type="button" className="btn primary" disabled={busy} onClick={() => { setError(''); setEdit('new'); }}>口座を追加</button></div>
      {error && !edit && <p className="error" role="alert">{error}</p>}
      {accounts.length === 0 ? <p>口座が未登録です。</p> : <div className="table-wrap">
        <table className="data-table"><caption className="sr-only">銀行口座</caption>
          <thead><tr><th>口座名</th><th>金融機関</th><th>下4桁</th><th>状態</th><th>操作</th></tr></thead>
          <tbody>{accounts.map((a) => <tr key={a.id}>
            <td>{a.name}</td><td>{[a.bankName, a.branchName].filter(Boolean).join(' ') || '—'}</td>
            <td>{a.accountLast4 ?? '—'}</td>
            <td>{a.archived ? <span className="badge badge-muted">アーカイブ</span> : <span className="badge badge-ok">使用中</span>}</td>
            <td><div className="actions">
              <button type="button" className="btn sm" disabled={busy} onClick={() => { setError(''); setEdit(a); }}>編集</button>
              <button type="button" className="btn sm" disabled={busy} onClick={() => void toggleArchive(a)}>{a.archived ? '戻す' : 'アーカイブ'}</button>
              <button type="button" className="btn sm danger" disabled={busy} onClick={() => setDeleteTarget(a)}>削除</button>
            </div></td></tr>)}</tbody>
        </table></div>}
    </section>
    {edit && <AccountEditor key={edit === 'new' ? 'new' : edit.id} account={edit === 'new' ? null : edit}
      busy={busy} error={error} onSubmit={(f) => void save(f)} onCancel={() => { setEdit(null); setError(''); }} />}
    <ImportCard accounts={accounts} onDone={reload} />
    {deleteTarget && <ConfirmDialog open title={`口座「${deleteTarget.name}」を削除しますか？`}
      message="この口座に紐づく分類ルールも削除されます。" confirmLabel="削除する" danger busy={busy}
      onConfirm={() => void remove(deleteTarget)} onCancel={() => setDeleteTarget(null)} />}
  </div>;
}
