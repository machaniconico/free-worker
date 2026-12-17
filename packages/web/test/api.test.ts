import { afterEach, describe, expect, it, vi } from 'vitest';
import { api, onMutation } from '../src/api.js';
import { urgentCount, watchAgenda, type AgendaState } from '../src/lib/agenda.js';

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe.each(['HTTP', 'IPC'])('%s agenda updates', mode => {
  function setup() {
    let count = 2;
    let status = 200;
    const handler = vi.fn((method: string, path: string) => {
      if (!status) throw new Error('offline');
      if (path.startsWith('/api/agenda')) return {
        today: '2026-06-10', alerts: Array.from({ length: count }, (_, id) => ({
          kind: 'obligation', severity: id ? 'overdue' : 'due_soon', ref: { id: id + 1 }, title: '合成',
        })),
      };
      if (status < 300 && method !== 'GET') count = method === 'DELETE' ? 0 : 1;
      return null;
    });
    if (mode === 'HTTP') {
      vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
        const body = handler(init.method!, path);
        return new Response(body && JSON.stringify(body), { status: init.method === 'GET' ? 200 : status });
      });
    } else {
      vi.stubGlobal('window', { __TAURI_INTERNALS__: {
        invoke: async (_: string, args: { method: string; path: string }) =>
          ({ status: args.method === 'GET' ? 200 : status, body: handler(args.method, args.path) }),
      } });
    }
    return (value: number) => { status = value; };
  }

  it('publishes the shared list and badge after completion, 204 deletion and reopening', async () => {
    vi.useFakeTimers();
    const status = setup();
    const snapshots: AgendaState[] = [];
    const stop = watchAgenda(state => snapshots.push(state));
    try {
      await vi.advanceTimersByTimeAsync(50);
      await api.post('/api/obligations/1/status', { status: 'done' });
      await vi.advanceTimersByTimeAsync(50);
      status(204);
      await api.del('/api/obligations/2');
      await vi.advanceTimersByTimeAsync(50);
      status(200);
      await api.patch('/api/obligations/1/status', { status: 'pending' });
      await vi.advanceTimersByTimeAsync(50);
      expect(snapshots.map(s => urgentCount(s.agenda))).toEqual([2, 1, 0, 1]);
      expect(snapshots.map(s => s.agenda?.alerts.length)).toEqual([2, 1, 0, 1]);
    } finally { stop(); }
  });

  it('does not publish reads, previews, output or failed changes', async () => {
    const status = setup();
    const notify = vi.fn();
    const stop = onMutation(notify);
    try {
      await api.get('/api/obligations');
      await api.post('/api/legal/generate', { save: false });
      await api.post('/api/print/invoice/1');
      await api.post('/api/export');
      for (const code of [400, 409, 0]) {
        status(code);
        await expect(api.put('/api/obligations/1', {})).rejects.toThrow();
      }
      expect(notify).not.toHaveBeenCalled();
      status(200);
      await api.post('/api/legal/generate', { save: true });
      expect(notify).toHaveBeenCalledTimes(1);
    } finally { stop(); }
  });
});

it('publishes a completed file import only', async () => {
  const invoke = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce({ packId: 'test' });
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
  const notify = vi.fn();
  const stop = onMutation(notify);
  try {
    await api.importRulePackFile();
    expect(notify).not.toHaveBeenCalled();
    await api.importRulePackFile();
    expect(notify).toHaveBeenCalledTimes(1);
  } finally { stop(); }
});
