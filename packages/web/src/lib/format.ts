/**
 * UI 表示・入力補助用の純粋ユーティリティ。
 * 金額・按分率はすべて整数演算（浮動小数不使用）で扱う。
 */

/** "¥1,200" / "−¥1,200"(U+2212)。-0 は "¥0"。 */
export function formatYen(amount: number): string {
  const sign = amount < 0 ? '−' : '';
  return `${sign}¥${Math.abs(amount).toLocaleString('ja-JP')}`;
}

export function formatYenPrint(amount: number): string {
  return formatYen(amount);
}

export function todayStr(now: Date = new Date()): string {
  const y = now.getFullYear();
  const m = String(now.getMonth() + 1).padStart(2, '0');
  const d = String(now.getDate()).padStart(2, '0');
  return `${y}-${m}-${d}`;
}

export function currentMonth(now: Date = new Date()): string {
  const y = now.getFullYear();
  const m = String(now.getMonth() + 1).padStart(2, '0');
  return `${y}-${m}`;
}

/**
 * 全角数字・カンマ・円記号・空白を取り除いて半角数字文字列へ正規化する。
 */
export function normalizeNumericInput(raw: string): string {
  return raw
    .normalize('NFKC')
    .replace(/[,\s¥円]/g, '')
    .trim();
}

/**
 * 非負整数としてパースする。空文字や不正値は null を返す。
 */
export function parseNonNegativeInt(raw: string): number | null {
  const norm = normalizeNumericInput(raw);
  if (!/^\d+$/.test(norm)) return null;
  const n = Number(norm);
  return Number.isSafeInteger(n) ? n : null;
}

/**
 * bps (0..10000) をパーセント文字列へ変換する（整数演算のみ）。
 * 例: 10000 -> "100", 5000 -> "50", 3333 -> "33.33", 500 -> "5"
 */
export function bpsToPercentStr(bps: number): string {
  if (!Number.isInteger(bps) || bps < 0 || bps > 10_000) return '';
  const whole = Math.floor(bps / 100);
  const frac = bps % 100;
  if (frac === 0) return String(whole);
  const fracStr = String(frac).padStart(2, '0').replace(/0+$/, '');
  return `${whole}.${fracStr}`;
}

/**
 * パーセント文字列 ("0" 〜 "100", 小数第2位まで) を整数 bps (0..10000) へ変換する。
 * 浮動小数は一切使わない。不正値は null を返す。
 */
export function percentStrToBps(raw: string): number | null {
  const norm = raw.normalize('NFKC').replace(/[%\s％]/g, '').trim();
  const match = /^(\d{1,3})(?:\.(\d{1,2}))?$/.exec(norm);
  if (!match) return null;
  const whole = Number(match[1]);
  const frac = Number((match[2] ?? '').padEnd(2, '0'));
  const bps = whole * 100 + frac;
  return bps >= 0 && bps <= 10_000 ? bps : null;
}

/**
 * 税込金額（整数円）と税率（整数 %: 10, 8, 0）から内税額を整数除算（切り捨て）で算出する。
 */
export function calcTaxIncludedInt(amountTaxIncluded: number, ratePercent: number): number {
  if (!Number.isSafeInteger(amountTaxIncluded) || amountTaxIncluded <= 0 || ratePercent <= 0) return 0;
  return Math.floor((amountTaxIncluded * ratePercent) / (100 + ratePercent));
}

const ORDER_STATUS_LABELS: Record<string, string> = {
  paid: '入金済み',
  unpaid: '未入金',
  partial: '一部入金',
  pending: '保留',
  refunded: '返金済み',
  cancelled: 'キャンセル',
};

export function orderStatusLabel(status?: string | null): string {
  if (!status) return '—';
  return ORDER_STATUS_LABELS[status] ?? status;
}

export function orderStatusBadgeClass(status?: string | null): string {
  switch (status) {
    case 'paid':
      return 'badge badge-ok';
    case 'partial':
    case 'pending':
      return 'badge badge-info';
    case 'unpaid':
      return 'badge badge-warn';
    case 'refunded':
    case 'cancelled':
      return 'badge badge-danger';
    default:
      return 'badge badge-default';
  }
}

export const RESTORE_TICKET_MESSAGES = {
  restore_requires_dedicated_command: '本復元はデスクトップ版のバックアップ管理から実行してください。',
  restore_file_invalid: 'バックアップを開けません。拡張子が .fwbak のファイルを選び直してください。',
  restore_ticket_invalid: 'この選択は無効です。バックアップを選び直してください。',
  restore_ticket_expired: '選択の有効期限が切れました。バックアップを選び直してください。',
  restore_file_changed: '選択後にファイルが変更されました。内容を確認し、バックアップを選び直してください。',
  invalid_backup: 'ファイルとパスフレーズを確認し、バックアップを選び直してください。',
};

export const ERROR_CODE_MAP: Record<string, string> = {
  ...RESTORE_TICKET_MESSAGES,
  db_already_open: 'このデータフォルダーは使用中です。先に起動したアプリを終了してください。',
  corrected_invoice_no_change: '元文書と現在の内容に差がありません。訂正する項目を確認してください。',
  corrected_invoice_original_invalid: '発行済みの領収書、納品書、返還文書を選んでください。',
  corrected_invoice_source_missing: '訂正に必要な元の受注や返金記録が見つかりません。',
  reason_required: '訂正理由を1〜200文字で入力してください。',
  credit_note_already_issued: 'この返金の文書は発行済みです。発行履歴から開いてください。',
  credit_note_original_invalid: '同じ注文の発行済み領収書か納品書を選んでください。',
  credit_note_legacy_refund: '旧形式の返金には金額の記録がないため発行できません。',
  credit_note_prior_refund_unknown: '直前の返金額が不明なため発行できません。',
  credit_note_no_return_amount: '返還額が正の金額になっていません。',
  credit_note_allocation_required: '標準税率と軽減税率の返還額をそれぞれ入力してください。',
  credit_note_allocation_invalid: '税率別の返還額と合計額を確認してください。',
  future_issue_date: '発行日は本日までの日付を指定してください。',
  invalid_issue_date: '対象日以降の発行日を指定してください。',
  print_document_not_issuable: '訂正後の書類の発行条件を確認してください。',
  not_withdrawal: '出金明細を選んでください。',
  not_deposit: '入金明細を選んでください。',
  bank_transaction_excluded: '除外を解除してから消込してください。',
  bank_transaction_in_use: 'この明細は承認待ちまたは消込済みです。',
  invalid_classification_rule: '分類ルールの対象、支払先、提案内容を確認してください。',
  allocation_target_invalid: '充当先を選んでください。',
  allocation_amount_invalid: '充当額は1円以上で入力してください。',
  allocation_amount_mismatch: '充当額が対象の金額と一致しません。',
  allocation_note_required: '外注に紐づかない納税にはメモが必要です。',
  allocation_duplicate_target: '同じ充当先が重複しています。',
  allocation_exceeds_transaction: '充当額の合計が出金額を超えています。',
  allocation_sum_mismatch: '充当額の合計が出金額と一致しません。',
  allocation_expense_not_found: '対象の経費が見つかりません。',
  allocation_subcontract_not_found: '対象の外注発注が見つかりません。',
  expense_already_allocated: 'この経費はすでに充当されています。',
  expense_not_allocatable: '手数料や外注に紐づく経費は充当できません。',
  expense_reconciled: '消込済みの経費です。先に消込を取り消してください。',
  subcontract_payment_reconciled: '外注支払は消込済みです。先に出金消込を取り消してください。',
  subcontract_already_allocated: 'この外注はすでに充当されています。',
  subcontract_already_paid: '別の日に支払済みの外注です。',
  subcontract_not_payable: 'この外注は現在支払えません。',
  subcontract_paid_before_ordered: '出金日が発注日より前です。',
  subcontract_withholding_not_remittable: 'この外注の源泉税は納付対象外です。',
  subcontract_withholding_remitted: '源泉税の納付を先に取り消してください。',
  subcontract_state_diverged: '確定後に外注の内容が変わったため取り消せません。',
  subcontract_has_issued_document: '発行済みの書類があるため取り消せません。',
  subcontract_expense_linked: '経費と紐づいているため取り消せません。',
  reconciliation_not_staged: '承認待ちの消込を選んでください。',
  reconciliation_not_confirmed: '確定済みの消込を選んでください。',
  reconciliation_stale: '対象の情報が変わりました。再編集して保存してください。',
  reconciliation_confirm_failed: '消込を確定できませんでした。',
  withdrawal_proposal_candidate_invalid: '経費候補を選び直してください。',
  withdrawal_proposal_category_required: '経費の科目を入力してください。',
  duplicate_candidates_unacknowledged: '同額の経費を確認してください。',
  preview_stale: '内容が変わりました。プレビューを再取得してください。',
  period_has_unmatched_withdrawals: '未消込の出金があります。消込または除外してから確定締めしてください。',
  payout_platform_invalid: 'プラットフォーム名は半角小文字・数字で始まる32文字以内の識別子にしてください。',
  payout_period_invalid: '精算期間の開始日と終了日を確認してください。',
  payout_fee_invalid: '手数料の税区分、税率、登録番号を確認してください。',
  payout_line_invalid: '注文番号、金額、源泉徴収額を確認してください。',
  payout_order_not_found: '該当する注文番号がありません。',
  payout_line_duplicate_order: '同じ区分に同じ注文を複数回指定できません。',
  payout_amount_out_of_range: '金額は15桁以内で入力してください。',
  payout_identity_mismatch: '総売上から手数料・返金・源泉徴収を引いた額が振込額と一致しません。',
  payout_lines_gross_mismatch: '売上明細の合計が総売上と一致しません。',
  payout_lines_refund_mismatch: '返金明細の合計が返金額と一致しません。',
  payout_lines_withholding_mismatch: '明細の源泉徴収合計が精算書と一致しません。',
  payout_bank_amount_mismatch: '着金明細の金額が振込額と一致しません。',
  payout_bank_transaction_required: '着金明細を選んでください。',
  payout_line_order_missing: '明細の注文が見つかりません。',
  payout_line_before_order_date: '着金日が注文日より前です。',
  payout_line_exceeds_outstanding: '売上明細が未収額を超えています。',
  payout_line_refund_invalid: '返金額と注文の入金状況を確認してください。',
  payout_statement_duplicate: '同じ精算書番号または同じ内容の精算が登録済みです。',
  payout_stale: '精算対象が更新されました。再編集して保存してください。',
  payout_confirm_failed: '精算を確定できませんでした。',
  payout_not_staged: '承認待ちの精算を選んでください。',
  payout_not_confirmed: '確定済みの精算を選んでください。',
  payout_state_diverged: '確定後に関連記録が変更されたため取り消せません。',
  pack_preview_stale: '帳簿が更新されました。再プレビューして内容を確認してください。',
  pack_output_exists: '同名のフォルダがあります。別の保存先を選んでください。',
  pack_output_invalid: 'この保存先は使えません。証憑の管理領域外にあるフォルダを選んでください。',
  pack_passphrase_required: '証憑の暗号化には8文字以上のパスフレーズを入力してください。',
  pack_passphrase_unexpected: '証憑を同梱しない場合はパスフレーズを指定できません。',
  pack_evidence_integrity_failed: '証憑原本の整合性を確認できません。原本の欠落や変更を確認してください。',
  pack_confidentiality_check_failed: '機密保護の検査に失敗しました。帳簿データと重複しない別のパスフレーズを指定してください。',
  pack_generation_failed: 'パックを書き出せませんでした。もう一度お試しください。',
  not_found: '対象のデータが見つかりません。画面を再読み込みしてください。',
  invalid_id: '指定されたIDが正しくありません。',
  invalid_payload: '入力内容に誤りがあります。必須項目や数値を確認してください。',
  invalid_csv: 'CSVの形式が正しくありません。ヘッダ行と数値列を確認してください。',
  csv_required: 'CSVファイルを選択してください。',
  linked_fee_expense: '入金記録に連動した振込手数料のため、注文の入金記録側から削除・変更してください。',
  internal_error: 'ローカル処理でエラーが発生しました。入力内容を確認して再試行してください。',
};

/**
 * API・例外オブジェクトを日本語の分かりやすいメッセージに整形する。
 */
export function toJapaneseError(err: unknown): string {
  if (err && typeof err === 'object') {
    const data = (err as { data?: { message?: unknown; error?: unknown } }).data;
    if (typeof data?.message === 'string' && data.message.trim() && data.message !== data.error) {
      return data.message;
    }
    if (typeof data?.error === 'string' && data.error in ERROR_CODE_MAP) {
      return ERROR_CODE_MAP[data.error]!;
    }
  }
  const msg = err instanceof Error ? err.message : String(err);
  const statusMatch = /failed:\s*(\d{3})/.exec(msg);
  if (statusMatch) {
    const code = Number(statusMatch[1]);
    if (code === 400) return '入力内容を確認してください（400）。';
    if (code === 404) return '対象データが見つかりませんでした（404）。';
    if (code === 409) return '他のデータと競合しているため処理できませんでした（409）。';
    if (code >= 500) return `ローカル処理でエラーが発生しました（${code}）。`;
  }
  return msg || '処理に失敗しました。';
}
