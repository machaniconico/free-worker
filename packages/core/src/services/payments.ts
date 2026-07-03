import { writeAudit } from '../audit.js';
import type { DB } from '../db/connection.js';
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
}

interface PaymentOrderRow {
  id: number;
  subtotal_tax_included: number;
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
    refreshOrderPaymentStatus(db, order);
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
  const before = getPayment(db, paymentId);
  if (!before) return false;
  return db.transaction(() => {
    const order = getPaymentOrder(db, before.orderId);
    if (!order) throw new PaymentOrderNotFoundError(before.orderId);
    writeAudit(db, { actor, action: 'delete', entityType: PAYMENT_ENTITY, entityId: paymentId, before });
    db.prepare('DELETE FROM payment_records WHERE id = ?').run(paymentId);
    refreshOrderPaymentStatus(db, order);
    return true;
  })();
}

export function paymentSummaryForOrder(db: DB, orderId: number): PaymentSummary {
  const normalizedOrderId = requirePositiveInteger(orderId, 'orderId');
  const order = getPaymentOrder(db, normalizedOrderId);
  if (!order) throw new PaymentOrderNotFoundError(normalizedOrderId);
  const paidTotal = paidTotalForOrder(db, normalizedOrderId);
  return {
    orderId: normalizedOrderId,
    orderTotal: order.subtotal_tax_included,
    paidTotal,
    unpaidAmount: Math.max(order.subtotal_tax_included - paidTotal, 0),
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

function refreshOrderPaymentStatus(db: DB, order: PaymentOrderRow): void {
  if (isTerminalOrder(order)) return;
  const paidTotal = paidTotalForOrder(db, order.id);
  const nextStatus = paidTotal >= order.subtotal_tax_included ? 'paid' : order.payment_status === 'paid' ? 'pending' : order.payment_status;
  db.prepare('UPDATE orders SET payment_status = ? WHERE id = ?').run(nextStatus, order.id);
}

function paidTotalForOrder(db: DB, orderId: number): number {
  const row = db.prepare('SELECT COALESCE(SUM(amount), 0) AS paidTotal FROM payment_records WHERE order_id = ?').get(orderId) as
    | { paidTotal: number }
    | undefined;
  return row?.paidTotal ?? 0;
}

function getPaymentOrder(db: DB, orderId: number): PaymentOrderRow | null {
  return (
    (db
      .prepare('SELECT id, subtotal_tax_included, payment_status, refund_status FROM orders WHERE id = ?')
      .get(orderId) as PaymentOrderRow | undefined) ?? null
  );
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
