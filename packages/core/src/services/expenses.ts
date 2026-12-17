import { createHash } from 'node:crypto';
import { backupDeletedRow, writeAudit } from '../audit.js';
import type { DB } from '../db/connection.js';
import { parseCsv, serializeCsv, type CsvRow } from '../util/csv.js';
import { applyBpsFloor } from '../util/money.js';
import { yearMonth } from '../util/dates.js';
import { cellToInteger, cellToNullableInteger, nullableText, requireText } from '../util/validate.js';

export interface Expense {
  id: number;
  spentAt: string;
  vendor: string | null;
  category: string;
  amountTaxIncluded: number;
  taxAmount: number | null;
  paymentMethod: string | null;
  purpose: string | null;
  attachmentId: number | null;
  createdAt: string;
}

export interface CreateExpenseInput {
  spentAt: string;
  vendor?: string | null;
  category: string;
  amountTaxIncluded: number;
  taxAmount?: number | null;
  paymentMethod?: string | null;
  purpose?: string | null;
  attachmentId?: number | null;
}

export type UpdateExpenseInput = Partial<CreateExpenseInput>;

export interface ImportExpensesCsvResult {
  imported: number;
  created: number;
  updated: number;
}

export interface MonthlyExpenseSummary {
  month: string;
  amountTaxIncluded: number;
  taxAmount: number;
  expenseCount: number;
}

export interface CategoryExpenseSummary {
  category: string;
  amountTaxIncluded: number;
  taxAmount: number;
  expenseCount: number;
}

interface ExpenseRow {
  id: number;
  spent_at: string;
  vendor: string | null;
  category: string;
  amount_tax_included: number;
  tax_amount: number | null;
  payment_method: string | null;
  purpose: string | null;
  attachment_id: number | null;
  created_at: string;
  invoice_status: string;
  supplier_invoice_no: string | null;
  tax_rate_bps: number;
  business_use_ratio_bps: number;
  deductible_amount_tax_included: number | null;
}

interface ExpenseTaxPatch {
  invoiceStatus?: string;
  supplierInvoiceNo?: string | null;
  taxRateBps?: number;
  businessUseRatioBps?: number;
}

const EXPENSE_ENTITY = 'expense';
const CSV_COLUMNS = [
  'id',
  'spentAt',
  'vendor',
  'category',
  'amountTaxIncluded',
  'taxAmount',
  'paymentMethod',
  'purpose',
  'attachmentId',
  'invoiceStatus',
  'supplierInvoiceNo',
  'taxRateBps',
  'businessUseRatioBps',
  'deductibleAmountTaxIncluded',
];

export class LinkedFeeExpenseError extends Error {
  constructor() {
    super('入金に紐づく支払手数料です。入金記録から変更してください');
    this.name = 'LinkedFeeExpenseError';
  }
}

function requireUnlinkedFee(db: DB, id: number): void {
  if (db.prepare('SELECT 1 FROM payment_records WHERE fee_expense_id = ?').get(id)) {
    throw new LinkedFeeExpenseError();
  }
}

export function createExpense(db: DB, input: CreateExpenseInput, actor = 'local_user'): Expense {
  return createExpenseWithTax(db, input, {}, actor);
}

function createExpenseWithTax(db: DB, input: CreateExpenseInput, taxPatch: ExpenseTaxPatch, actor: string): Expense {
  const payload = normalizeCreate(input);
  return db.transaction(() => {
    const ratio = (db.prepare(
      'SELECT business_use_ratio_bps FROM apportionment_rules WHERE category = ?',
    ).pluck().get(payload.category) as number | undefined) ?? 10_000;
    const tax = resolveExpenseTax(payload.amountTaxIncluded, taxPatch, ratio);
    const result = db
      .prepare(
        `INSERT INTO expenses
          (spent_at, vendor, category, amount_tax_included, tax_amount, payment_method, purpose, attachment_id,
           invoice_status, supplier_invoice_no, tax_rate_bps,
           business_use_ratio_bps, deductible_amount_tax_included)
         VALUES
          (@spentAt, @vendor, @category, @amountTaxIncluded, @taxAmount, @paymentMethod, @purpose, @attachmentId,
           @invoiceStatus, @supplierInvoiceNo, @taxRateBps, @businessUseRatioBps, @deductible)`,
      )
      .run({ ...payload, ...tax });
    const created = getExpenseRowOrThrow(db, Number(result.lastInsertRowid));
    writeAudit(db, { actor, action: 'create', entityType: EXPENSE_ENTITY, entityId: created.id, after: auditExpense(created) });
    return mapExpense(created);
  }).immediate();
}

export function getExpense(db: DB, id: number): Expense | null {
  const row = db.prepare('SELECT * FROM expenses WHERE id = ?').get(id) as ExpenseRow | undefined;
  return row ? mapExpense(row) : null;
}

export function listExpenses(db: DB): Expense[] {
  const rows = db.prepare('SELECT * FROM expenses ORDER BY spent_at ASC, id ASC').all() as ExpenseRow[];
  return rows.map(mapExpense);
}

export function updateExpense(db: DB, id: number, input: UpdateExpenseInput, actor = 'local_user'): Expense | null {
  return updateExpenseWithTax(db, id, input, {}, actor);
}

function updateExpenseWithTax(
  db: DB, id: number, input: UpdateExpenseInput, taxPatch: ExpenseTaxPatch, actor: string,
): Expense | null {
  return db.transaction(() => {
    const current = db.prepare('SELECT * FROM expenses WHERE id = ?').get(id) as ExpenseRow | undefined;
    if (!current) return null;
    const before = mapExpense(current);
    const next = { ...before, ...normalizeUpdate(input) };
    if (next.amountTaxIncluded !== before.amountTaxIncluded) requireUnlinkedFee(db, id);
    const tax = resolveExpenseTax(next.amountTaxIncluded, taxPatch, current.business_use_ratio_bps, current);
    db.prepare(
      `UPDATE expenses SET
         spent_at = @spentAt,
         vendor = @vendor,
         category = @category,
         amount_tax_included = @amountTaxIncluded,
         tax_amount = @taxAmount,
         payment_method = @paymentMethod,
         purpose = @purpose,
         attachment_id = @attachmentId,
         invoice_status = @invoiceStatus,
         supplier_invoice_no = @supplierInvoiceNo,
         tax_rate_bps = @taxRateBps,
         business_use_ratio_bps = @businessUseRatioBps,
         deductible_amount_tax_included = @deductible
       WHERE id = @id`,
    ).run({
      id,
      spentAt: next.spentAt,
      vendor: next.vendor,
      category: next.category,
      amountTaxIncluded: next.amountTaxIncluded,
      taxAmount: next.taxAmount,
      paymentMethod: next.paymentMethod,
      purpose: next.purpose,
      attachmentId: next.attachmentId,
      ...tax,
    });
    const after = getExpenseRowOrThrow(db, id);
    writeAudit(db, {
      actor, action: 'update', entityType: EXPENSE_ENTITY, entityId: id,
      before: auditExpense(current), after: auditExpense(after),
    });
    return mapExpense(after);
  }).immediate();
}

export function deleteExpense(db: DB, id: number, actor = 'local_user'): boolean {
  return db.transaction(() => {
    const before = db.prepare('SELECT * FROM expenses WHERE id = ?').get(id) as ExpenseRow | undefined;
    if (!before) return false;
    requireUnlinkedFee(db, id);
    const original = db.prepare('SELECT * FROM expenses WHERE id = ?').safeIntegers().get(id);
    backupDeletedRow(db, actor, EXPENSE_ENTITY, id, original);
    writeAudit(db, { actor, action: 'delete', entityType: EXPENSE_ENTITY, entityId: id, before: auditExpense(before) });
    db.prepare('DELETE FROM expenses WHERE id = ?').run(id);
    return true;
  }).immediate();
}

export function summarizeExpensesByMonth(db: DB, month?: string): MonthlyExpenseSummary[] {
  const summaries = new Map<string, MonthlyExpenseSummary>();
  for (const expense of listExpenses(db)) {
    const key = yearMonth(expense.spentAt);
    if (month && key !== month) continue;
    const current =
      summaries.get(key) ??
      ({ month: key, amountTaxIncluded: 0, taxAmount: 0, expenseCount: 0 } satisfies MonthlyExpenseSummary);
    current.amountTaxIncluded += expense.amountTaxIncluded;
    current.taxAmount += expense.taxAmount ?? 0;
    current.expenseCount += 1;
    summaries.set(key, current);
  }
  return [...summaries.values()].sort((a, b) => a.month.localeCompare(b.month));
}

export function summarizeExpensesByCategory(db: DB, month?: string): CategoryExpenseSummary[] {
  const summaries = new Map<string, CategoryExpenseSummary>();
  for (const expense of listExpenses(db)) {
    if (month && yearMonth(expense.spentAt) !== month) continue;
    const current =
      summaries.get(expense.category) ??
      ({ category: expense.category, amountTaxIncluded: 0, taxAmount: 0, expenseCount: 0 } satisfies CategoryExpenseSummary);
    current.amountTaxIncluded += expense.amountTaxIncluded;
    current.taxAmount += expense.taxAmount ?? 0;
    current.expenseCount += 1;
    summaries.set(expense.category, current);
  }
  return [...summaries.values()].sort((a, b) => a.category.localeCompare(b.category));
}

export function exportExpensesCsv(db: DB): string {
  const records = db.prepare('SELECT * FROM expenses ORDER BY spent_at ASC, id ASC').safeIntegers().all() as Array<{
    id: bigint; spent_at: string; vendor: string | null; category: string; amount_tax_included: bigint;
    tax_amount: bigint | null; payment_method: string | null; purpose: string | null; attachment_id: bigint | null;
    invoice_status: string; supplier_invoice_no: string | null; tax_rate_bps: bigint;
    business_use_ratio_bps: bigint; deductible_amount_tax_included: bigint | null;
  }>;
  const rows: CsvRow[] = records.map((row) => ({
    id: String(row.id),
    spentAt: row.spent_at,
    vendor: row.vendor ?? '',
    category: row.category,
    amountTaxIncluded: String(row.amount_tax_included),
    taxAmount: numberToCell(row.tax_amount),
    paymentMethod: row.payment_method ?? '',
    purpose: row.purpose ?? '',
    attachmentId: numberToCell(row.attachment_id),
    invoiceStatus: row.invoice_status,
    supplierInvoiceNo: row.supplier_invoice_no ?? '',
    taxRateBps: String(row.tax_rate_bps),
    businessUseRatioBps: String(row.business_use_ratio_bps),
    deductibleAmountTaxIncluded: numberToCell(row.deductible_amount_tax_included),
  }));
  return serializeCsv(rows, { columns: CSV_COLUMNS, bom: false });
}

export function importExpensesCsv(db: DB, text: string, actor = 'local_user'): ImportExpensesCsvResult {
  const rows = parseCsv(text);
  const result: ImportExpensesCsvResult = { imported: 0, created: 0, updated: 0 };
  db.transaction(() => {
    for (const row of rows) {
      const input = expenseInputFromCsv(row);
      const taxPatch: ExpenseTaxPatch = {
        invoiceStatus: nullableText(row.invoiceStatus) ?? undefined,
        supplierInvoiceNo: row.supplierInvoiceNo === undefined ? undefined : nullableText(row.supplierInvoiceNo),
        taxRateBps: cellToNullableInteger(row.taxRateBps, 'taxRateBps') ?? undefined,
        businessUseRatioBps: cellToNullableInteger(row.businessUseRatioBps, 'businessUseRatioBps') ?? undefined,
      };
      const id = cellToNullableInteger(row.id, 'id');
      if (id != null && getExpense(db, id)) {
        updateExpenseWithTax(db, id, input, taxPatch, actor);
        result.updated += 1;
      } else {
        createExpenseWithTax(db, input, taxPatch, actor);
        result.created += 1;
      }
      result.imported += 1;
    }
  })();
  return result;
}

function getExpenseRowOrThrow(db: DB, id: number): ExpenseRow {
  const row = db.prepare('SELECT * FROM expenses WHERE id = ?').get(id) as ExpenseRow | undefined;
  if (!row) throw new Error('expense not found');
  return row;
}

function resolveExpenseTax(amount: number, patch: ExpenseTaxPatch, defaultRatio: number, before?: ExpenseRow) {
  const invoiceStatus = patch.invoiceStatus ?? before?.invoice_status ?? 'qualified';
  const supplierInvoiceNo = patch.supplierInvoiceNo === undefined
    ? before?.supplier_invoice_no ?? null : patch.supplierInvoiceNo;
  const taxRateBps = patch.taxRateBps ?? before?.tax_rate_bps ?? 1000;
  const businessUseRatioBps = patch.businessUseRatioBps ?? defaultRatio;
  if (!['qualified', 'non_qualified', 'tax_exempt_or_out_of_scope'].includes(invoiceStatus)) {
    throw new Error('インボイス区分が無効です');
  }
  if (supplierInvoiceNo !== null && !/^T[0-9]{13}$/.test(supplierInvoiceNo)) {
    throw new Error('登録番号はTと13桁の数字で入力してください');
  }
  if (![0, 800, 1000].includes(taxRateBps)) throw new Error('消費税率が無効です');
  const deductible = applyBpsFloor(amount, businessUseRatioBps);
  return {
    invoiceStatus, supplierInvoiceNo, taxRateBps, businessUseRatioBps,
    deductible: deductible < 0 ? null : deductible,
  };
}

function auditExpense(row: ExpenseRow) {
  return {
    ...mapExpense(row),
    invoiceStatus: row.invoice_status,
    supplierInvoiceNoSha256: row.supplier_invoice_no === null
      ? null : createHash('sha256').update(row.supplier_invoice_no).digest('hex'),
    taxRateBps: row.tax_rate_bps,
    businessUseRatioBps: row.business_use_ratio_bps,
    deductibleAmountTaxIncluded: row.deductible_amount_tax_included,
  };
}

function normalizeCreate(input: CreateExpenseInput): Omit<Expense, 'id' | 'createdAt'> {
  return {
    spentAt: requireText(input.spentAt, 'spentAt'),
    vendor: nullableText(input.vendor),
    category: requireText(input.category, 'category'),
    amountTaxIncluded: requireInteger(input.amountTaxIncluded, 'amountTaxIncluded'),
    taxAmount: nullableInteger(input.taxAmount, 'taxAmount'),
    paymentMethod: nullableText(input.paymentMethod),
    purpose: nullableText(input.purpose),
    attachmentId: nullableInteger(input.attachmentId, 'attachmentId'),
  };
}

function normalizeUpdate(input: UpdateExpenseInput): Partial<Omit<Expense, 'id' | 'createdAt'>> {
  const next: Partial<Omit<Expense, 'id' | 'createdAt'>> = {};
  if (input.spentAt !== undefined) next.spentAt = requireText(input.spentAt, 'spentAt');
  if (input.vendor !== undefined) next.vendor = nullableText(input.vendor);
  if (input.category !== undefined) next.category = requireText(input.category, 'category');
  if (input.amountTaxIncluded !== undefined) {
    next.amountTaxIncluded = requireInteger(input.amountTaxIncluded, 'amountTaxIncluded');
  }
  if (input.taxAmount !== undefined) next.taxAmount = nullableInteger(input.taxAmount, 'taxAmount');
  if (input.paymentMethod !== undefined) next.paymentMethod = nullableText(input.paymentMethod);
  if (input.purpose !== undefined) next.purpose = nullableText(input.purpose);
  if (input.attachmentId !== undefined) next.attachmentId = nullableInteger(input.attachmentId, 'attachmentId');
  return next;
}

function mapExpense(row: ExpenseRow): Expense {
  return {
    id: row.id,
    spentAt: row.spent_at,
    vendor: row.vendor,
    category: row.category,
    amountTaxIncluded: row.amount_tax_included,
    taxAmount: row.tax_amount,
    paymentMethod: row.payment_method,
    purpose: row.purpose,
    attachmentId: row.attachment_id,
    createdAt: row.created_at,
  };
}

function expenseInputFromCsv(row: CsvRow): CreateExpenseInput {
  return {
    spentAt: requireText(row.spentAt, 'spentAt'),
    vendor: nullableText(row.vendor),
    category: requireText(row.category, 'category'),
    amountTaxIncluded: cellToInteger(row.amountTaxIncluded, 'amountTaxIncluded'),
    taxAmount: cellToNullableInteger(row.taxAmount, 'taxAmount'),
    paymentMethod: nullableText(row.paymentMethod),
    purpose: nullableText(row.purpose),
    attachmentId: cellToNullableInteger(row.attachmentId, 'attachmentId'),
  };
}

function requireInteger(value: number | null | undefined, field: string): number {
  if (!Number.isInteger(value)) throw new Error(`${field} must be an integer`);
  return Number(value);
}

function nullableInteger(value: number | null | undefined, field: string): number | null {
  if (value == null) return null;
  return requireInteger(value, field);
}

function numberToCell(value: number | bigint | null): string {
  return value == null ? '' : String(value);
}
