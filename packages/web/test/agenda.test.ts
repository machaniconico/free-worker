import { expect, it, vi } from 'vitest';
import { api } from '../src/api.js';
import { alertTargetLink, findTarget, focusTarget, urgentCount, validId, watchAgenda, type Agenda, type AgendaState } from '../src/lib/agenda.js';

const alert = { severity: 'overdue', title: '合成', kind: 'obligation' } as const;
function target(kind: string, ref?: Record<string, unknown>, dueDate?: string) {
  return alertTargetLink({ ...alert, kind, ref, dueDate });
}

it('opens an exact row, an unassigned task, and an earlier document version', () => {
  expect(target('obligation', { id: 42 })).toBe('/checklist?obligationId=42');
  const rows = [41, 42].map(id => ({ id, title: '同名', focus: vi.fn(), scrollIntoView: vi.fn() }));
  focusTarget(findTarget(rows, '42')!);
  expect(rows[0]?.focus).not.toHaveBeenCalled();
  expect(rows[1]?.focus).toHaveBeenCalledOnce();
  expect(rows[1]?.scrollIntoView).toHaveBeenCalledOnce();
  expect(findTarget(rows, '43')).toBeUndefined();
  expect(target('task', { id: 7, projectId: null })).toBe('/content?taskId=7');
  expect(target('document_review', { id: 13 })).toBe('/documents?documentId=13');
  const versions = [14, 13].map(id => ({ id, docType: 'terms' }));
  expect(findTarget(versions, '13')?.id).toBe(13);
  for (const id of [0, -1, 1.2, '1e2', '2&x=1', '9007199254740992', null]) {
    expect(validId(id)).toBeNull();
    expect(target('task', { id })).toBe('/content?missing=1');
  }
  expect(target('task')).toBe('/content?missing=1');
  expect(target('task', { type: 'obligation', id: 42 })).toBe('/content?missing=1');
  expect(target('unknown')).toBeNull();
});

it('preserves the payment year and the exact remittance group across January', () => {
  expect(target('payroll_withholding', { fiscalYear: 2026, period: 'monthly', paymentIds: [2, 3] }, '2027-01-12'))
    .toBe('/tax?tab=payroll&year=2026&period=monthly&dueDate=2027-01-12&paymentIds=2%2C3');
  expect(target('payroll_year_end', { fiscalYear: 2026, workerId: 8 })).toContain('year=2026&workerId=8');
  expect(target('payroll_salary_report', { fiscalYear: 2026 })).toContain('year=2026&section=salary-report');
  expect(target('subcontract_withholding', { orderId: 4 })).toBe('/subcontractors?orderId=4&field=withholding');
  expect(target('cash_shortage', { balance: 10 }, '2026-06-10')).toBe('/cashflow?shortage=2026-06-10');
  expect(target('rule_pack_missing_year', { fiscalYear: 2026 })).toBe('/rule-packs?fiscalYear=2026');
  expect(target('rule_pack_stale', { fiscalYear: 2026, packId: 'a&b' })).toContain('packId=a%26b');
  expect(target('law_transition', { key: 'test' }, '2026-06-10')).toContain('tab=calendar&year=2026&key=test&dueDate=2026-06-10');
  expect(target('backup', { reason: 'empty' })).toBe('/backup#backup-create');
  expect(target('backup', { id: 2 })).toBe('/backup?backupId=2');
  const info = { ...alert, severity: 'info' } as const;
  expect(urgentCount({ today: '', alerts: [alert, { ...alert, severity: 'due_soon' }, info, info] })).toBe(2);
});

it('drops stale responses, keeps the last snapshot on failure and coalesces retries', async () => {
  vi.useFakeTimers();
  let resolve!: (value: Agenda) => void;
  const old = new Promise<Agenda>(done => { resolve = done; });
  const current = { today: '', alerts: [alert] };
  const get = vi.spyOn(api, 'get').mockReturnValueOnce(old).mockResolvedValueOnce(current)
    .mockRejectedValueOnce(new Error('offline')).mockResolvedValueOnce({ today: '', alerts: [] });
  vi.stubGlobal('fetch', async () => new Response(null, { status: 204 }));
  const states: AgendaState[] = [];
  const stop = watchAgenda(state => states.push(state));
  try {
    await api.put('/api/obligations/1');
    await vi.advanceTimersByTimeAsync(60);
    resolve({ today: '', alerts: [alert, alert] });
    await vi.advanceTimersByTimeAsync(60);
    expect(states.map(s => urgentCount(s.agenda))).toEqual([1]);
    await api.put('/api/obligations/1');
    await vi.advanceTimersByTimeAsync(60);
    expect(states.at(-1)?.agenda).toBe(current);
    expect(states.at(-1)?.agendaError).toBeTruthy();
    await Promise.all([api.del('/api/obligations/1'), api.del('/api/obligations/2')]);
    await vi.advanceTimersByTimeAsync(60);
    expect(get).toHaveBeenCalledTimes(4);
    expect(states.map(s => urgentCount(s.agenda))).toEqual([1, 1, 0]);
  } finally {
    stop();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
