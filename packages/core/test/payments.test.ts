import { describe, expect, it } from 'vitest';
import { bootstrap } from '../src/db/bootstrap.js';
import type { DB } from '../src/db/connection.js';
import { getOrder } from '../src/services/sales.js';
import { deletePayment, listPaymentsByOrder, paymentSummaryForOrder, recordPayment } from '../src/services/payments.js';

describe('payments service', () => {
  it('部分入金では paid にせず、満額入金で paid にする', () => {
    const db = bootstrap({ filename: ':memory:' });
    const orderId = seedOrder(db, { orderNo: 'PAY-001', total: 10_000, paymentStatus: 'pending' });

    const first = recordPayment(db, { orderId, paidOn: '2026-06-20', amount: 4_000, method: 'bank', note: 'first' });
    expect(first).toMatchObject({ orderId, paidOn: '2026-06-20', amount: 4_000, method: 'bank', note: 'first' });
    expect(getOrder(db, orderId)?.paymentStatus).toBe('pending');
    expect(paymentSummaryForOrder(db, orderId)).toEqual({
      orderId,
      orderTotal: 10_000,
      paidTotal: 4_000,
      unpaidAmount: 6_000,
    });

    recordPayment(db, { orderId, paidOn: '2026-06-25', amount: 6_000 });
    expect(getOrder(db, orderId)?.paymentStatus).toBe('paid');
    expect(listPaymentsByOrder(db, orderId).map((payment) => payment.amount)).toEqual([4_000, 6_000]);

    db.close();
  });

  it('入金削除後に満額未満なら payment_status を pending に戻し、監査ログを記録する', () => {
    const db = bootstrap({ filename: ':memory:' });
    const orderId = seedOrder(db, { orderNo: 'PAY-DEL-001', total: 10_000, paymentStatus: 'pending' });
    const first = recordPayment(db, { orderId, paidOn: '2026-06-20', amount: 4_000 });
    recordPayment(db, { orderId, paidOn: '2026-06-21', amount: 6_000 });
    expect(getOrder(db, orderId)?.paymentStatus).toBe('paid');

    expect(deletePayment(db, first.id)).toBe(true);
    expect(getOrder(db, orderId)?.paymentStatus).toBe('pending');
    expect(paymentSummaryForOrder(db, orderId)).toMatchObject({ paidTotal: 6_000, unpaidAmount: 4_000 });

    const auditActions = db
      .prepare('SELECT action FROM audit_logs WHERE entity_type = ? ORDER BY id ASC')
      .all('payment_record') as Array<{ action: string }>;
    expect(auditActions.map((row) => row.action)).toEqual(['create', 'create', 'delete']);

    db.close();
  });

  it('存在しない order_id は明示エラー', () => {
    const db = bootstrap({ filename: ':memory:' });
    expect(() => recordPayment(db, { orderId: 999, paidOn: '2026-06-20', amount: 1 })).toThrow('order not found: 999');
    expect(() => listPaymentsByOrder(db, 999)).toThrow('order not found: 999');
    expect(() => paymentSummaryForOrder(db, 999)).toThrow('order not found: 999');
    db.close();
  });
});

function seedOrder(db: DB, input: { orderNo: string; total: number; paymentStatus: string }): number {
  const result = db
    .prepare(
      `INSERT INTO orders (order_no, ordered_at, channel, subtotal_tax_included, tax_amount, payment_status)
       VALUES (@orderNo, @orderedAt, @channel, @total, @taxAmount, @paymentStatus)`,
    )
    .run({
      orderNo: input.orderNo,
      orderedAt: '2026-06-20',
      channel: 'direct',
      total: input.total,
      taxAmount: 909,
      paymentStatus: input.paymentStatus,
    });
  return Number(result.lastInsertRowid);
}
