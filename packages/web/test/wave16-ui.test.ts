import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createElement as h } from 'react';
import { renderToStaticMarkup as render } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { apiMessage, buildRuleBody, ruleToForm } from '../src/lib/wave11.js';
import { BANK_SECTIONS } from '../src/pages/BankReconciliationPage.js';
import { ClosingPanel, PeriodRow } from '../src/pages/ClosingPanel.js';
import { BankTransactionsPanel } from '../src/pages/bank/BankTransactionsPanel.js';
import { BankStagingPanel } from '../src/pages/bank/BankStagingPanel.js';
import { RuleEditor } from '../src/pages/bank/BankRulesPanel.js';
import { WithdrawalEditor } from '../src/pages/bank/Withdrawals.js';
import { PayoutSummary, PlatformPayoutsPanel, type Payout } from '../src/pages/bank/PlatformPayoutsPanel.js';
import { ReviewActions, reviewRequest } from '../src/pages/bank/BankReview.js';

const noop = () => {};
const props = { revision: 0, onChanged: noop };
const payout: Payout = {
  id: 7, digest: 'synthetic', status: 'staged', platform: 'synthetic', statementRef: 'S1',
  periodStart: '2026-01-01', periodEnd: '2026-01-31', grossTotal: 1200, feeTotal: 200,
  refundTotal: 0, withholdingTotal: 0, payoutAmount: 1100, bankTransactionId: 2, fee: {},
  balanced: false, identityDiff: '-100', issues: ['payout_identity_mismatch'],
  lines: [{ kind: 'sale', orderNo: 'S1', grossAmount: 1200, withholdingAmount: 0 }],
};

describe('Wave 16 銀行消込', () => {
  it('入出金の絞り込み、出金の充当、経費提案、承認待ちを表示する', () => {
    const list = render(h(BankTransactionsPanel, { ...props, accounts: [], customers: [], onMakeRule: noop }));
    expect(list).toContain('value="out">出金');
    const editor = render(h(WithdrawalEditor, { tx: { id: 1, bookedOn: '2026-01-01', description: '合成', amount: 1100 },
      onClose: noop, onDone: noop }));
    expect(editor).toContain('未充当額　1,100円');
    expect(editor).toContain('経費提案を見る');
    expect(render(h(BankStagingPanel, { ...props, year: 2026 }))).toContain('出金消込の一覧');
    expect(reviewRequest('/api/bank/withdrawal-reconciliations', payout, 'confirm')).toEqual({
      path: '/api/bank/withdrawal-reconciliations/confirm', body: { confirm: true, items: [{ id: 7, digest: 'synthetic' }] },
    });
  });

  it('支払先・経費テンプレートと出金区分・除外の送信項目を混ぜない', () => {
    const initial = { ...ruleToForm(null, '合成'), name: 'テスト', direction: 'out', action: 'expense_proposal' as const,
      vendorId: 1, expenseCategory: '通信費', taxRateBps: 0 };
    const editor = render(h(RuleEditor, { initial, accounts: [], customers: [], busy: false, error: '', onSubmit: noop, onCancel: noop }));
    expect(editor).toContain('支払先');
    expect(buildRuleBody(initial)).toMatchObject({ ok: true, body: { action: 'expense_proposal', vendorId: 1, taxRateBps: 0 } });
    expect(buildRuleBody({ ...initial, direction: 'in' }).ok).toBe(false);
    for (const action of ['withdrawal_kind', 'exclude'] as const) {
      const built = buildRuleBody({ ...initial, action, withdrawalKind: 'transfer', excludeReason: 'other' });
      expect(built).toMatchObject({ ok: true, body: { action } });
      expect(built).not.toHaveProperty('body.vendorId');
      if (action === 'exclude') expect(built).not.toHaveProperty('body.withdrawalKind');
      else expect(built).toHaveProperty('body.withdrawalKind', 'transfer');
    }
  });

  it('精算タブで符号付き差額と問題を表示し、不一致の確定を防ぐ', () => {
    expect(BANK_SECTIONS.map(s => s.id)).toContain('payouts');
    expect(render(h(PlatformPayoutsPanel, props))).toContain('精算バッチを作成');
    const html = render(h(PayoutSummary, { item: payout }));
    expect(html).toContain('恒等式差額 -100円');
    expect(html).toContain('振込額と一致しません');
    const base = '/api/platform-payouts';
    const actions = { base, label: '精算', onEdit: noop, onChanged: noop };
    expect(render(h(ReviewActions, { ...actions, item: payout }))).toMatch(/disabled="">承認して確定/);
    expect(render(h(ReviewActions, { ...actions, item: { ...payout, balanced: true }, blocked: true }))).toMatch(/disabled="">承認して確定/);
    expect(render(h(ReviewActions, { ...actions, item: { ...payout, status: 'confirmed' } }))).toContain('取消理由');
    expect(reviewRequest(base, payout, 'confirm')).toEqual({ path: base + '/7/confirm', body: { confirm: true, stageDigest: 'synthetic' } });
    expect(reviewRequest(base, payout, 'void', ' 訂正 ')).toEqual({ path: base + '/7/void', body: { confirm: true, reason: '訂正' } });
    expect(reviewRequest(base, payout, 'discard')).toEqual({ path: base + '/7/discard', body: {} });
  });

  it('月次・年次それぞれの未消込出金と確定締めポリシーを表示する', () => {
    expect(render(h(ClosingPanel, { year: 2026 }))).toContain('確定締めを禁止する');
    for (const kind of ['month', 'year'] as const) {
      const html = render(h(PeriodRow, { yearStatus: 'open', today: '2026-06-01', busy: false, start: noop,
        p: { key: kind === 'month' ? '2026-01' : '2026', kind, status: 'open', effectiveStatus: 'open',
          closedAt: null, reopenedAt: null, reopenReason: null, reopenTrigger: null,
          counts: { unmatchedDeposits: 0, unmatchedWithdrawals: 17, stagedReconciliations: 0 } } }));
      expect(html).toContain('badge badge-warn">17</span>');
    }
    expect(apiMessage({ data: { error: 'period_has_unmatched_withdrawals' } })).toContain('未消込の出金');
    expect(apiMessage({ data: { error: 'payout_confirm_failed', failures: [{ lineNo: 2, code: 'payout_order_not_found' }] } })).toContain('2行目　該当する注文');
  });

  it('12ワークスペースと共通のスタイル・確認手順を維持する', () => {
    expect(WORKSPACES).toHaveLength(12);
    const dir = fileURLToPath(new URL('../src/', import.meta.url));
    for (const path of readdirSync(dir, { recursive: true }).filter(name => /\.tsx?$/.test(name))) {
      expect(readFileSync(dir + path, 'utf8'), path).not.toMatch(/style\s*=\s*\{\{|\bconfirm\s*\(/);
    }
  });
});
