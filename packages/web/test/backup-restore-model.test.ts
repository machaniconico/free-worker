/**
 * Wave 9-1 (R3) 受け入れテスト: 復元フォームの純関数モデル(SPEC 1.6 / 2.7)。
 */
import { describe, expect, it } from 'vitest';
import {
  backupKindLabel,
  buildRestoreRequest,
  canSubmitRestore,
  clearSecrets,
  describeRestoreError,
  MIN_PASSPHRASE_CHARS,
  nextPhaseAfterError,
  RESTORE_CONFIRM_PHRASE,
  RESTORE_ERROR_MESSAGES,
  validateRestoreForm,
  type RestoreForm,
  type RestorePhase,
} from '../src/pages/backupRestoreModel.js';

const PASS = 'synthetic-passphrase-2026';

const SERVER_CODES = [
  'invalid_payload',
  'restore_confirmation_required',
  'backup_not_found',
  'invalid_backup',
  'backup_schema_too_new',
  'restore_busy',
  'restore_leftover_journal',
  'pre_restore_failed',
  'restore_failed',
  'attachment_conflict',
  'restore_rollback_failed',
  'restore_reconnect_failed',
];

const RESTART_CODES = ['restore_rollback_failed', 'restore_reconnect_failed'];

const valid: RestoreForm = {
  filePath: '/synthetic/backup.fwbak',
  passphrase: PASS,
  confirmText: '復元',
  acknowledged: true,
};

function fieldOf(form: RestoreForm): string {
  const result = validateRestoreForm(form);
  if (result.ok) return 'ok';
  expect(result.message.length).toBeGreaterThan(0);
  return result.field;
}

function apiError(data: Record<string, unknown>, message = 'request failed'): Error {
  return Object.assign(new Error(message), { data });
}

describe('backupRestoreModel', () => {
  it('定数', () => {
    expect(RESTORE_CONFIRM_PHRASE).toBe('復元');
    expect(MIN_PASSPHRASE_CHARS).toBe(8);
  });

  it('validate: 検証順', () => {
    const form: RestoreForm = { filePath: '   ', passphrase: 'short', confirmText: '', acknowledged: false };
    expect(fieldOf(form)).toBe('filePath');
    form.filePath = valid.filePath;
    expect(fieldOf(form)).toBe('passphrase');
    form.passphrase = PASS;
    expect(fieldOf(form)).toBe('acknowledged');
    form.acknowledged = true;
    expect(fieldOf(form)).toBe('confirmText');
    form.confirmText = '復元';
    expect(validateRestoreForm(form)).toEqual({ ok: true });
  });

  it('validate: passphrase はコードポイント数・trim しない', () => {
    expect(fieldOf({ ...valid, passphrase: '🔑'.repeat(7) })).toBe('passphrase');
    expect(fieldOf({ ...valid, passphrase: '🔑'.repeat(8) })).toBe('ok');
    expect(fieldOf({ ...valid, passphrase: ' '.repeat(8) })).toBe('ok');
  });

  it('validate: confirmText は trim + NFC の完全一致', () => {
    expect(fieldOf({ ...valid, confirmText: ' 復元 ' })).toBe('ok');
    for (const confirmText of ['復元する', 'ふくげん', '']) {
      expect(fieldOf({ ...valid, confirmText }), confirmText).toBe('confirmText');
    }
  });

  it('canSubmit: phase と desktop', () => {
    const phases: RestorePhase[] = ['idle', 'running', 'success', 'failed', 'restart_required'];
    for (const phase of phases) {
      for (const desktop of [true, false]) {
        expect(canSubmitRestore(valid, phase, desktop), `${phase} desktop=${desktop}`).toBe(
          desktop && (phase === 'idle' || phase === 'failed'),
        );
      }
    }
    expect(canSubmitRestore({ ...valid, acknowledged: false }, 'idle', true)).toBe(false);
  });

  it('buildRestoreRequest', () => {
    const request = buildRestoreRequest({ ...valid, filePath: ' /a/b.fwbak ', passphrase: '  p a s s 1  ' });
    expect(request).toStrictEqual({
      filePath: '/a/b.fwbak',
      passphrase: '  p a s s 1  ',
      confirmOverwrite: true,
    });
    expect(Object.keys(request)).toHaveLength(3);
  });

  it('describeRestoreError: 既知コード', () => {
    for (const code of SERVER_CODES) {
      const restart = RESTART_CODES.includes(code);
      const view = describeRestoreError(apiError({ error: code, restartRequired: restart }));
      expect(view.code).toBe(code);
      expect(view.message, code).toBe(RESTORE_ERROR_MESSAGES[code]);
      expect(view.restartRequired, code).toBe(restart);
      if (restart) expect(view.message, code).toContain('再起動');
    }
    expect(describeRestoreError(apiError({ error: 'invalid_backup' })).message).toContain('パスフレーズ');
  });

  it('describeRestoreError: 付帯情報', () => {
    const view = describeRestoreError(
      apiError({ error: 'restore_failed', originalPreserved: true, preRestore: { filePath: '/x/y.fwbak' } }),
    );
    expect(view.originalPreserved).toBe(true);
    expect(view.preRestorePath).toBe('/x/y.fwbak');
  });

  it('describeRestoreError: 未知・不正入力', () => {
    for (const input of ['boom', null, new Error('no data'), apiError({ error: 'weird' })]) {
      const view = describeRestoreError(input);
      expect(view.code).toBe('unknown');
      expect(view.message).toBe(RESTORE_ERROR_MESSAGES.unknown);
      expect(view.restartRequired).toBe(false);
      expect(view.preRestorePath).toBeNull();
    }
  });

  it('describeRestoreError: 秘密を出さない', () => {
    const inputs: unknown[] = [
      apiError({ error: 'invalid_backup', message: `bad passphrase ${PASS}` }, `failed with ${PASS}`),
      apiError({ error: PASS, message: PASS }, PASS),
      new Error(PASS),
      PASS,
    ];
    for (const input of inputs) {
      expect(JSON.stringify(describeRestoreError(input))).not.toContain(PASS);
    }
  });

  it('nextPhaseAfterError', () => {
    const base = describeRestoreError(apiError({ error: 'restore_failed' }));
    expect(nextPhaseAfterError({ ...base, restartRequired: true })).toBe('restart_required');
    expect(nextPhaseAfterError({ ...base, restartRequired: false })).toBe('failed');
  });

  it('clearSecrets', () => {
    const form: RestoreForm = { ...valid };
    expect(clearSecrets(form)).toEqual({
      filePath: valid.filePath,
      passphrase: '',
      confirmText: '',
      acknowledged: false,
    });
    expect(form).toEqual(valid);
  });

  it('backupKindLabel', () => {
    const cases: Array<[unknown, string]> = [
      ['manual', '手動'],
      ['auto', '自動'],
      ['pre_restore', '復元前の自動退避'],
      ['x', '—'],
      [undefined, '—'],
      [1, '—'],
    ];
    for (const [kind, label] of cases) {
      expect(backupKindLabel(kind), String(kind)).toBe(label);
    }
  });

  it('RESTORE_ERROR_MESSAGES 網羅', () => {
    for (const code of [...SERVER_CODES, 'restore_unavailable', 'unknown']) {
      expect(RESTORE_ERROR_MESSAGES[code], code).toEqual(expect.any(String));
      expect(RESTORE_ERROR_MESSAGES[code]?.length, code).toBeGreaterThan(0);
    }
  });
});
