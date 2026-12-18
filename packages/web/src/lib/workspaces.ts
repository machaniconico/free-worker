/**
 * 12ワークスペースの単一ソース。
 * サイドバー・水平タブ・ルート表・旧URLリダイレクト・クイック移動はすべてここから組み立てる。
 */
import type { ReactNode } from 'react';
import { matchPath, type LoaderFunction, type RouteObject } from 'react-router-dom';

/** path は正規URL、legacy は置換対象の旧URL。tabs の先頭がサイドバーの移動先。 */
export const WORKSPACES = [
  {
    id: 'overview',
    label: '経営',
    tabs: [
      { path: '/work/overview/home', legacy: '/', label: 'ホーム' },
      { path: '/work/overview/dashboard', legacy: '/dashboard', label: 'ダッシュボード' },
      { path: '/work/overview/cashflow', legacy: '/cashflow', label: '資金繰り' },
    ],
  },
  {
    id: 'sales',
    label: '売上・請求',
    tabs: [
      { path: '/work/sales/orders', legacy: '/sales', label: '売上・請求' },
      { path: '/work/sales/quotes', legacy: '/quotes', label: '見積書' },
      { path: '/work/sales/recurring', legacy: '/recurring', label: '定期請求' },
    ],
  },
  {
    id: 'products',
    label: '商品',
    tabs: [{ path: '/work/products/catalog', legacy: '/products', label: '商品管理' }],
  },
  {
    id: 'customers',
    label: '顧客・同意',
    tabs: [{ path: '/work/customers/directory', legacy: '/customers', label: '顧客・同意' }],
  },
  {
    id: 'expenses',
    label: '経費・証憑',
    tabs: [
      { path: '/work/expenses/ledger', legacy: '/expenses', label: '経費管理' },
      { path: '/work/expenses/attachments', legacy: '/attachments', label: '証憑ストレージ' },
    ],
  },
  {
    id: 'assets',
    label: '固定資産',
    tabs: [{ path: '/work/assets/register', legacy: '/fixed-assets', label: '固定資産' }],
  },
  {
    id: 'subcontracts',
    label: '外注',
    tabs: [{ path: '/work/subcontracts/vendors', legacy: '/subcontractors', label: '外注管理' }],
  },
  {
    id: 'tax',
    label: '税務・申告',
    tabs: [
      { path: '/work/tax/report', legacy: '/tax', label: '確定申告' },
      { path: '/work/tax/checklist', legacy: '/checklist', label: 'チェックリスト' },
      { path: '/work/tax/rules', legacy: '/rule-packs', label: 'ルールパック' },
    ],
  },
  {
    id: 'documents',
    label: '文書・規約',
    tabs: [{ path: '/work/documents/library', legacy: '/documents', label: '文書・規約' }],
  },
  {
    id: 'accounting',
    label: '会計出力',
    tabs: [{ path: '/work/accounting/export', legacy: '/accounting-export', label: '会計仕訳CSV' }],
  },
  {
    id: 'content',
    label: 'コンテンツ制作',
    frozenNote: 'コンテンツ制作は現行の仕様で凍結しています。登録と状態変更はこれまでどおり使えます。',
    tabs: [{ path: '/work/content/projects', legacy: '/content', label: 'コンテンツ制作' }],
  },
  {
    id: 'system',
    label: 'システム',
    tabs: [
      { path: '/work/system/profile', legacy: '/profile', label: '事業プロフィール' },
      { path: '/work/system/backup', legacy: '/backup', label: 'バックアップ' },
      { path: '/work/system/audit', legacy: '/audit', label: '監査ログ' },
      { path: '/work/system/settings', legacy: '/settings', label: '設定' },
    ],
  },
] as const;

/**
 * 12ワークスペースの既存タブに追加する画面。サイドバーの項目は増やさない。
 * 旧URLを持たないため WORKSPACES.tabs とは別に持ち、水平タブの後ろに追加表示する。
 */
export const EXTRA_TABS = [
  { workspace: 'sales', path: '/work/sales/reconciliation', label: '銀行消込' },
] as const;

export type ExtraPath = (typeof EXTRA_TABS)[number]['path'];

export function extraTabsOf(workspaceId: string) {
  return EXTRA_TABS.filter((tab) => tab.workspace === workspaceId);
}

export type Workspace = (typeof WORKSPACES)[number];
export type CanonicalPath = Workspace['tabs'][number]['path'];

/** 帳票ルートは現行パスのまま直接開く。値はサイドバーで現在地にするワークスペース。 */
export const PRINT_ROUTES = {
  'invoice/:orderId': 'sales',
  'receipt/:orderId': 'sales',
  'delivery-note/:orderId': 'sales',
  'quotes/:id/print': 'sales',
  'purchase-order/:orderId': 'subcontracts',
} as const satisfies Record<string, Workspace['id']>;

export type PrintPath = keyof typeof PRINT_ROUTES;

const TABS = WORKSPACES.flatMap((workspace) => [...workspace.tabs]);
const CANONICAL_BY_LEGACY = new Map<string, CanonicalPath>(TABS.map((tab) => [tab.legacy, tab.path]));

/** 現在の pathname が属するワークスペース。帳票ルートも対応先を返す。 */
export function findWorkspace(pathname: string): Workspace | undefined {
  const lower = pathname.toLowerCase();
  const printId = Object.entries(PRINT_ROUTES).find(([path]) => matchPath('/' + path, pathname))?.[1];
  return WORKSPACES.find((w) => w.id === printId || lower.startsWith(`/work/${w.id}/`));
}

/**
 * 旧URL(query/hash 付き)を正規URLにする。query/hash は1文字も変えない。旧URL以外はそのまま返す。
 * pathname の大文字と末尾スラッシュは、ルーターの照合に合わせて許容する。
 */
export function canonicalUrl(url: string): string {
  const cut = url.search(/[?#]/);
  const pathname = cut < 0 ? url : url.slice(0, cut);
  const canonical = CANONICAL_BY_LEGACY.get(pathname.toLowerCase().replace(/(.)\/+$/, '$1'));
  return canonical ? canonical + url.slice(pathname.length) : url;
}

/** 追加タブのルート。正規URLのみで旧URLの置換は持たない。 */
export function buildExtraRoutes(pages: Record<ExtraPath, ReactNode>): RouteObject[] {
  return EXTRA_TABS.map((tab) => ({ path: tab.path.slice(1), element: pages[tab.path] }));
}

/** App 配下の子ルート。pages の型で全タブ・全帳票の画面指定漏れを検出する。 */
export function buildChildRoutes(
  pages: Record<CanonicalPath, ReactNode>,
  printPages: Record<PrintPath, ReactNode>,
  legacyLoader: (to: CanonicalPath) => LoaderFunction,
): RouteObject[] {
  return [
    ...TABS.map((tab) => ({ path: tab.path.slice(1), element: pages[tab.path] })),
    ...TABS.map((tab): RouteObject =>
      tab.legacy === '/'
        ? { index: true, loader: legacyLoader(tab.path) }
        : { path: tab.legacy.slice(1), loader: legacyLoader(tab.path) },
    ),
    ...Object.entries(printPages).map(([path, element]) => ({ path, element })),
  ];
}
