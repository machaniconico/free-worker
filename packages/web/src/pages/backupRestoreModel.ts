export const RESTORE_CONFIRM_PHRASE = '復元';
export const MIN_PASSPHRASE_CHARS = 8;
export type RestorePhase = 'idle' | 'running' | 'success' | 'failed' | 'restart_required';
export interface RestoreForm {
  filePath: string;
  passphrase: string;
  confirmText: string;
  acknowledged: boolean;
}
export type RestoreField = keyof RestoreForm;

export function validateRestoreForm(f: RestoreForm): { ok: true } | { ok: false; field: RestoreField; message: string } {
  if (!f.filePath.trim()) return { ok: false, field: 'filePath', message: 'バックアップを選択してください。' };
  if ([...f.passphrase].length < MIN_PASSPHRASE_CHARS) {
    return { ok: false, field: 'passphrase', message: 'パスフレーズを8文字以上で入力してください。' };
  }
  if (!f.acknowledged) return { ok: false, field: 'acknowledged', message: '上書きの注意事項を確認してください。' };
  if (f.confirmText.trim().normalize('NFC') !== RESTORE_CONFIRM_PHRASE) {
    return { ok: false, field: 'confirmText', message: '確認欄に「復元」と入力してください。' };
  }
  return { ok: true };
}

export function canSubmitRestore(f: RestoreForm, phase: RestorePhase, desktop: boolean): boolean {
  return desktop && (phase === 'idle' || phase === 'failed') && validateRestoreForm(f).ok;
}

export function buildRestoreRequest(f: RestoreForm) {
  return { filePath: f.filePath.trim(), passphrase: f.passphrase, confirmOverwrite: true as const };
}

export const RESTORE_ERROR_MESSAGES: Readonly<Record<string, string>> = {
  invalid_payload: '絶対パスとパスフレーズを確認してください。',
  restore_confirmation_required: '上書きの確認が必要です。',
  backup_not_found: 'バックアップが見つかりません。ファイルを選び直してください。',
  invalid_backup: 'バックアップファイルまたはパスフレーズを確認してください。',
  backup_schema_too_new: 'このバックアップの復元には新しいバージョンのアプリが必要です。',
  restore_busy: 'データベースを使用中です。他のアプリを閉じてから再試行してください。',
  restore_leftover_journal: '復元先にSQLiteの補助ファイルが残っています。別のデータフォルダーを使用してください。',
  pre_restore_failed: '自動退避できませんでした。空き容量と証憑の整合性を確認してください。',
  attachment_conflict: '同じ保存先に内容の異なる証憑があります。別のデータフォルダーを使用してください。',
  restore_failed: '復元に失敗しました。空き容量を確認し、復元テストを実行してください。',
  restore_rollback_failed: '元の状態に戻せませんでした。退避ファイルを保管し、アプリを再起動してください。',
  restore_reconnect_failed: 'データベースに再接続できません。アプリを再起動して復元結果を確認してください。',
  restore_unavailable: '復元はデスクトップ版で利用できます。',
  unknown: '復元結果を確認できませんでした。',
};

export interface RestoreErrorView {
  code: string;
  message: string;
  restartRequired: boolean;
  originalPreserved: boolean | null;
  preRestorePath: string | null;
}

export function describeRestoreError(err: unknown): RestoreErrorView {
  const data = (err as { data?: { error?: unknown; restartRequired?: unknown; originalPreserved?: unknown;
    preRestore?: { filePath?: unknown } } } | null)?.data;
  const code = typeof data?.error === 'string' && Object.hasOwn(RESTORE_ERROR_MESSAGES, data.error)
    ? data.error : 'unknown';
  return {
    code,
    message: RESTORE_ERROR_MESSAGES[code]!,
    restartRequired: data?.restartRequired === true || code === 'restore_rollback_failed' || code === 'restore_reconnect_failed',
    originalPreserved: typeof data?.originalPreserved === 'boolean' ? data.originalPreserved : null,
    preRestorePath: typeof data?.preRestore?.filePath === 'string' ? data.preRestore.filePath : null,
  };
}

export function nextPhaseAfterError(v: RestoreErrorView): 'failed' | 'restart_required' {
  return v.restartRequired ? 'restart_required' : 'failed';
}

export function clearSecrets(f: RestoreForm): RestoreForm {
  return { filePath: f.filePath, passphrase: '', confirmText: '', acknowledged: false };
}

export function backupKindLabel(kind: unknown): string {
  switch (kind) {
    case 'manual': return '手動';
    case 'auto': return '自動';
    case 'pre_restore': return '復元前の自動退避';
    default: return '—';
  }
}
