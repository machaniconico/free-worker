import { describe, expect, it } from 'vitest';
import { bootstrap } from '../src/db/bootstrap.js';
import type { DB } from '../src/db/connection.js';
import { createExpense } from '../src/services/expenses.js';
import { createRecurringBilling, updateRecurringBilling } from '../src/services/recurring-billing.js';
import { createOrder } from '../src/services/sales.js';
import { computeSubscriptionMetrics } from '../src/services/subscription-metrics.js';

describe('subscription metrics service', () => {
  it('MRR, month-boundary counts, churn, and gross profit are computed for a selected month', () => {
    const db = bootstrap({ filename: ':memory:' });
    seedProduct(db, 1);

    createRecurringBilling(db, {
      productId: 1,
      planName: '月初開始',
      amountTaxIncluded: 10_000,
      billingPeriod: 'monthly',
      startDate: '2026-06-01',
      nextBillingDate: '2026-06-01',
    });
    createRecurringBilling(db, {
      productId: 1,
      planName: '年額プラン',
      amountTaxIncluded: 120_012,
      billingPeriod: 'yearly',
      startDate: '2026-05-20',
      nextBillingDate: '2026-05-20',
    });
    createRecurringBilling(db, {
      productId: 1,
      planName: '前月からの月額',
      amountTaxIncluded: 5_000,
      billingPeriod: 'monthly',
      startDate: '2026-05-01',
      nextBillingDate: '2026-05-01',
    });
    const ended = createRecurringBilling(db, {
      productId: 1,
      planName: '当月終了',
      amountTaxIncluded: 8_000,
      billingPeriod: 'monthly',
      startDate: '2026-04-01',
      nextBillingDate: '2026-06-15',
    });
    updateRecurringBilling(db, ended.id, { status: 'ended', nextBillingDate: '2026-06-15' });
    const endedBefore = createRecurringBilling(db, {
      productId: 1,
      planName: '前月終了',
      amountTaxIncluded: 9_000,
      billingPeriod: 'monthly',
      startDate: '2026-04-01',
      nextBillingDate: '2026-05-31',
    });
    updateRecurringBilling(db, endedBefore.id, { status: 'ended', nextBillingDate: '2026-05-31' });

    createOrder(db, {
      orderNo: 'MET-001',
      orderedAt: '2026-06-03',
      channel: 'direct',
      subtotalTaxIncluded: 30_000,
      taxAmount: 2_727,
      paymentStatus: 'paid',
    });
    createOrder(db, {
      orderNo: 'MET-CANCELLED',
      orderedAt: '2026-06-04',
      channel: 'direct',
      subtotalTaxIncluded: 7_000,
      taxAmount: 636,
      paymentStatus: 'cancelled',
    });
    createExpense(db, {
      spentAt: '2026-06-05',
      vendor: '仕入先',
      category: '外注費',
      amountTaxIncluded: 12_000,
    });

    expect(computeSubscriptionMetrics(db, { month: '2026-06' })).toEqual({
      mrr: 25_001,
      activeCount: 3,
      newCount: 1,
      endedCount: 1,
      churnRatePercent: 25,
      monthlySales: 30_000,
      monthlyExpenses: 12_000,
      grossProfit: 18_000,
    });

    db.close();
  });

  it('returns zero values when there are no contracts or monthly transactions', () => {
    const db = bootstrap({ filename: ':memory:' });

    expect(computeSubscriptionMetrics(db, { month: '2026-07' })).toEqual({
      mrr: 0,
      activeCount: 0,
      newCount: 0,
      endedCount: 0,
      churnRatePercent: 0,
      monthlySales: 0,
      monthlyExpenses: 0,
      grossProfit: 0,
    });

    db.close();
  });

  it('counts ended contracts by status=ended and nextBillingDate month when no end-date column exists', () => {
    const db = bootstrap({ filename: ':memory:' });
    seedProduct(db, 1);
    const ended = createRecurringBilling(db, {
      productId: 1,
      planName: '終了日の代替',
      amountTaxIncluded: 8_000,
      billingPeriod: 'monthly',
      startDate: '2026-05-01',
      nextBillingDate: '2026-06-30',
    });
    updateRecurringBilling(db, ended.id, { status: 'ended', nextBillingDate: '2026-06-30' });

    expect(computeSubscriptionMetrics(db, { month: '2026-06' })).toMatchObject({
      activeCount: 0,
      endedCount: 1,
      churnRatePercent: 100,
    });

    db.close();
  });

  it('rejects invalid month format', () => {
    const db = bootstrap({ filename: ':memory:' });
    expect(() => computeSubscriptionMetrics(db, { month: '202606' })).toThrow('month must be YYYY-MM');
    db.close();
  });
});

function seedProduct(db: DB, id: number): void {
  db.prepare(
    `INSERT INTO products (id, sku, title, product_type, price_tax_included)
     VALUES (@id, @sku, @title, @productType, @priceTaxIncluded)`,
  ).run({
    id,
    sku: `SUB-MET-${id}`,
    title: 'サブスク指標テスト商品',
    productType: 'membership',
    priceTaxIncluded: 11_000,
  });
}
