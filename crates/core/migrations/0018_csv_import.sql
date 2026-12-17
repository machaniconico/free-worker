CREATE TABLE import_profiles (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  target TEXT NOT NULL CHECK(target IN ('sales','expenses')),
  source_key TEXT NOT NULL,              -- 重複判定の名前空間。^[a-z0-9][a-z0-9_-]{0,31}$ は Rust 側で検証
  encoding TEXT NOT NULL DEFAULT 'auto' CHECK(encoding IN ('auto','utf-8','cp932')),
  header_row INTEGER NOT NULL DEFAULT 1 CHECK(header_row BETWEEN 1 AND 100),
  mapping_json TEXT NOT NULL,
  defaults_json TEXT NOT NULL DEFAULT '{}',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE import_batches (
  id INTEGER PRIMARY KEY,
  profile_id INTEGER REFERENCES import_profiles(id) ON DELETE SET NULL,
  profile_snapshot_json TEXT NOT NULL,   -- ステージ時点のプロファイル。以後の編集・削除の影響を受けない
  target TEXT NOT NULL CHECK(target IN ('sales','expenses')),
  source_key TEXT NOT NULL,
  file_name TEXT NOT NULL,
  file_sha256 TEXT NOT NULL CHECK(length(file_sha256) = 64),   -- デコード前の生バイトの SHA-256
  file_size_bytes INTEGER NOT NULL CHECK(file_size_bytes > 0),
  detected_encoding TEXT NOT NULL CHECK(detected_encoding IN ('utf-8','cp932')),
  had_bom INTEGER NOT NULL DEFAULT 0 CHECK(had_bom IN (0,1)),
  duplicate_file_ack INTEGER NOT NULL DEFAULT 0 CHECK(duplicate_file_ack IN (0,1)),
  status TEXT NOT NULL DEFAULT 'staged'
    CHECK(status IN ('staged','confirmed','discarded','reverted')),
  preview_digest TEXT NOT NULL CHECK(length(preview_digest) = 64),
  row_count INTEGER NOT NULL CHECK(row_count >= 0),
  staged_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  confirmed_at TEXT,
  discarded_at TEXT,
  reverted_at TEXT,
  revert_reason TEXT,
  revert_backup_sha256 TEXT,
  CHECK(status <> 'staged' OR (confirmed_at IS NULL AND reverted_at IS NULL AND discarded_at IS NULL)),
  CHECK(status <> 'confirmed' OR (confirmed_at IS NOT NULL AND reverted_at IS NULL)),
  CHECK(status <> 'reverted' OR (confirmed_at IS NOT NULL AND reverted_at IS NOT NULL AND revert_reason IS NOT NULL))
);
CREATE INDEX idx_import_batches_status ON import_batches(status, id);
CREATE INDEX idx_import_batches_sha ON import_batches(file_sha256);
-- 重複承認なしで確定済みのバッチは、同一ファイルにつき 1 件まで
CREATE UNIQUE INDEX idx_import_batches_file_confirmed
  ON import_batches(file_sha256) WHERE status = 'confirmed' AND duplicate_file_ack = 0;

CREATE TABLE import_row_links (
  id INTEGER PRIMARY KEY,
  batch_id INTEGER NOT NULL REFERENCES import_batches(id),
  row_no INTEGER NOT NULL CHECK(row_no >= 1),          -- parse 結果の 1 始まりレコード番号(ヘッダ含む)
  row_status TEXT NOT NULL
    CHECK(row_status IN ('ready','duplicate','error','imported','skipped','reverted')),
  external_txn_id TEXT,
  dedupe_key TEXT,                                      -- error 行は NULL 可
  duplicate_reason TEXT CHECK(duplicate_reason IS NULL OR
    duplicate_reason IN ('imported_row','in_file','existing_order_no')),
  occurred_on TEXT,                                     -- 正規化済み YYYY-MM-DD
  gross_amount INTEGER CHECK(gross_amount IS NULL OR gross_amount >= 1),
  fee_amount INTEGER NOT NULL DEFAULT 0 CHECK(fee_amount >= 0),
  tax_amount INTEGER CHECK(tax_amount IS NULL OR tax_amount >= 0),
  normalized_json TEXT,                                 -- マッピング済み列の正規化値のみ
  errors_json TEXT,
  order_id INTEGER, payment_id INTEGER, expense_id INTEGER,   -- 履歴リンク。意図的に FK なし
  entity_fingerprint TEXT,
  UNIQUE(batch_id, row_no),
  CHECK(gross_amount IS NULL OR fee_amount <= gross_amount),
  CHECK(row_status <> 'imported' OR order_id IS NOT NULL OR expense_id IS NOT NULL)
);
CREATE INDEX idx_import_row_links_batch ON import_row_links(batch_id, row_status);
CREATE INDEX idx_import_row_links_ext ON import_row_links(external_txn_id);
CREATE INDEX idx_import_row_links_order ON import_row_links(order_id);
CREATE INDEX idx_import_row_links_expense ON import_row_links(expense_id);
-- 二重取込の DB 側の最終防壁。取消で 'reverted' になるとキーが解放される
CREATE UNIQUE INDEX idx_import_row_links_dedupe_imported
  ON import_row_links(dedupe_key) WHERE row_status = 'imported';
