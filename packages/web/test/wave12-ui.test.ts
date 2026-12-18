import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { Outlet, Route, Routes } from 'react-router-dom';
import { StaticRouter } from 'react-router-dom/server';
import { HomePage } from '../src/pages/HomePage.js';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { api, deletions, draftStore, inbox, listenInboxDrop } from '../src/api.js';
import { canSubmitNext } from '../src/components/Drawer.js';
import { undoDelay } from '../src/components/ToastProvider.js';
import { alertTargetLink, urgentCount, watchAgenda, type Agenda } from '../src/lib/agenda.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { applyCandidate, filingAction } from '../src/pages/AttachmentInboxView.js';
import { fillProduct } from '../src/pages/ProductsPage.js';

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const src = fileURLToPath(new URL('../src/', import.meta.url));
describe('Wave 12 UI constraints', () => {
  it('keeps the 12 workspaces and removes native confirmation calls', () => {
    expect(WORKSPACES).toHaveLength(12);
    const files = readdirSync(src, {recursive: true, encoding: 'utf8'}).filter(p => /\.[jt]sx?$/.test(p));
    expect(files.length).toBeGreaterThan(10);
    for (const file of files) {
      expect(readFileSync(join(src, file), 'utf8'), file).not.toMatch(/window\.confirm|\bconfirm\s*\(/);
    }
  });
  it('uses classes in the new view and SQLite for entry data', () => {
    expect(readFileSync(join(src, 'pages/AttachmentInboxView.tsx'), 'utf8')).not.toMatch(/style\s*=\s*\{\s*\{/);
    for (const file of ['components/Drawer.tsx', 'api.ts', 'pages/ExpensesPage.tsx', 'pages/SalesPage.tsx']) {
      expect(readFileSync(join(src, file), 'utf8')).not.toContain('localStorage');
    }
  });
  it('accepts Ctrl+Enter only outside composition, repeats and submission', () => {
    const event = {key: 'Enter', ctrlKey: true, metaKey: false, isComposing: false, keyCode: 13, repeat: false};
    expect(canSubmitNext(event, false)).toBe(true);
    expect(canSubmitNext(event, true)).toBe(false);
    for (const patch of [{ctrlKey: false}, {key: 'a'}, {isComposing: true}, {keyCode: 229}, {repeat: true}]) {
      expect(canSubmitNext({...event, ...patch}, false)).toBe(false);
    }
  });
});

describe('inbox', () => {
  const initial = {transactionDate: '', amountTaxIncluded: '', counterparty: '合成商店'};
  it('applies selected candidates only and preserves decimal yen on the wire', () => {
    const date = applyCandidate(initial, 'dates', '2024-02-29');
    const fields = applyCandidate(date, 'amounts', '0');
    expect(date.amountTaxIncluded).toBe('');
    expect(filingAction('createExpense', fields, '', '通信費')).toEqual({
      type: 'createExpense', metadata: {...fields, docCategory: 'receipt'},
      expense: {spentAt: '2024-02-29', vendor: '合成商店', category: '通信費', amountTaxIncluded: 0},
    });
    const max = {...fields, amountTaxIncluded: '9223372036854775807'};
    expect(filingAction('linkInvoice', max, '3', '')).toMatchObject({orderId: 3, metadata: {amountTaxIncluded: max.amountTaxIncluded}});
    expect(() => filingAction('createExpense', max, '', '通信費')).toThrow();
    expect(() => filingAction('linkReceipt', {...fields, amountTaxIncluded: '-5'}, '1', '')).toThrow();
  });
  it.each([['linkExpense', 'expenseId'], ['linkReceipt', 'issuedDocumentId'], ['linkDeduction', 'deductionId']] as const)(
    'maps %s to the Rust target', (type, field) => {
      expect(filingAction(type, {...initial, amountTaxIncluded: '１,０００'}, '7', ''))
        .toMatchObject({[field]: 7, metadata: {amountTaxIncluded: '1000'}});
    });
  it('uses the native token only and unregisters the drop listener', async () => {
    const invoke = vi.fn().mockResolvedValue(12);
    const transformCallback = vi.fn().mockReturnValue(42);
    const unregisterCallback = vi.fn();
    vi.stubGlobal('window', {__TAURI_INTERNALS__: {invoke, transformCallback, unregisterCallback}});
    const stop = listenInboxDrop(token => void inbox.drop(token), vi.fn());
    const handler = transformCallback.mock.calls[0]![0];
    handler({payload: {dropToken: 'synthetic', count: 1}});
    expect(invoke).toHaveBeenCalledWith('attachment_inbox_drop', {dropToken: 'synthetic'});
    stop?.();
    await Promise.resolve();
    expect(unregisterCallback).toHaveBeenCalledWith(42);
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('plugin:event|unlisten', {event: 'attachment-inbox-drop', eventId: 12}));
  });
});

describe('entry and recovery', () => {
  it.each([0, 800, 1000, null])('fills zero price and rate %s without replacing manual values', taxRateBps => {
    const product = {priceTaxIncluded: 0, taxRateBps};
    expect(fillProduct('', '', product)).toEqual({unitPriceTaxIncluded: '0', taxRateBps: String(taxRateBps ?? '')});
    expect(fillProduct('123', '0', product)).toEqual({unitPriceTaxIncluded: '123', taxRateBps: '0'});
    expect(fillProduct('100', '800', product, {price: false, rate: true})).toEqual({unitPriceTaxIncluded: '0', taxRateBps: '800'});
  });
  it('restores the same retry key and serializes writes before deletion', async () => {
    const payload = {form: {amount: '0'}, idempotencyKey: 'same-key'};
    vi.spyOn(api, 'get').mockResolvedValue({items: [{targetId: null, version: 5, payload}]});
    const put = vi.spyOn(api, 'put').mockResolvedValueOnce({version: 6}).mockResolvedValueOnce({version: 7});
    const del = vi.spyOn(api, 'del').mockResolvedValue(null);
    const store = draftStore('order');
    expect(await store.read()).toEqual(payload);
    await Promise.all([store.write(payload), store.write(payload), store.clear()]);
    expect(put.mock.calls.map(call => call[1])).toEqual([5, 6].map(baseVersion => ({payload, baseVersion})));
    expect(del).toHaveBeenCalledWith('/api/drafts/order/new');
    expect(del.mock.invocationCallOrder[0]).toBeGreaterThan(put.mock.invocationCallOrder[1]!);
  });
  it('keeps the original version on conflict', async () => {
    const store = draftStore('expense');
    const put = vi.spyOn(api, 'put').mockRejectedValue(Error('draft_version_conflict'));
    await expect(store.write({form: {}, idempotencyKey: 'same-key'})).rejects.toThrow('draft_version_conflict');
    expect(put.mock.calls[0]?.[1]).toMatchObject({baseVersion: null});
  });
  it('uses the server deadline even after restart and cancels by pending ID', async () => {
    expect([100, 10099, 10100, 10101].map(now => undoDelay(10100, now))).toEqual([10000, 1, 0, 0]);
    const post = vi.spyOn(api, 'post').mockResolvedValue({id: 42});
    const row = await deletions.register('expense', 3);
    await deletions.cancel(row.id);
    await deletions.commit();
    expect(post.mock.calls).toEqual([
      ['/api/pending-deletions', {entityType: 'expense', entityId: 3}],
      ['/api/pending-deletions/42/cancel'], ['/api/pending-deletions/commit-due'],
    ]);
  });
});

it('links recurring alerts and refreshes Agenda after a run', async () => {
  vi.useFakeTimers();
  const alert = {kind: 'recurring_billing', title: '合成', severity: 'due_soon', ref: {recurringBillingId: 12}} as const;
  expect(alertTargetLink(alert)).toBe('/recurring?recurringBillingId=12');
  let alerts = [alert];
  vi.stubGlobal('window', {__TAURI_INTERNALS__: {invoke: async (_: string, {path}: {path: string}) => {
    if (path === '/api/recurring-billings/run') alerts = [];
    return {status: 200, body: {alerts, today: '2026-12-18'}};
  }}});
  const states: (Agenda | null)[] = [];
  const stop = watchAgenda(s => states.push(s.agenda));
  try {
    await vi.advanceTimersByTimeAsync(50);
    await api.post('/api/recurring-billings/run', {asOf: '2026-12-18'});
    await vi.advanceTimersByTimeAsync(50);
    expect(states.map(urgentCount)).toEqual([1, 0]);
  } finally { stop(); }
});

it('renders one batch action for multiple due contracts and hides it after completion', () => {
  function render(ids: number[]) {
    const alerts = ids.map(id => ({kind: 'recurring_billing', title: '定期請求の生成待ち 合成' + id,
      severity: 'due_soon', ref: {recurringBillingId: id}}));
    const context = {agenda: {today: '2026-12-18', alerts}, agendaError: null};
    return renderToStaticMarkup(createElement(StaticRouter, {location: '/'},
      createElement(Routes, null, createElement(Route, {element: createElement(Outlet, {context})},
        createElement(Route, {index: true, element: createElement(HomePage)})))));
  }
  const html = render([1, 2]);
  expect(html.match(/本日までの定期請求を一括生成/g)).toHaveLength(1);
  expect(html).toContain('生成待ち 2 契約');
  expect(html).toContain('/recurring?recurringBillingId=2');
  expect(render([])).not.toContain('定期請求を一括生成');
});
