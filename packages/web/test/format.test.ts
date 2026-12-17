import { describe, expect, it } from 'vitest';
import {
  bpsToPercentStr,
  calcTaxIncludedInt,
  formatYen,
  formatYenPrint,
  normalizeNumericInput,
  orderStatusBadgeClass,
  orderStatusLabel,
  parseNonNegativeInt,
  percentStrToBps,
  toJapaneseError,
} from '../src/lib/format.js';

describe('format utilities (integer-safe)', () => {
  it('formats yen for screen and print consistently', () => {
    expect(formatYen(0)).toBe('¥0');
    expect(formatYen(110000)).toBe('¥110,000');
    expect(formatYen(-5500)).toBe('−¥5,500');
    expect(formatYenPrint(110000)).toBe('¥110,000');
  });

  it('normalizes full-width digits, commas, and currency marks', () => {
    expect(normalizeNumericInput('１１０，０００円')).toBe('110000');
    expect(normalizeNumericInput(' ¥ 12,800 ')).toBe('12800');
    expect(parseNonNegativeInt('１２，８００')).toBe(12800);
    expect(parseNonNegativeInt('0')).toBe(0);
    expect(parseNonNegativeInt('-100')).toBeNull();
    expect(parseNonNegativeInt('12.5')).toBeNull();
    expect(parseNonNegativeInt('')).toBeNull();
  });

  it('converts bps <-> percent without floating point arithmetic', () => {
    expect(bpsToPercentStr(10000)).toBe('100');
    expect(bpsToPercentStr(5000)).toBe('50');
    expect(bpsToPercentStr(3333)).toBe('33.33');
    expect(bpsToPercentStr(550)).toBe('5.5');
    expect(bpsToPercentStr(0)).toBe('0');

    expect(percentStrToBps('100')).toBe(10000);
    expect(percentStrToBps('50%')).toBe(5000);
    expect(percentStrToBps('３３．３３％')).toBe(3333);
    expect(percentStrToBps('5.5')).toBe(550);
    expect(percentStrToBps('0')).toBe(0);
    expect(percentStrToBps('100.01')).toBeNull();
    expect(percentStrToBps('-10')).toBeNull();
    expect(percentStrToBps('abc')).toBeNull();
  });

  it('calculates included tax using integer division', () => {
    expect(calcTaxIncludedInt(110000, 10)).toBe(10000);
    expect(calcTaxIncludedInt(10800, 8)).toBe(800);
    expect(calcTaxIncludedInt(1000, 10)).toBe(90);
    expect(calcTaxIncludedInt(10000, 0)).toBe(0);
    expect(calcTaxIncludedInt(0, 10)).toBe(0);
  });

  it('maps order statuses to Japanese labels and badge classes', () => {
    expect(orderStatusLabel('paid')).toBe('入金済み');
    expect(orderStatusLabel('unpaid')).toBe('未入金');
    expect(orderStatusLabel('partial')).toBe('一部入金');
    expect(orderStatusBadgeClass('paid')).toBe('badge badge-ok');
    expect(orderStatusBadgeClass('unpaid')).toBe('badge badge-warn');
    expect(orderStatusBadgeClass('cancelled')).toBe('badge badge-danger');
  });

  it('translates API error objects into actionable Japanese messages', () => {
    const withMsg = Object.assign(new Error('API POST /api/sales failed: 400'), {
      data: { error: 'invalid_payload', message: '税込金額が不正です' },
    });
    expect(toJapaneseError(withMsg)).toBe('税込金額が不正です');

    const withCode = Object.assign(new Error('API DELETE /api/expenses/1 failed: 409'), {
      data: { error: 'linked_fee_expense' },
    });
    expect(toJapaneseError(withCode)).toContain('入金記録に連動した振込手数料');

    const statusOnly = new Error('API GET /api/sales/999 failed: 404');
    expect(toJapaneseError(statusOnly)).toContain('404');
  });
});
