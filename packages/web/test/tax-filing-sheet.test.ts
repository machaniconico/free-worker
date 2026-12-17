import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../src/api.js';
import { loadSheet, SheetContent, type Sheet } from '../src/pages/TaxFilingSheetPanel.js';

const sheet: Sheet = {
  year: 2026, rulePackId: 'test', rulePackLocked: true, warnings: [],
  rows: [
    {section: '収入', label: '収入額', amount: '0', sourceId:'S26', checkedOn:'2026-12-18', status:'転記候補'},
    {section: '所得', label: '所得額', amount: null, sourceId:'S27', checkedOn:'2026-12-18', status:'要確認'},
  ],
};
afterEach(() => { vi.restoreAllMocks(); });
it('転記順、空欄、確認日と注意書きを読み取り専用で表示する', () => {
  const html = renderToStaticMarkup(createElement(SheetContent, {sheet}));
  expect(html.indexOf('収入額')).toBeLessThan(html.indexOf('所得額'));
  expect(html).toContain('¥0');
  expect(html).toContain('<td class="num"></td>');
  expect(html).toContain('固定済み');
  expect(html).toContain('S27');
  expect(html).toContain('2026-12-18');
  expect(html).toContain('登録データに基づく申告準備資料です。転記前に帳簿・証明書・対象年分の公式様式と照合してください');
  expect(html).not.toMatch(/<(input|button|form)/);
});
it('年切替後に旧年分の応答を表示しない', async () => {
  const publish = vi.fn();
  const fail = vi.fn();
  let resolveOld!: (v: unknown) => void;
  vi.spyOn(api,'get').mockImplementationOnce(() => new Promise(resolve => { resolveOld = resolve; })).mockResolvedValueOnce(sheet);
  const cancel = loadSheet(2025, publish, fail);
  cancel();
  loadSheet(2026, publish, fail);
  await Promise.resolve();
  resolveOld({...sheet, year:2025});
  await Promise.resolve();
  expect(publish).toHaveBeenCalledTimes(1);
  expect(publish).toHaveBeenCalledWith(sheet);
});

it('正規URLから申告準備と指定年を初回描画で選択する', async () => {
  const { StaticRouter } = await import('react-router-dom/server');
  const { TaxReportPage } = await import('../src/pages/TaxReportPage.js');
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: vi.fn() } });
  try {
    const html = renderToStaticMarkup(createElement(StaticRouter,
      {location: '/work/tax/report?tab=filing-sheet&year=2000'}, createElement(TaxReportPage)));
    expect(html).toContain('id="tax-panel-filing-sheet"');
    expect(html).toContain('value="2000" selected=""');
    expect(html).not.toContain('id="tax-panel-annual"');
  } finally {
    vi.unstubAllGlobals();
  }
});
