/**
 * Wave 9-1 (R3) 受け入れテスト: TS/Rust 共通突合(SPEC 1.8 / 2.6)。
 *
 * フィクスチャの契約は crates/core/tests/parity_fixtures_test.rs と共通:
 * - money-vectors.json の args は位置引数の配列。
 *   taxFromInclusive / exclusiveFromInclusive / inclusiveFromExclusive: [amount, ratePercent, mode]
 *   yearlyToMonthly / formatYen / computeWithholdingTax: [amount]
 *   sumTaxIncluded: [[[unitPrice, quantity], ...]]
 *   applyBpsFloor: [amount, bps]
 * - 失敗期待は `"error": true` または `"expected": {"error": true}`。
 * - marker は app_settings の `restore_marker` の値。
 * - rowCounts は {テーブル名: 件数}。
 */
import { createHash } from 'node:crypto';
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it } from 'vitest';
import { assertNodeCompatibleSchema } from '../src/index.js';
import { openDb } from '../src/db/connection.js';
import { restoreBackup } from '../src/services/backup.js';
import {
  applyBpsFloor,
  computeWithholdingTax,
  exclusiveFromInclusive,
  formatYen,
  inclusiveFromExclusive,
  sumTaxIncluded,
  taxFromInclusive,
  type RoundMode,
} from '../src/util/money.js';

const FIXTURES = fileURLToPath(new URL('../../../fixtures/parity/', import.meta.url));
const MIGRATIONS = fileURLToPath(new URL('../migrations/', import.meta.url));

const FROZEN = [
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
];

const FUNCTIONS = [
  'taxFromInclusive',
  'exclusiveFromInclusive',
  'inclusiveFromExclusive',
  'yearlyToMonthly',
  'sumTaxIncluded',
  'formatYen',
  'computeWithholdingTax',
  'applyBpsFloor',
];

interface VectorCase {
  id: string | number;
  fn: string;
  args: unknown[];
  expected?: unknown;
  error?: boolean;
}

interface BackupManifest {
  passphrase: string;
  sha256: string;
  migrations: number;
  marker: string;
  rowCounts: Record<string, number>;
}

let tempDirs: string[] = [];

afterEach(() => {
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
  tempDirs = [];
});

describe('TS/Rust 突合フィクスチャ', () => {
  it('money vectors が TS と全件一致', () => {
    const fixture = readJson<{ version: number; cases: VectorCase[] }>('money-vectors.json');
    expect(fixture.version).toBe(1);
    expect(fixture.cases.length).toBeGreaterThanOrEqual(2000);

    const seen = new Set<string>();
    const mismatches: Array<{ id: VectorCase['id']; fn: string; actual: unknown }> = [];
    for (const testCase of fixture.cases) {
      seen.add(testCase.fn);
      const expectsError =
        testCase.error === true ||
        (testCase.expected as { error?: boolean } | undefined)?.error === true;
      let actual: unknown;
      let threw = false;
      try {
        actual = evaluate(testCase.fn, testCase.args);
      } catch {
        threw = true;
      }
      const matched = expectsError ? threw : !threw && Object.is(actual, testCase.expected);
      if (!matched) {
        mismatches.push({ id: testCase.id, fn: testCase.fn, actual: threw ? 'threw' : actual });
      }
    }

    expect(mismatches.slice(0, 20), `${mismatches.length} 件の不一致`).toEqual([]);
    for (const name of FUNCTIONS) {
      expect(seen, name).toContain(name);
    }
  });

  it('money アンカー値', () => {
    const inclusiveCases: Array<[number, number, RoundMode, number]> = [
      [1100, 0.1, 'floor', 100],
      [1280, 0.1, 'floor', 116],
      [1280, 0.1, 'round', 116],
      [1280, 0.1, 'ceil', 117],
      [0, 0.1, 'floor', 0],
      [10, 0.1, 'floor', 0],
      [11, 0.1, 'floor', 1],
      [-1100, 0.1, 'floor', -100],
      [-1280, 0.1, 'floor', -117],
      [-1280, 0.1, 'round', -116],
      [-1280, 0.1, 'ceil', -116],
      [1080, 0.08, 'floor', 80],
    ];
    for (const [amount, rate, mode, expected] of inclusiveCases) {
      expect(plain(taxFromInclusive(amount, rate, mode)), `tax ${amount} ${rate} ${mode}`).toBe(expected);
    }
    expect(exclusiveFromInclusive(1280, 0.1, 'floor')).toBe(1164);

    for (const [amount, expected] of [[5, 6], [15, 17], [-5, -5], [-15, -16]] as const) {
      expect(plain(inclusiveFromExclusive(amount, 0.1, 'round')), `inclusive ${amount}`).toBe(expected);
    }
    for (const [amount, expected] of [[6, 1], [18, 2], [-6, 0], [120_000, 10_000], [100_000, 8_333]] as const) {
      expect(plain(taxFromInclusive(amount, 1 / 11, 'round')), `monthly ${amount}`).toBe(expected);
    }
    for (const [base, expected] of [
      [0, 0],
      [9, 0],
      [10, 1],
      [10_000, 1_021],
      [999_999, 102_099],
      [1_000_000, 102_100],
      [1_000_001, 102_100],
      [1_004_897, 103_099],
      [1_004_898, 103_100],
      [1_500_000, 204_200],
      [2_000_000, 306_300],
    ] as const) {
      expect(computeWithholdingTax(base), `withholding ${base}`).toBe(expected);
    }
    expect(() => computeWithholdingTax(-1)).toThrow();

    for (const [amount, bps, expected] of [
      [1_000, 3_333, 333],
      [-1_000, 3_333, -333],
      [1, 9_999, 0],
      [9_999, 1, 0],
      [10_000, 1, 1],
      [123_456, 0, 0],
      [-123_456, 0, 0],
      [123_456, 10_000, 123_456],
      [-123_456, 10_000, -123_456],
    ] as const) {
      expect(plain(applyBpsFloor(amount, bps)), `bps ${amount} ${bps}`).toBe(expected);
    }
    expect(() => applyBpsFloor(100, 10_001)).toThrow();
    expect(() => applyBpsFloor(100, -1)).toThrow();

    for (const [amount, expected] of [
      [0, '¥0'],
      [999, '¥999'],
      [1_000, '¥1,000'],
      [1_234_567, '¥1,234,567'],
      [-500, '-¥500'],
    ] as const) {
      expect(formatYen(amount)).toBe(expected);
    }

    expect(
      sumTaxIncluded([
        { unitPriceTaxIncluded: 1100, quantity: 2 },
        { unitPriceTaxIncluded: 500, quantity: 3 },
      ]),
    ).toBe(3700);
    expect(sumTaxIncluded([])).toBe(0);
  });

  it('migrations 凍結集合と sha256 が manifest と一致', () => {
    const names = readdirSync(MIGRATIONS)
      .filter((file) => file.toLowerCase().endsWith('.sql'))
      .sort();
    expect(names).toEqual(FROZEN);

    const manifest = readJson<{ maxNodeMigration: number; files: Array<{ name: string; sha256: string }> }>(
      'migrations-frozen.json',
    );
    expect(manifest.maxNodeMigration).toBe(16);
    expect(manifest.files.map((file) => file.name).sort()).toEqual(FROZEN);
    for (const file of manifest.files) {
      const text = readFileSync(join(MIGRATIONS, file.name), 'utf8').replace(/\r\n/g, '\n');
      expect(createHash('sha256').update(text, 'utf8').digest('hex'), file.name).toBe(file.sha256);
    }
  });

  it('Node 製 v1 フィクスチャを Node で復元できる', () => {
    restoreAndVerify('node-v1-backup');
  });

  it('Rust 製 v1 フィクスチャを Node で復元できる', () => {
    restoreAndVerify('rust-v1-backup');
  });
});

function evaluate(fn: string, args: unknown[]): number | string {
  const amount = args[0] as number;
  switch (fn) {
    case 'taxFromInclusive':
      return plain(taxFromInclusive(amount, (args[1] as number) / 100, args[2] as RoundMode));
    case 'exclusiveFromInclusive':
      return plain(exclusiveFromInclusive(amount, (args[1] as number) / 100, args[2] as RoundMode));
    case 'inclusiveFromExclusive':
      return plain(inclusiveFromExclusive(amount, (args[1] as number) / 100, args[2] as RoundMode));
    case 'yearlyToMonthly':
      return plain(taxFromInclusive(amount, 1 / 11, 'round'));
    case 'sumTaxIncluded':
      return plain(
        sumTaxIncluded(
          (args[0] as Array<[number, number]>).map(([unitPriceTaxIncluded, quantity]) => ({
            unitPriceTaxIncluded,
            quantity,
          })),
        ),
      );
    case 'formatYen':
      return formatYen(amount);
    case 'computeWithholdingTax':
      return plain(computeWithholdingTax(amount));
    case 'applyBpsFloor':
      return plain(applyBpsFloor(amount, args[1] as number));
    default:
      // 未知の fn はエラー期待のケースでも通さない。
      return `unknown function: ${fn}`;
  }
}

/** -0 は整数円として 0 と同じ(JSON でも区別されない)。 */
function plain(value: number): number {
  return value === 0 ? 0 : value;
}

function restoreAndVerify(name: string): void {
  const manifest = readJson<BackupManifest>(`${name}.json`);
  const backup = join(FIXTURES, `${name}.fwbak`);
  expect(statSync(backup).size).toBeLessThanOrEqual(512 * 1024);
  expect(createHash('sha256').update(readFileSync(backup)).digest('hex')).toBe(manifest.sha256);
  expect(manifest.migrations).toBe(16);

  const dir = mkdtempSync(join(tmpdir(), 'free-worker-parity-'));
  tempDirs.push(dir);
  const target = join(dir, 'free-worker.sqlite');
  restoreBackup(backup, manifest.passphrase, target);

  const db = openDb({ filename: target });
  try {
    expect(() => assertNodeCompatibleSchema(db)).not.toThrow();
    expect(db.prepare('SELECT COUNT(*) AS n FROM schema_migrations').get()).toEqual({ n: 16 });
    expect(db.prepare('SELECT value FROM app_settings WHERE key = ?').get('restore_marker')).toEqual({
      value: manifest.marker,
    });
    const entries = Object.entries(manifest.rowCounts);
    expect(entries.length).toBeGreaterThan(0);
    for (const [table, expected] of entries) {
      expect(table).toMatch(/^[a-z_]+$/);
      expect(db.prepare(`SELECT COUNT(*) AS n FROM "${table}"`).get(), table).toEqual({ n: expected });
    }
  } finally {
    db.close();
  }
}

function readJson<T>(name: string): T {
  return JSON.parse(readFileSync(join(FIXTURES, name), 'utf8')) as T;
}
