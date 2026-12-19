import * as React from 'react';
import * as Router from 'react-router-dom';
import * as agenda from '../src/lib/agenda.js';
import { EntryDrawer } from '../src/components/Drawer.js';
import { FilingForm } from '../src/pages/AttachmentInboxView.js';
import { DashboardPage } from '../src/pages/DashboardPage.js';
import { Promotions } from '../src/pages/ExpensesPage.js';
import { api } from '../src/api.js';
import { accountToForm, exclusionRequest, type BankAccount, type ClassificationRule } from '../src/lib/wave11.js';
import { ExportView } from '../src/pages/AccountingExportPage.js';
import { ExportDiffPanel } from '../src/pages/ExportDiffPanel.js';
import { BankAccountsPanel, ImportCard } from '../src/pages/bank/BankAccountsPanel.js';
import { BankRulesPanel } from '../src/pages/bank/BankRulesPanel.js';
import { BankStagingPanel, loadRows } from '../src/pages/bank/BankStagingPanel.js';

import { ConfirmDialog } from '../src/components/ConfirmDialog.js';
import { BankTransactionsPanel } from '../src/pages/bank/BankTransactionsPanel.js';
import { readFileSync } from 'node:fs';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { matchRoutes } from 'react-router-dom';
import { StaticRouter } from 'react-router-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App.js';
import { ClosingOverridePrompt } from '../src/components/ClosingOverridePrompt.js';
import {
  allowedActions, buildAccountBody, buildRuleBody, closeBody, confirmSummary, diffPending, monthEnded,
  needsPassphrase, periodBlock, periodEnded, reopenBody, sumCounts, summarizeDeductions,
  summarizeWithholding, totalAmount, unresolvedBadges, validateReason, withOverride, yearEnded,
  type AccountForm, type ClosingPeriod, type DeductionRow, type ExportDiffResponse, type PackInputs,
  type ReceivedWithholdingReport, type RuleForm,
} from '../src/lib/wave11.js';
import { buildExtraRoutes, findWorkspace } from '../src/lib/workspaces.js';
import { BankReconciliationPage } from '../src/pages/BankReconciliationPage.js';
import { PackV2, TaxFilingSheetPanel } from '../src/pages/TaxFilingSheetPanel.js';

vi.mock('react-router-dom', async importOriginal => ({ ...await importOriginal<typeof Router>() }));

const today = '2026-03-01';
const bankPath = '/work/sales/reconciliation';
const noop = () => {};

function closingPeriod(
  kind: ClosingPeriod['kind'], key: string, status: ClosingPeriod['status'],
): ClosingPeriod {
  return {
    kind, key, status, effectiveStatus: status, closedAt: null, reopenedAt: null,
    reopenReason: null, reopenTrigger: null, counts: { stagedReconciliations: 0, unmatchedDeposits: 0 },
  };
}

describe('期間締めと上書き', () => {
  it.each([
    ['', '理由を入力してください。'],
    [' \t\r\n　', '理由を入力してください。'],
    ['訂正\n理由', '理由に改行などの制御文字は使えません。'],
    ['訂正\u007f理由', '理由に改行などの制御文字は使えません。'],
    ['𠮷'.repeat(201), '理由は200文字以内で入力してください。'],
  ])('無効な理由 %j を拒否する', (raw, message) => {
    expect(validateReason(raw)).toEqual({ ok: false, message });
  });

  it.each(['訂', '𠮷'.repeat(200)])('前後の空白を除いた1〜200文字を受け付ける (%j)', (value) => {
    expect(validateReason(`　 ${value} \n`)).toEqual({ ok: true, value });
  });

  it('月末・年末の当日まで期間内とし、翌日から終了扱いにする', () => {
    expect(monthEnded('2024-02', '2024-02-29')).toBe(false);
    expect(monthEnded('2024-02', '2024-03-01')).toBe(true);
    expect(yearEnded('2025', '2025-12-31')).toBe(false);
    expect(yearEnded('2025', '2026-01-01')).toBe(true);
    expect(periodEnded({ kind: 'month', key: '2026-02' }, today)).toBe(true);
    expect(periodEnded({ kind: 'month', key: '2026-03' }, today)).toBe(false);
    expect(periodEnded({ kind: 'year', key: '2026' }, today)).toBe(false);
    expect(periodEnded({ kind: 'year', key: '2025' }, today)).toBe(true);
  });

  it.each([
    ['open', ['soft', 'hard']],
    ['reopened', ['soft', 'hard']],
    ['soft_closed', ['hard', 'reopen']],
    ['hard_locked', ['reopen']],
  ] as const)('終了月の状態 %s に応じて操作を選べる', (status, actions) => {
    expect(allowedActions(closingPeriod('month', '2026-02', status), 'open', today)).toEqual(actions);
  });

  it('未終了期間と年次確定締め配下の月への操作を制限する', () => {
    expect(allowedActions(closingPeriod('month', '2026-03', 'open'), 'open', today)).toEqual([]);
    expect(allowedActions(closingPeriod('month', '2026-04', 'open'), 'open', today)).toEqual([]);
    expect(allowedActions(closingPeriod('year', '2026', 'open'), 'open', today)).toEqual([]);
    expect(allowedActions(closingPeriod('month', '2025-12', 'soft_closed'), 'hard_locked', today)).toEqual([]);
    expect(allowedActions(closingPeriod('year', '2025', 'hard_locked'), 'hard_locked', today)).toEqual(['reopen']);
  });

  it('年次の確定締め解除でパスフレーズを要求する', () => {
    expect(needsPassphrase({ kind: 'year', status: 'hard_locked' })).toBe(true);
    expect(needsPassphrase({ kind: 'year', status: 'soft_closed' })).toBe(false);
    expect(needsPassphrase({ kind: 'month', status: 'hard_locked' })).toBe(false);
  });

  it('確認フラグと入力済みの任意項目を締め・解除の本文に入れる', () => {
    expect(closeBody('soft', ' \n ')).toStrictEqual({ confirm: true, mode: 'soft' });
    expect(closeBody('hard', ' 照合済み ')).toStrictEqual({ confirm: true, mode: 'hard', note: '照合済み' });
    expect(reopenBody('転記訂正', '')).toStrictEqual({ confirm: true, reason: '転記訂正' });
    expect(reopenBody('転記訂正', ' synthetic passphrase ')).toStrictEqual({
      confirm: true, reason: '転記訂正', passphrase: ' synthetic passphrase ',
    });
  });

  it('仮締めと確定締めを直接エラー・一括処理の失敗内訳から識別する', () => {
    const soft = [{ kind: 'month', key: '2026-02', status: 'soft_closed' }];
    const hard = [{ kind: 'year', key: '2025', status: 'hard_locked' }];
    expect(periodBlock({ data: { error: 'period_soft_closed', overrideRequired: true, periods: soft } }))
      .toEqual({ overrideRequired: true, locked: false, periods: soft });
    expect(periodBlock({ data: { error: 'period_soft_closed' } }))
      .toEqual({ overrideRequired: false, locked: false, periods: [] });
    expect(periodBlock({ data: { error: 'reconciliation_confirm_failed', failures: [
      { code: 'reconciliation_stale' },
      { code: 'period_locked', overrideRequired: true, periods: hard },
    ] } })).toEqual({ overrideRequired: false, locked: true, periods: hard });
    expect(periodBlock(new Error('読み込み失敗'))).toBeNull();
    expect(periodBlock({ data: { error: 'reconciliation_stale', overrideRequired: true } })).toBeNull();
  });

  it('上書き確認を本文の最上位に追加し、元の本文を保持する', () => {
    const body = { items: [{ id: 1, stageDigest: 'synthetic' }] };
    expect(withOverride(body, '記帳内容を訂正')).toStrictEqual({
      items: [{ id: 1, stageDigest: 'synthetic' }],
      closingOverride: { confirm: true, reason: '記帳内容を訂正' },
    });
    expect(body).toStrictEqual({ items: [{ id: 1, stageDigest: 'synthetic' }] });
  });
});

const deductions: DeductionRow[] = [
  { id: 1, label: '受領済みの控除', paidAmount: 2000, deductibleAmount: 1500, certificateReceivedFlag: true },
  { id: 2, label: '未受領の控除', paidAmount: 0, deductibleAmount: null, certificateReceivedFlag: false },
];

const reports: ReceivedWithholdingReport[] = [
  {
    id: 1, payerName: '合成支払元A', reportedWithholdingTax: 1000, accrual: { gross: 10000, withholding: 900 },
    cash: { gross: 5000, withholding: 450 }, reconciliationStatus: 'pending', liveStatus: 'discrepancy',
  },
  {
    id: 2, payerName: '合成支払元B', reportedWithholdingTax: 0, accrual: { gross: 0, withholding: 0 },
    cash: { gross: 0, withholding: 0 }, reconciliationStatus: 'pending', liveStatus: 'matched',
  },
  {
    id: 3, payerName: '合成支払元C', reportedWithholdingTax: 200, accrual: null, cash: null,
    reconciliationStatus: 'resolved', liveStatus: 'pending',
  },
];

const diff: ExportDiffResponse = {
  format: 'standard_journal', from: '2026-01-01', to: '2026-12-31', digest: 'synthetic',
  summary: { unexported: 2, changed: 3, removed: 4, exported: 20 }, journals: [], warnings: [],
};

const pack: PackInputs = {
  year: 2026, today, diff, deductions, sheetNeedsReview: 4,
  withholding: summarizeWithholding(reports, [{ id: 1, employerName: '合成勤務先', withheldIncomeTax: 600 }]),
  closing: {
    year: closingPeriod('year', '2026', 'open'),
    months: [
      { ...closingPeriod('month', '2026-01', 'reopened'), counts: { stagedReconciliations: 1, unmatchedDeposits: 3 } },
      { ...closingPeriod('month', '2026-02', 'open'), effectiveStatus: 'soft_closed' },
      { ...closingPeriod('month', '2026-03', 'open'), counts: { stagedReconciliations: 2, unmatchedDeposits: 1 } },
      closingPeriod('month', '2026-04', 'open'),
    ],
  },
};

describe('申告準備と承認の集計', () => {
  it('支払元ごとに照合額を保ち、0円・未取得・確認済みを区別する', () => {
    expect(pack.withholding).toEqual({
      rows: [
        { key: 'report:1', payer: '合成支払元A', reported: 1000, accrual: 900, cash: 450, diff: 100, status: 'discrepancy' },
        { key: 'report:2', payer: '合成支払元B', reported: 0, accrual: 0, cash: 0, diff: 0, status: 'matched' },
        { key: 'report:3', payer: '合成支払元C', reported: 200, accrual: null, cash: null, diff: null, status: 'pending' },
      ],
      salaryRows: [{ key: 'slip:1', payer: '合成勤務先', withheld: 600 }],
      reportedTotal: 1200, accrualTotal: 900, salaryTotal: 600, unresolved: 1,
    });
    expect(summarizeWithholding([], [])).toEqual({
      rows: [], salaryRows: [], reportedTotal: 0, accrualTotal: 0, salaryTotal: 0, unresolved: 0,
    });
  });

  it('金額にかかわらず控除証明書の受領状況を数える', () => {
    expect(summarizeDeductions(deductions)).toEqual({ total: 2, received: 1, missing: 1 });
    expect(summarizeDeductions([])).toEqual({ total: 0, received: 0, missing: 0 });
  });

  it('工程別に未解決件数を数え、月次締めは終了済みの実効状態で判定する', () => {
    expect(unresolvedBadges(pack).map(({ id, count, href }) => [id, count, href])).toEqual([
      ['bank', 7, bankPath],
      ['closing', 1, '/work/accounting/export?tab=closing&year=2026'],
      ['export', 9, '/work/accounting/export?tab=diff&year=2026'],
      ['deduction', 1, '/work/tax/report?tab=reserve&year=2026'],
      ['withholding', 1, '/work/tax/report?tab=filing-sheet&year=2026'],
      ['sheet', 4, '/work/tax/report?tab=filing-sheet&year=2026'],
    ]);
    const unavailable = { ...pack, closing: null, diff: null, deductions: null, withholding: null, sheetNeedsReview: null };
    const empty = {
      ...pack, closing: { year: closingPeriod('year', '2026', 'open'), months: [] },
      diff: { ...diff, summary: { unexported: 0, changed: 0, removed: 0, exported: 20 } },
      deductions: [], withholding: summarizeWithholding([], []), sheetNeedsReview: 0,
    };
    expect(unresolvedBadges(unavailable).map((badge) => badge.count)).toEqual([null, null, null, null, null, null]);
    expect(unresolvedBadges(empty).map((badge) => badge.count)).toEqual([0, 0, 0, 0, 0, 0]);
  });

  it('月次件数・出力対象件数・承認金額をそれぞれ合算する', () => {
    expect(sumCounts(pack.closing!.months)).toEqual({ staged: 3, unmatched: 4 });
    expect(sumCounts([])).toEqual({ staged: 0, unmatched: 0 });
    expect(diffPending(diff.summary)).toBe(9);
    expect(diffPending({ unexported: 0, changed: 0, removed: 0, exported: 20 })).toBe(0);

    const lines = [{ amount: 1200 }, { amount: 0 }, { amount: 34 }];
    expect(totalAmount(lines)).toBe(1234);
    expect(totalAmount([])).toBe(0);
    expect(confirmSummary(lines)).toEqual([
      '3件', '入金合計 1,234円', '承認すると入金記録が作成されます(後から取消できます)',
    ]);
    expect(confirmSummary([]).slice(0, 2)).toEqual(['0件', '入金合計 0円']);
  });
});

const account: AccountForm = {
  name: ' 合成口座 ', bankName: ' 合成銀行 ', branchName: ' ', accountType: 'ordinary', accountLast4: ' 0072 ',
  headerRow: ' 1 ', encoding: 'cp932', amountMode: 'split', bookedOn: ' 日付 ', description: ' 摘要 ',
  deposit: ' 入金 ', withdrawal: ' ', signedAmount: ' 金額 ', balance: ' 残高 ',
};

describe('口座CSVプロファイル', () => {
  it.each([
    [{ name: ' ' }, '口座名を入力してください。'],
    [{ accountLast4: '123' }, '口座番号の下4桁は数字4桁で入力してください。'],
    [{ accountLast4: '12a4' }, '口座番号の下4桁は数字4桁で入力してください。'],
    ...['0', '101', '1.5', 'abc'].map((headerRow) =>
      [{ headerRow }, '見出し行は1〜100の整数で入力してください。'] as const),
    [{ bookedOn: ' ' }, '日付列と摘要列の見出し名を入力してください。'],
    [{ description: ' ' }, '日付列と摘要列の見出し名を入力してください。'],
    [{ deposit: ' ', withdrawal: '' }, '入金列か出金列の少なくとも一方を入力してください。'],
    [{ amountMode: 'signed', signedAmount: ' ' }, '符号付き金額の列名を入力してください。'],
  ] as const)('無効な口座フォーム %j を拒否する', (fields, message) => {
    expect(buildAccountBody({ ...account, ...fields })).toEqual({ ok: false, message });
  });

  it('見出しや口座名を正規化し、入金列だけで登録できる', () => {
    expect(buildAccountBody(account)).toStrictEqual({
      ok: true, body: {
        name: '合成口座', bankName: '合成銀行', branchName: undefined, accountType: 'ordinary', accountLast4: '0072',
        csvProfile: {
          headerRow: 1, encoding: 'cp932',
          columns: { bookedOn: '日付', description: '摘要', deposit: '入金', withdrawal: undefined, balance: '残高' },
        },
      },
    });
  });

  it('見出し行の上限を受け付け、符号付き方式では選択した金額列を送る', () => {
    expect(buildAccountBody({ ...account, headerRow: '100', amountMode: 'signed', accountLast4: '' }, false))
      .toStrictEqual({
        ok: true, body: {
          name: '合成口座', bankName: '合成銀行', branchName: undefined, accountType: 'ordinary', accountLast4: undefined,
          csvProfile: {
            headerRow: 100, encoding: 'cp932',
            columns: { bookedOn: '日付', description: '摘要', signedAmount: '金額', balance: '残高' },
          },
          archived: false,
        },
      });
  });
});

const rule: RuleForm = {
  name: ' 合成ルール ', pattern: ' 𠮷社 ', matchType: 'prefix', direction: 'in', priority: ' ',
  action: 'customer', customerId: '7', excludeReason: 'interest', bankAccountId: '3',
  amountMin: ' 0 ', amountMax: ' ', enabled: true,
};

describe('銀行明細の分類ルール', () => {
  it.each([
    [{ name: ' ' }, 'ルール名を入力してください。'],
    [{ pattern: ' 𠮷 ' }, '照合する文字列は2文字以上で入力してください。'],
    ...['-1', '10000', '1.5', 'abc'].map((priority) =>
      [{ priority }, '優先度は0〜9999の整数で入力してください。'] as const),
    [{ amountMin: '-1' }, '金額の範囲は0以上の整数で入力してください。'],
    [{ amountMax: '1.5' }, '金額の範囲は0以上の整数で入力してください。'],
    [{ amountMin: '1001', amountMax: '1000' }, '金額の下限が上限を超えています。'],
    [{ customerId: '' }, '提案する顧客を選んでください。'],
    [{ action: 'exclude', excludeReason: '' }, '除外の理由を選んでください。'],
  ] as const)('無効な分類ルール %j を拒否する', (fields, message) => {
    expect(buildRuleBody({ ...rule, ...fields })).toEqual({ ok: false, message });
  });

  it('顧客ルールの文字列・数値・空欄を正規化する', () => {
    expect(buildRuleBody(rule)).toStrictEqual({
      ok: true, body: {
        name: '合成ルール', pattern: '𠮷社', matchType: 'prefix', direction: 'in', priority: 100,
        action: 'customer', customerId: 7, excludeReason: null, bankAccountId: 3,
        amountMin: 0, amountMax: null, enabled: true,
      },
    });
  });

  it.each(['0', '9999'])('除外ルールで優先度 %s と上下限が同額の条件を受け付ける', (priority) => {
    expect(buildRuleBody({ ...rule, action: 'exclude', priority, bankAccountId: '', amountMax: '0', enabled: false }))
      .toStrictEqual({
        ok: true, body: {
          name: '合成ルール', pattern: '𠮷社', matchType: 'prefix', direction: 'in', priority: Number(priority),
          action: 'exclude', customerId: null, excludeReason: 'interest', bankAccountId: null,
          amountMin: 0, amountMax: 0, enabled: false,
        },
      });
  });
});

describe('ワークスペースと静的描画', () => {
  afterEach(() => { vi.unstubAllGlobals(); });

  it('銀行消込の正規ルートを売上・請求に収容し、サイドバーを12項目に保つ', () => {
    const page = createElement(BankReconciliationPage);
    const routes = buildExtraRoutes({ [bankPath]: page });
    expect(matchRoutes(routes, bankPath)?.at(-1)?.route.element).toBe(page);
    expect(findWorkspace(bankPath)).toMatchObject({ id: 'sales', label: '売上・請求' });

    vi.stubGlobal('document', { documentElement: { getAttribute: () => 'light' } });
    const html = renderToStaticMarkup(createElement(StaticRouter, { location: bankPath }, createElement(App)));
    const sidebar = html.match(/<nav aria-label="メインメニュー"[^>]*>(.*?)<\/nav>/)?.[1] ?? '';
    const items = sidebar.match(/<a [^>]*>.*?<\/a>/g) ?? [];
    expect(items).toHaveLength(12);
    expect(items.filter((item) => item.includes('aria-current='))).toEqual([
      expect.stringContaining('<span>売上・請求</span>'),
    ]);
    expect(sidebar).not.toContain(bankPath);
    const extra = html.match(/<nav[^>]*aria-label="売上・請求の追加画面"[^>]*>(.*?)<\/nav>/)?.[1];
    expect(extra).toMatch(/<a(?=[^>]*aria-current="page")(?=[^>]*href="\/work\/sales\/reconciliation")[^>]*>銀行消込<\/a>/);
  });

  it('仮締めでは理由入力と再実行を表示する', () => {
    const html = renderToStaticMarkup(createElement(ClosingOverridePrompt, {
      block: { locked: false, overrideRequired: true, periods: [{ kind: 'month', key: '2026-02', status: 'soft_closed' }] },
      busy: false, onRetry: noop, onCancel: noop, year: 2026,
    }));
    expect(html).toContain('role="alert"');
    expect(html).toContain('2026年2月');
    expect(html).toContain('maxLength="200"');
    expect(html).toContain('理由を残して再実行');
    expect(html).not.toContain('締めの画面を開く');
  });

  it('確定締めでは締め画面へのリンクを表示する', () => {
    const prompt = createElement(ClosingOverridePrompt, {
      block: { locked: true, overrideRequired: false, periods: [{ kind: 'year', key: '2025', status: 'hard_locked' }] },
      busy: false, onRetry: noop, onCancel: noop, year: 2025,
    });
    const html = renderToStaticMarkup(createElement(StaticRouter, { location: bankPath }, prompt));
    expect(html).toContain('確定締めの期間です');
    expect(html).toContain('href="/work/accounting/export?tab=closing&amp;year=2025"');
    expect(html).not.toMatch(/<input\b|理由を残して再実行/);
  });

  it('転記シートの初期状態と申告準備パックのリンク・受領状況を表示する', () => {
    const initial = renderToStaticMarkup(createElement(TaxFilingSheetPanel, { year: 2026 }));
    expect(initial).toContain('id="tax-panel-filing-sheet"');
    expect(initial).toContain('aria-labelledby="tax-tab-filing-sheet"');
    expect(initial).toContain('role="status">読み込み中…');

    const html = renderToStaticMarkup(createElement(PackV2, { data: pack, sheetNeedsReview: null, today }));
    expect(html).toContain(`href="${bankPath}"`);
    expect(html).toContain('href="/work/accounting/export?tab=diff&amp;year=2026"');
    expect(html).toContain('badge badge-warn">7件');
    expect(html).toContain('badge badge-muted">取得不可');
    expect(html).toContain('1 / 2件 受領');
    expect(html).toContain('合成支払元B');
    expect(html).toContain('合成勤務先(給与・源泉徴収票)');
    expect(html).not.toMatch(/<(input|button|form)\b/);
  });

  it('デスクトップの銀行消込で5タブを表示し、未消込の明細を初期選択する', () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: vi.fn() } });
    const html = renderToStaticMarkup(createElement(BankReconciliationPage));
    expect(html).toContain('<h1>銀行消込</h1>');
    expect(html).toContain('aria-label="銀行消込の画面"');
    expect([...html.matchAll(/<button[^>]*role="tab"[^>]*>(.*?)<\/button>/g)].map((match) => match[1]))
      .toEqual(['未消込の明細', '承認待ち・消込済み', 'プラットフォーム精算', '口座・CSV取込', '分類ルール']);
    expect(html).toMatch(/id="bank-tab-unmatched"[^>]*aria-selected="true"/);
    expect(html).toContain('id="bank-panel-unmatched" aria-labelledby="bank-tab-unmatched"');
    expect(html).toContain('role="status">読み込み中…');
  });

  it('デスクトップ環境外では銀行消込の利用条件を表示する', () => {
    const html = renderToStaticMarkup(createElement(BankReconciliationPage));
    expect(html).toContain('<h1>銀行消込</h1>');
    expect(html).toContain('デスクトップアプリで利用できます。');
    expect(html).not.toContain('role="tablist"');
  });

  // 初期SSRに現れないフォームや状態も、ソースを検査してカバーする。
  it.each([
    'components/ClosingOverridePrompt.tsx',
    'pages/TaxFilingSheetPanel.tsx',
    'pages/BankReconciliationPage.tsx',
    'pages/bank/BankAccountsPanel.tsx',
    'pages/bank/BankTransactionsPanel.tsx',
    'pages/bank/BankStagingPanel.tsx',
    'pages/bank/BankRulesPanel.tsx',
    'pages/ClosingPanel.tsx',
    'pages/ExportDiffPanel.tsx',
  ])('%s はインラインのスタイルオブジェクトを使わない', (path) => {
    const source = readFileSync(new URL(`../src/${path}`, import.meta.url), 'utf8');
    expect(source).not.toMatch(/\bstyle\s*=\s*\{\s*\{/);
  });
});

// React の元の関数を保持し、操作テストの間だけ spy を設定可能にする。
vi.mock('react', async (original) => ({ ...await original<typeof React>() }));

const syntheticAccount: BankAccount = {
  id: 1, name: '合成口座', accountType: 'ordinary', bankName: null, branchName: null, accountLast4: null, archived: false,
  csvProfile: { headerRow: 1, encoding: 'auto', columns: {
    bookedOn: '日付', description: '摘要', deposit: '振込額', withdrawal: null, signedAmount: null, balance: null,
  } },
};

describe('Wave 11 の入力境界と復帰', () => {
  it('除外解除には理由を要求し、その他は空白だけのメモも拒否する', () => {
    expect(exclusionRequest(7, 'excluded', '', '訂正').ok).toBe(false);
    expect(exclusionRequest(7, 'excluded', 'other', '　').ok).toBe(false);
    expect(exclusionRequest(7, 'excluded', 'other', ' 訂正 ')).toStrictEqual({
      ok: true, path: '/api/bank/transactions/7/include', body: { reason: 'other', note: '訂正' },
    });
    expect(exclusionRequest(8, 'excluded', 'interest', '')).toStrictEqual({
      ok: true, path: '/api/bank/transactions/8/include', body: { reason: 'interest' },
    });
    expect(exclusionRequest(7, 'unmatched', 'interest', '')).toMatchObject({ path: '/api/bank/transactions/7/exclude' });
  });

  it.each(['2025', '2025-12'])('別年の確定締め %s を仮締めより優先して開く', (key) => {
    const prompt = createElement(ClosingOverridePrompt, {
      block: { locked: true, overrideRequired: false, periods: [
        { kind: 'year', key: '2024', status: 'soft_closed' },
        { kind: key.length === 4 ? 'year' : 'month', key, status: 'hard_locked' },
      ] }, year: 2026, busy: false, onRetry: noop, onCancel: noop,
    });
    expect(renderToStaticMarkup(createElement(StaticRouter, { location: bankPath }, prompt)))
      .toContain('tab=closing&amp;year=2025');
  });

  it.each([null, undefined])('出金列が %s の口座をアーカイブ・復帰しても入金列だけを送る', (withdrawal) => {
    const a = structuredClone(syntheticAccount);
    if (withdrawal === undefined) Reflect.deleteProperty(a.csvProfile.columns, 'withdrawal');
    for (const archived of [true, false]) {
      const form = accountToForm(a);
      expect(form.withdrawal).toBe('');
      const result = buildAccountBody(form, archived);
      expect(result).toMatchObject({ ok: true, body: { archived, csvProfile: { columns: { deposit: '振込額' } } } });
      expect(JSON.stringify(result)).not.toContain('withdrawal');
      a.archived = archived;
    }
    expect(accountToForm(null).withdrawal).toBe('出金金額');
  });

  it.each(['amountMin', 'amountMax'])('%s を整数のまま検証する', (field) => {
    for (const raw of ['9007199254740992', '9007199254740993', '9007199254740991.1', '1e3', '0xff']) {
      expect(buildRuleBody({ ...rule, [field]: raw }).ok).toBe(false);
    }
    expect(buildRuleBody({ ...rule, [field]: ' 9007199254740991 ' }))
      .toMatchObject({ ok: true, body: { [field]: Number.MAX_SAFE_INTEGER } });
  });

  it('理由中の C0・DEL・C1 制御文字をすべて拒否する', () => {
    for (let n = 0; n <= 0x9f; n++) {
      if (n < 32 || n >= 127) expect(validateReason('前' + String.fromCharCode(n) + '後').ok).toBe(false);
    }
    expect(validateReason('前\u00a0後').ok).toBe(true);
  });

  it('科目編集も帳面のクラスを使う', () => {
    expect(readFileSync(new URL('../src/pages/AccountingExportPage.tsx', import.meta.url), 'utf8'))
      .not.toMatch(/\bstyle\s*=\s*\{\s*\{/);
  });
});

// Node 環境でパネル単体のイベントを実行する。再描画ごとに状態と ref を保持し、
// 依存値が変わった effect は前回の cleanup 後に実行する。
function panel(render: () => React.ReactElement) {
  const slots: unknown[] = [];
  const effects = new Map<number, { deps?: React.DependencyList; cleanup?: void | (() => void) }>();
  let index = 0;
  const pending: (() => void)[] = [];
  vi.spyOn(React, 'useState').mockImplementation((initial?: unknown) => {
    const i = index++;
    if (!(i in slots)) slots[i] = typeof initial === 'function' ? initial() : initial;
    return [slots[i], (value: unknown) => { slots[i] = typeof value === 'function' ? value(slots[i]) : value; }];
  });
  vi.spyOn(React, 'useRef').mockImplementation((initial: unknown) => {
    const i = index++;
    return (slots[i] ??= { current: initial }) as React.MutableRefObject<unknown>;
  });
  const effect = (fn: React.EffectCallback, deps?: React.DependencyList) => {
    const i = index++;
    const prev = effects.get(i);
    if (deps && prev?.deps && deps.every((v, j) => Object.is(v, prev.deps?.[j]))) return;
    pending.push(() => { prev?.cleanup?.(); effects.set(i, { deps, cleanup: fn() }); });
  };
  vi.spyOn(React, 'useLayoutEffect').mockImplementation(effect);
  vi.spyOn(React, 'useEffect').mockImplementation(effect);
  return () => {
    let tree: React.ReactElement;
    do {
      index = 0;
      tree = render();
      if (!pending.length) break;
      pending.splice(0).forEach((run) => run());
    } while (true);
    const nodes: React.ReactElement[] = [];
    function walk(node: React.ReactNode) {
      React.Children.forEach(node, (child) => {
        if (!React.isValidElement<{ children?: React.ReactNode }>(child)) return;
        nodes.push(child);
        walk(child.props.children);
      });
    }
    walk(tree);
    return {
      keyFor: (name: string) => nodes.find(({ props }) => name in props)?.key,
      withProp: (name: string) => nodes.find(({ props }) => name in props)?.props,
      find: (label: string) => nodes.find(({ props }) => props.children === label || props['aria-label'] === label)?.props,
      byType: (type: React.ElementType) => nodes.filter((n) => n.type === type).map((n) => n.props),
      html: () => renderToStaticMarkup(tree),
    };
  };
}

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
const softError = { data: { error: 'period_soft_closed', overrideRequired: true, periods: [
  { kind: 'month', key: '2025-01', status: 'soft_closed' },
] } };

describe('Wave 11 の操作と非同期応答', () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

  it('201件目の詳細だけを取得し、最終行取消後は存在するページに戻す', async () => {
    const list = Array.from({ length: 201 }, (_, i) => ({ id: i + 1 }));
    const get = vi.spyOn(api, 'get').mockResolvedValueOnce(list)
      .mockResolvedValueOnce({ id: 201, bankTransactionId: 901 }).mockResolvedValueOnce({ id: 901 });
    expect(await loadRows('confirmed', 200)).toMatchObject({ total: 201, offset: 200, rows: [{ recon: { id: 201 }, tx: { id: 901 } }] });
    expect(get.mock.calls.map(([path]) => path)).toEqual(['/api/bank/reconciliations?status=confirmed',
      '/api/bank/reconciliations/201', '/api/bank/transactions/901']);
    get.mockResolvedValueOnce([]);
    expect(await loadRows('confirmed', 200)).toEqual({ total: 0, offset: 0, rows: [] });
  });

  it('除外された明細から解除フォームを開き、対象を切り替えると入力を引き継がない', async () => {
    vi.spyOn(api, 'get').mockResolvedValue({ total: 2, items: [7, 8].map((id) => ({
      id, matchStatus: 'excluded', direction: 'in', amount: 300, description: '合成明細',
    })) });
    const view = panel(() => BankTransactionsPanel({ accounts: [], customers: [], revision: 0, onChanged: noop, onMakeRule: noop }));
    view(); await settle();
    const buttons = () => view().byType('button').filter((p) => p.children === '除外解除');
    buttons()[0].onClick();
    expect(view().withProp('tx').tx.id).toBe(7);
    const key = view().keyFor('tx');
    buttons()[1].onClick();
    expect(view().withProp('tx').tx.id).toBe(8);
    expect(view().keyFor('tx')).not.toBe(key);
    expect(view().html()).toContain('除外を解除する');
  });

  it('個別選択・全選択・再読込で承認の上書き確認を破棄する', async () => {
    let revision = 0;
    vi.spyOn(api, 'get').mockImplementation(async (path) => {
      if (path.endsWith('status=staged')) return [{ id: 1 }, { id: 2 }];
      if (path.endsWith('status=confirmed')) return [];
      return { id: Number(path.slice(-1)), digest: '合成', bankTransactionId: null, lines: [] };
    });
    const post = vi.spyOn(api, 'post').mockRejectedValue(softError);
    const view = panel(() => BankStagingPanel({ revision, year: 2026, onChanged: noop }));
    view(); await settle();
    const request = async () => {
      view().byType(ConfirmDialog)[0].onConfirm(); await settle();
      expect(view().byType(ClosingOverridePrompt)).toHaveLength(1);
    };
    view().find('消込#1を選択').onChange();
    await request();
    view().find('消込#2を選択').onChange();
    expect(view().byType(ClosingOverridePrompt)).toHaveLength(0);
    await request();
    view().find('すべて選択').onChange({ target: { checked: false } });
    expect(view().byType(ClosingOverridePrompt)).toHaveLength(0);
    view().find('消込#2を選択').onChange();
    await request();
    revision++; view(); await settle();
    expect(view().byType(ClosingOverridePrompt)).toHaveLength(0);
    expect(post).toHaveBeenCalledTimes(3);
  });

  it('次ページの201件目を理由付きで取り消せる', async () => {
    vi.spyOn(api, 'get').mockImplementation(async (path) => {
      if (path.endsWith('status=staged')) return [];
      if (path.endsWith('status=confirmed')) return Array.from({ length: 201 }, (_, i) => ({ id: i + 1 }));
      return { id: Number(path.split('/').pop()), bankTransactionId: null, lines: [] };
    });
    const post = vi.spyOn(api, 'post').mockResolvedValue({});
    const view = panel(() => BankStagingPanel({ revision: 0, year: 2026, onChanged: noop }));
    view(); await settle();
    view().find('次へ').onClick(); view(); await settle();
    expect(view().find('次へ').disabled).toBe(true);
    expect(view().find('前へ').disabled).toBe(false);
    view().find('取消').onClick();
    view().byType('input')[0].onChange({ target: { value: ' 入金訂正 ' } });
    view().find('取り消す').onClick(); await settle();
    expect(post).toHaveBeenCalledWith('/api/bank/reconciliations/201/void', { confirm: true, reason: '入金訂正' });
  });

  it.each(['承認', '破棄'])('承認待ち201件を200件ずつ表示し、次ページの行を%sできる', async (action) => {
    let revision = 0;
    let list = Array.from({ length: 201 }, (_, i) => ({ id: i + 1 }));
    vi.spyOn(api, 'get').mockImplementation(async (path) => {
      if (path.startsWith('/api/bank/withdrawal-reconciliations')) return { items: [] };
      if (path.endsWith('status=staged')) return list;
      if (path.endsWith('status=confirmed')) return [];
      return { id: Number(path.split('/').pop()), digest: '合成', bankTransactionId: null, lines: [] };
    });
    const post = vi.spyOn(api, 'post').mockImplementation(async () => { list = list.slice(0, -1); });
    const view = panel(() => BankStagingPanel({ revision, year: 2026, onChanged: () => { revision++; } }));
    const rowCount = () => view().byType('button').filter((p) => p.children === '破棄').length;
    view(); await settle();
    expect(rowCount()).toBe(200);
    expect(view().html()).toContain('承認待ち <small>201件</small>');
    expect(view().html()).toContain('1〜200 / 201');
    expect(view().find('前へ').disabled).toBe(true);
    expect(view().find('消込#201を選択')).toBeUndefined();
    view().find('すべて選択').onChange({ target: { checked: true } });
    view().find('次へ').onClick(); view(); await settle();
    expect(rowCount()).toBe(1);
    expect(view().html()).toContain('201〜201 / 201');
    expect(view().find('次へ').disabled).toBe(true);
    expect(view().find('前へ').disabled).toBe(false);
    expect(view().find('消込#201を選択').checked).toBe(false);
    if (action === '承認') {
      view().find('消込#201を選択').onChange();
      const approve = view().byType('button').find((p) => Array.isArray(p.children) && p.children.includes('件を承認'));
      approve.onClick();
      expect(view().byType(ConfirmDialog)[0].open).toBe(true);
      view().byType(ConfirmDialog)[0].onConfirm();
      await settle();
      expect(post).toHaveBeenCalledWith('/api/bank/reconciliations/confirm', { confirm: true, items: [{ id: 201, digest: '合成' }] });
    } else {
      view().find('破棄').onClick(); await settle();
      expect(post).toHaveBeenCalledWith('/api/bank/reconciliations/201/discard', {});
    }
    expect(post).toHaveBeenCalledTimes(1);
    view(); await settle(); view(); await settle();
    expect(rowCount()).toBe(200);
    expect(view().html()).toContain('承認待ち <small>200件</small>');
  });

  it.each(['口座', '分類ルール'])('%sは削除を確定したときだけ削除する', async (target) => {
    const bankRule: ClassificationRule = {
      id: 9, name: '合成分類', priority: 0, enabled: true, bankAccountId: null,
      direction: 'in', matchType: 'contains', pattern: '合成',
      amountMin: null, amountMax: null, action: 'customer', customerId: 1, excludeReason: null,
    };
    vi.spyOn(api, 'get').mockResolvedValue([bankRule]);
    const remove = vi.spyOn(api, 'del').mockResolvedValue(undefined);
    const view = panel(() => target === '口座'
      ? BankAccountsPanel({ accounts: [syntheticAccount], reload: noop })
      : BankRulesPanel({ accounts: [], customers: [], prefill: null, onPrefillUsed: noop }));
    const dialog = () => view().byType(ConfirmDialog)[0];
    view(); await settle();
    view().find('削除').onClick();
    expect(dialog()).toMatchObject({
      open: true, danger: true, title: expect.stringContaining(target === '口座' ? syntheticAccount.name : bankRule.name),
    });
    if (target === '口座') expect(dialog().message).toContain('紐づく分類ルールも削除されます');
    expect(remove).not.toHaveBeenCalled();
    dialog().onCancel();
    expect(dialog()).toBeUndefined();
    expect(remove).not.toHaveBeenCalled();
    view().find('削除').onClick();
    dialog().onConfirm(); await settle();
    expect(remove).toHaveBeenCalledTimes(1);
    expect(remove).toHaveBeenCalledWith(target === '口座'
      ? `/api/bank/accounts/${syntheticAccount.id}` : '/api/bank/rules/9');
    expect(dialog()).toBeUndefined();
  });

  it('科目の仮締めは同じ年・科目・本文で上書きし、確定締めは解除へ案内する', async () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: vi.fn() } });
    vi.spyOn(api, 'get').mockResolvedValueOnce({}).mockResolvedValueOnce([{ sourceCategory: 'expense:default', accountName: '合成経費' }]);
    const put = vi.spyOn(api, 'put').mockRejectedValueOnce(softError)
      .mockRejectedValueOnce({ data: { error: 'period_locked', periods: [{ key: '2025', kind: 'year', status: 'hard_locked' }] } });
    const view = panel(() => ExportView({ initial: { year: 2025, tab: 'accounts' } }));
    view(); await settle();
    view().find('編集').onClick();
    const body = { accountName: '合成費', subAccount: null, defaultTaxCategory: 'auto' };
    await view().withProp('save').save(body);
    const prompt = view().byType(ClosingOverridePrompt)[0];
    expect(prompt.block.overrideRequired).toBe(true);
    prompt.onRetry('入力訂正'); await settle();
    const path = '/api/accounting-mappings/expense%3Adefault?year=2025';
    expect(put.mock.calls).toEqual([[path, body], [path, withOverride(body, '入力訂正')]]);
    expect(view().byType(ClosingOverridePrompt)[0].block.locked).toBe(true);
  });

  it('口座を往復しても旧応答を採用せず、文字コード・ファイル変更で取込を無効化する', async () => {
    const accounts = [structuredClone(syntheticAccount), { ...syntheticAccount, id: 2 }];
    const view = panel(() => ImportCard({ accounts, onDone: noop }));
    let finish!: (value: unknown) => void;
    const post = vi.spyOn(api, 'post').mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
      .mockResolvedValue({ rows: [], duplicates: 0 });
    const pick = () => view().byType('input')[0].onChange({ target: { files: [new File(['合成'], 'synthetic.csv')] } });
    const preview = async () => { view().find('内容を確認(取り込まない)').onClick(); await settle(); };
    const disabled = () => view().find('この内容で取り込む').disabled;
    pick(); await preview();
    for (const value of ['2', '1']) view().byType('select')[0].onChange({ target: { value } });
    view(); finish({ rows: [] }); await settle();
    expect(disabled()).toBe(true);
    await preview(); expect(disabled()).toBe(false);
    accounts[0]!.csvProfile.encoding = 'cp932';
    expect(disabled()).toBe(true);
    await preview(); expect(disabled()).toBe(false);
    pick(); expect(disabled()).toBe(true);
    expect(post).toHaveBeenLastCalledWith('/api/bank/accounts/1/import', expect.objectContaining({ encoding: 'cp932', dryRun: true }));
  });

  it('出力形式・年分の変更で全件出力と差分出力のプレビューを消す', async () => {
    let year = 2026;
    let format: ExportDiffResponse['format'] = 'standard_journal';
    vi.spyOn(api, 'get').mockImplementation(async (path) => path.includes('/diff?') ? { ...diff, format } : []);
    const view = panel(() => ExportDiffPanel({ year, format }));
    for (const change of [() => { format = 'freee'; }, () => { year = 2025; }]) {
      view().find('差分を確認').onClick(); await settle();
      expect(view().find('期間内をすべて出力')).toBeDefined();
      change();
      expect(view().find('期間内をすべて出力')).toBeUndefined();
      expect(view().html()).not.toContain('未出力差分のみ出力');
    }
    expect(view().byType('input').map((input) => input.value)).toEqual(['2025-01-01', '2025-12-31']);
  });

  it.each(['形式', '年分'])('バッチ作成の応答前に%sが変わると旧結果を表示しない', async (field) => {
    let year = 2026;
    let format = diff.format;
    let finish!: (value: unknown) => void;
    const response = { batch: { id: 15, filename: 'synthetic.csv' }, csv: '合成', manualActions: [] };
    vi.spyOn(api, 'get').mockImplementation(async (path) => path.includes('/diff?') ? diff : []);
    vi.spyOn(api, 'post').mockImplementation(() => new Promise((resolve) => { finish = resolve; }));
    const save = vi.spyOn(api, 'exportTextFile').mockResolvedValue(null);
    const view = panel(() => ExportDiffPanel({ year, format }));
    view().find('差分を確認').onClick(); await settle();
    view().find('期間内をすべて出力').onClick();
    if (field === '形式') format = 'freee';
    else year = 2025;
    view(); finish(response); await settle();
    expect(view().html()).not.toContain('バッチ#15');
    expect(save).not.toHaveBeenCalled();
    expect(view().find('差分を確認').disabled).toBe(false);
  });

  it('CSV保存の応答前に形式が変わると旧結果を表示しない', async () => {
    let format = diff.format;
    let finish!: (value: string) => void;
    vi.spyOn(api, 'get').mockImplementation(async (path) => path.includes('/diff?') ? diff : []);
    vi.spyOn(api, 'post').mockResolvedValue({
      batch: { id: 15, filename: 'synthetic.csv', journalCount: 2 }, csv: '合成', manualActions: [],
    });
    const save = vi.spyOn(api, 'exportTextFile').mockImplementation(() => new Promise((resolve) => { finish = resolve; }));
    const view = panel(() => ExportDiffPanel({ year: 2026, format }));
    view().find('差分を確認').onClick(); await settle();
    view().find('期間内をすべて出力').onClick(); await settle();
    expect(save).toHaveBeenCalledWith('synthetic.csv', '合成', 'utf8');
    format = 'freee';
    view(); finish('synthetic.csv'); await settle();
    expect(view().html()).not.toContain('2伝票を出力しました');
    expect(view().find('差分を確認').disabled).toBe(false);
  });

  it('差分の期間変更後は遅延応答と取得済み結果を破棄し、保存中止時は履歴からの再保存を案内する', async () => {
    let finish!: (value: unknown) => void;
    const batch = { id: 15, filename: 'synthetic.csv', journalCount: 2, debitTotal: 500, status: 'issued' };
    vi.spyOn(api, 'get').mockResolvedValueOnce([]).mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce(diff).mockResolvedValueOnce(diff).mockResolvedValue([batch]);
    const post = vi.spyOn(api, 'post').mockResolvedValue({ batch, csv: '合成', manualActions: [] });
    vi.spyOn(api, 'exportTextFile').mockResolvedValue(null);
    const view = panel(() => ExportDiffPanel({ year: 2026, format: diff.format }));
    const change = (i: number, value: string) => view().byType('input')[i].onChange({ target: { value } });
    const load = async () => { view().find('差分を確認').onClick(); await settle(); };
    const issue = () => view().find('期間内をすべて出力');
    await load(); change(0, '2026-02-01'); view(); finish(diff); await settle();
    expect(issue()).toBeUndefined();
    change(0, diff.from); await load(); expect(issue()).toBeDefined();
    change(1, '2026-06-30'); expect(issue()).toBeUndefined();
    expect(post).not.toHaveBeenCalled();
    change(1, diff.to); await load(); issue().onClick(); await settle();
    expect(post).toHaveBeenCalledTimes(1);
    const html = view().html();
    expect(html).toContain('バッチ#15は作成済み');
    expect(html).toContain('ファイルは保存されていません');
    expect(html).toContain('出力履歴の「CSV再保存」');
    expect(html).not.toContain('伝票を出力しました');
    await settle(); // バッチ作成後の履歴再取得を待つ
    const save = vi.spyOn(api, 'downloadCsv').mockResolvedValueOnce(null).mockResolvedValueOnce('synthetic.csv');
    view().find('CSV再保存').onClick(); await settle();
    expect(view().html()).toContain('ファイルは保存されていません');
    view().find('CSV再保存').onClick(); await settle();
    expect(save).toHaveBeenLastCalledWith('/api/accounting-export/batches/15/csv', 'synthetic.csv');
    expect(view().html()).toContain('2伝票を出力しました');
    expect(post).toHaveBeenCalledTimes(1);
  });
});

describe('Wave 12/13 の連続入力と画面切替', () => {
  afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); vi.useRealTimers(); });

  it.each([false, true])('仕分け開始時に一度だけフォーカスし、金額エラーは本文だけを表示する（初期busy %s）', initialBusy => {
    vi.useFakeTimers();
    const item = { id: 1, originalFilename: 'synthetic.txt', candidates: { dates: [], amounts: [] } };
    let busy = initialBusy;
    const focus = vi.fn();
    const view = panel(() => {
      const form = FilingForm({ item, busy, resolve: noop });
      const fields = form.props.children[0];
      const select = fields.props.children[0].props.children[1];
      expect(select.type).toBe('select');
      select.ref.current = { focus };
      return form;
    });
    view();
    expect(focus).toHaveBeenCalledTimes(initialBusy ? 0 : 1);
    busy = false;
    view().byType('form')[0].onSubmit({ preventDefault: noop });
    expect(view().byType('p')[0].children).toBe('税込金額は0以上の整数で入力してください。');
    busy = true;
    view();
    busy = false;
    view();
    expect(focus).toHaveBeenCalledTimes(1);
    expect(focus).toHaveBeenCalledWith({ preventScroll: true });
  });

  it.each([false, true])('復元した下書きは編集時だけ送信キーを更新する（編集 %s）', async edited => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: noop } });
    vi.spyOn(Router, 'useBlocker').mockReturnValue({ state: 'unblocked', location: undefined, proceed: undefined, reset: undefined });
    const payload = { form: { amount: '100' }, idempotencyKey: 'original' };
    vi.spyOn(api, 'get').mockResolvedValue({ items: [{ targetId: null, version: 1, payload }] });
    const put = vi.spyOn(api, 'put').mockResolvedValue({ version: 2 });
    const save = vi.fn(async (_key: string) => false);
    let value = { amount: '' };
    const view = panel(() => EntryDrawer({
      kind: 'expense', editing: false, title: '合成経費', children: null, onClose: noop,
      value, restore: form => { value = form; }, save, next: () => ({ amount: '' }),
    }));
    view();
    await settle();
    view().find('復元する').onClick();
    view();
    expect(value).toEqual(payload.form);
    if (edited) value = { amount: '200' };
    const submit = async () => {
      view().byType('form')[0].onSubmit({ preventDefault: noop, nativeEvent: {} });
      await settle();
    };
    await submit();
    const key = save.mock.calls[0][0];
    if (edited) expect(key).not.toBe(payload.idempotencyKey);
    else expect(key).toBe(payload.idempotencyKey);
    expect(put).toHaveBeenCalledWith('/api/drafts/expense/new', { baseVersion: 1, payload: { form: value, idempotencyKey: key } });
    await submit();
    expect(save.mock.calls[1][0]).toBe(key);
  });

  it('対象月を変更しても売掛区分と注文IDを保持する', () => {
    const prev = new URLSearchParams('month=2026-04&bucket=90%2B&orderId=7');
    const update = vi.fn();
    vi.spyOn(Router, 'useSearchParams').mockReturnValue([prev, update]);
    vi.spyOn(agenda, 'useAgendaFocus').mockImplementation(noop);
    vi.spyOn(api, 'get').mockResolvedValue([]);
    panel(DashboardPage)().byType('input')[0].onChange({ target: { value: '2026-05' } });
    const next = update.mock.calls[0][0](prev);
    expect(Object.fromEntries(next)).toEqual({ month: '2026-05', bucket: '90+', orderId: '7' });
    expect(prev.get('month')).toBe('2026-04');
  });

  it('昇格候補を切り替えると経費IDごとに償却方法のフォームを作り直す', async () => {
    const candidates = [{ expenseId: 7, defaultMethod: 'straight_line' }, { expenseId: 8, defaultMethod: 'lump_sum_3y' }];
    vi.spyOn(api, 'get').mockResolvedValueOnce({ candidates })
      .mockResolvedValueOnce({ candidate: candidates[0] }).mockResolvedValueOnce({ candidate: candidates[1] });
    const view = panel(() => Promotions({ year: '2026', revision: 0, changed: noop }));
    view();
    await settle();
    for (const [index, candidate] of candidates.entries()) {
      view().byType('button')[index].onClick();
      await settle();
      expect(view().keyFor('candidate')).toBe(String(candidate.expenseId));
    }
  });
});
