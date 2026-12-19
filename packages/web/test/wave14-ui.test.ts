import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
import * as React from 'react';
import { createElement as h } from 'react';
import { renderToStaticMarkup as html } from 'react-dom/server';
import { afterEach, expect, it, vi } from 'vitest';
import { Outlet, Route, Routes } from 'react-router-dom';
import { StaticRouter } from 'react-router-dom/server';
import { HomePage } from '../src/pages/HomePage.js';
import { api } from '../src/api.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { yearTransitionLinks } from '../src/lib/agendaLinks.js';
import { matchingCommands, recentPaths } from '../src/components/CommandPalette.js';
import { AgingChart } from '../src/components/Charts.js';
import { filingErrors, FilingForm } from '../src/pages/AttachmentInboxView.js';
import { PackReview } from '../src/pages/RulePacksPage.js';
import { SheetContent } from '../src/pages/TaxFilingSheetPanel.js';
import { TransitionResult, YearTransitionPanel } from '../src/pages/TaxReportPage.js';

vi.mock('react', async original => ({ ...await original<typeof React>() }));
afterEach(() => { vi.restoreAllMocks(); });

it('銀行明細消込を検索し、正規パスだけを履歴に残す', () => {
  const path = '/work/sales/reconciliation';
  for (const q of ['銀行明細', '銀行消込', 'ＲＥＣＯＮＣＩＬＩＡＴＩＯＮ']) {
    expect(matchingCommands(q).map(c => c.to)).toContain(path);
  }
  expect(recentPaths(path, [path, '/unknown'])).toEqual([path]);
});

it('証憑の仕分け先ごとに不正な全項目を検出し、修正を反映する', () => {
  const fields = {transactionDate: '2026-02-29', counterparty: '　', amountTaxIncluded: '-1'};
  expect(Object.keys(filingErrors('createExpense', fields, '', ''))).toEqual(
    ['category', 'transactionDate', 'amountTaxIncluded', 'counterparty']);
  const valid = {transactionDate: '2026-02-28', counterparty: '合成商店', amountTaxIncluded: '１,０００'};
  expect(Object.keys(filingErrors('linkReceipt', valid, '0', ''))).toEqual(['target']);
  expect(filingErrors('linkReceipt', valid, '8', '')).toEqual({});
});

// DOM 環境を追加せず、送信後の再描画とコミット時の副作用を分けて検証する。
function renderPanel(render: () => React.ReactElement) {
  const values: unknown[] = [];
  const effects: React.EffectCallback[] = [];
  let index = 0;
  vi.spyOn(React, 'useState').mockImplementation((initial?: unknown) => {
    const slot = index++;
    if (!(slot in values)) values[slot] = initial;
    return [values[slot], (next: unknown) => {
      values[slot] = typeof next === 'function' ? next(values[slot]) : next;
    }];
  });
  vi.spyOn(React, 'useEffect').mockImplementation(fn => { effects.push(fn); });
  return () => {
    index = 0;
    effects.length = 0;
    const tree = render();
    return {tree, commit: () => effects.map(run => run())};
  };
}

it('確定失敗後にエラーと各入力を関連付け、入力を保持して先頭にフォーカスする', () => {
  const focus = vi.fn();
  const querySelector = vi.fn(() => ({focus}));
  const resolve = vi.fn();
  vi.spyOn(React, 'useRef').mockImplementation(value => ({current: value ?? {querySelector, focus: vi.fn()}}));
  const view = renderPanel(() => FilingForm({busy: false, resolve,
    item: {id: 1, originalFilename: '合成.pdf', candidates: {dates: [], amounts: []}}}));
  const first = view().tree;
  expect(html(first)).not.toContain('aria-invalid');
  const input = first.props.children[0].props.children.find((node: React.ReactElement) =>
    node?.props?.children?.[1]?.props?.maxLength === 500);
  input.props.children[1].props.onChange({target: {value: '合成商店'}});
  view().tree.props.onSubmit({preventDefault: vi.fn()});
  const next = view();
  const markup = html(next.tree);
  expect(markup).toContain('value="合成商店"');
  for (const key of ['target', 'transactionDate', 'amountTaxIncluded']) {
    expect(markup).toContain('aria-invalid="true" aria-describedby="inbox-1-' + key + '"');
    expect(markup).toContain('id="inbox-1-' + key + '"');
  }
  next.commit().forEach(cleanup => cleanup?.());
  expect(querySelector).toHaveBeenCalledWith('[aria-invalid="true"]:enabled');
  expect(focus).toHaveBeenCalledOnce();
  expect(resolve).not.toHaveBeenCalled();
});

const buckets = ['0-30', '31-60', '61-90', '90+', '追加A', '追加B'].map((label,i) =>
  ({label, amount: i + 1, count: 1}));
it('累積境界が隙間なく720で終わり、5区分目以降にも塗りとリンクがある', () => {
  const markup = html(h(AgingChart, {buckets, total: {amount: 21, count: 6}}));
  for (const text of ['61〜90日', '91日以上', 'bucket=90%2B', 'patternTransform="rotate(90)"']) {
    expect(markup).toContain(text);
  }
  const bars = [...markup.matchAll(/<rect x="([\d.]+)" width="([\d.]+)" height="52"[^>]+fill="([^"]+)"/g)];
  expect(bars).toHaveLength(6);
  let end = 0;
  for (const [, x, width] of bars) {
    expect(Number(x)).toBeCloseTo(end, 10);
    end = Number(x) + Number(width);
  }
  expect(end).toBe(720);
});
it('1ピクセル未満の区分にも棒とリンクを残す', () => {
  const markup = html(h(AgingChart, {
    buckets: [{label: '0-30', count: 1, amount: 1}, {label: '90+', count: 1, amount: 9999}],
    total: {count: 2, amount: 10000},
  }));
  expect(markup).toContain('width="0.072');
  expect(markup.match(/bucket=0-30/g)).toHaveLength(2);
});
it.each([{amount: 22, count: 6}, {amount: 21, count: 0}])('合計不一致なら数値表と警告を残す %j', total => {
  const markup = html(h(AgingChart, {buckets, total}));
  expect(markup).toContain('role="alert"');
  expect(markup).toContain('<table');
  expect(markup).not.toContain('<svg');
});

const provisional = [
  {path: 'incomeTax.example', reason: '合成の確認理由', overridden: true, reviewAfter: '2027-04-01'},
  {path: 'incomeTax.other', reason: '別項目', overridden: false, reviewAfter: null},
];
function expectReview(markup: string) {
  for (const text of ['暫定値（要確認）', 'incomeTax.example', '合成の確認理由', '上書きあり', '上書きなし', '2027-04-01', '未設定']) {
    expect(markup).toContain(text);
  }
}
it('申告準備では暫定値の有無を区別する', () => {
  const sheet = {year: 2027, rulePackId: 'test', rulePackLocked: true, rows: [], warnings: []};
  expectReview(html(h(SheetContent, {sheet: {...sheet, provisional}})));
  expect(html(h(SheetContent, {sheet}))).not.toContain('暫定値');
});

it('有効パックの解決結果から暫定値を表示する', async () => {
  const get = vi.spyOn(api, 'get').mockResolvedValue({pack: {packId: '合成パック'}, provisional});
  const view = renderPanel(() => PackReview({year: 2027}));
  view().commit();
  await new Promise(resolve => setImmediate(resolve));
  expect(get).toHaveBeenCalledWith('/api/rule-packs/active?year=2027');
  expectReview(html(view().tree));
});

it('移行試算の読込失敗時に再試行を提示する', async () => {
  const get = vi.spyOn(api, 'get').mockRejectedValue(new Error('未収録'));
  const view = renderPanel(YearTransitionPanel);
  view().commit();
  await new Promise(resolve => setImmediate(resolve));
  expect(get).toHaveBeenCalledWith('/api/tax-sim/year-transition?fromYear=2026');
  expect(html(view().tree)).toContain('再試行');
});

it('方式別の試算・最小額・届出期限・移行特例・対象外警告を表示する', () => {
  const from = {potentiallyEligible: true, totalTax: 0};
  const to = {potentiallyEligible: false, totalTax: null};
  const markup = html(h(TransitionResult, {result: {
    fromYear: 2026, toYear: 2027, provisional, warnings: ['飲食料品の案は対象外です。'], disclaimer: '試算です。',
    methods: [
      {method: 'general', from, to: from, deltaTotalTax: 0},
      {method: 'two_tenths', from, to, deltaTotalTax: null},
      {method: 'three_tenths', from: to, to: from, deltaTotalTax: null},
      {method: 'simplified', from, to, deltaTotalTax: null},
    ],
    lowestEstimate: {method: 'general', totalTax: 0},
    simplifiedElection: {principleDueDate: '2026-12-31', principle: '原則', transitionalGuidance: '合成の移行ガイド'},
  }}));
  expectReview(markup);
  for (const text of ['本則課税 ¥0', '2割特例', '3割特例', '簡易課税', '比較不可', '2026-12-31', '合成の移行ガイド', '飲食料品の案は対象外']) {
    expect(markup).toContain(text);
  }
});

it('年跨ぎの各遷移先が締め年と翌年を区別し、不正な年を拒否する', () => {
  const alert = {kind: 'year_transition_checklist', title: '年跨ぎ', severity: 'info' as const};
  const ref = {fromYear: 2026, toYear: 2027, openCount: 1, items: [{title: '締め', dueDate: '2027-03-15', status: 'todo'}]};
  expect(yearTransitionLinks({...alert, ref})).toMatchObject({
    filing: '/tax?tab=filing-sheet&year=2026', rules: '/rule-packs?fiscalYear=2027',
    transition: '/tax?tab=invoice&year=2026', openCount: 1, items: [{status: '未対応'}],
  });
  expect(yearTransitionLinks({...alert, ref: {...ref, toYear: 2028}})).toBeNull();
});

it('Home の年跨ぎ欄に件数・状態と年別のリンクを描画する', () => {
  const alert = {kind: 'year_transition_checklist', title: '年跨ぎチェックリスト', severity: 'due_soon',
    ref: {fromYear: 2026, toYear: 2027, openCount: 1,
      items: [{title: 'カレンダー生成', dueDate: '2026-12-31', status: 'blocked'}]}};
  const context = {agenda: {today: '2026-12-21', alerts: [alert]}, agendaError: null};
  const markup = html(h(StaticRouter, {location: '/'},
    h(Routes, null, h(Route, {element: h(Outlet, {context})},
      h(Route, {index: true, element: h(HomePage)})))));
  for (const text of ['未対応 1件', 'カレンダー生成（前提未完了）', 'href="/tax?tab=filing-sheet&amp;year=2026"',
    'href="/rule-packs?fiscalYear=2027"', 'href="/tax?tab=invoice&amp;year=2026"']) {
    expect(markup).toContain(text);
  }
});

it('12ワークスペースとスタイル・確認ダイアログの規約を維持する', () => {
  expect(WORKSPACES).toHaveLength(12);
  const root = fileURLToPath(new URL('../src/', import.meta.url));
  for (const file of readdirSync(root, {recursive: true, encoding: 'utf8'})) {
    if (/\.[jt]sx?$/.test(file)) expect(readFileSync(join(root, file), 'utf8'), file).not.toMatch(/style=\{\{|confirm\(/);
  }
});
