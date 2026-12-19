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

const ERROR_CODE_MAP: Record<string, string> = {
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
