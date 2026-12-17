import { backupDeletedRow, writeAudit } from '../audit.js';
import type { DB } from '../db/connection.js';
import { deleteExpense } from './expenses.js';
import { parseIsoDate } from '../util/dates.js';
import { nullableText, requirePositiveInteger, requireText } from '../util/validate.js';

export interface PaymentRecord {
  id: number;
  orderId: number;
  paidOn: string;
  amount: number;
  method: string | null;
  note: string | null;
  createdAt: string;
}

export interface RecordPaymentInput {
  orderId: number;
  paidOn: string;
  amount: number;
  method?: string | null;
  note?: string | null;
}

export interface PaymentSummary {
  orderId: number;
  orderTotal: number;
  paidTotal: number;
  unpaidAmount: number;
}

interface PaymentRecordRow {
  id: number;
  order_id: number;
  paid_on: string;
  amount: number;
  method: string | null;
  note: string | null;
  created_at: string;
  fee_expense_id: number | null;
}

interface PaymentOrderRow {
  id: number;
  subtotal_tax_included: bigint;
  payment_status: string;
  refund_status: string;
}

const PAYMENT_ENTITY = 'payment_record';

export class PaymentOrderNotFoundError extends Error {
  constructor(orderId: number) {
    super(`order not found: ${orderId}`);
    this.name = 'PaymentOrderNotFoundError';
  }
}

export class PaymentTerminalOrderError extends Error {
  constructor(orderId: number, reason: 'cancelled' | 'refunded') {
    super(`cannot record payment for ${reason} order: ${orderId}`);
    this.name = 'PaymentTerminalOrderError';
  }
}

export class PaymentInvalidPaidOnError extends Error {
  constructor(paidOn: string) {
    super(`invalid paidOn date: ${paidOn}`);
    this.name = 'PaymentInvalidPaidOnError';
  }
}

export function recordPayment(db: DB, input: RecordPaymentInput, actor = 'local_user'): PaymentRecord {
  const payload = normalizeRecordPayment(input);
  return db.transaction(() => {
    const order = getPaymentOrder(db, payload.orderId);
    if (!order) throw new PaymentOrderNotFoundError(payload.orderId);
    rejectTerminalOrder(order);

    const result = db
      .prepare(
        `INSERT INTO payment_records (order_id, paid_on, amount, method, note)
         VALUES (@orderId, @paidOn, @amount, @method, @note)`,
      )
      .run(payload);
    const created = getPaymentOrThrow(db, Number(result.lastInsertRowid));
    refreshOrderPaymentStatus(db, order, actor);
    writeAudit(db, { actor, action: 'create', entityType: PAYMENT_ENTITY, entityId: created.id, after: created });
    return created;
  })();
}

export function listPaymentsByOrder(db: DB, orderId: number): PaymentRecord[] {
  const normalizedOrderId = requirePositiveInteger(orderId, 'orderId');
  const order = getPaymentOrder(db, normalizedOrderId);
  if (!order) throw new PaymentOrderNotFoundError(normalizedOrderId);
  const rows = db
    .prepare('SELECT * FROM payment_records WHERE order_id = ? ORDER BY paid_on ASC, id ASC')
    .all(normalizedOrderId) as PaymentRecordRow[];
  return rows.map(mapPayment);
}

export function deletePayment(db: DB, id: number, actor = 'local_user'): boolean {
  const paymentId = requirePositiveInteger(id, 'id');
  return db.transaction(() => {
    const row = db.prepare('SELECT * FROM payment_records WHERE id = ?').get(paymentId) as PaymentRecordRow | undefined;
    if (!row) return false;
    const order = getPaymentOrder(db, row.order_id);
    if (!order) throw new PaymentOrderNotFoundError(row.order_id);
    deletePaymentRow(db, row, actor);
    refreshOrderPaymentStatus(db, order, actor);
    return true;
  }).immediate();
}

/** Caller owns the order deletion transaction. */
export function deleteOrderPaymentsInTransaction(db: DB, orderId: number, actor: string): void {
  const rows = db.prepare('SELECT * FROM payment_records WHERE order_id = ? ORDER BY id').all(orderId) as PaymentRecordRow[];
  for (const row of rows) deletePaymentRow(db, row, actor);
}

function deletePaymentRow(db: DB, row: PaymentRecordRow, actor: string): void {
  const original = db.prepare('SELECT * FROM payment_records WHERE id = ?').safeIntegers().get(row.id);
  backupDeletedRow(db, actor, PAYMENT_ENTITY, row.id, original);
  writeAudit(db, { actor, action: 'delete', entityType: PAYMENT_ENTITY, entityId: row.id, before: mapPayment(row) });
  db.prepare('DELETE FROM payment_records WHERE id = ?').run(row.id);
  if (row.fee_expense_id != null && !deleteExpense(db, row.fee_expense_id, actor)) {
    throw new Error('linked payment fee expense was not found');
  }
}

export function paymentSummaryForOrder(db: DB, orderId: number): PaymentSummary {
  const normalizedOrderId = requirePositiveInteger(orderId, 'orderId');
  const order = getPaymentOrder(db, normalizedOrderId);
  if (!order) throw new PaymentOrderNotFoundError(normalizedOrderId);
  const { cash, settled } = paymentTotalsForOrder(db, normalizedOrderId);
  const remaining = order.subtotal_tax_included - settled;
  return {
    orderId: normalizedOrderId,
    orderTotal: exactYen(order.subtotal_tax_included),
    paidTotal: exactYen(cash),
    unpaidAmount: exactYen(remaining > 0n ? remaining : 0n),
  };
}

function normalizeRecordPayment(input: RecordPaymentInput): Required<RecordPaymentInput> {
  const paidOn = requireText(input.paidOn, 'paidOn');
  validatePaidOn(paidOn);
  return {
    orderId: requirePositiveInteger(input.orderId, 'orderId'),
    paidOn,
    amount: requirePositiveInteger(input.amount, 'amount'),
    method: nullableText(input.method),
    note: nullableText(input.note),
  };
}

function refreshOrderPaymentStatus(db: DB, order: PaymentOrderRow, actor: string): void {
  if (isTerminalOrder(order)) return;
  const { settled } = paymentTotalsForOrder(db, order.id);
  const nextStatus = settled >= order.subtotal_tax_included
    ? 'paid' : order.payment_status === 'paid' ? 'pending' : order.payment_status;
  if (nextStatus === order.payment_status) return;
  db.prepare('UPDATE orders SET payment_status = ? WHERE id = ?').run(nextStatus, order.id);
  writeAudit(db, {
    actor, action: 'update', entityType: 'order', entityId: order.id,
    before: { paymentStatus: order.payment_status }, after: { paymentStatus: nextStatus },
  });
}

function paymentTotalsForOrder(db: DB, orderId: number): { cash: bigint; settled: bigint } {
  const stmt = db.prepare(
    'SELECT amount, fee_amount, withholding_applied FROM payment_records WHERE order_id = ?',
  ).safeIntegers();
  let cash = 0n;
  let settled = 0n;
  for (const row of stmt.iterate(orderId) as Iterable<{ amount: bigint; fee_amount: bigint; withholding_applied: bigint }>) {
    cash += row.amount;
    settled += row.amount + row.fee_amount + row.withholding_applied;
  }
  if (settled > 9_223_372_036_854_775_807n) throw new RangeError('消込金額が記録できる範囲を超えています');
  return { cash, settled };
}

function exactYen(amount: bigint): number {
  const value = Number(amount);
  if (!Number.isSafeInteger(value)) throw new RangeError('合計金額が記録できる範囲を超えています');
  return value;
}

function getPaymentOrder(db: DB, orderId: number): PaymentOrderRow | null {
  const row = db
    .prepare('SELECT id, subtotal_tax_included, payment_status, refund_status FROM orders WHERE id = ?')
    .safeIntegers()
    .get(orderId) as (Omit<PaymentOrderRow, 'id'> & { id: bigint }) | undefined;
  return row ? { ...row, id: exactYen(row.id) } : null;
}

function validatePaidOn(paidOn: string): void {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(paidOn)) throw new PaymentInvalidPaidOnError(paidOn);
  try {
    parseIsoDate(paidOn);
  } catch {
    throw new PaymentInvalidPaidOnError(paidOn);
  }
}

function rejectTerminalOrder(order: PaymentOrderRow): void {
  if (order.payment_status === 'cancelled') throw new PaymentTerminalOrderError(order.id, 'cancelled');
  if (order.refund_status === 'refunded') throw new PaymentTerminalOrderError(order.id, 'refunded');
}

function isTerminalOrder(order: PaymentOrderRow): boolean {
  return order.payment_status === 'cancelled' || order.refund_status === 'refunded';
}

function getPayment(db: DB, id: number): PaymentRecord | null {
  const row = db.prepare('SELECT * FROM payment_records WHERE id = ?').get(id) as PaymentRecordRow | undefined;
  return row ? mapPayment(row) : null;
}

function getPaymentOrThrow(db: DB, id: number): PaymentRecord {
  const payment = getPayment(db, id);
  if (!payment) throw new Error(`payment not found: ${id}`);
  return payment;
}

function mapPayment(row: PaymentRecordRow): PaymentRecord {
  return {
    id: row.id,
    orderId: row.order_id,
    paidOn: row.paid_on,
    amount: row.amount,
    method: row.method,
    note: row.note,
    createdAt: row.created_at,
  };
}
