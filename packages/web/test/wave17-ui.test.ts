import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { createElement as h } from 'react';
import { renderToStaticMarkup as render } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { api } from '../src/api.js';
import { alertTargetLink } from '../src/lib/agenda.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { VerificationResult } from '../src/pages/AuditPage.js';
import { buildRestoreRequest, canSubmitRestore, clearSecrets, describeRestoreError } from '../src/pages/backupRestoreModel.js';
import { DocumentSheet, issueDocument, loadDocuments, previewDocument } from '../src/pages/CreditNotesPanel.js';

afterEach(() => vi.unstubAllGlobals());

function desktop() {
  const invoke = vi.fn();
  vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
  return invoke;
}

const original = { documentId: 4, docNo: 'R-1', docType: 'receipt', issuedOn: '2026-01-01' } as const;
const credit = {
  docType: 'credit_note', title: '適格返還請求書', original, docNo: null, issuedOn: '2026-01-03',
  deliveryChannel: 'electronic', qualified: true, canIssue: true, blockers: [],
  issuer: { name: '合成事業者', invoiceRegistrationNumber: null }, buyer: { name: '合成宛先' },
  originalTransactionDate: original.issuedOn, returnedOn: '2026-01-02', description: '返品',
  totalReturnTaxIncluded: 9999, totalTaxAmount: 909,
  taxRateBreakdown: [{ taxRate: 10, returnAmountTaxIncluded: 9999, taxAmount: 909 }],
  exemptionNote: '税込1万円未満の返還です。', nonQualifiedNote: null,
  disclaimer: '専門家に確認してください。', sources: ['S3', 'S4'], sourceCheckedOn: { S3: '2026-01-01', S4: '2026-02-01' },
} satisfies Parameters<typeof DocumentSheet>[0]['view'];

describe('Wave 17', () => {
  it.each(['restore_ticket_expired', 'restore_file_changed', 'restore_ticket_invalid', 'invalid_backup'])(
    '%s は再選択が必要で、パスや表示情報を送らない', async error => {
      const invoke = desktop();
      const picked = { ticket: 'synthetic', fileName: 'synthetic.fwbak', sizeBytes: 42, expiresAtMs: Date.now() + 600000 };
      invoke.mockResolvedValueOnce(picked).mockResolvedValueOnce({ status: 400, body: { error } })
        .mockResolvedValueOnce({ ...picked, ticket: 'new' });
      const form = { selection: await api.pickRestoreFile(), passphrase: 'synthetic-pass', acknowledged: true, confirmText: '復元' };
      expect(invoke.mock.calls[0]?.[0]).toBe('pick_restore_file');
      const failure = await api.restoreBackup(buildRestoreRequest(form)).catch(describeRestoreError);
      expect(invoke).toHaveBeenCalledWith('restore_backup', { request: {
        ticket: 'synthetic', passphrase: form.passphrase, confirmOverwrite: true,
      } });
      expect(failure).toMatchObject({ code: error, message: expect.stringContaining('選び直') });
      const cleared = clearSecrets();
      expect(cleared).toMatchObject({ selection: null, passphrase: '', acknowledged: false, confirmText: '' });
      expect(canSubmitRestore({ ...form, selection: cleared.selection }, 'failed', true)).toBe(false);
      expect(buildRestoreRequest({ ...form, selection: await api.pickRestoreFile() }).ticket).toBe('new');
    });

  it('有効期限に達した選択では確認済みでも送信できない', () => {
    const selection = { ticket: 'old', fileName: 'synthetic.fwbak', sizeBytes: 32, expiresAtMs: Date.now() };
    expect(canSubmitRestore({ selection, passphrase: 'synthetic-pass', acknowledged: true, confirmText: '復元' },
      'idle', true)).toBe(false);
  });

  it('連鎖・移行前件数、末尾、不整合の位置、検知限界を表示する', () => {
    const report = { ok: true, chainedCount: 22, legacyCount: 3, headId: 25, headHash: 'synthetic-hash',
      checkedAt: '2026-01-01T00:00:00Z', limitations: ['tail_truncation_requires_expected_head'], firstBreak: null, breakCount: 0 };
    const html = render(h(VerificationResult, { report }));
    for (const text of ['不整合は見つかりません', '22 件', '3 件', '25', 'synthetic-hash', '末尾の削除']) expect(html).toContain(text);
    const broken = render(h(VerificationResult, { report: { ...report, ok: false, breakCount: 1,
      firstBreak: { id: 13, kind: 'entry_hash_mismatch' } } }));
    expect(broken).toContain('ID 13');
    expect(broken).toContain('ハッシュが一致しません');
  });

  it.each(['restore_drill_due', 'restore_drill'])('%s は期日なしでもバックアップへ', kind => {
    expect(alertTargetLink({ kind, severity: 'due_soon', title: '復元テスト', dueDate: null })).toBe('/backup');
  });

  it('同じ注文の発行記録に限定し、発行済み返金を重複表示しない', async () => {
    const invoke = desktop();
    const log = (id: number, orderId: number, docType: string) => ({
      entityId: String(id), afterJson: JSON.stringify({ ...original, orderId, docType }),
    });
    invoke.mockResolvedValueOnce({ status: 200, body: [log(4, 1, 'receipt'), log(5, 2, 'receipt'),
      log(6, 1, 'credit_note'), log(7, 1, 'corrected_invoice'), { entityId: '8', afterJson: '{' }] })
      .mockResolvedValueOnce({ status: 200, body: { items: [{ issued: { documentId: 6, docNo: 'CN-1', issuedOn: credit.issuedOn } }] } });
    expect((await loadDocuments(1)).entries.map(row => row.documentId)).toEqual([4, 6, 7]);
    expect(invoke).toHaveBeenCalledWith('api_request', expect.objectContaining({ path: '/api/credit-notes?orderId=1' }));
  });

  it.each([
    ['credit_note', '/api/credit-notes', { originalDocumentId: 4, refundEventId: 8 }, 'CN-1'],
    ['corrected_invoice', '/api/corrected-invoices', { originalDocumentId: 4, reason: '宛名 & 訂正' }, 'CI-1'],
  ] as const)('%s はGETで未採番、同じ入力でPOSTし印刷する', async (kind, path, input, docNo) => {
    const invoke = desktop();
    const view = kind === 'credit_note' ? credit : { ...credit, docType: kind, title: '訂正書', correctionSeq: 1,
      reason: '宛名 & 訂正', corrections: [{ field: 'buyerName', before: '旧', after: '新' }], corrected: credit };
    invoke.mockResolvedValueOnce({ status: 200, body: view }).mockResolvedValueOnce({ status: 201, body: { ...view, docNo } });
    const draft = await previewDocument(kind, input);
    const call = invoke.mock.calls[0]![1];
    expect(call).toMatchObject({ method: 'GET', body: null });
    expect(call.path.split('?')[0]).toBe(path + '/preview');
    expect(invoke).toHaveBeenCalledTimes(1);
    const query = new URLSearchParams(call.path.split('?')[1]);
    for (const [key, value] of Object.entries(input)) expect(query.get(key)).toBe(String(value));
    const html = render(h(DocumentSheet, { view: draft }));
    for (const text of ['未発行', '1万円未満', '交付義務免除', '¥9,999', 'S3', 'S4', '2026-02-01', credit.disclaimer]) expect(html).toContain(text);
    if (kind === 'corrected_invoice') expect(html).toContain('旧 → 新');
    const issued = await issueDocument(kind, input);
    expect(invoke).toHaveBeenCalledWith('api_request', { method: 'POST', path, body: input });
    expect(render(h(DocumentSheet, { view: issued }))).toContain(docNo);
    await api.printCurrentView();
    expect(invoke.mock.calls[2]?.[0]).toBe('export_pdf_print');
  });

  it('領収書・納品書の訂正は元番号、差分と訂正後の税率別明細を表示する', () => {
    const html = render(h(DocumentSheet, { view: {
      ...credit, docType: 'corrected_invoice', title: '修正インボイス(訂正)', correctionSeq: 2,
      reason: '宛先修正', corrections: [{ field: 'buyerName', before: '旧宛名', after: '新宛名' }],
      corrected: { issuerName: '合成事業者', buyerName: '新宛名', qualifiedInvoice: { registrationNo: null },
        transactionDate: '2026-01-01', amountTaxIncluded: 11000, taxAmount: 1000,
        items: [{ productTitle: '合成商品', quantity: 1, taxRate: 10, subtotalTaxIncluded: 11000 }],
        perRate: [{ taxRate: 10, taxableAmountTaxIncluded: 11000, taxAmount: 1000 }] },
    } }));
    for (const text of ['R-1', '第2回', '旧宛名 → 新宛名', '合成商品', '10%対象', '¥11,000', '¥1,000']) expect(html).toContain(text);
    expect(html).not.toContain('交付義務免除');
  });

  it('免除の有無と非適格の表題・注記はサーバーの判定を使用する', () => {
    const html = render(h(DocumentSheet, { view: { ...credit, title: '返金明細書', qualified: false,
      exemptionNote: null, nonQualifiedNote: '登録を確認できません。' } }));
    expect(html).toContain('返金明細書');
    expect(html).toContain('登録を確認できません');
    expect(html).not.toMatch(/交付義務免除|適格返還請求書|登録番号/);
  });

  it('12ワークスペース、インラインスタイル・直接確認なし', () => {
    expect(WORKSPACES).toHaveLength(12);
    const dir = fileURLToPath(new URL('../src/', import.meta.url));
    for (const path of readdirSync(dir, { recursive: true }).filter(name => /\.tsx?$/.test(name))) {
      expect(readFileSync(dir + path, 'utf8'), path).not.toMatch(/style\s*=\s*\{\{|\bconfirm\s*\(/);
    }
  });
});
