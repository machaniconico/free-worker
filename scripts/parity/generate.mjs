// From repo root: npm run build -w @free-worker/server && node scripts/parity/generate.mjs
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { bootstrap, createBackup, createProduct, FROZEN_NODE_MIGRATIONS, setSetting } from '@free-worker/core';
import { buildApp } from '../../packages/server/dist/app.js';
import { moneyVectors } from './money.mjs';

const dest = resolve('fixtures/parity');
mkdirSync(dest, { recursive: true });
const sha256 = data => createHash('sha256').update(data).digest('hex');
const save = (name, data) => writeFileSync(join(dest, name + '.json'), JSON.stringify(data, null, 2) + '\n');
const files = FROZEN_NODE_MIGRATIONS.map(name => ({
  name, sha256: sha256(readFileSync(join('packages/core/migrations', name), 'utf8').replace(/\r\n/g, '\n')),
}));
save('migrations-frozen', { maxNodeMigration: 16, files });
writeFileSync(join(dest, 'money-vectors.json'),
  '{"version":1,"cases":[\n' + moneyVectors().map(c => JSON.stringify(c)).join(',\n') + '\n]}\n');

const passphrase = 'synthetic-parity-v1';
const dir = mkdtempSync(join(tmpdir(), 'parity-'));
function publish(runtime, path, products, extra = {}) {
  const data = readFileSync(path);
  if (data.length > 512 * 1024) throw new Error('fixture too large');
  const name = runtime + '-v1-backup';
  copyFileSync(path, join(dest, name + '.fwbak'));
  save(name, { passphrase, sha256: sha256(data), migrations: 16, marker: 'synthetic-' + runtime,
    rowCounts: { products, orders: 0, recurring_billings: 0 }, ...extra });
}

try {
  execFileSync('cargo', ['build', '--offline', '-p', 'free-worker-core'], { stdio: 'inherit' });
  const binary = join(dir, process.platform === 'win32' ? 'generate.exe' : 'generate');
  execFileSync('rustc', ['--edition=2021', 'scripts/parity/rust-v1.rs', '-L', 'dependency=target/debug/deps',
    '--extern', 'free_worker_core=target/debug/libfree_worker_core.rlib', '-o', binary], { stdio: 'inherit' });
  execFileSync(binary, [passphrase], { cwd: dir, stdio: 'inherit' });
  publish('rust', join(dir, 'rust-v1-backup.fwbak'), 0);

  const dbFile = join(dir, 'synthetic-node.sqlite');
  const db = bootstrap({ filename: dbFile, seed: false });
  setSetting(db, 'restore_marker', 'synthetic-node');
  createProduct(db, { sku: 'SYN-01', title: '合成サンプル', productType: 'download', priceTaxIncluded: 1280 });
  db.close();
  const backup = createBackup(dbFile, passphrase, dir);
  process.env.LOG_LEVEL = 'silent';
  const app = buildApp({ dbFile, dataDir: dir, host: '127.0.0.1', port: 4319, webDistDir: join(dir, 'none') });
  const routeGoldens = [];
  try {
    for (const path of ['/api/products', '/api/sales', '/api/quotes', '/api/recurring-billings']) {
      const res = await app.inject({ method: 'GET', url: path });
      if (res.statusCode !== 200) throw new Error(path);
      routeGoldens.push({ path, status: res.statusCode, body: res.json(), ignore: [] });
    }
  } finally {
    await app.close();
  }
  publish('node', backup.filePath, 1, { routeGoldens });
} finally {
  rmSync(dir, { recursive: true, force: true });
}
