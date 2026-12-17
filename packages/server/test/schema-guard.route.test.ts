/**
 * Wave 9-1 (R3) 受け入れテスト: 旧 Node サーバーのスキーマ版ガード(SPEC 1.7 / 2.5)。
 */
import { mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import Database from 'better-sqlite3';
import type { FastifyInstance } from 'fastify';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { bootstrap } from '@free-worker/core';
import { buildApp } from '../src/app.js';
import type { ServerConfig } from '../src/config.js';

let tempDir: string;
let apps: FastifyInstance[] = [];
let handles: Database.Database[] = [];

beforeEach(() => {
  vi.stubEnv('LOG_LEVEL', 'silent');
  tempDir = mkdtempSync(join(tmpdir(), 'free-worker-guard-route-'));
});

afterEach(async () => {
  for (const app of apps) await app.close();
  apps = [];
  for (const db of handles) {
    if (db.open) db.close();
  }
  handles = [];
  vi.unstubAllEnvs();
  rmSync(tempDir, { recursive: true, force: true });
});

describe('Node サーバーのスキーマ版ガード', () => {
  it('buildApp は 0017 適用済み dbFile を拒否', () => {
    const config = makeConfig(['0017_rust_only.sql']);
    expect(() => track(buildApp(config))).toThrowError(
      expect.objectContaining({ name: 'SchemaVersionGuardError', code: 'schema_too_new' }),
    );
  });

  it('buildApp は注入された 0017 ハンドルも拒否', () => {
    const config = makeConfig(['0017_rust_only.sql']);
    const db = new Database(config.dbFile);
    handles.push(db);
    expect(() => track(buildApp(config, db))).toThrowError(
      expect.objectContaining({ name: 'SchemaVersionGuardError', code: 'schema_too_new' }),
    );
  });

  it('0016 DB では /api/health が 200', async () => {
    const app = track(buildApp(makeConfig()));
    const response = await app.inject({ method: 'GET', url: '/api/health' });
    expect(response.statusCode).toBe(200);
    expect(response.json()).toMatchObject({ migrations: 16 });
  });

  it('旧サーバーに復元ルートは存在しない', async () => {
    const app = track(buildApp(makeConfig()));
    const response = await app.inject({
      method: 'POST',
      url: '/api/backup/restore',
      payload: {
        filePath: join(tempDir, 'x.fwbak'),
        passphrase: 'synthetic-passphrase-2026',
        confirmOverwrite: true,
      },
    });
    expect(response.statusCode).toBe(404);
  });
});

function track(app: FastifyInstance): FastifyInstance {
  apps.push(app);
  return app;
}

function makeConfig(extraMigrations: string[] = []): ServerConfig {
  const dbFile = join(tempDir, 'free-worker.sqlite');
  const db = bootstrap({ filename: dbFile });
  for (const name of extraMigrations) {
    db.prepare('INSERT INTO schema_migrations (name) VALUES (?)').run(name);
  }
  db.close();
  return {
    host: '127.0.0.1',
    port: 4319,
    dataDir: tempDir,
    dbFile,
    webDistDir: join(tempDir, 'no-web-dist'),
  };
}
