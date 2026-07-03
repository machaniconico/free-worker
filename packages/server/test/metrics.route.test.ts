import Fastify, { type FastifyInstance } from 'fastify';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  bootstrap,
  createExpense,
  createOrder,
  createRecurringBilling,
  type DB,
} from '@free-worker/core';
import { metricsRoutes } from '../src/routes/metrics.js';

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
  await app.register(metricsRoutes);
});

afterEach(async () => {
  await app.close();
  db.close();
});

describe('metricsRoutes', () => {
  it('returns subscription metrics for a valid month', async () => {
    createRecurringBilling(db, {
      productId: 1,
      planName: '月額保守',
      amountTaxIncluded: 11_000,
      billingPeriod: 'monthly',
      startDate: '2026-06-01',
    });
    createRecurringBilling(db, {
      productId: 1,
      planName: '年額保守',
      amountTaxIncluded: 132_000,
      billingPeriod: 'yearly',
      startDate: '2026-05-01',
    });
    createOrder(db, {
      orderNo: 'MET-ROUTE-001',
      orderedAt: '2026-06-10',
      channel: 'direct',
      subtotalTaxIncluded: 50_000,
      taxAmount: 4_545,
      paymentStatus: 'paid',
    });
    createExpense(db, {
      spentAt: '2026-06-11',
      category: '外注費',
      amountTaxIncluded: 20_000,
    });

    const response = await app.inject({ method: 'GET', url: '/api/metrics/subscriptions?month=2026-06' });

    expect(response.statusCode).toBe(200);
    expect(response.json()).toMatchObject({
      mrr: 22_000,
      activeCount: 2,
      newCount: 1,
      endedCount: 0,
      churnRatePercent: 0,
      monthlySales: 50_000,
      monthlyExpenses: 20_000,
      grossProfit: 30_000,
    });
  });

  it('returns 400 for invalid month format', async () => {
    const response = await app.inject({ method: 'GET', url: '/api/metrics/subscriptions?month=202606' });

    expect(response.statusCode).toBe(400);
    expect(response.json()).toMatchObject({ error: 'invalid_month' });
  });

  it('defaults month when omitted', async () => {
    const response = await app.inject({ method: 'GET', url: '/api/metrics/subscriptions' });

    expect(response.statusCode).toBe(200);
    expect(response.json()).toMatchObject({
      mrr: 0,
      activeCount: 0,
      newCount: 0,
      endedCount: 0,
      churnRatePercent: 0,
      monthlySales: 0,
      monthlyExpenses: 0,
      grossProfit: 0,
    });
  });
});

function seedProduct(db: DB, id: number): void {
  db.prepare(
    `INSERT INTO products (id, sku, title, product_type, price_tax_included)
     VALUES (@id, @sku, @title, @productType, @priceTaxIncluded)`,
  ).run({
    id,
    sku: `ROUTE-MET-${id}`,
    title: '指標ルートテスト商品',
    productType: 'membership',
    priceTaxIncluded: 11_000,
  });
}
