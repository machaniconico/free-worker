const MIN_YEAR = 2000;
const MAX_YEAR = 2100;

/**
 * 対象年の選択肢(昇順・重複なし)。当年の10年前から翌年まで、データのある年の前後年、
 * extraYears(URL クエリ・ルールパックの年分)を 2000–2100 に限って返し、選択中の年は必ず含める。
 * データのない年も、所得控除だけを登録した過去年を開けるように残す。
 */
export function buildYearOptions(
  dates: ReadonlyArray<string | null | undefined>,
  currentYear: number,
  selectedYear: number,
  extraYears: ReadonlyArray<number> = [],
): number[] {
  const candidates = [...extraYears];
  for (let y = currentYear - 10; y <= currentYear + 1; y += 1) candidates.push(y);
  for (const date of dates) {
    const match = /^(\d{4})[-/]/.exec(date ?? '');
    if (!match) continue;
    const year = Number(match[1]);
    candidates.push(year - 1, year, year + 1);
  }
  const years = new Set(
    candidates.filter((y) => Number.isInteger(y) && y >= MIN_YEAR && y <= MAX_YEAR),
  );
  years.add(selectedYear);
  return [...years].sort((a, b) => a - b);
}

/** 2000–2100 の整数年か。 */
export function isSelectableYear(year: number): boolean {
  return Number.isInteger(year) && year >= MIN_YEAR && year <= MAX_YEAR;
}

/**
 * 「他の年を指定」欄の入力を年に変換する。前後の空白だけを許し、半角4桁で 2000–2100 の時だけ年を返す。
 * 入力途中の『202』や範囲外・全角・小数は null(API を呼ばない)。
 */
export function parseYearInput(text: string): number | null {
  const match = /^\s*(\d{4})\s*$/.exec(text);
  if (!match) return null;
  const year = Number(match[1]);
  return isSelectableYear(year) ? year : null;
}

/** 前年・翌年ボタン用。2000–2100 を越える移動は null(ボタンを無効化する)。 */
export function shiftYear(year: number, delta: number): number | null {
  const next = year + delta;
  return isSelectableYear(next) ? next : null;
}
