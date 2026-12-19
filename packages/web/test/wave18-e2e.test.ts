import postcss from 'postcss';
import ts from 'typescript';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { act, createElement as h, type ComponentType } from 'react';
import { createRoot } from 'react-dom/client';
import { Simulate } from 'react-dom/test-utils';
import { createMemoryRouter, RouterProvider } from 'react-router-dom';
import { afterEach, expect, it, vi } from 'vitest';
import { ToastProvider } from '../src/components/ToastProvider.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { AttachmentInboxView } from '../src/pages/AttachmentInboxView.js';
import { BackupPage } from '../src/pages/BackupPage.js';
import { SalesPage } from '../src/pages/SalesPage.js';

// Vitest runs in Node without jsdom. Provide just the host operations ReactDOM
// needs. React owns the component tree, effects, refs and synthetic events.
class Host {
  nodeType = 1;
  tagName: string;
  nodeName: string;
  ownerDocument = doc;
  parentNode: Host | null = null;
  children: Host[] = [];
  attrs = new Map<string, string>();
  nodeValue = '';
  value = '';
  checked = false;
  disabled = false;
  open = false;
  constructor(tag: string) {
    this.tagName = this.nodeName = tag.toUpperCase();
  }
  get textContent(): string {
    return this.nodeValue + this.children.map((c) => c.textContent).join('');
  }
  set textContent(text: string) {
    this.children = [];
    this.nodeValue = text;
  }
  get options() {
    return this.all('option');
  }
  all(tag: string): Host[] {
    return this.children.flatMap((c) => [...(c.tagName === tag.toUpperCase() ? [c] : []), ...c.all(tag)]);
  }
  setAttribute(key: string, value: string) {
    this.attrs.set(key, String(value));
  }
  removeAttribute(key: string) {
    this.attrs.delete(key);
  }
  appendChild(child: Host) {
    this.insertBefore(child, null);
  }
  insertBefore(child: Host, before: Host | null) {
    child.parentNode?.removeChild(child);
    child.parentNode = this;
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, child);
  }
  removeChild(child: Host) {
    this.children.splice(this.children.indexOf(child), 1);
    child.parentNode = null;
  }
  showModal() {
    this.open = true;
  }
  close() {
    this.open = false;
  }
  querySelector() {
    return null;
  }
  addEventListener() {}
  focus() {}
}
const doc = {
  nodeType: 9,
  addEventListener() {},
  createElement: (tag: string): Host => new Host(tag),
  createTextNode(text: string): Host {
    return Object.assign(new Host('#text'), { nodeType: 3, nodeValue: text });
  },
};

type Request = { method: string; path: string; body: Record<string, unknown> | null };
const ok = (body: unknown) => ({ status: 200, body });
let dispose: (() => void) | undefined;
afterEach(() => {
  dispose?.();
  dispose = undefined;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function mount(Page: ComponentType, reply: (path: string, request: Request) => unknown) {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
  vi.setSystemTime(new Date('2026-05-06T03:00:00Z'));
  const invoke = vi.fn(async (cmd: string, args: Request) => {
    if (cmd !== 'api_request') return reply(cmd, args);
    const path = args.path.split('?')[0]!;
    if ((path === '/api/pending-deletions' && args.method === 'GET') || path === '/api/drafts')
      return ok({ items: [] });
    if (path === '/api/drafts/order/new') return ok({ version: 1 });
    if (['/api/sales/summary', '/api/products', '/api/customers'].includes(path)) return ok([]);
    return reply(path, args);
  });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('fetch', vi.fn().mockRejectedValue(Error('unexpected HTTP request')));
  vi.stubGlobal('document', doc);
  vi.stubGlobal('window', {
    document: doc,
    addEventListener() {},
    removeEventListener() {},
    HTMLIFrameElement: class {},
    setTimeout,
    clearTimeout,
    __TAURI_INTERNALS__: { invoke, transformCallback: () => 1, unregisterCallback: vi.fn() },
  });
  const host = new Host('div');
  const root = createRoot(host as unknown as HTMLElement);
  const router = createMemoryRouter([{ path: '/', element: h(ToastProvider, { children: h(Page) }) }]);
  dispose = () => {
    act(() => root.unmount());
    router.dispose();
    expect(fetch).not.toHaveBeenCalled();
  };
  await act(async () => root.render(h(RouterProvider, { router, future: { v7_startTransition: true } })));
  function find(tag: string, match: (el: Host) => boolean = () => true) {
    const nodes = host.all(tag).filter(match);
    expect(nodes.length, tag + ' in ' + host.textContent).toBe(1);
    return nodes[0]!;
  }
  const button = (text: string) => find('button', (el) => el.textContent === text);
  const field = (label: string) => find('label', (el) => el.textContent.startsWith(label)).all('input')[0]!;
  async function fire(el: Host, event: 'click' | 'change' | 'submit', data: object = {}) {
    expect(el.disabled || el.attrs.has('disabled')).toBe(false);
    Object.assign(el, data);
    await act(async () => Simulate[event](el as unknown as HTMLElement));
  }
  return {
    host,
    invoke,
    find,
    field,
    button,
    fire,
    click: (name: string) => fire(button(name), 'click'),
    change: (el: Host, value: string) => fire(el, 'change', { value }),
    submit: () => fire(find('form'), 'submit'),
  };
}

function ledger(visible: boolean, paid = false) {
  const order = {
    id: 7,
    orderNo: 'SYN-7',
    orderedAt: '2026-05-06',
    paymentStatus: paid ? 'paid' : 'pending',
    subtotalTaxIncluded: 11001,
    amountTaxIncluded: '11001',
    unpaidAmount: paid ? '0' : '11001',
    taxAmount: null,
  };
  return {
    order,
    page: {
      items: visible ? [order] : [],
      pageTotals: {
        count: Number(visible),
        amountTaxIncluded: visible ? '11001' : '0',
        taxAmount: '0',
        withholdingTax: '0',
      },
    },
  };
}

it('売上登録 → 一覧から入金消込 → 残高再取得', async () => {
  let saved = false,
    paid = false;
  const ui = await mount(SalesPage, (path, req) => {
    if (path === '/api/sales') {
      saved = true;
      return ok({ id: 7 });
    }
    if (path === '/api/sales/list') return ok(ledger(saved, paid).page);
    if (path === '/api/sales/7') return ok(ledger(saved).order);
    if (path === '/api/payments') {
      if (req.method === 'POST') {
        paid = true;
        return ok({ id: 9 });
      }
      return ok({
        payments: [],
        summary: { orderTotal: 11001, paidTotal: paid ? 11001 : 0, unpaidAmount: paid ? 0 : 11001 },
      });
    }
  });
  await ui.click('+ 注文を追加');
  await ui.change(ui.field('税込金額'), '１１,００１');
  await ui.submit();
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    method: 'POST',
    path: '/api/sales',
    body: expect.objectContaining({ subtotalTaxIncluded: 11001, idempotencyKey: expect.any(String) }),
  });
  await ui.click('入金');
  expect(ui.host.textContent).toContain('現在の未収残額¥11,001');
  await ui.click('残額入力');
  await ui.submit();
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    method: 'POST',
    path: '/api/payments',
    body: expect.objectContaining({ orderId: 7, amount: 11001 }),
  });
  expect(ui.host.textContent).toContain('現在の未収残額¥0');
});

it('証憑の左右分割表示 → 候補を採用して経費作成 → 次の証憑', async () => {
  const items = [1, 2].map((id) => ({
    id,
    originalFilename: 'synthetic-' + id + '.csv',
    candidates: {
      dates: [{ source: 'filename', value: '2026-05-06' }],
      amounts: [{ source: 'text', value: '8801' }],
    },
  }));
  const ui = await mount(AttachmentInboxView, (path) => {
    if (path.startsWith('plugin:event|')) return 1;
    if (path === '/api/attachment-inbox') return ok({ items, counts: { pending: 2, skipped: 0 } });
    if (path.endsWith('/preview')) return ok({ pageCount: 1, text: '合成本文 ' + path });
    if (path.endsWith('/resolve')) return ok({});
  });
  expect(ui.host.textContent).toContain('合成本文 /api/attachment-inbox/1/preview');
  await ui.change(
    ui.find('select', (e) => e.options.some((o) => o.attrs.get('value') === 'createExpense')),
    'createExpense',
  );
  await ui.change(ui.field('経費カテゴリ'), '通信費');
  await ui.click('2026-05-06（ファイル名）');
  await ui.click('¥8,801（本文）');
  await ui.change(ui.field('取引先'), '合成商店');
  await ui.submit();
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    method: 'POST',
    path: '/api/attachment-inbox/1/resolve',
    body: {
      requestId: expect.any(String),
      action: {
        type: 'createExpense',
        metadata: {
          transactionDate: '2026-05-06',
          counterparty: '合成商店',
          docCategory: 'receipt',
          amountTaxIncluded: '8801',
        },
        expense: { spentAt: '2026-05-06', vendor: '合成商店', category: '通信費', amountTaxIncluded: 8801 },
      },
    },
  });
  expect(ui.host.textContent).toContain('未仕分け 1');
  expect(ui.host.textContent).toContain('合成本文 /api/attachment-inbox/2/preview');
  expect(ui.host.textContent).not.toContain('合成本文 /api/attachment-inbox/1/preview');
});

it('CSVの請求書番号重複で全行失敗 → 修正して再取込', async () => {
  // Rust checks the actual transaction in duplicate_invoice_rolls_back_import_on_upgraded_db.
  const duplicate =
    'orderNo,orderedAt,channel,subtotalTaxIncluded,invoiceNo,invoiceIssuedAt\nSYN-2,2026-05-06,direct,701,SYN-INV,2026-05-06\nSYN-3,2026-05-06,direct,702,SYN-INV,2026-05-06';
  const fixed = duplicate.replace('702,SYN-INV', '702,SYN-OTHER');
  const ui = await mount(SalesPage, (path, req) => {
    if (path === '/api/sales/list') return ok(ledger(false).page);
    if (path === '/api/sales/import')
      return req.body?.csv === duplicate
        ? { status: 400, body: { error: 'invalid_csv', message: 'UNIQUE constraint failed: invoices.invoice_no' } }
        : ok({ imported: 2, created: 2, updated: 0 });
  });
  const file = ui.find('input', (e) => e.attrs.get('type') === 'file');
  const upload = (csv: string) =>
    ui.fire(file, 'change', { files: [{ text: async () => csv }], value: 'synthetic.csv' });
  await upload(duplicate);
  expect(ui.host.textContent).toContain('インポート失敗: UNIQUE constraint failed: invoices.invoice_no');
  expect(ui.host.textContent).not.toContain('CSVインポート完了');
  expect(file.value).toBe('');
  await upload(fixed);
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    method: 'POST',
    path: '/api/sales/import',
    body: { csv: fixed },
  });
  expect(ui.host.textContent).toContain('CSVインポート完了: 2 件処理（新規 2 件、更新 0 件）');
});

it.each([true, false])('10 秒の削除待ち（期限直前の Undo %s）', async (undo) => {
  const pending = '/api/pending-deletions';
  const ui = await mount(SalesPage, (path) => {
    if (path === '/api/sales/list') return ok(ledger(true).page);
    if (path === '/api/sales/7') return ok(ledger(true).order);
    if (path === pending) return ok({ entityType: 'order', entityId: 7, id: 42, dueAtMs: Date.now() + 10000 });
    if (path === pending + '/42/cancel') return ok({});
    if (path === pending + '/commit-due') return ok({ committed: [42] });
  });
  await ui.click('削除');
  await ui.click('削除する');
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    method: 'POST',
    path: pending,
    body: { entityType: 'order', entityId: 7 },
  });
  const commits = () => ui.invoke.mock.calls.filter(([, args]) => args.path === pending + '/commit-due');
  await act(async () => {
    await vi.advanceTimersByTimeAsync(9999);
  });
  expect(commits()).toHaveLength(0);
  expect(ui.host.textContent).toContain('元に戻す');
  if (undo) {
    await ui.click('元に戻す');
    expect(ui.invoke).toHaveBeenCalledWith('api_request', {
      method: 'POST',
      path: pending + '/42/cancel',
      body: null,
    });
    expect(ui.host.textContent).toContain('削除を取り消しました');
  }
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(commits()).toHaveLength(undo ? 0 : 1);
  expect(ui.host.textContent).not.toContain('元に戻す');
});

it('暗号化バックアップ作成 → 選択チケット・二段階確認 → 復元結果', async () => {
  const passphrase = 'synthetic-passphrase';
  const backup = { id: 5, kind: 'manual', filePath: 'synthetic.fwbkp', formatVersion: 2, attachmentCount: 1 };
  let created = false;
  const ui = await mount(BackupPage, (path, req) => {
    if (path === '/api/backup') {
      if (req.method === 'POST') {
        created = true;
        return ok(backup);
      }
      return ok(created ? [backup] : []);
    }
    if (path === 'pick_restore_file')
      return { ticket: 'synthetic', fileName: backup.filePath, sizeBytes: 512, expiresAtMs: Date.now() + 600000 };
    if (path === 'restore_backup')
      return ok({ rowCounts: { orders: 2 }, attachmentCount: 1, preRestore: { filePath: 'synthetic-before.fwbkp' } });
  });
  const input = (key: string) => ui.find('input', (e) => e.attrs.get('data-testid') === 'restore-' + key);
  await ui.change(
    ui.find('input', (e) => e.attrs.get('autoComplete') === 'new-password'),
    passphrase,
  );
  await ui.click('バックアップ作成');
  expect(ui.invoke).toHaveBeenCalledWith('api_request', {
    path: '/api/backup',
    method: 'POST',
    body: { passphrase },
  });
  expect(ui.host.textContent).toContain('バックアップを作成しました');
  expect(ui.find('table').textContent).toContain(backup.filePath);
  await ui.click('バックアップを選択');
  expect(ui.find('p', (e) => e.attrs.get('data-testid') === 'restore-file-path').textContent).toContain(
    backup.filePath,
  );
  const submit = '現在のデータを上書きして復元';
  await ui.change(input('passphrase'), passphrase);
  await ui.fire(input('ack'), 'change', { checked: true });
  expect(ui.button(submit).attrs.has('disabled')).toBe(true);
  await ui.change(input('confirm-text'), '復元');
  await ui.click(submit);
  expect(ui.invoke.mock.calls.some(([cmd]) => cmd === 'restore_backup')).toBe(false);
  await ui.click('上書きして復元');
  expect(ui.invoke).toHaveBeenCalledWith('restore_backup', {
    request: { ticket: 'synthetic', passphrase, confirmOverwrite: true },
  });
  expect(ui.host.textContent).toContain('復元が完了しました。主要テーブルの合計 2件');
  expect(ui.host.textContent).toContain('synthetic-before.fwbkp');
});

const src = fileURLToPath(new URL('../src/', import.meta.url));
const read = (file: string) => readFileSync(src + file, 'utf8');
const sheet = postcss.parse(read('styles.css'));

// Match the width/height queries used by the app, retaining declaration order.
function styles(selector: string, screen?: { width: number; height: number }) {
  const result: Record<string, string> = {};
  sheet.walkRules((rule) => {
    if (!rule.selectors.includes(selector)) return;
    const parent = rule.parent;
    if (parent?.type === 'atrule' && parent.name === 'media') {
      const query = parent.params;
      if (!screen ? query !== 'print' : query.includes('print')) return;
      if (screen) {
        for (const [, bound, axis, size] of query.matchAll(/(min|max)-(width|height):\s*(\d+)px/g)) {
          const actual = screen[axis as 'width' | 'height'];
          if (bound === 'min' ? actual < Number(size) : actual > Number(size)) return;
        }
      }
    } else if (!screen) return;
    rule.walkDecls((d) => {
      result[d.prop] = d.value + (d.important ? ' !important' : '');
    });
  });
  return result;
}

it.each([
  [1366, 768, 608],
  [1280, 720, 560],
  [960, 640, 500],
])('%i×%i で証憑の分割表示とアイコンレールを維持', (width, height, inboxHeight) => {
  const screen = { width, height };
  const rule = (selector: string) => styles(selector, screen);
  const rail = '.attachment-workspace:has(.inbox)';
  expect(rule('.app')['grid-template-columns']).toBe('240px minmax(0, 1fr)');
  expect(rule(rail)['grid-template-columns']).toBe('56px minmax(0,1fr)');
  expect(rule(rail + ' .rail-icon').display).toBe('block');
  expect(rule(rail + ' :is(.sidebar-header, .sidebar-footer, .cmd-trigger, .nav span)').display).toBe('none');
  expect(rule(rail + ' .nav')['min-height']).toBe('44px');
  expect(rule('.inbox-split')['grid-template-columns']).toBe('minmax(0, 3fr) minmax(360px, 2fr)');
  const size = rule('.inbox').height!.match(/^max\((\d+)px, calc\(100dvh - (\d+)px\)\)$/);
  expect(size).not.toBeNull();
  expect(Math.max(Number(size![1]), height - Number(size![2]))).toBe(inboxHeight);
  for (const pane of ['.preview-scroll', '.filing-fields']) expect(rule(pane).overflow).toBe('auto');
});

it('自動縮小は741〜1440pxだけ、900px以下は縦積み', () => {
  const rail = '.attachment-workspace:has(.inbox)';
  for (const width of [740, 741, 1440, 1441]) {
    expect(styles(rail, { width, height: 768 })['grid-template-columns']).toBe(
      width === 741 || width === 1440 ? '56px minmax(0,1fr)' : undefined,
    );
  }
  expect(styles('.inbox-split', { width: 900, height: 640 })['grid-template-columns']).toBe('minmax(0,1fr)');
  expect(read('App.tsx')).toContain("pathname === '/work/expenses/attachments' ? 'app attachment-workspace'");
  expect(read('App.tsx')).toContain('className="rail-icon"');
  expect(read('pages/AttachmentInboxView.tsx')).toContain('className="inbox-split"');
});

it.each([
  ['請求書', 'InvoicePrintPage'],
  ['領収書', 'ReceiptPrintPage'],
  ['納品書', 'DeliveryNotePrintPage'],
  ['見積書', 'QuotePrintPage'],
  ['発注書', 'PurchaseOrderPrintPage'],
  ['返還請求書', 'CreditNotesPanel'],
])('%s は印刷時に操作欄を隠し、用紙を残す', (title, page) => {
  for (const name of ['.sidebar', '.invoice-screen-header', 'nav', 'dialog', '.toast-region'])
    expect(styles(name).display).toBe('none !important');
  expect(styles('.invoice-body')['max-width']).toBe('none');
  expect(styles('.paper-sheet')['box-shadow']).toBe('none');
  for (const name of ['.paper-sheet', '.invoice-body', '.invoice-wrap', 'article', 'div', '.content'])
    expect(styles(name).display ?? '').not.toContain('none');
  const source = read('pages/' + page + '.tsx');
  if (page === 'DeliveryNotePrintPage') expect(source).toContain('<DocumentPrintPage kind="delivery-note"');
  if (page === 'ReceiptPrintPage') expect(source).toContain('<DocumentPrintPage kind="receipt"');
  const file = ts.createSourceFile(
    'document.tsx',
    page === 'DeliveryNotePrintPage' ? read('pages/ReceiptPrintPage.tsx') : source,
    ts.ScriptTarget.Latest,
    true,
  );
  let controls = 0,
    sheets = 0;
  function visit(node: ts.Node, hidden = false) {
    if (ts.isJsxElement(node) || ts.isJsxSelfClosingElement(node)) {
      const el = ts.isJsxElement(node) ? node.openingElement : node;
      const tag = el.tagName.getText(file);
      const classes =
        el.attributes
          .getText(file)
          .match(/className="([^"]*)"/)?.[1]
          ?.split(/\s+/) ?? [];
      hidden ||= classes.includes('invoice-screen-header');
      if (['input', 'select', 'textarea', 'form', 'button'].includes(tag)) {
        expect(hidden, title + ' ' + el.getText(file)).toBe(true);
        controls++;
      }
      if (classes.includes('paper-sheet')) {
        expect(classes).toContain('invoice-body');
        expect(hidden).toBe(false);
        sheets++;
      }
      if (tag === 'DocumentSheet') expect(hidden).toBe(false);
    }
    ts.forEachChild(node, (child) => visit(child, hidden));
  }
  visit(file);
  expect(controls).toBeGreaterThan(0);
  expect(sheets).toBe(1);
  if (page === 'CreditNotesPanel') expect(source).toContain('<DocumentSheet view={result.view}');
});

it('12 ワークスペース、インラインスタイルと confirm 呼び出しなし', () => {
  expect(WORKSPACES).toHaveLength(12);
  for (const path of readdirSync(src, { recursive: true, encoding: 'utf8' }).filter((f) => /\.[jt]sx?$/.test(f)))
    expect(read(path), path).not.toMatch(/style\s*=\s*\{\s*\{|\bconfirm\s*\(/);
});
