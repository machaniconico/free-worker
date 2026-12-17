import { missingTarget, useAgendaRow, useAgendaFocus } from '../lib/agenda.js';
import { Link, useLocation } from 'react-router-dom';
import React, { useEffect, useRef, useState } from 'react';
import { api, invokeTauri, isTauriDesktop, type RestoreOutcome } from '../api.js';
import {
  backupKindLabel, buildRestoreRequest, canSubmitRestore, clearSecrets, describeRestoreError,
  nextPhaseAfterError, RESTORE_CONFIRM_PHRASE, validateRestoreForm,
  type RestoreForm, type RestoreErrorView, type RestorePhase,
} from './backupRestoreModel.js';

interface BackupEntry {
  id?: number;
  createdAt?: string;
  filePath?: string;
  note?: string;
  formatVersion?: number;
  attachmentCount?: number | null;
  [k: string]: unknown;
}

interface RestoreTestResult {
  success: boolean;
  restoredRowCounts?: Record<string, number>;
  [k: string]: unknown;
}

export function BackupPage() {
  const [backups, setBackups] = useState<BackupEntry[]>([]);
  const [passphrase, setPassphrase] = useState('');
  const [note, setNote] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [msg, setMsg] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  // Restore test state
  const [restoreFilePath, setRestoreFilePath] = useState('');
  const [restorePass, setRestorePass] = useState('');
  const [restoreResult, setRestoreResult] = useState<RestoreTestResult | null>(null);
  const [restoreError, setRestoreError] = useState<string | null>(null);

  const desktop = isTauriDesktop();
  const [pending, setPending] = useState(false);
  const [phase, setPhase] = useState<RestorePhase>('idle');
  const [form, setForm] = useState<RestoreForm>({ filePath: '', passphrase: '', acknowledged: false, confirmText: '' });
  const [failure, setFailure] = useState<RestoreErrorView | null>(null);
  const [outcome, setOutcome] = useState<RestoreOutcome | null>(null);
  const blocked = phase === 'running' || phase === 'restart_required';
  const dialog = useRef<HTMLDialogElement>(null);
  const validation = validateRestoreForm(form);
  const ready = !pending && !loading && canSubmitRestore(form, phase, desktop);

  useEffect(() => {
    const el = dialog.current;
    if (!el || !blocked) return;
    el.showModal();
    return () => el.close();
  }, [blocked]);

  const load = () => {
    setLoading(true);
    api.get<BackupEntry[]>('/api/backup')
      .then(setBackups)
      .catch(() => setError('履歴を読み込めませんでした。'))
      .finally(() => setLoading(false));
  };

  useEffect(load, []);
  const { missing } = useAgendaRow('backupId', backups, loading);
  useAgendaFocus(useLocation().hash === '#backup-create' ? 'backup-create' : null);

  const createBackup = async () => {
    if (!passphrase) { setError('パスフレーズを入力してください'); return; }
    setError(null);
    setMsg(null);
    setPending(true);
    try {
      await api.post('/api/backup', { passphrase, note: note || undefined });
      setMsg('バックアップを作成しました');
      setPassphrase('');
      setNote('');
      load();
    } catch {
      setError('バックアップを作成できませんでした。パスフレーズと空き容量を確認してください。');
    } finally {
      setPending(false);
    }
  };

  const runRestoreTest = async () => {
    if (!restoreFilePath || !restorePass) { setRestoreError('ファイルパスとパスフレーズを入力してください'); return; }
    setRestoreError(null);
    setRestoreResult(null);
    setPending(true);
    try {
      const res = await api.post<RestoreTestResult>('/api/backup/restore-test', {
        filePath: restoreFilePath,
        passphrase: restorePass,
      });
      setRestoreResult(res);
    } catch {
      setRestoreError('復元テストを実行できませんでした。');
    } finally {
      setRestorePass('');
      setPending(false);
    }
  };

  const restore = async () => {
    if (!ready) return;
    setPhase('running');
    setFailure(null);
    setRestoreResult(null);
    setRestoreError(null);
    setMsg(null);
    setError(null);
    try {
      const result = await api.restoreBackup(buildRestoreRequest(form));
      setOutcome(result);
      setPhase('success');
      load();
    } catch (error) {
      const view = describeRestoreError(error);
      setFailure(view);
      setPhase(nextPhaseAfterError(view));
    } finally {
      setForm(clearSecrets);
      setPassphrase('');
      setRestorePass('');
    }
  };

  const failureNotice = failure && (
    <div role="alert" className="error" style={{ overflowWrap: 'anywhere' }}>
      <p>{failure.message}</p>
      {failure.originalPreserved && <p>現在のデータは変更されていません。</p>}
      {failure.preRestorePath && <p>退避先　{failure.preRestorePath}</p>}
    </div>
  );

  return (
    <div aria-busy={phase === 'running'}>
      {blocked && (
        <dialog ref={dialog} className="confirm-dialog" aria-labelledby="restore-progress"
          onCancel={e => e.preventDefault()} onKeyDown={e => e.stopPropagation()}>
          <h2 id="restore-progress">{phase === 'running' ? '復元中です。アプリを閉じないでください。' : '再起動が必要です'}</h2>
          {failureNotice}
        </dialog>
      )}
      <fieldset disabled={blocked || pending} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
        <h1>バックアップ管理</h1>
        {missing && <p role="status">{missingTarget}</p>}
        <p className="lead">暗号化バックアップの作成・復元テストを行います。</p>

        <section className="card" style={{ borderColor: 'var(--danger)', borderWidth: 1 }}>
          <h2 style={{ color: 'var(--danger)' }}>⚠️ 重要な注意事項</h2>
          <p style={{ color: 'var(--text)', margin: '0 0 4px' }}>
            <b>パスフレーズは保存されません。忘れると復元できません。</b>
          </p>
          <p style={{ color: 'var(--muted)', margin: 0, fontSize: 13 }}>
            パスフレーズは安全な場所(パスワードマネージャー等)に必ず保管してください。
          </p>
        </section>

        {error && <p className="error">{error}</p>}
        {msg && <p style={{ color: 'var(--accent-2)' }}>{msg}</p>}

        <section className="card">
          <h2 id="backup-create" tabIndex={-1}>バックアップ作成</h2>
          <label className="field">
            <span>パスフレーズ *</span>
            <input
              type="password"
              value={passphrase}
              onChange={(e) => setPassphrase(e.target.value)}
              placeholder="強力なパスフレーズを入力"
              autoComplete="new-password"
            />
          </label>
          <label className="field">
            <span>メモ</span>
            <input type="text" value={note} onChange={(e) => setNote(e.target.value)} placeholder="任意のメモ" />
          </label>
          <button className="btn primary" style={{ marginTop: 8 }} onClick={() => void createBackup()}>
            バックアップ作成
          </button>
        </section>

        <section className="card">
          <h2>復元テスト</h2>
          <label className="field">
            <span>ファイルパス *</span>
            <div style={{ display: 'flex', gap: 8 }}>
              <input
                type="text"
                style={{ flex: 1 }}
                value={restoreFilePath}
                onChange={(e) => setRestoreFilePath(e.target.value)}
                placeholder="/path/to/backup.sqlite.fwbak"
              />
              {isTauriDesktop() && (
                <button
                  type="button"
                  className="btn"
                  onClick={() => {
                    void invokeTauri<string | null>('pick_backup_file')
                      .then((picked) => { if (picked) setRestoreFilePath(picked); })
                      .catch(() => setRestoreError('ファイルを選択できませんでした。'));
                  }}
                >
                  選択…
                </button>
              )}
            </div>
          </label>
          <label className="field">
            <span>パスフレーズ *</span>
            <input
              type="password"
              value={restorePass}
              onChange={(e) => setRestorePass(e.target.value)}
              autoComplete="off"
            />
          </label>
          {restoreError && <p className="error">{restoreError}</p>}
          {restoreResult && (
            <div style={{
              marginTop: 8,
              padding: '10px 14px',
              borderRadius: 8,
              background: restoreResult.success ? 'rgba(43,191,138,0.12)' : 'rgba(255,107,107,0.12)',
              border: `1px solid ${restoreResult.success ? 'var(--accent-2)' : 'var(--danger)'}`,
              color: restoreResult.success ? 'var(--accent-2)' : 'var(--danger)',
            }}>
              {restoreResult.success ? '✓ 復元テスト成功' : '✗ 復元テスト失敗'}
              {restoreResult.success && restoreResult.restoredRowCounts?.attachment_files !== undefined && (
                <span> ・証憑 {restoreResult.restoredRowCounts.attachment_files}件を検証</span>
              )}
              {!restoreResult.success && <span>　ファイルとパスフレーズを確認してください。</span>}
            </div>
          )}
          <button className="btn" style={{ marginTop: 8 }} onClick={() => void runRestoreTest()}>
            復元テスト実行
          </button>
        </section>

        <section className="card" data-testid="restore-section" style={{ borderColor: 'var(--danger)' }}>
          <h2 style={{ color: 'var(--danger)' }}>バックアップから復元</h2>
          {!desktop ? (
            <p data-testid="restore-unavailable">復元はデスクトップ版で利用できます。</p>
          ) : (
            <>
              <p><strong>監査ログを含むすべてのデータがバックアップ時点に戻ります。</strong></p>
              <ul>
                <li>現在のデータは復元前に自動で暗号化し、データフォルダー/backups に退避します。</li>
                <li>退避ファイルは今回入力するパスフレーズで暗号化します。</li>
                <li>証憑ファイルは不足分だけを追加します。既存のファイルは削除しません。</li>
                <li>先に復元テストでファイルとパスフレーズを確認することをおすすめします。</li>
              </ul>
              {!outcome && <>
                <label className="field" htmlFor="restore-path">バックアップファイル</label>
                <div style={{ display: 'flex', gap: 8 }}>
                  <input id="restore-path" className="input" data-testid="restore-file-path" style={{ flex: 1, minWidth: 0 }}
                    placeholder="ファイルの絶対パス" value={form.filePath}
                    onChange={e => setForm({ ...clearSecrets(form), filePath: e.target.value })} />
                  <button type="button" className="btn" onClick={() => {
                    void invokeTauri<string | null>('pick_backup_file')
                      .then(path => { if (path) setForm(f => ({ ...clearSecrets(f), filePath: path })); })
                      .catch(() => setError('ファイルを選択できませんでした。'));
                  }}>選択…</button>
                </div>
                <label className="field">
                  <span>パスフレーズ（8文字以上）</span>
                  <input data-testid="restore-passphrase" type="password" autoComplete="off" value={form.passphrase}
                    onChange={e => setForm({ ...form, passphrase: e.target.value })} />
                </label>
                <label>
                  <input data-testid="restore-ack" type="checkbox" checked={form.acknowledged}
                    onChange={e => setForm({ ...form, acknowledged: e.target.checked })} />
                  注意事項を読み、現在のデータを上書きすることに同意します
                </label>
                <label className="field">
                  <span>確認のため「{RESTORE_CONFIRM_PHRASE}」と入力してください</span>
                  <input data-testid="restore-confirm-text" autoComplete="off" value={form.confirmText}
                    onChange={e => setForm({ ...form, confirmText: e.target.value })} />
                </label>
                {!validation.ok && form.confirmText && <p role="status">{validation.message}</p>}
                <button className="btn danger-solid" data-testid="restore-submit" disabled={!ready}
                  onClick={() => void restore()}>現在のデータを上書きして復元</button>
              </>}
              {phase === 'failed' && failureNotice}
              {outcome && (
                <div role="status" style={{ overflowWrap: 'anywhere' }}>
                  <p>復元が完了しました。主要テーブルの合計 {Object.values(outcome.rowCounts).reduce((a, b) => a + b, 0)}件
                    ／ 証憑 {outcome.attachmentCount === null ? '対象外' : outcome.attachmentCount + '件'}</p>
                  <p>退避先　{outcome.preRestore.filePath}</p>
                  <button className="btn primary" onClick={() => window.location.reload()}>アプリを再読み込み</button>
                </div>
              )}
            </>
          )}
        </section>

        <section className="card">
          <h2>バックアップ履歴</h2>
          {isTauriDesktop() && <Link to="/attachments">保存中の証憑の整合性を確認</Link>}
          {loading && <p style={{ color: 'var(--muted)' }}>読み込み中…</p>}
          {!loading && backups.length === 0 && <p style={{ color: 'var(--muted)' }}>バックアップがありません。</p>}
          {backups.length > 0 && (
            <table className="data-table">
              <thead>
                <tr>
                  <th>種別</th>
                  <th>作成日時</th>
                  <th>ファイルパス</th>
                  <th>証憑</th>
                  <th>メモ</th>
                </tr>
              </thead>
              <tbody>
                {backups.map((b, i) => (
                  <tr key={b.id ?? i} id={'backupId-' + b.id} tabIndex={-1}>
                    <td>{backupKindLabel(b.kind)}</td>
                    <td>{String(b.createdAt ?? '—')}</td>
                    <td style={{ fontFamily: 'monospace', fontSize: 12 }}>{String(b.filePath ?? '—')}</td>
                    <td>{b.formatVersion === 2 ? `${b.attachmentCount ?? 0}件` : '—'}</td>
                    <td>{String(b.note ?? '—')}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </section>
      </fieldset>
    </div>
  );
}
