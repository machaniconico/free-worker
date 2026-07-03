import Fastify, { type FastifyInstance } from 'fastify';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { bootstrap, type DB } from '@free-worker/core';
import { recurringBillingRoutes } from '../src/routes/recurring-billing.js';

declare module 'fastify' {
  interface FastifyInstance {
    db: DB;
  }
}

let app: FastifyInstance;
let db: DB;

beforeEach(async () => {
  db = bootstrap({ filename: ':memory:' });
  seedProduct(db, 1);
  app = Fastify({ logger: false });
  app.decorate('db', db);
  await app.register(recurringBillingRoutes);
});

afterEach(async () => {
  await app.close();
  db.close();
});

describe('recurringBillingRoutes', () => {
  it('handles recurring billing CRUD and status transitions via inject', async () => {
    const created = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings',
      payload: {
        customerId: null,
        productId: 1,
        planName: '月額保守',
        amountTaxIncluded: 11_000,
        taxAmount: 1_000,
        billingPeriod: 'monthly',
        startDate: '2026-06-01',
        note: '初回契約',
      },
    });
    expect(created.statusCode).toBe(201);
    expect(created.json()).toMatchObject({
      id: expect.any(Number),
      productId: 1,
      planName: '月額保守',
      amountTaxIncluded: 11_000,
      billingPeriod: 'monthly',
      startDate: '2026-06-01',
      nextBillingDate: '2026-06-01',
      status: 'active',
    });
    const id = created.json<{ id: number }>().id;

    const fetched = await app.inject({ method: 'GET', url: `/api/recurring-billings/${id}` });
    expect(fetched.statusCode).toBe(200);
    expect(fetched.json()).toMatchObject({ id, planName: '月額保守' });

    const updated = await app.inject({
      method: 'PUT',
      url: `/api/recurring-billings/${id}`,
      payload: {
        planName: '月額保守 Pro',
        amountTaxIncluded: 16_500,
        taxAmount: 1_500,
        nextBillingDate: '2026-07-01',
        note: 'アップグレード',
      },
    });
    expect(updated.statusCode).toBe(200);
    expect(updated.json()).toMatchObject({
      id,
      planName: '月額保守 Pro',
      amountTaxIncluded: 16_500,
      taxAmount: 1_500,
      nextBillingDate: '2026-07-01',
      note: 'アップグレード',
    });

    const paused = await app.inject({
      method: 'POST',
      url: `/api/recurring-billings/${id}/status`,
      payload: { status: 'paused' },
    });
    expect(paused.statusCode).toBe(200);
    expect(paused.json()).toMatchObject({ id, status: 'paused' });

    const list = await app.inject({ method: 'GET', url: '/api/recurring-billings' });
    expect(list.statusCode).toBe(200);
    expect(list.json()).toHaveLength(1);
    expect(list.json()[0]).toMatchObject({ id, status: 'paused' });

    const deleted = await app.inject({ method: 'DELETE', url: `/api/recurring-billings/${id}` });
    expect(deleted.statusCode).toBe(204);

    const missing = await app.inject({ method: 'GET', url: `/api/recurring-billings/${id}` });
    expect(missing.statusCode).toBe(404);
  });

  it('generates due billings once and does not duplicate orders on rerun', async () => {
    const created = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings',
      payload: {
        productId: 1,
        planName: '月額ライセンス',
        amountTaxIncluded: 5_500,
        taxAmount: 500,
        billingPeriod: 'monthly',
        startDate: '2026-06-01',
        nextBillingDate: '2026-06-01',
      },
    });
    expect(created.statusCode).toBe(201);
    const billingId = created.json<{ id: number }>().id;

    const firstRun = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings/run',
      payload: { asOf: '2026-06-01' },
    });
    expect(firstRun.statusCode).toBe(200);
    expect(firstRun.json()).toMatchObject({
      asOf: '2026-06-01',
      errors: [],
      generated: [
        {
          billingId,
          order: {
            orderNo: `RB-${billingId}-2026-06-01`,
            orderedAt: '2026-06-01',
            channel: 'recurring',
            subtotalTaxIncluded: 5_500,
            taxAmount: 500,
          },
        },
      ],
    });

    const afterFirst = await app.inject({ method: 'GET', url: `/api/recurring-billings/${billingId}` });
    expect(afterFirst.statusCode).toBe(200);
    expect(afterFirst.json()).toMatchObject({
      nextBillingDate: '2026-07-01',
      lastGeneratedOrderId: expect.any(Number),
    });

    const secondRun = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings/run',
      payload: { asOf: '2026-06-01' },
    });
    expect(secondRun.statusCode).toBe(200);
    expect(secondRun.json()).toEqual({ asOf: '2026-06-01', generated: [], errors: [] });

    const orderCount = db
      .prepare('SELECT COUNT(*) AS count FROM orders WHERE order_no = ?')
      .get(`RB-${billingId}-2026-06-01`) as { count: number };
    expect(orderCount.count).toBe(1);
  });

  it('returns 404 for missing ids', async () => {
    const getMissing = await app.inject({ method: 'GET', url: '/api/recurring-billings/9999' });
    expect(getMissing.statusCode).toBe(404);

    const putMissing = await app.inject({
      method: 'PUT',
      url: '/api/recurring-billings/9999',
      payload: { planName: '存在しない契約' },
    });
    expect(putMissing.statusCode).toBe(404);

    const statusMissing = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings/9999/status',
      payload: { status: 'paused' },
    });
    expect(statusMissing.statusCode).toBe(404);

    const deleteMissing = await app.inject({ method: 'DELETE', url: '/api/recurring-billings/9999' });
    expect(deleteMissing.statusCode).toBe(404);
  });

  it('returns 4xx for invalid ids and payloads', async () => {
    const invalidId = await app.inject({ method: 'GET', url: '/api/recurring-billings/not-a-number' });
    expect(invalidId.statusCode).toBe(400);

    const invalidCreate = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings',
      payload: {
        productId: 1,
        planName: '不正金額',
        amountTaxIncluded: 1_000.5,
        billingPeriod: 'monthly',
        startDate: '2026-06-01',
      },
    });
    expect(invalidCreate.statusCode).toBe(400);

    const created = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings',
      payload: {
        productId: 1,
        planName: '状態検証',
        amountTaxIncluded: 1_000,
        billingPeriod: 'monthly',
        startDate: '2026-06-01',
      },
    });
    expect(created.statusCode).toBe(201);
    const id = created.json<{ id: number }>().id;

    const invalidUpdate = await app.inject({
      method: 'PUT',
      url: `/api/recurring-billings/${id}`,
      payload: { billingPeriod: 'weekly' },
    });
    expect(invalidUpdate.statusCode).toBe(400);

    const invalidStatus = await app.inject({
      method: 'POST',
      url: `/api/recurring-billings/${id}/status`,
      payload: { status: 'invalid' },
    });
    expect(invalidStatus.statusCode).toBe(400);

    const missingStatus = await app.inject({
      method: 'POST',
      url: `/api/recurring-billings/${id}/status`,
      payload: {},
    });
    expect(missingStatus.statusCode).toBe(400);

    const invalidRun = await app.inject({
      method: 'POST',
      url: '/api/recurring-billings/run',
      payload: { asOf: '20260601' },
    });
    expect(invalidRun.statusCode).toBe(400);
  });
});

function seedProduct(db: DB, id: number): void {
  db.prepare(
    `INSERT INTO products (id, sku, title, product_type, price_tax_included)
     VALUES (@id, @sku, @title, @productType, @priceTaxIncluded)`,
  ).run({
    id,
    sku: `ROUTE-RB-${id}`,
    title: '継続課金テスト商品',
    productType: 'membership',
    priceTaxIncluded: 11_000,
  });
}
