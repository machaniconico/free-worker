import Fastify, { type FastifyInstance } from 'fastify';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { bootstrap, type DB } from '@free-worker/core';
import { paymentsRoutes } from '../src/routes/payments.js';

declare module 'fastify' {
  interface FastifyInstance {
    db: DB;
  }
}

let app: FastifyInstance;
let db: DB;

beforeEach(async () => {
  db = bootstrap({ filename: ':memory:' });
  app = Fastify({ logger: false });
  app.decorate('db', db);
  await app.register(paymentsRoutes, { prefix: '/api/payments' });
});

afterEach(async () => {
  await app.close();
  db.close();
});

describe('paymentsRoutes', () => {
  it('POST/GET/DELETE で入金を記録・照会・削除できる', async () => {
    const orderId = seedOrder(db, { orderNo: 'PAY-ROUTE-001', total: 10_000, paymentStatus: 'pending' });

    const partial = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId, paidOn: '2026-06-20', amount: 4_000, method: 'bank', note: 'first' },
    });
    expect(partial.statusCode).toBe(201);
    expect(partial.json()).toMatchObject({ orderId, paidOn: '2026-06-20', amount: 4_000, method: 'bank' });
    expect(paymentStatus(db, orderId)).toBe('pending');

    const full = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId, paidOn: '2026-06-21', amount: 6_000 },
    });
    expect(full.statusCode).toBe(201);
    expect(paymentStatus(db, orderId)).toBe('paid');

    const list = await app.inject({ method: 'GET', url: `/api/payments?orderId=${orderId}` });
    expect(list.statusCode).toBe(200);
    expect(list.json()).toMatchObject({
      payments: [{ amount: 4_000 }, { amount: 6_000 }],
      summary: { orderId, orderTotal: 10_000, paidTotal: 10_000, unpaidAmount: 0 },
    });

    const deleted = await app.inject({ method: 'DELETE', url: `/api/payments/${partial.json().id}` });
    expect(deleted.statusCode).toBe(204);
    expect(paymentStatus(db, orderId)).toBe('pending');
  });

  it('負値・0円・不正日付・存在しない orderId を 4xx で弾く', async () => {
    const orderId = seedOrder(db, { orderNo: 'PAY-ROUTE-VALID-001', total: 10_000, paymentStatus: 'pending' });

    const negative = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId, paidOn: '2026-06-20', amount: -1 },
    });
    expect(negative.statusCode).toBe(400);

    const zero = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId, paidOn: '2026-06-20', amount: 0 },
    });
    expect(zero.statusCode).toBe(400);

    const badDate = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId, paidOn: '2026/06/20', amount: 1 },
    });
    expect(badDate.statusCode).toBe(400);

    const missingOrder = await app.inject({
      method: 'POST',
      url: '/api/payments',
      payload: { orderId: 999, paidOn: '2026-06-20', amount: 1 },
    });
    expect(missingOrder.statusCode).toBe(404);
    expect(missingOrder.json().error).toBe('order_not_found');
  });

  it('GET と DELETE の不正IDを 4xx にする', async () => {
    const badQuery = await app.inject({ method: 'GET', url: '/api/payments?orderId=0' });
    expect(badQuery.statusCode).toBe(400);

    const missingOrder = await app.inject({ method: 'GET', url: '/api/payments?orderId=999' });
    expect(missingOrder.statusCode).toBe(404);

    const badDelete = await app.inject({ method: 'DELETE', url: '/api/payments/not-number' });
    expect(badDelete.statusCode).toBe(400);

    const missingDelete = await app.inject({ method: 'DELETE', url: '/api/payments/999' });
    expect(missingDelete.statusCode).toBe(404);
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

function paymentStatus(db: DB, orderId: number): string {
  const row = db.prepare('SELECT payment_status FROM orders WHERE id = ?').get(orderId) as { payment_status: string };
  return row.payment_status;
}
