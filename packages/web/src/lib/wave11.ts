import { ERROR_CODE_MAP } from './format.js';
/**
 * Wave 11 Web UI の型・表示ラベル・純粋ロジック。
 * 形は crates/core/src/services/{bank_reconciliation,classification_rules,period_guard,export_batches}.rs の応答に合わせる。
 * 金額は整数(円)のまま扱い、UI 側で丸めない。
 */

export type IsoDate = string;
export type Yen = number;

// ───────── 銀行口座・明細 ─────────
export type TextEncodingName = 'auto' | 'utf-8' | 'cp932';
export type MatchStatus = 'unmatched' | 'staged' | 'reconciled' | 'excluded';
export type ExcludeReason = 'owner_transfer' | 'already_recorded' | 'non_business' | 'interest' | 'other';
export type AllocationKind = 'receipt' | 'transfer_fee' | 'withholding';

export interface CsvProfile {
  headerRow: number;
  encoding: TextEncodingName;
  columns: {
    bookedOn: string; description: string;
    deposit: string | null; withdrawal: string | null; signedAmount: string | null; balance: string | null;
  };
}
export interface BankAccount {
  id: number; name: string; bankName: string | null; branchName: string | null;
  accountType: 'ordinary' | 'checking' | 'savings' | 'other';
  accountLast4: string | null; archived: boolean; csvProfile: CsvProfile;
}
interface OutboundRule {
  vendorId?: number | null; expenseCategory?: string | null; invoiceStatus?: string | null;
  taxRateBps?: number | null; withdrawalKind?: 'owner_draw' | 'tax_remittance' | 'transfer' | null;
}
export interface RuleSuggestion extends OutboundRule {
  ruleId: number; action: RuleAction; customerId: number | null; excludeReason: ExcludeReason | null;
}
export interface BankTransaction {
  id: number; bankAccountId: number; bookedOn: IsoDate; direction: 'in' | 'out'; amount: Yen;
  description: string; balanceAfter: number | null; sourceFileName: string; memo: string | null;
  excludeReason: ExcludeReason | null; excludeNote: string | null;
  matchStatus: MatchStatus; suggestion: RuleSuggestion | null;
}
export interface BankTransactionsResponse { total: number; items: BankTransaction[] }
export interface AllocationLine {
  kind: AllocationKind; orderId: number; amount: Yen; allowOverpayment?: boolean;
}
export type CandidateReason =
  | 'amount_exact' | 'amount_withholding' | 'amount_transfer_fee' | 'amount_withholding_fee' | 'amount_partial'
  | 'rule_customer' | 'name_in_description' | 'order_no_in_description' | 'date_within_45' | 'date_within_90';
export interface CandidateOrder {
  orderId: number; orderNo: string; customerId: number | null; customerName: string | null;
  orderedOn: IsoDate; outstandingAmount: Yen;
}
export interface Candidate {
  rank: number; score: number; band: 'high' | 'medium' | 'low'; reasons: CandidateReason[];
  orders: CandidateOrder[]; lines: AllocationLine[];
}
export interface PossibleDuplicate { id: number; orderId: number; paidOn: IsoDate; amount: Yen }
export interface CandidatesResponse {
  transaction: BankTransaction; ruleSuggestion: RuleSuggestion | null;
  candidates: Candidate[]; possibleDuplicates: PossibleDuplicate[];
}
export interface BankImportPreviewRow {
  rowNo: number; bookedOn: IsoDate; direction: 'in' | 'out'; amount: Yen; description: string;
  balanceAfter: number | null; duplicate: boolean;
}
export interface BankImportResponse {
  inserted: number; duplicates: number; sourceFileSha256: string; rows?: BankImportPreviewRow[];
}

export type ReconciliationStatus = 'staged' | 'confirmed' | 'discarded' | 'voided';
export interface ReconciliationLine {
  kind: AllocationKind; orderId: number | null; amount: Yen; allowOverpayment: boolean; paymentId: number | null;
}
export interface Reconciliation {
  id: number; bankTransactionId: number | null; status: ReconciliationStatus; origin: 'manual' | 'suggested';
  digest: string; note: string | null; stagedAt: string; confirmedAt: string | null; voidReason: string | null;
  lines: ReconciliationLine[];
}
/** 一覧の要素は lines を持たない。 */
export type ReconciliationListItem = Omit<Reconciliation, 'lines'> & { stageDigest: string };
export interface StageSuggestedResponse {
  staged: Reconciliation[]; skipped: { transactionId: number; code: string }[];
}

export type RuleAction = 'customer' | 'exclude' | 'expense_proposal' | 'withdrawal_kind';
export interface ClassificationRule extends OutboundRule {
  id: number; name: string; priority: number; enabled: boolean; bankAccountId: number | null;
  direction: 'in' | 'out' | 'any'; matchType: 'contains' | 'prefix' | 'exact'; pattern: string;
  amountMin: number | null; amountMax: number | null; action: RuleAction;
  customerId: number | null; excludeReason: ExcludeReason | null;
}

// ───────── 期間締め ─────────
export type PeriodStatus = 'open' | 'soft_closed' | 'hard_locked' | 'reopened';
export interface ClosingPeriod {
  key: string; kind: 'year' | 'month'; status: PeriodStatus; effectiveStatus: PeriodStatus;
  closedAt: string | null; reopenedAt: string | null; reopenReason: string | null;
  reopenTrigger: 'manual' | 'override' | null;
  counts: { stagedReconciliations: number; unmatchedDeposits: number; unmatchedWithdrawals?: number };
}
export interface ClosingPeriodsResponse { year: ClosingPeriod; months: ClosingPeriod[] }

// ───────── 仕訳 CSV の差分・出力バッチ ─────────
export type ExportFormat = 'standard_journal' | 'freee' | 'mf_cloud' | 'yayoi';
export type DiffStatus = 'unexported' | 'exported' | 'changed' | 'removed';
export interface ExportDiffItem {
  journalKey: string; source: string; sourceId: number; date: IsoDate; memo: string; amount: Yen;
  status: DiffStatus; lastBatchId: number | null;
}
export interface ExportDiffResponse {
  format: ExportFormat; from: IsoDate; to: IsoDate; digest: string;
  summary: Record<DiffStatus, number>; warnings: { code: string; message: string }[]; journals: ExportDiffItem[];
}
export interface ExportBatch {
  id: number; format: ExportFormat; periodFrom: IsoDate; periodTo: IsoDate; mode: 'diff' | 'full';
  status: 'issued' | 'voided'; journalCount: number; debitTotal: Yen; filename: string;
  note: string | null; createdAt: string; voidedAt: string | null; voidReason: string | null;
}
export interface ExportManualAction {
  journalKey: string; kind: 'changed' | 'removed'; date: IsoDate; memo: string; amount: Yen;
}
export interface CreateExportBatchResponse { batch: ExportBatch; csv: string; manualActions: ExportManualAction[] }

// ───────── 申告準備パック v2 ─────────
export interface DeductionRow {
  id: number; label: string; paidAmount: Yen; deductibleAmount: number | null; certificateReceivedFlag: boolean;
}
export interface ReceivedWithholdingReport {
  id: number; payerName: string; reportedWithholdingTax: Yen;
  accrual: { gross: Yen; withholding: Yen } | null; cash: { gross: Yen; withholding: Yen } | null;
  reconciliationStatus: string; liveStatus: 'pending' | 'matched' | 'timing_diff_likely' | 'discrepancy';
}
export interface SalarySlipRow { id: number; employerName: string; withheldIncomeTax: Yen }

// ───────── 表示ラベル ─────────
export const MATCH_STATUS_LABELS: Record<MatchStatus, string> = {
  unmatched: '未消込', staged: 'ステージ済み', reconciled: '消込済み', excluded: '除外',
};
export const EXCLUDE_REASON_LABELS: Record<ExcludeReason, string> = {
  owner_transfer: '事業主の資金移動', already_recorded: '入金記録済み', non_business: '事業外',
  interest: '預金利息', other: 'その他(メモ必須)',
};
export const KIND_LABELS: Record<AllocationKind, string> = {
  receipt: '入金', transfer_fee: '振込手数料', withholding: '源泉徴収',
};
export const REASON_LABELS: Record<CandidateReason, string> = {
  amount_exact: '金額が未収と一致', amount_withholding: '源泉徴収後の金額が一致',
  amount_transfer_fee: '振込手数料差引で一致', amount_withholding_fee: '源泉徴収と手数料差引で一致',
  amount_partial: '一部入金の可能性', rule_customer: '分類ルールの顧客と一致',
  name_in_description: '摘要に顧客名', order_no_in_description: '摘要に注文番号',
  date_within_45: '受注から45日以内', date_within_90: '受注から90日以内',
};
export const BAND_LABELS: Record<Candidate['band'], string> = { high: '高', medium: '中', low: '低' };
export const BAND_CLASS: Record<Candidate['band'], string> = {
  high: 'badge badge-ok', medium: 'badge badge-info', low: 'badge badge-muted',
};
export const SKIP_LABELS: Record<string, string> = {
  no_candidate: '候補なし', ambiguous_top: '最上位が複数で決められない', below_min_score: '基準点未満',
  already_active: 'すでにステージ・消込済み', excluded: '除外済み', not_deposit: '出金明細',
};
export const PERIOD_STATUS_LABELS: Record<PeriodStatus, string> = {
  open: '未締め', soft_closed: '仮締め', hard_locked: '確定締め', reopened: '解除済み',
};
export const PERIOD_STATUS_CLASS: Record<PeriodStatus, string> = {
  open: 'badge badge-muted', soft_closed: 'badge badge-warn', hard_locked: 'badge badge-ok', reopened: 'badge badge-info',
};
export const DIFF_STATUS_LABELS: Record<DiffStatus, string> = {
  unexported: '未出力', changed: '変更あり', removed: '取消(削除)', exported: '出力済み',
};
export const DIFF_STATUS_CLASS: Record<DiffStatus, string> = {
  unexported: 'badge badge-info', changed: 'badge badge-warn', removed: 'badge badge-danger', exported: 'badge badge-muted',
};
export const WITHHOLDING_STATUS_LABELS: Record<ReceivedWithholdingReport['liveStatus'], string> = {
  pending: '未照合', matched: '一致', timing_diff_likely: '計上時期の差の可能性', discrepancy: '差異あり',
};
export const API_ERROR_LABELS: Record<string, string> = {
  duplicate_file: '同じ内容のファイルがすでに取り込まれています。重複を承知で取り込む場合は「同一ファイルも取り込む」を選んでください。',
  bank_csv_has_errors: 'CSVに誤りがあります。行ごとの内容を確認してください。',
  file_too_large: 'ファイルが大きすぎます(上限10MiB)。',
  bank_account_in_use: '明細がある口座は削除できません。アーカイブしてください。',
  bank_transaction_in_use: 'ステージ中または消込済みのため、この操作はできません。',
  reconciliation_stale: '内容が変わっています。候補を取得し直してください。',
  reconciliation_confirm_failed: '承認に失敗したため、すべて変更していません。',
  allocation_exceeds_outstanding: '未収額を超えています。',
  allocation_sum_mismatch: '入金額の合計が明細金額と一致しません。',
  export_preview_stale: 'プレビュー後に仕訳が変わりました。差分を取得し直してください。',
  nothing_to_export: '出力する差分がありません。',
  period_has_staged_work: '期間内にステージ中の消込があるため確定締めできません。',
  period_not_ended: 'まだ終了していない期間は締められません。',
  unlock_backup_required: '年次の確定締めを解除するには、事前バックアップ用のパスフレーズが必要です。',
  period_locked: '確定締め済みの期間です。先に解除してください。',
  period_soft_closed: '仮締め済みの期間です。',
};

// ───────── エラーの読み取り ─────────
export interface ErrorBody {
  error?: string; message?: string; lineNo?: number; overrideRequired?: boolean;
  periods?: { kind: 'month' | 'year'; key: string; status: PeriodStatus }[];
  errors?: { rowNo: number; field: string; code: string }[];
  failures?: { lineNo?: number; code?: string | null; error?: string | null; id?: number; message?: string;
    periods?: ErrorBody['periods']; overrideRequired?: boolean }[];
}
export function errorBody(err: unknown): ErrorBody {
  const data = err && typeof err === 'object' ? (err as { data?: unknown }).data : undefined;
  return data && typeof data === 'object' ? (data as ErrorBody) : {};
}

/** コードごとの日本語説明を優先し、無ければサーバーの message、最後に例外メッセージ。 */
export function apiMessage(err: unknown): string {
  const body = errorBody(err);
  const code = body.error;
  const base = (code && (API_ERROR_LABELS[code] ?? ERROR_CODE_MAP[code])) || body.message
    || (err instanceof Error ? err.message : String(err));
  if (body.lineNo) return `明細${body.lineNo}行目　${base}`;
  if (code === 'bank_csv_has_errors' && body.errors?.length) {
    const rows = body.errors.slice(0, 5).map((e) => `${e.rowNo}行目(${e.field})`).join('、');
    return `${base} ${rows}${body.errors.length > 5 ? ` ほか${body.errors.length - 5}件` : ''}`;
  }
  const failure = body.failures?.[0];
  if (failure) {
    const detail = (failure.code && (ERROR_CODE_MAP[failure.code] ?? API_ERROR_LABELS[failure.code])) || failure.message || failure.code || '';
    if (failure.lineNo) return `${base} 明細${failure.lineNo}行目　${detail}`;
    if (code === 'payout_confirm_failed') return base + detail;
    return detail ? `${base} (消込#${failure.id ?? '?'}: ${detail})` : base;
  }
  return base;
}

/** 締め済み期間への書込みで拒否されたか。soft のときだけ理由付き上書きで再実行できる。 */
export interface PeriodBlock { overrideRequired: boolean; locked: boolean; periods: NonNullable<ErrorBody['periods']> }
export function periodBlock(err: unknown): PeriodBlock | null {
  const body = errorBody(err);
  const candidates = [body, ...(body.failures ?? [])];
  for (const item of candidates) {
    const code = 'error' in item && item.error ? item.error : (item as { code?: string | null }).code;
    if (code === 'period_soft_closed' || code === 'period_locked') {
      return {
        overrideRequired: code === 'period_soft_closed' && item.overrideRequired === true,
        locked: code === 'period_locked',
        periods: item.periods ?? [],
      };
    }
  }
  return null;
}

/** 理由の検証。サーバーと同じく trim 後 1〜200 文字・制御文字なし。 */
export function validateReason(raw: string): { ok: true; value: string } | { ok: false; message: string } {
  const value = raw.trim();
  if (value.length < 1) return { ok: false, message: '理由を入力してください。' };
  if ([...value].length > 200) return { ok: false, message: '理由は200文字以内で入力してください。' };
  if (/\p{Cc}/u.test(value)) return { ok: false, message: '理由に改行などの制御文字は使えません。' };
  return { ok: true, value };
}

/** 締め済み期間の上書き(任意の書込み body の最上位に付ける)。 */
export function withOverride<T extends object>(body: T, reason: string): T & { closingOverride: { confirm: true; reason: string } } {
  return { ...body, closingOverride: { confirm: true, reason } };
}

// ───────── 日付・期間 ─────────
export function periodLabel(key: string): string {
  return /^\d{4}-\d{2}$/.test(key) ? `${key.slice(0, 4)}年${Number(key.slice(5))}月` : `${key}年`;
}
export function yearRange(year: number): { from: IsoDate; to: IsoDate } {
  return { from: `${year}-01-01`, to: `${year}-12-31` };
}
/** 月キーが今月より前(=終了済み)か。サーバーの period_not_ended と同じ基準。 */
export function monthEnded(key: string, today: IsoDate): boolean {
  return key < today.slice(0, 7);
}
export function yearEnded(key: string, today: IsoDate): boolean {
  return key < today.slice(0, 4);
}
export function periodEnded(period: Pick<ClosingPeriod, 'key' | 'kind'>, today: IsoDate): boolean {
  return period.kind === 'month' ? monthEnded(period.key, today) : yearEnded(period.key, today);
}

export type ClosingAction = 'soft' | 'hard' | 'reopen';
/** 期間・状態ごとに選べる操作。年が確定締めの間は月の操作はできない(サーバー側も period_locked)。 */
export function allowedActions(period: ClosingPeriod, yearStatus: PeriodStatus, today: IsoDate): ClosingAction[] {
  if (period.kind === 'month' && yearStatus === 'hard_locked') return [];
  const status = period.status;
  const actions: ClosingAction[] = [];
  const ended = periodEnded(period, today);
  if ((status === 'open' || status === 'reopened') && ended) actions.push('soft');
  if (status !== 'hard_locked' && ended) actions.push('hard');
  if (status === 'soft_closed' || status === 'hard_locked') actions.push('reopen');
  return actions;
}
/** 年の確定締めの解除はバックアップ用のパスフレーズが必須。 */
export function needsPassphrase(period: Pick<ClosingPeriod, 'kind' | 'status'>): boolean {
  return period.kind === 'year' && period.status === 'hard_locked';
}
export function closeBody(mode: 'soft' | 'hard', note: string) {
  const trimmed = note.trim();
  return { confirm: true as const, mode, ...(trimmed ? { note: trimmed } : {}) };
}
export function reopenBody(reason: string, passphrase: string) {
  return { confirm: true as const, reason, ...(passphrase ? { passphrase } : {}) };
}

// ───────── 集計 ─────────
export function sumCounts(months: ClosingPeriod[]): { staged: number; unmatched: number } {
  return months.reduce((acc, m) => ({
    staged: acc.staged + m.counts.stagedReconciliations,
    unmatched: acc.unmatched + m.counts.unmatchedDeposits,
  }), { staged: 0, unmatched: 0 });
}
export function diffPending(summary: ExportDiffResponse['summary']): number {
  return summary.unexported + summary.changed + summary.removed;
}
export function totalAmount(lines: { amount: Yen }[]): Yen {
  return lines.reduce((sum, line) => sum + line.amount, 0);
}

/** ファイルの Blob を Base64 にする(data URL 経由)。 */
export async function fileToBase64(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = '';
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

// ───────── 申告準備パック v2 ─────────
export interface WithholdingRow {
  key: string; payer: string; reported: Yen; accrual: Yen | null; cash: Yen | null;
  /** 支払調書の記載額と発生ベース(台帳)の差。台帳が無ければ null。 */
  diff: Yen | null; status: ReceivedWithholdingReport['liveStatus'];
}
export interface WithholdingSummary {
  rows: WithholdingRow[]; salaryRows: { key: string; payer: string; withheld: Yen }[];
  reportedTotal: Yen; accrualTotal: Yen; salaryTotal: Yen; unresolved: number;
}
export function summarizeWithholding(
  reports: ReceivedWithholdingReport[], slips: SalarySlipRow[],
): WithholdingSummary {
  const rows = reports.map((r): WithholdingRow => ({
    key: `report:${r.id}`, payer: r.payerName, reported: r.reportedWithholdingTax,
    accrual: r.accrual ? r.accrual.withholding : null, cash: r.cash ? r.cash.withholding : null,
    diff: r.accrual ? r.reportedWithholdingTax - r.accrual.withholding : null,
    status: r.liveStatus,
  }));
  const salaryRows = slips.map((s) => ({ key: `slip:${s.id}`, payer: s.employerName, withheld: s.withheldIncomeTax }));
  const resolved = new Set(reports.filter((r) => r.reconciliationStatus === 'resolved').map((r) => r.id));
  return {
    rows, salaryRows,
    reportedTotal: rows.reduce((s, r) => s + r.reported, 0),
    accrualTotal: rows.reduce((s, r) => s + (r.accrual ?? 0), 0),
    salaryTotal: salaryRows.reduce((s, r) => s + r.withheld, 0),
    unresolved: reports.filter((r) => r.liveStatus !== 'matched' && !resolved.has(r.id)).length,
  };
}
export function summarizeDeductions(rows: DeductionRow[]) {
  const received = rows.filter((r) => r.certificateReceivedFlag).length;
  return { total: rows.length, received, missing: rows.length - received };
}

export interface StageBadge {
  id: 'bank' | 'closing' | 'export' | 'deduction' | 'withholding' | 'sheet';
  label: string;
  /** null は取得できなかったことを表す(0件と区別する)。 */
  count: number | null;
  href: string;
}
export interface PackInputs {
  year: number; today: IsoDate;
  closing: ClosingPeriodsResponse | null;
  diff: ExportDiffResponse | null;
  deductions: DeductionRow[] | null;
  withholding: WithholdingSummary | null;
  sheetNeedsReview: number | null;
}
export function unresolvedBadges(i: PackInputs): StageBadge[] {
  const months = i.closing?.months ?? null;
  const counts = months ? sumCounts(months) : null;
  const openEnded = months
    ? months.filter((m) => monthEnded(m.key, i.today) && (m.effectiveStatus === 'open' || m.effectiveStatus === 'reopened')).length
    : null;
  return [
    { id: 'bank', label: '銀行消込', count: counts ? counts.staged + counts.unmatched : null, href: '/work/sales/reconciliation' },
    { id: 'closing', label: '月次締め', count: openEnded, href: `/work/accounting/export?tab=closing&year=${i.year}` },
    { id: 'export', label: '仕訳の未出力差分', count: i.diff ? diffPending(i.diff.summary) : null,
      href: `/work/accounting/export?tab=diff&year=${i.year}` },
    { id: 'deduction', label: '控除証明書の未受領', count: i.deductions ? summarizeDeductions(i.deductions).missing : null,
      href: `/work/tax/report?tab=reserve&year=${i.year}` },
    { id: 'withholding', label: '源泉徴収の未照合', count: i.withholding ? i.withholding.unresolved : null,
      href: `/work/tax/report?tab=filing-sheet&year=${i.year}` },
    { id: 'sheet', label: '転記シートの要確認', count: i.sheetNeedsReview, href: `/work/tax/report?tab=filing-sheet&year=${i.year}` },
  ];
}

// ───────── フォーム → API 本文 ─────────
export function exclusionRequest(id: number, status: MatchStatus, reason: ExcludeReason | '', note: string) {
  if (!reason) return { ok: false, message: '理由を選んでください。' } as const;
  if (reason === 'other' && !note.trim()) return { ok: false, message: '「その他」はメモが必要です。' } as const;
  const action = status === 'excluded' ? 'include' : 'exclude';
  return { ok: true, path: `/api/bank/transactions/${id}/${action}`, body: { reason, ...(note.trim() ? { note: note.trim() } : {}) } } as const;
}

export interface Customer { id: number; displayName: string }

/** 口座フォームの入力(すべて文字列)。金額列は「入金/出金」か「符号付き金額」のどちらか一方。 */
export interface AccountForm {
  name: string; bankName: string; branchName: string; accountType: string; accountLast4: string;
  headerRow: string; encoding: string; amountMode: 'split' | 'signed';
  bookedOn: string; description: string; deposit: string; withdrawal: string; signedAmount: string; balance: string;
}
export function buildAccountBody(f: AccountForm, archived?: boolean):
  { ok: true; body: object } | { ok: false; message: string } {
  const name = f.name.trim();
  if (!name) return { ok: false, message: '口座名を入力してください。' };
  const last4 = f.accountLast4.trim();
  if (last4 && !/^\d{4}$/.test(last4)) return { ok: false, message: '口座番号の下4桁は数字4桁で入力してください。' };
  const headerRow = Number(f.headerRow);
  if (!Number.isInteger(headerRow) || headerRow < 1 || headerRow > 100) {
    return { ok: false, message: '見出し行は1〜100の整数で入力してください。' };
  }
  const col = (v: string) => v.trim() || undefined;
  if (!col(f.bookedOn) || !col(f.description)) return { ok: false, message: '日付列と摘要列の見出し名を入力してください。' };
  const amountColumns = f.amountMode === 'signed'
    ? { signedAmount: col(f.signedAmount) }
    : { deposit: col(f.deposit), withdrawal: col(f.withdrawal) };
  const hasAmount = f.amountMode === 'signed' ? !!amountColumns.signedAmount
    : !!(('deposit' in amountColumns && amountColumns.deposit) || ('withdrawal' in amountColumns && amountColumns.withdrawal));
  if (!hasAmount) {
    return { ok: false, message: f.amountMode === 'signed'
      ? '符号付き金額の列名を入力してください。' : '入金列か出金列の少なくとも一方を入力してください。' };
  }
  return {
    ok: true,
    body: {
      name, bankName: col(f.bankName), branchName: col(f.branchName), accountType: f.accountType,
      accountLast4: last4 || undefined,
      csvProfile: {
        headerRow, encoding: f.encoding,
        columns: { bookedOn: col(f.bookedOn), description: col(f.description), ...amountColumns, balance: col(f.balance) },
      },
      ...(archived === undefined ? {} : { archived }),
    },
  };
}
export function accountToForm(a: BankAccount | null): AccountForm {
  const c = a?.csvProfile.columns;
  return {
    name: a?.name ?? '', bankName: a?.bankName ?? '', branchName: a?.branchName ?? '',
    accountType: a?.accountType ?? 'ordinary', accountLast4: a?.accountLast4 ?? '',
    headerRow: String(a?.csvProfile.headerRow ?? 1), encoding: a?.csvProfile.encoding ?? 'auto',
    amountMode: c?.signedAmount ? 'signed' : 'split',
    bookedOn: c?.bookedOn ?? '日付', description: c?.description ?? '摘要',
    deposit: c ? c.deposit ?? '' : '入金金額', withdrawal: c ? c.withdrawal ?? '' : '出金金額',
    signedAmount: c?.signedAmount ?? '', balance: c?.balance ?? '',
  };
}

export interface RuleForm extends OutboundRule {
  name: string; pattern: string; matchType: string; direction: string; priority: string;
  action: RuleAction; customerId: string; excludeReason: string; bankAccountId: string;
  amountMin: string; amountMax: string; enabled: boolean;
}
export function buildRuleBody(f: RuleForm): { ok: true; body: object } | { ok: false; message: string } {
  if (!f.name.trim()) return { ok: false, message: 'ルール名を入力してください。' };
  if ([...f.pattern.trim()].length < 2) return { ok: false, message: '照合する文字列は2文字以上で入力してください。' };
  const priority = f.priority.trim() === '' ? 100 : Number(f.priority);
  if (!Number.isInteger(priority) || priority < 0 || priority > 9999) {
    return { ok: false, message: '優先度は0〜9999の整数で入力してください。' };
  }
  const bounds = [f.amountMin.trim(), f.amountMax.trim()];
  for (const value of bounds) {
    if (!value) continue;
    if (!/^\d+$/.test(value)) return { ok: false, message: '金額の範囲は0以上の整数で入力してください。' };
    if (BigInt(value) > BigInt(Number.MAX_SAFE_INTEGER)) {
      return { ok: false, message: '金額は9,007,199,254,740,991円以下で入力してください。' };
    }
  }
  const [min = null, max = null] = bounds.map((value) => value ? Number(value) : null);
  if (min !== null && max !== null && min > max) return { ok: false, message: '金額の下限が上限を超えています。' };
  if ((f.action === 'expense_proposal' || f.action === 'withdrawal_kind') && f.direction !== 'out') {
    return { ok: false, message: '対象は出金を選んでください。' };
  }
  if (f.action === 'expense_proposal' && !f.expenseCategory?.trim()) return { ok: false, message: '経費科目を入力してください。' };
  if (f.action === 'withdrawal_kind' && !f.withdrawalKind) return { ok: false, message: '出金区分を選んでください。' };
  if (f.action === 'customer' && !f.customerId) return { ok: false, message: '提案する顧客を選んでください。' };
  if (f.action === 'exclude' && !f.excludeReason) return { ok: false, message: '除外の理由を選んでください。' };
  return {
    ok: true,
    body: {
      name: f.name.trim(), pattern: f.pattern.trim(), matchType: f.matchType, direction: f.direction, priority,
      enabled: f.enabled, bankAccountId: f.bankAccountId ? Number(f.bankAccountId) : null,
      amountMin: min, amountMax: max, action: f.action,
      ...(f.action === 'expense_proposal' && { vendorId: f.vendorId ?? null, expenseCategory: f.expenseCategory?.trim(),
        invoiceStatus: f.invoiceStatus ?? null, taxRateBps: f.taxRateBps ?? null }),
      ...(f.action === 'withdrawal_kind' && { withdrawalKind: f.withdrawalKind }),
      customerId: f.action === 'customer' ? Number(f.customerId) : null,
      excludeReason: f.action === 'exclude' ? f.excludeReason : null,
    },
  };
}
export function ruleToForm(r: ClassificationRule | null, pattern = ''): RuleForm {
  return {
    vendorId: r?.vendorId, expenseCategory: r?.expenseCategory, invoiceStatus: r?.invoiceStatus,
    taxRateBps: r?.taxRateBps, withdrawalKind: r?.withdrawalKind,
    name: r?.name ?? '', pattern: r?.pattern ?? pattern, matchType: r?.matchType ?? 'contains',
    direction: r?.direction ?? 'in', priority: String(r?.priority ?? 100), action: r?.action ?? 'customer',
    customerId: r?.customerId ? String(r.customerId) : '', excludeReason: r?.excludeReason ?? '',
    bankAccountId: r?.bankAccountId ? String(r.bankAccountId) : '',
    amountMin: r?.amountMin == null ? '' : String(r.amountMin), amountMax: r?.amountMax == null ? '' : String(r.amountMax),
    enabled: r?.enabled ?? true,
  };
}

/** ルール提案の説明文。提案は表示のみで、明細・消込は一切書き換えない。 */
export function describeSuggestion(s: RuleSuggestion | null, customers: Customer[]): string {
  if (!s) return '';
  if (s.action === 'expense_proposal') return `経費提案　${s.expenseCategory}${s.vendorId ? '　支払先 #' + s.vendorId : ''}`;
  if (s.action === 'withdrawal_kind') return s.withdrawalKind === 'transfer' ? '口座間振替' : s.withdrawalKind === 'owner_draw' ? '事業主貸' : '納税・源泉納付';
  if (s.action === 'customer') {
    const name = customers.find((c) => c.id === s.customerId)?.displayName;
    return `顧客「${name ?? `#${s.customerId}`}」の入金かもしれません`;
  }
  return `除外候補: ${s.excludeReason ? EXCLUDE_REASON_LABELS[s.excludeReason] : ''}`;
}

/** 承認ダイアログに出す内訳(件数・入金合計)。 */
export function confirmSummary(items: { amount: Yen }[]): string[] {
  return [`${items.length}件`, `入金合計 ${totalAmount(items).toLocaleString('ja-JP')}円`,
    '承認すると入金記録が作成されます(後から取消できます)'];
}
