import type { DB } from '../db/connection.js';
import { taxFromInclusive } from '../util/money.js';
import { summarizeExpensesByMonth } from './expenses.js';
import { monthlySummary } from './sales.js';

export interface SubscriptionMetrics {
  mrr: number;
  activeCount: number;
  newCount: number;
  endedCount: number;
  churnRatePercent: number;
  monthlySales: number;
  monthlyExpenses: number;
  grossProfit: number;
}

export interface SubscriptionMetricsOptions {
  month: string;
}

interface RecurringBillingMetricRow {
  amount_tax_included: number;
  billing_period: 'monthly' | 'yearly' | string;
  start_date: string;
  next_billing_date: string;
  status: 'active' | 'paused' | 'ended' | string;
}

const MONTH_PATTERN = /^\d{4}-\d{2}$/;
const YEARLY_TO_MONTHLY_RATE = 1 / 11;

export function computeSubscriptionMetrics(db: DB, options: SubscriptionMetricsOptions): SubscriptionMetrics {
  const month = requireMonth(options.month);
  const monthStart = `${month}-01`;
  const monthEnd = monthEndDate(month);
  const rows = db
    .prepare(
      `SELECT amount_tax_included, billing_period, start_date, next_billing_date, status
       FROM recurring_billings
       WHERE start_date <= ?`,
    )
    .all(monthEnd) as RecurringBillingMetricRow[];

  let mrr = 0;
  let activeCount = 0;
  let newCount = 0;
  let endedCount = 0;
  let monthStartActiveCount = 0;

  for (const row of rows) {
    const startedInMonth = yearMonth(row.start_date) === month;
    const endedInMonth = row.status === 'ended' && yearMonth(row.next_billing_date) === month;
    const activeForMrr = row.status === 'active' && row.start_date <= monthEnd;
    const activeAtMonthStart =
      row.start_date <= monthStart &&
      (row.status === 'active' || (row.status === 'ended' && row.next_billing_date >= monthStart));

    if (activeForMrr) {
      activeCount += 1;
      mrr += monthlyAmount(row);
    }
    if (startedInMonth) newCount += 1;
    if (endedInMonth) endedCount += 1;
    if (activeAtMonthStart) monthStartActiveCount += 1;
  }

  const sales = monthlySummary(db, month)[0];
  const expenses = summarizeExpensesByMonth(db, month)[0];
  const monthlySales = sales ? sales.salesTaxIncluded - sales.cancelledAmount : 0;
  const monthlyExpenses = expenses?.amountTaxIncluded ?? 0;

  return {
    mrr,
    activeCount,
    newCount,
    endedCount,
    churnRatePercent: monthStartActiveCount === 0 ? 0 : (endedCount * 100) / monthStartActiveCount,
    monthlySales,
    monthlyExpenses,
    grossProfit: monthlySales - monthlyExpenses,
  };
}

function requireMonth(month: string): string {
  if (!MONTH_PATTERN.test(month)) throw new Error('month must be YYYY-MM');
  const monthNumber = Number(month.slice(5, 7));
  if (monthNumber < 1 || monthNumber > 12) throw new Error('month must be YYYY-MM');
  return month;
}

function yearMonth(date: string): string {
  return date.slice(0, 7);
}

function monthlyAmount(row: RecurringBillingMetricRow): number {
  if (row.billing_period === 'yearly') return taxFromInclusive(row.amount_tax_included, YEARLY_TO_MONTHLY_RATE, 'round');
  return row.amount_tax_included;
}

function monthEndDate(month: string): string {
  const [yearText, monthText] = month.split('-');
  const year = Number(yearText);
  const monthNumber = Number(monthText);
  return new Date(Date.UTC(year, monthNumber, 0)).toISOString().slice(0, 10);
}
