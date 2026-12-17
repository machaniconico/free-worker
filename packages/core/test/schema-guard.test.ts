/**
 * Wave 9-1 (R3) 受け入れテスト: Node 0017+ スキーマ版ガード(SPEC 1.7 / 2.4)。
 */
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import Database from 'better-sqlite3';
import { afterEach, describe, expect, it } from 'vitest';
import {
  assertNodeCompatibleSchema,
  bootstrap,
  FROZEN_NODE_MIGRATIONS,
  migrate,
  NODE_MAX_MIGRATION,
  openDb,
  SchemaVersionGuardError,
} from '../src/index.js';

let tempDirs: string[] = [];
let handles: Database.Database[] = [];

afterEach(() => {
  for (const db of handles) {
    if (db.open) db.close();
  }
  handles = [];
  for (const dir of tempDirs) {
    rmSync(dir, { recursive: true, force: true });
  }
  tempDirs = [];
});

describe('Node スキーマ版ガード', () => {
  it('fresh な :memory: は通過し 16 件適用', () => {
    const db = track(bootstrap({ filename: ':memory:' }));
    const names = migrationNames(db);
    expect(names).toHaveLength(16);
    for (const name of names) {
      expect(FROZEN_NODE_MIGRATIONS).toContain(name);
    }
    expect(NODE_MAX_MIGRATION).toBe(16);
    expect(FROZEN_NODE_MIGRATIONS).toHaveLength(16);
  });

  it('0016 までのファイル DB は再オープンできる', () => {
    const dbFile = makeNodeDb();
    expect(() => track(openDb({ filename: dbFile }))).not.toThrow();
  });

  it('0017 適用済み DB を openDb が拒否', () => {
    const dbFile = makeNodeDb(['0017_rust_only.sql']);
    const error = catchError(() => track(openDb({ filename: dbFile })));
    expectTooNew(error);
    expect(error.maxSupported).toBe(16);
    expect(error.offending).toEqual(['0017_rust_only.sql']);
    expect(error.message).toContain('0017_rust_only.sql');
  });

  it('readonly でも拒否', () => {
    const dbFile = makeNodeDb(['0017_rust_only.sql']);
    const error = catchError(() => track(openDb({ filename: dbFile, readonly: true })));
    expectTooNew(error);
    expect(error.maxSupported).toBe(16);
    expect(error.offending).toEqual(['0017_rust_only.sql']);
    expect(error.message).toContain('0017_rust_only.sql');
  });

  it('拒否時に DB 本体を変更しない', () => {
    const dbFile = makeNodeDb();
    const raw = track(new Database(dbFile));
    raw.pragma('journal_mode = DELETE');
    insertMigration(raw, '0017_rust_only.sql');
    const rowsBefore = migrationRows(raw);
    raw.close();
    const before = sha256(dbFile);

    expect(() => track(openDb({ filename: dbFile }))).toThrow();

    expect(sha256(dbFile)).toBe(before);
    expect(existsSync(`${dbFile}-wal`)).toBe(false);
    const reader = track(new Database(dbFile, { readonly: true }));
    expect(migrationRows(reader)).toEqual(rowsBefore);
  });

  it('migrate は生ハンドルの 0017 DB に何も適用しない', () => {
    const db = memoryWithMigrations(['0017_x.sql']);

    expect(() => migrate(db)).toThrow();

    const tables = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all();
    expect(tables).toEqual([{ name: 'schema_migrations' }]);
    expect(migrationNames(db)).toHaveLength(1);
  });

  it('bootstrap は拒否時に seed しない', () => {
    const dbFile = makeNodeDb();
    const raw = track(new Database(dbFile));
    raw.prepare('DELETE FROM sources').run();
    insertMigration(raw, '0017_rust_only.sql');
    raw.close();

    expect(() => track(bootstrap({ filename: dbFile }))).toThrow();

    const reader = track(new Database(dbFile));
    expect(reader.prepare('SELECT COUNT(*) AS n FROM sources').get()).toEqual({ n: 0 });
  });

  it('判定境界', () => {
    for (const name of ['0016_x.sql', '0000_x.sql']) {
      expect(() => assertNodeCompatibleSchema(memoryWithMigrations([name])), name).not.toThrow();
    }
    const rejected = [
      '0017_x.sql',
      '0100_x.sql',
      '9999_z.sql',
      '17_x.sql',
      '0017',
      'abc.sql',
      '0017_X.SQL',
      '0016_x.SQL',
      ' 0016_x.sql',
      '00017_x.sql',
      '',
    ];
    for (const name of rejected) {
      const error = catchError(() => assertNodeCompatibleSchema(memoryWithMigrations([name])));
      expect(error.code, JSON.stringify(name)).toBe('schema_too_new');
    }
  });

  it('offending は昇順・重複なし', () => {
    // 重複行を作れるように PRIMARY KEY なしの表にする。
    const db = track(new Database(':memory:'));
    db.exec('CREATE TABLE schema_migrations (name TEXT)');
    for (const name of ['0018_b.sql', '0017_a.sql', '0017_a.sql']) insertMigration(db, name);
    const error = catchError(() => assertNodeCompatibleSchema(db));
    expect(error.offending).toEqual(['0017_a.sql', '0018_b.sql']);

    // 最大 20 件(SPEC 1.7)。
    const many = Array.from({ length: 30 }, (_, i) => `${String(46 - i).padStart(4, '0')}_m.sql`);
    const capped = catchError(() => assertNodeCompatibleSchema(memoryWithMigrations(many)));
    expect(capped.offending).toEqual([...many].sort().slice(0, 20));
  });

  it('schema_migrations が想定外の形なら fail-closed', () => {
    const db = track(new Database(':memory:'));
    db.exec('CREATE TABLE schema_migrations(id INTEGER)');
    const error = catchError(() => assertNodeCompatibleSchema(db));
    expectTooNew(error);
  });

  it('migrations ディレクトリに 0017 以上があれば何も適用しない', () => {
    const dir = makeTempDir();
    writeFileSync(join(dir, '0017_x.sql'), 'CREATE TABLE should_not_exist (id INTEGER);');
    const db = track(new Database(':memory:'));

    const error = catchError(() => migrate(db, dir));

    expect(error.code).toBe('frozen_migration_set_violation');
    expect(db.prepare('SELECT name FROM sqlite_master').all()).toEqual([]);
  });

  it('assertNodeCompatibleSchema は読み取りのみ', () => {
    const db = track(openDb({ filename: makeNodeDb() }));
    const totalChanges = () => (db.prepare('SELECT total_changes() AS n').get() as { n: number }).n;
    const before = totalChanges();
    assertNodeCompatibleSchema(db);
    expect(totalChanges()).toBe(before);
  });
});

interface GuardErrorShape extends Error {
  code: string;
  maxSupported: number;
  offending: string[];
}

function catchError(run: () => unknown): GuardErrorShape {
  try {
    run();
  } catch (error) {
    return error as GuardErrorShape;
  }
  throw new Error('例外が送出されませんでした');
}

function expectTooNew(error: GuardErrorShape): void {
  expect(error).toBeInstanceOf(SchemaVersionGuardError);
  expect(error.name).toBe('SchemaVersionGuardError');
  expect(error.code).toBe('schema_too_new');
}

function track<T extends Database.Database>(db: T): T {
  handles.push(db);
  return db;
}

function makeTempDir(): string {
  const dir = mkdtempSync(join(tmpdir(), 'free-worker-schema-guard-'));
  tempDirs.push(dir);
  return dir;
}

/** 0001..0016 適用済みのファイル DB を作り、必要なら migration 行を追加して閉じる。 */
function makeNodeDb(extraMigrations: string[] = []): string {
  const dbFile = join(makeTempDir(), 'free-worker.sqlite');
  bootstrap({ filename: dbFile }).close();
  if (extraMigrations.length > 0) {
    const raw = new Database(dbFile);
    for (const name of extraMigrations) insertMigration(raw, name);
    raw.close();
  }
  return dbFile;
}

function memoryWithMigrations(names: string[]): Database.Database {
  const db = track(new Database(':memory:'));
  db.exec(`CREATE TABLE schema_migrations (
    name TEXT PRIMARY KEY,
    applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
  )`);
  for (const name of names) insertMigration(db, name);
  return db;
}

function insertMigration(db: Database.Database, name: string): void {
  db.prepare('INSERT INTO schema_migrations (name) VALUES (?)').run(name);
}

function migrationRows(db: Database.Database): unknown[] {
  return db.prepare('SELECT * FROM schema_migrations ORDER BY name').all();
}

function migrationNames(db: Database.Database): string[] {
  return (migrationRows(db) as Array<{ name: string }>).map((row) => row.name);
}

function sha256(path: string): string {
  return createHash('sha256').update(readFileSync(path)).digest('hex');
}
