/**
 * Wave 9-1 (R3) 受け入れテスト: api.restoreBackup の経路(SPEC 1.6 / 2.8)。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from '../src/api.js';

const PASS = 'synthetic-passphrase-2026';
const req = { filePath: '/synthetic/backup.fwbak', passphrase: PASS, confirmOverwrite: true as const };

const fetchStub = vi.fn();

beforeEach(() => {
  fetchStub.mockReset();
  vi.stubGlobal('fetch', fetchStub);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function stubDesktop(status: number, body: unknown) {
  const invoke = vi.fn().mockResolvedValue({ status, contentType: 'application/json', body });
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
  return invoke;
}

async function rejection(promise: Promise<unknown>): Promise<Error & { data?: { error?: string } }> {
  try {
    await promise;
  } catch (error) {
    return error as Error & { data?: { error?: string } };
  }
  throw new Error('reject されませんでした');
}

describe('api.restoreBackup', () => {
  it('desktop: 専用コマンドを 1 回呼ぶ', async () => {
    const invoke = stubDesktop(200, { restored: true });

    await expect(api.restoreBackup(req)).resolves.toEqual({ restored: true });

    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('restore_backup', { request: req });
    expect(invoke.mock.calls[0]?.[0]).not.toBe('api_request');
    expect(fetchStub).not.toHaveBeenCalled();
  });

  it('desktop: 非 2xx は data 付きで reject', async () => {
    stubDesktop(400, { error: 'invalid_backup' });

    const error = await rejection(api.restoreBackup(req));

    expect(error.data?.error).toBe('invalid_backup');
    expect(String(error)).not.toContain(PASS);
    expect(JSON.stringify(error)).not.toContain(PASS);
  });

  it('非 desktop: fetch せず restore_unavailable', async () => {
    vi.stubGlobal('window', undefined);

    const error = await rejection(api.restoreBackup(req));

    expect(error.data?.error).toBe('restore_unavailable');
    expect(fetchStub).not.toHaveBeenCalled();
  });
});
