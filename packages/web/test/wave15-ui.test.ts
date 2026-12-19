import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import * as React from 'react';
import { createElement as h } from 'react';
import { renderToStaticMarkup as html } from 'react-dom/server';
import { StaticRouter } from 'react-router-dom/server';
import { afterEach, expect, it, vi } from 'vitest';
import { generateAccountantPack } from '../src/api.js';
import { toJapaneseError } from '../src/lib/format.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { AccountantPackPanel, PackPreview, PreflightReport } from '../src/pages/AccountantPackPanel.js';
import { TaxReportPage } from '../src/pages/TaxReportPage.js';

vi.mock('react', async original => ({ ...await original<typeof React>() }));
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it('年次診断の8項目、締め状態、重要度、該当例と出典を表示する', () => {
  const keys = ['unfiled_inbox', 'unmatched_deposits', 'journal_export_diff', 'withholding_report_discrepancy',
    'missing_deduction_certificates', 'legacy_refund_unknown_amount', 'expenses_without_evidence', 'provisional_rules'];
  const page = html(h(PreflightReport, { report: {
    closure: { status: 'soft_closed' }, summary: { blockers: 1, warnings: 0, readyToClose: false },
    items: keys.map((key, i) => ({
      key, severity: [1, 3, 5].includes(i) ? 'blocker' : 'warning', count: Number(i === 1),
      sourceId: i === 1 ? 'S2' : null, samples: i === 1 ? [{ id: 83, label: '未消込入金 #83' }] : [], truncated: false,
    })), notice: '専門家にご確認ください。',
  } }));
  expect(page.match(/<tr>/g)).toHaveLength(9);
  for (const text of ['仮締め', '年次締め前に対応', 'ブロッカー 1件', '警告 0件', '未消込入金 #83', 'S2', '専門家',
    '未整理の証憑', '未消込の入金', '変更済みの仕訳', '支払調書', '控除証明書', '返金額', '証憑未添付', '暫定値']) {
    expect(page).toContain(text);
  }
});

it('12ファイルの行数・サイズ・指紋、金額と未確定版の区別を表示する', () => {
  const files = ['01_filing_sheet.csv', '01_filing_sheet.json', '02_monthly_trend.csv', '03_journal_freee.csv',
    '04_fixed_assets_depreciation.csv', '05_withholding_outgoing_report.csv', '06_withholding_received_reconciliation.csv',
    '07_withholding_remittances.csv', '08_evidence_index.csv', '09_unresolved_issues.csv', '09_unresolved_issues.json',
    'README.txt'].map((name, i) => ({ name, rows: name.endsWith('csv') ? i : null, bytes: 1234, sha256: String(i).padStart(64, 'a') }));
  const preview = { files, packDigest: 'f'.repeat(64), warnings: [], isProvisionalDraft: true,
    summary: { sales: { totalTaxIncluded: 8900, taxAmount: 0, withholdingTax: 0 }, expenses: { totalTaxIncluded: 0 },
      grossProfit: 8900, journal: { debitTotal: 8900, creditTotal: 8900 } } };
  const page = html(h(PackPreview, { preview }));
  expect(page.match(/<tr>/g)).toHaveLength(13);
  for (const file of files) {
    expect(page).toContain(file.name);
    expect(page).toContain(file.sha256);
  }
  for (const text of ['未確定版（DRAFT）', preview.packDigest, '¥8,900', '1,234', '>0</td>', '>—</td>']) expect(page).toContain(text);
  expect(html(h(PackPreview, { preview: { ...preview, isProvisionalDraft: false } }))).not.toContain('DRAFT');
});

it('ブラウザで対象年を引き継ぎ、書き出しを禁止する', async () => {
  const page = html(h(StaticRouter, { location: '/work/tax/report?tab=accountant-pack&year=2025' }, h(TaxReportPage)));
  expect(page).toContain('2025年の年次決算');
  expect(page).toContain('デスクトップ版専用');
  expect(page).toMatch(/disabled=""[^>]*>保存先フォルダ/);
  await expect(generateAccountantPack(request)).rejects.toThrow('デスクトップ版専用');
});

it('証憑同梱は既定OFFで、ONの間だけ8文字以上のパスフレーズ欄を表示する', () => {
  const values: unknown[] = [];
  let index = 0;
  vi.spyOn(React, 'useState').mockImplementation((initial?: unknown) => {
    const slot = index++;
    if (!(slot in values)) values[slot] = initial;
    return [values[slot], (next: unknown) => { values[slot] = typeof next === 'function' ? next(values[slot]) : next; }];
  });
  vi.spyOn(React, 'useEffect').mockImplementation(() => {});
  function render() {
    index = 0;
    const tree = AccountantPackPanel({ year: 2025 });
    const checkbox = tree.props.children[1].props.children[1].props.children[0];
    return { page: html(tree), toggle: (checked: boolean) => checkbox.props.onChange({ target: { checked } }) };
  }
  const initial = render();
  expect(initial.page).not.toMatch(/checked=""|type="password"/);
  initial.toggle(true);
  const enabled = render();
  expect(enabled.page).toMatch(/type="password"[^>]*minLength="8"/i);
  expect(enabled.page).toContain('監査ログには保存しません');
  enabled.toggle(false);
  expect(render().page).not.toContain('type="password"');
});

const request = { year: 2025, format: 'freee' as const, expectedDigest: 'd'.repeat(64), includeEncryptedEvidence: false };
it('IPCには許可した項目だけを渡し、キャンセルとRustのエラーを区別する', async () => {
  const invoke = vi.fn().mockResolvedValueOnce({ cancelled: true });
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
  const extra = { ...request, path: 'ignored', passphrase: 'synthetic' };
  await expect(generateAccountantPack(extra)).resolves.toEqual({ cancelled: true });
  expect(invoke).toHaveBeenCalledWith('generate_accountant_pack', { request });
  const encrypted = { ...request, includeEncryptedEvidence: true, passphrase: 'synthetic' };
  const error = 'pack_preview_stale';
  invoke.mockRejectedValueOnce({ status: 409, body: { error, message: error } });
  await expect(generateAccountantPack(encrypted)).rejects.toMatchObject({ data: { error } });
  expect(invoke).toHaveBeenLastCalledWith('generate_accountant_pack', { request: encrypted });
});

it.each([
  ['pack_preview_stale', '再プレビュー'], ['pack_output_exists', '同名'], ['pack_output_invalid', '保存先'],
  ['pack_passphrase_required', '8文字以上'], ['pack_passphrase_unexpected', '指定できません'],
  ['pack_evidence_integrity_failed', '証憑原本'], ['pack_confidentiality_check_failed', '帳簿データと重複しない別のパスフレーズ'],
])('%s の復旧方法を日本語で表示する', (error, message) => {
  expect(toJapaneseError({ data: { error, message: error } })).toContain(message);
});

it('12ワークスペースを維持し、インラインスタイルとconfirmを使わない', () => {
  expect(WORKSPACES).toHaveLength(12);
  const root = fileURLToPath(new URL('../src/', import.meta.url));
  for (const file of readdirSync(root, { recursive: true, encoding: 'utf8' })) {
    if (/\.[jt]sx?$/.test(file)) expect(readFileSync(join(root, file), 'utf8'), file).not.toMatch(/style=\{\{|confirm\(/);
  }
});
