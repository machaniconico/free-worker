import { expect, it } from 'vitest';
import { selectRows, selectedAmount, yen, type LedgerRow } from '../src/lib/ledgerList.js';

it('ページを越えて選択を保持し同じIDは一度だけ整数加算する', () => {
  const row = (id: number, amountTaxIncluded: string): LedgerRow => ({ id, amountTaxIncluded, taxAmount: null });
  const first = [row(1, '9007199254740993'), row(2, '1')];
  const page = selectRows(new Map<number, LedgerRow>(), first, true);
  const both = selectRows(page, [row(1, '9007199254740993'), row(3, '10')], true);
  expect(selectedAmount(both.values())).toBe('9007199254741004');
  expect(selectedAmount(selectRows(both, first, false).values())).toBe('10');
  expect(page.size).toBe(2);
  expect(yen('9223372036854775807')).toBe('¥9,223,372,036,854,775,807');
});
