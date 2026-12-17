import { readdirSync } from 'node:fs';
import type { DB } from './connection.js';

export const NODE_MAX_MIGRATION = 16;
export const FROZEN_NODE_MIGRATIONS: readonly string[] = Object.freeze([
  '0001_init.sql',
  '0002_app_extensions.sql',
  '0003_withholding_tax.sql',
  '0004_quotes.sql',
  '0005_recurring_billings.sql',
  '0006_payment_records.sql',
  '0007_rule_packs.sql',
  '0008_tax_calendar_deductions_reserves.sql',
  '0009_ebookkeeping_attachments.sql',
  '0010_expense_tax_and_payment_fees.sql',
  '0011_fixed_assets_and_documents.sql',
  '0012_cashflow_and_subcontractors.sql',
  '0013_accounting_mappings.sql',
  '0014_sidejob_and_payroll.sql',
  '0015_subcontract_terms.sql',
  '0016_received_report_resolution.sql',
]);

export class SchemaVersionGuardError extends Error {
  override readonly name = 'SchemaVersionGuardError';
  readonly maxSupported = NODE_MAX_MIGRATION;
  readonly offending: string[];

  constructor(readonly code: 'schema_too_new' | 'frozen_migration_set_violation', names: string[]) {
    const offending = [...new Set(names)].sort().slice(0, 20);
    super(`旧Node版ではこのスキーマを利用できません。デスクトップ版を使用してください。 ${offending.join(', ')}`);
    this.offending = offending;
  }
}

function unsupported(name: string): boolean {
  const match = /^(\d{4})_[a-z0-9_]+\.sql$/.exec(name);
  return !match || Number(match[1]) > NODE_MAX_MIGRATION;
}

export function assertFrozenMigrationDir(dir: string): void {
  const bad = readdirSync(dir).filter(name => /\.sql$/i.test(name) && unsupported(name));
  if (bad.length) throw new SchemaVersionGuardError('frozen_migration_set_violation', bad);
}

export function assertNodeCompatibleSchema(db: DB): void {
  const bad: string[] = [];
  try {
    const object = db.prepare('SELECT type FROM main.sqlite_master WHERE name = ? COLLATE NOCASE')
      .pluck().get('schema_migrations');
    if (object === undefined) return;
    if (object !== 'table') throw new SchemaVersionGuardError('schema_too_new', []);
    for (const name of db.prepare('SELECT name FROM main.schema_migrations').pluck().iterate()) {
      if (typeof name !== 'string' || unsupported(name)) bad.push(String(name));
    }
  } catch {
    throw new SchemaVersionGuardError('schema_too_new', []);
  }
  if (bad.length) throw new SchemaVersionGuardError('schema_too_new', bad);
}
