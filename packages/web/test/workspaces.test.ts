/**
 * Wave 10-1: 12ワークスペースと旧22 URL。
 * DOM 基盤がないため、実ルーター(履歴は最小の window 代替)・ルート照合・静的マークアップで検証する。
 */
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import {
  createBrowserRouter, createMemoryRouter, matchRoutes, type LoaderFunction, type RouteObject,
} from 'react-router-dom';
import { StaticRouter } from 'react-router-dom/server';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App.js';
import { createAppRouter } from '../src/components/LegacyRedirect.js';
import { alertTargetLink, urgentCount } from '../src/lib/agenda.js';
import {
  buildChildRoutes, canonicalUrl, findWorkspace, PRINT_ROUTES, WORKSPACES,
  type CanonicalPath, type PrintPath,
} from '../src/lib/workspaces.js';

vi.mock('../src/lib/agenda.js', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/lib/agenda.js')>()),
  urgentCount: vi.fn(() => 0),
}));

// PLAN の表をそのまま書き写した独立の期待値。実装から生成しない。
const REDIRECTS: ReadonlyArray<readonly [string, CanonicalPath]> = [
  ['/', '/work/overview/home'],
  ['/dashboard', '/work/overview/dashboard'],
  ['/cashflow', '/work/overview/cashflow'],
  ['/sales', '/work/sales/orders'],
  ['/quotes', '/work/sales/quotes'],
  ['/recurring', '/work/sales/recurring'],
  ['/products', '/work/products/catalog'],
  ['/customers', '/work/customers/directory'],
  ['/expenses', '/work/expenses/ledger'],
  ['/attachments', '/work/expenses/attachments'],
  ['/fixed-assets', '/work/assets/register'],
  ['/subcontractors', '/work/subcontracts/vendors'],
  ['/tax', '/work/tax/report'],
  ['/checklist', '/work/tax/checklist'],
  ['/rule-packs', '/work/tax/rules'],
  ['/documents', '/work/documents/library'],
  ['/accounting-export', '/work/accounting/export'],
  ['/content', '/work/content/projects'],
  ['/profile', '/work/system/profile'],
  ['/backup', '/work/system/backup'],
  ['/audit', '/work/system/audit'],
  ['/settings', '/work/system/settings'],
];

const SUFFIXES = [
  '',
  '?q=合成データ&memo=%E6%97%A5%E6%9C%AC',
  '?empty=&flag',
  '?tag=a&tag=b&tag=a',
  '?q=a+b%2Bc&r=%26%23%3D',
  '#backup-create',
  '#%E8%A6%8B%E5%87%BA%E3%81%97',
  '?new=1',
  '?new=1&prefill=1&vendor=%E5%90%88%E6%88%90&amount=1100&attachmentId=5',
  '?tab=payroll&year=2026&paymentIds=2%2C3',
  '?taskId=7',
  '?obligationId=42#row',
];

const PRINT_SAMPLES: ReadonlyArray<readonly [string, PrintPath, string]> = [
  ['/invoice/1', 'invoice/:orderId', 'sales'],
  ['/receipt/1', 'receipt/:orderId', 'sales'],
  ['/delivery-note/1', 'delivery-note/:orderId', 'sales'],
  ['/quotes/1/print', 'quotes/:id/print', 'sales'],
  ['/purchase-order/1', 'purchase-order/:orderId', 'subcontracts'],
];

const pages = Object.fromEntries(REDIRECTS.map(([, path]) => [path, `page:${path}`])) as Record<CanonicalPath, string>;
const printPages = Object.fromEntries(PRINT_SAMPLES.map(([, path]) => [path, `print:${path}`])) as Record<PrintPath, string>;
const routesWith = (legacyLoader: (to: CanonicalPath) => LoaderFunction): RouteObject[] =>
  [{ path: '/', children: buildChildRoutes(pages, printPages, legacyLoader) }];
const routes = routesWith((to) => Object.assign(() => null, { to }));
const routeAt = (pathname: string) => matchRoutes(routes, pathname)?.at(-1)?.route;
const elementAt = (pathname: string) => routeAt(pathname)?.element;
const redirectAt = (pathname: string) => (routeAt(pathname)?.loader as { to?: string } | undefined)?.to;

const ORIGIN = 'http://app.test';

/** ブラウザー履歴の最小代替。URL を変える replaceState / pushState を記録する。 */
function fakeWindow(url: string) {
  let current = new URL(ORIGIN + url);
  let state: unknown = null;
  const writes: Array<readonly ['REPLACE' | 'PUSH', string]> = [];
  const write = (kind: 'REPLACE' | 'PUSH') => (next: unknown, _title: string, target?: string) => {
    state = next;
    if (!target) return; // 空の URL は state だけを更新する
    current = new URL(target, current);
    writes.push([kind, current.href.slice(ORIGIN.length)]);
  };
  const listeners = new Map<string, () => void>();
  const win = {
    get location() { return current; },
    history: { get state() { return state; }, replaceState: write('REPLACE'), pushState: write('PUSH'), go() {} },
    document: { createElement() {}, querySelector: () => null },
    addEventListener(type: string, fn: () => void) { listeners.set(type, fn); },
    removeEventListener() {},
  } as unknown as Window;
  /** 戻る / 進む の代替。ブラウザーが先に URL を変え、popstate を送る。 */
  const pop = (target: string, idx: number) => {
    current = new URL(ORIGIN + target);
    state = { usr: null, key: 'popped', idx };
    listeners.get('popstate')?.();
  };
  return { win, writes, pop };
}

/** main.tsx と同じ組み立てで、ブラウザー履歴の実ルーターを起動する。 */
async function startBrowser(url: string) {
  const { win, writes, pop } = fakeWindow(url);
  // createBrowserRouter は window オプションとは別にグローバルの window も読む。
  vi.stubGlobal('window', win);
  const router = createAppRouter(
    (legacyLoader) => createBrowserRouter(routesWith(legacyLoader), { window: win }),
    win,
  );
  await vi.waitFor(() => expect(router.state.initialized).toBe(true));
  return { router, writes, pop, href: () => win.location.href };
}

/** 履歴の確定(location の変化)を記録しながら、メモリ履歴の実ルーターを起動する。 */
function startMemory(url: string) {
  const router = createAppRouter((legacyLoader) =>
    createMemoryRouter(routesWith(legacyLoader), { initialEntries: [url] }));
  const commits: Array<readonly [string, string]> = [];
  let key = router.state.location.key;
  router.subscribe(({ historyAction, location }) => {
    if (location.key === key) return;
    key = location.key;
    commits.push([historyAction, location.pathname + location.search + location.hash]);
  });
  return { router, commits };
}

describe('ワークスペース定義', () => {
  it('12ワークスペースと22の正規URLを重複なく持つ', () => {
    expect(WORKSPACES.map((w) => w.label)).toEqual([
      '経営', '売上・請求', '商品', '顧客・同意', '経費・証憑', '固定資産',
      '外注', '税務・申告', '文書・規約', '会計出力', 'コンテンツ制作', 'システム',
    ]);
    const tabs = WORKSPACES.flatMap((w) => w.tabs.map((t) => ({ ...t, workspace: w.id })));
    expect(tabs.map((t) => [t.legacy, t.path])).toEqual(expect.arrayContaining(REDIRECTS.map((r) => [...r])));
    expect(tabs).toHaveLength(22);
    expect(new Set(tabs.map((t) => t.path)).size).toBe(22);
    for (const tab of tabs) {
      expect(tab.path.startsWith(`/work/${tab.workspace}/`)).toBe(true);
      expect(findWorkspace(tab.path)?.id).toBe(tab.workspace);
    }
  });

  it('旧URLはリダイレクト、正規URLは画面に一致する', () => {
    for (const [legacy, canonical] of REDIRECTS) {
      expect(redirectAt(legacy), legacy).toBe(canonical);
      expect(elementAt(canonical), canonical).toBe(`page:${canonical}`);
    }
  });

  it('5帳票は現行パスで直接開き、対応ワークスペースが現在地になる', () => {
    expect(Object.keys(PRINT_ROUTES)).toHaveLength(5);
    for (const [url, path, workspace] of PRINT_SAMPLES) {
      expect(elementAt(url), url).toBe(`print:${path}`);
      expect(findWorkspace(url)?.id, url).toBe(workspace);
      expect(canonicalUrl(url)).toBe(url);
    }
  });
});

describe('旧URLの置換', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('22 URL すべてで query と hash を変えずに replace する', async () => {
    // 空の ? / # は URL の区切りとして残ることも確かめる。
    const suffixes = [...SUFFIXES, '?', '#', '?#', '?#backup-create', '?tag=a&tag=b#'];
    for (const [legacy, canonical] of REDIRECTS) {
      for (const suffix of suffixes) {
        const { router, writes, href } = await startBrowser(legacy + suffix);
        const expected = new URL(ORIGIN + canonical + suffix).href;
        expect(writes, legacy + suffix).toEqual([['REPLACE', expected.slice(ORIGIN.length)]]);
        expect(href()).toBe(expected);
        expect(router.state.location.pathname).toBe(canonical);
        expect(canonicalUrl(legacy + suffix)).toBe(canonical + suffix);
        router.dispose();
      }
    }
  });

  it('末尾スラッシュや大文字の旧URLも、空の区切りを保って1回だけ replace する', async () => {
    const { router, writes } = await startBrowser('/Sales/?#');
    expect(writes).toEqual([['REPLACE', '/work/sales/orders?#']]);
    router.dispose();
  });

  it('loader 経由の初回表示は REPLACE が1回だけ確定する', async () => {
    for (const [legacy, canonical] of REDIRECTS) {
      const suffix = '?tag=a&tag=b#backup-create';
      const { router, commits } = startMemory(legacy + suffix);
      await vi.waitFor(() => expect(router.state.initialized).toBe(true));
      expect(commits, legacy).toEqual([['REPLACE', canonical + suffix]]);
      router.dispose();
    }
  });

  it('アプリ内遷移は呼び出し元の push / replace を引き継ぎ、旧URLを履歴に残さない', async () => {
    for (const replace of [false, true]) {
      const { router, commits } = startMemory('/work/overview/home');
      await router.navigate('/backup#backup-create', { replace });
      await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
      expect(commits).toEqual([[replace ? 'REPLACE' : 'PUSH', '/work/system/backup#backup-create']]);
      if (!replace) {
        await router.navigate(-1);
        await vi.waitFor(() => expect(router.state.location.pathname).toBe('/work/overview/home'));
      }
      router.dispose();
    }
  });

  // W10-1 再レビュー: アプリ内遷移でも空の ? / # を落とさない。
  const EMPTY_SEPARATOR_SUFFIXES = ['?#', '#', '?#abc', '?a#'];

  it('ブラウザー履歴のアプリ内遷移は空の ? / # を保ち、旧URLを履歴に残さない', async () => {
    for (const suffix of EMPTY_SEPARATOR_SUFFIXES) {
      for (const replace of [false, true]) {
        const label = `/sales${suffix} replace=${replace}`;
        const { router, writes, href } = await startBrowser('/work/overview/home');
        await router.navigate(`/sales${suffix}`, { replace });
        await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
        expect(href(), label).toBe(`${ORIGIN}/work/sales/orders${suffix}`);
        expect(router.state.location.pathname, label).toBe('/work/sales/orders');
        // 履歴の追加は push のときの1件だけで、最後の書き込みが生の suffix を持つ正規URL。
        expect(writes.filter(([kind]) => kind === 'PUSH'), label).toHaveLength(replace ? 0 : 1);
        expect(writes[0]?.[0], label).toBe(replace ? 'REPLACE' : 'PUSH');
        expect(writes.at(-1), label).toEqual(['REPLACE', `/work/sales/orders${suffix}`]);
        expect(writes.every(([, url]) => url.startsWith('/work/sales/orders')), label).toBe(true);
        router.dispose();
      }
    }
  });

  it('router.navigate("/sales?#", { replace: true }) は /work/sales/orders?# になる', async () => {
    const { router, href } = await startBrowser('/work/overview/home');
    await router.navigate('/sales?#', { replace: true });
    await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
    expect(href()).toBe(`${ORIGIN}/work/sales/orders?#`);
    router.dispose();
  });

  // W10-1 再々レビュー: 非ASCII・空白を含む URL でもエンコード前後の比較で空の区切りを落とさない。
  // 期待値は WHATWG URL の直列化(空の ? / # を残す)から独立に作る。
  const ENCODED_TARGETS: ReadonlyArray<readonly [string, string]> = [
    ['/sales?q=合成#', '/work/sales/orders?q=%E5%90%88%E6%88%90#'],
    ['/sales?#合成', '/work/sales/orders?#%E5%90%88%E6%88%90'],
    ['/sales?#a b', '/work/sales/orders?#a%20b'],
  ];

  it('非ASCII・空白を含む文字列の遷移先でも空の ? / # を保つ', async () => {
    for (const [target, expected] of ENCODED_TARGETS) {
      for (const replace of [false, true]) {
        const label = `${target} replace=${replace}`;
        const { router, writes, href } = await startBrowser('/work/overview/home');
        await router.navigate(target, { replace });
        await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
        expect(href(), label).toBe(ORIGIN + expected);
        expect(router.state.location.pathname, label).toBe('/work/sales/orders');
        expect(writes.filter(([kind]) => kind === 'PUSH'), label).toHaveLength(replace ? 0 : 1);
        expect(writes.at(-1), label).toEqual(['REPLACE', expected]);
        router.dispose();
      }
    }
  });

  it('オブジェクト形式の遷移先 { pathname, search: "?", hash: "#" } でも空の ? / # を保つ', async () => {
    for (const replace of [false, true]) {
      const { router, writes, href } = await startBrowser('/work/overview/home');
      await router.navigate({ pathname: '/sales', search: '?', hash: '#' }, { replace });
      await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
      expect(href(), `replace=${replace}`).toBe(`${ORIGIN}/work/sales/orders?#`);
      expect(router.state.location.pathname).toBe('/work/sales/orders');
      expect(writes.filter(([kind]) => kind === 'PUSH')).toHaveLength(replace ? 0 : 1);
      expect(writes.every(([, url]) => url.startsWith('/work/sales/orders'))).toBe(true);
      router.dispose();
    }
  });

  it('空の区切りを含まない遷移では追加の書き込みをしない', async () => {
    const { router, writes } = await startBrowser('/work/overview/home');
    await router.navigate('/sales?a#b', { replace: true });
    await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
    expect(writes).toEqual([['REPLACE', '/work/sales/orders?a#b']]);
    router.dispose();
  });

  it('戻る / 進む で旧URLに着いたときも、loader が空の ? / # を保って置換する', async () => {
    for (const suffix of EMPTY_SEPARATOR_SUFFIXES) {
      const { router, writes, pop, href } = await startBrowser('/work/overview/home');
      writes.length = 0;
      pop(`/sales${suffix}`, 0);
      await vi.waitFor(() => expect(router.state.location.pathname).toBe('/work/sales/orders'));
      await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
      expect(href(), suffix).toBe(`${ORIGIN}/work/sales/orders${suffix}`);
      expect(writes.at(-1), suffix).toEqual(['REPLACE', `/work/sales/orders${suffix}`]);
      router.dispose();
    }
  });

  it('メモリ履歴のアプリ内遷移も旧URLの loader を経ずに1回で確定する', async () => {
    // メモリ履歴の location は空の ? / # を表せないため、react-router が組み直した形で確定する。
    const expected: Record<string, string> = {
      '?#': '/work/sales/orders', '#': '/work/sales/orders', '?#abc': '/work/sales/orders#abc', '?a#': '/work/sales/orders?a',
    };
    for (const suffix of EMPTY_SEPARATOR_SUFFIXES) {
      for (const replace of [false, true]) {
        const { router, commits } = startMemory('/work/overview/home');
        await vi.waitFor(() => expect(router.state.initialized).toBe(true));
        await router.navigate(`/sales${suffix}`, { replace });
        await vi.waitFor(() => expect(router.state.navigation.state).toBe('idle'));
        expect(commits, suffix).toEqual([[replace ? 'REPLACE' : 'PUSH', expected[suffix]]]);
        router.dispose();
      }
    }
  });

  it('正規URLや未知のURLは書き換えない', () => {
    for (const url of ['/work/sales/orders?new=1', '/work/system/backup#backup-create', '/sales-old?x=1', '/unknown']) {
      expect(canonicalUrl(url)).toBe(url);
    }
  });

  it('アジェンダの対象リンクは対象IDを保って正規URLになる', () => {
    const link = (kind: string, ref: Record<string, unknown>) =>
      canonicalUrl(alertTargetLink({ kind, ref, severity: 'overdue', title: '合成' })!);
    expect(link('task', { id: 7 })).toBe('/work/content/projects?taskId=7');
    expect(link('obligation', { id: 42 })).toBe('/work/tax/checklist?obligationId=42');
    expect(link('backup', { reason: 'empty' })).toBe('/work/system/backup#backup-create');
    expect(link('payroll_year_end', { fiscalYear: 2026, workerId: 8 }))
      .toBe('/work/tax/report?tab=payroll&year=2026&workerId=8');
  });
});

describe('サイドバーと水平タブ', () => {
  beforeEach(() => {
    vi.stubGlobal('document', { documentElement: { getAttribute: () => 'light' } });
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.mocked(urgentCount).mockReturnValue(0);
  });

  const render = (location: string) =>
    renderToStaticMarkup(createElement(StaticRouter, { location }, createElement(App)));
  const navHtml = (html: string, label: string) =>
    html.match(new RegExp(`<nav[^>]*aria-label="${label}"[^>]*>(.*?)</nav>`))?.[1];
  const links = (html: string) =>
    [...html.matchAll(/<a ([^>]*)>(.*?)<\/a>/g)].map((m) => ({ attrs: m[1]!, text: m[2]!.replace(/<[^>]+>/g, '') }));

  it('サイドバーは12項目で、URLから現在地を決める', () => {
    const items = links(navHtml(render('/work/tax/checklist'), 'メインメニュー')!);
    expect(items).toHaveLength(12);
    const current = items.filter((item) => item.attrs.includes('aria-current'));
    expect(current.map((item) => item.text)).toEqual(['税務・申告']);
    expect(current[0]?.attrs).toContain('class="nav active"');
    expect(current[0]?.attrs).toContain('aria-current="true"');
  });

  it('複数タブのワークスペースだけがリンクの水平タブを持つ', () => {
    for (const workspace of WORKSPACES) {
      for (const tab of workspace.tabs) {
        const bar = navHtml(render(tab.path), `${workspace.label}の画面切替`);
        if (workspace.tabs.length === 1) {
          expect(bar, tab.path).toBeUndefined();
          continue;
        }
        const items = links(bar!);
        expect(items.map((i) => i.text)).toEqual(workspace.tabs.map((t) => t.label));
        expect(items.filter((i) => i.attrs.includes('aria-current="page"')).map((i) => i.text)).toEqual([tab.label]);
      }
    }
  });

  it('帳票ではタブを出さない', () => {
    const html = render('/quotes/1/print');
    expect(html).not.toContain('ws-tabs');
    expect(links(navHtml(html, 'メインメニュー')!).find((i) => i.attrs.includes('aria-current'))?.text).toBe('売上・請求');
  });

  it('未処理件数は経営に、凍結表示はコンテンツ制作に出す', () => {
    vi.mocked(urgentCount).mockReturnValue(3);
    const html = render('/work/content/projects');
    const items = links(navHtml(html, 'メインメニュー')!);
    expect(items.find((i) => i.attrs.includes('href="/work/overview/home"'))?.text).toBe('経営3');
    expect(items.find((i) => i.attrs.includes('href="/work/content/projects"'))?.text).toBe('コンテンツ制作凍結');
    expect(html).toContain('ws-frozen-note');
    expect(render('/work/sales/orders')).not.toContain('ws-frozen-note');
  });
});
