/**
 * 金額ユーティリティ。金額は整数(円・最小通貨単位)で扱う。
 * 日本の消費税(標準10% / 軽減8%)を前提に、税込/税抜/税額を相互変換する。
 * 丸めはここに集約する(UI/サーバで独自に丸めない)。
 */

export const TAX_RATE_STANDARD = 0.1;
export const TAX_RATE_REDUCED = 0.08;

export type RoundMode = 'floor' | 'round' | 'ceil';

function exactRate(rate: number): [bigint, bigint] | undefined {
  if (rate === TAX_RATE_STANDARD) return [1n, 10n];
  if (rate === TAX_RATE_REDUCED) return [2n, 25n];
  if (rate === 1 / 11) return [1n, 11n];
  return undefined;
}

function roundRatio(n: bigint, d: bigint, mode: RoundMode): number {
  // Euclidean remainder keeps ties toward +∞ even for negative amounts.
  const remainder = ((n % d) + d) % d;
  const floor = (n - remainder) / d;
  const up = mode === 'ceil' ? remainder > 0n : mode === 'round' && remainder * 2n >= d;
  return Number(up ? floor + 1n : floor);
}

function applyRound(value: number, mode: RoundMode): number {
  switch (mode) {
    case 'floor':
      return Math.floor(value);
    case 'ceil':
      return Math.ceil(value);
    case 'round':
      // 0.5 は四捨五入(銀行丸めではなく一般的な切り上げ)
      return Math.round(value);
  }
}

/** 税込金額に含まれる消費税額を求める。既定は円未満切り捨て。 */
export function taxFromInclusive(
  inclusive: number,
  rate: number = TAX_RATE_STANDARD,
  mode: RoundMode = 'floor',
): number {
  assertIntYen(inclusive);
  const ratio = exactRate(rate);
  if (ratio) return roundRatio(BigInt(inclusive) * ratio[0], ratio[0] + ratio[1], mode);
  const tax = inclusive - inclusive / (1 + rate);
  return applyRound(tax, mode);
}

/** 税込金額から税抜金額を求める。 */
export function exclusiveFromInclusive(
  inclusive: number,
  rate: number = TAX_RATE_STANDARD,
  mode: RoundMode = 'floor',
): number {
  return inclusive - taxFromInclusive(inclusive, rate, mode);
}

/** 税抜金額から税込金額を求める。 */
export function inclusiveFromExclusive(
  exclusive: number,
  rate: number = TAX_RATE_STANDARD,
  mode: RoundMode = 'floor',
): number {
  assertIntYen(exclusive);
  const ratio = exactRate(rate);
  if (ratio) return exclusive + roundRatio(BigInt(exclusive) * ratio[0], ratio[1], mode);
  return exclusive + applyRound(exclusive * rate, mode);
}

/** 税込合計(複数明細)。各 unit_price_tax_included * qty の単純合計。 */
export function sumTaxIncluded(items: ReadonlyArray<{ unitPriceTaxIncluded: number; quantity: number }>): number {
  return items.reduce((acc, it) => {
    assertIntYen(it.unitPriceTaxIncluded);
    return acc + it.unitPriceTaxIncluded * it.quantity;
  }, 0);
}

/** 円表記(総額表示用)。例: 1280 -> "¥1,280" */
export function formatYen(amount: number): string {
  const sign = amount < 0 ? '-' : '';
  const abs = Math.abs(Math.trunc(amount));
  return `${sign}¥${abs.toLocaleString('ja-JP')}`;
}

/**
 * 報酬・料金の源泉徴収税額を計算する(給与ではなく事業者報酬の標準税率)。
 * 国税庁ルール: 100万円以下 10.21%、超過分 20.42%。端数は切り捨て。
 */
export function computeWithholdingTax(base: number): number {
  assertNonNegativeIntYen(base);
  if (base <= 1_000_000) {
    return applyBpsFloor(base, 1021);
  }
  return applyBpsFloor(base - 1_000_000, 2042) + 102_100;
}

/** Apply an integer business-use rate, rounding down the absolute amount. */
export function applyBpsFloor(amount: number, bps: number): number {
  assertIntYen(amount);
  if (!Number.isInteger(bps) || bps < 0 || bps > 10_000) throw new RangeError('bps must be between 0 and 10000');
  return Number(BigInt(amount) * BigInt(bps) / 10_000n);
}

function assertIntYen(n: number): void {
  if (!Number.isSafeInteger(n)) {
    throw new Error(`金額は整数(円)で扱ってください: ${n}`);
  }
}

function assertNonNegativeIntYen(n: number): void {
  if (!Number.isSafeInteger(n) || n < 0) {
    throw new Error(`金額は非負整数(円)で扱ってください: ${n}`);
  }
}
