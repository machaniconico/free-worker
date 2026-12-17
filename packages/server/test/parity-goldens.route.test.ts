/**
 * Wave 9-1 (R3) 受け入れテスト: Node の GET 応答を routeGoldens に固定する(SPEC 1.8 / 2.5)。
 * 同じ golden を crates/core/tests/parity_fixtures_test.rs が Rust の dispatch と突合する。
 */
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import type { FastifyInstance } from 'fastify';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { restoreBackup } from '@free-worker/core';
import { buildApp } from '../src/app.js';

const FIXTURES = fileURLToPath(new URL('../../../fixtures/parity/', import.meta.url));

interface RouteGolden {
  path: string;
  status: number;
  body: unknown;
  ignore: string[];
}

interface NodeManifest {
  passphrase: string;
  sha256: string;
  routeGoldens: RouteGolden[];
}

let tempDir: string | null = null;
let app: FastifyInstance | null = null;

afterEach(async () => {
  await app?.close();
  app = null;
  vi.unstubAllEnvs();
  if (tempDir) rmSync(tempDir, { recursive: true, force: true });
  tempDir = null;
});

describe('routeGoldens', () => {
  it('Node の応答が routeGoldens と一致', async () => {
    const manifest = JSON.parse(readFileSync(join(FIXTURES, 'node-v1-backup.json'), 'utf8')) as NodeManifest;
    const backup = join(FIXTURES, 'node-v1-backup.fwbak');
    expect(createHash('sha256').update(readFileSync(backup)).digest('hex')).toBe(manifest.sha256);
    expect(manifest.routeGoldens.length).toBeGreaterThanOrEqual(3);

    tempDir = mkdtempSync(join(tmpdir(), 'free-worker-goldens-'));
    const dbFile = join(tempDir, 'free-worker.sqlite');
    restoreBackup(backup, manifest.passphrase, dbFile);
    vi.stubEnv('LOG_LEVEL', 'silent');
    app = buildApp({
      host: '127.0.0.1',
      port: 4319,
      dataDir: tempDir,
      dbFile,
      webDistDir: join(tempDir, 'no-web-dist'),
    });

    for (const golden of manifest.routeGoldens) {
      const response = await app.inject({ method: 'GET', url: golden.path });
      expect(response.statusCode, golden.path).toBe(golden.status);
      const actual: unknown = response.json();
      const expected: unknown = structuredClone(golden.body);
      for (const pointer of golden.ignore) {
        removePointer(actual, pointer);
        removePointer(expected, pointer);
      }
      expect(actual, golden.path).toEqual(expected);
    }
  });
});

/** JSON Pointer の指す値を取り除く(配列要素は位置がずれないよう null に置換)。 */
function removePointer(value: unknown, pointer: string): void {
  const segments = pointer
    .split('/')
    .slice(1)
    .map((segment) => segment.replace(/~1/g, '/').replace(/~0/g, '~'));
  const last = segments.pop();
  if (last === undefined) return;
  let current: unknown = value;
  for (const segment of segments) {
    if (current === null || typeof current !== 'object') return;
    current = (current as Record<string, unknown>)[segment];
  }
  if (Array.isArray(current)) {
    const index = Number(last);
    if (index < current.length) current[index] = null;
  } else if (current !== null && typeof current === 'object') {
    delete (current as Record<string, unknown>)[last];
  }
}
