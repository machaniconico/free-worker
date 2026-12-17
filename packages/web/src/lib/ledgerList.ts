import { useEffect, useRef } from 'react';
import { useLocation } from 'react-router-dom';
import { api } from '../api.js';
import { missingTarget, validId } from './agenda.js';
import { toJapaneseError } from './format.js';

export interface LedgerRow {
  id: number;
  amountTaxIncluded: string;
  taxAmount: string | null;
  category?: string;
  warnings?: string[];
}
export interface Totals { count: number; amountTaxIncluded: string; taxAmount: string; withholdingTax: string }
export interface LedgerPage<T> {
  items: T[];
  nextCursor: string | null;
  pageTotals: Totals;
  filteredTotals: Totals | null;
}
export function yen(value: string | null) {
  return value == null ? '—' : '¥' + BigInt(value).toLocaleString('ja-JP');
}
export function selectRows<T extends LedgerRow>(current: Map<number,T>, rows: T[], checked: boolean) {
  const next = new Map(current);
  for (const row of rows) {
    if (checked) next.set(row.id, row);
    else next.delete(row.id);
  }
  return next;
}
export function selectedAmount(rows: Iterable<LedgerRow>) {
  let total = 0n;
  for (const row of rows) total += BigInt(row.amountTaxIncluded);
  return total.toString();
}

export function useLedgerDetail<T>(kind: 'sales' | 'expenses', open: (row: T) => void, fail: (message: string) => void) {
  const location = useLocation();
  const seq = useRef(0);
  const key = kind === 'sales' ? 'orderId' : 'expenseId';
  const id = new URLSearchParams(location.search).get(key);
  function fetchDetail(raw: string | number, action: (row: T) => void) {
    const request = ++seq.current;
    if (!validId(raw)) return fail(missingTarget);
    void api.get<T>('/api/' + kind + '/' + raw)
      .then(row => { if (request === seq.current) action(row); })
      .catch((error: unknown) => {
        if (request === seq.current) fail(error instanceof Error && error.message.endsWith('404') ? missingTarget : toJapaneseError(error));
      });
  }
  useEffect(() => {
    if (id !== null) fetchDetail(id, open);
    return () => { ++seq.current; };
  }, [id, location.key]);
  return fetchDetail;
}
