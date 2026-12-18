-- (A) 銀行口座。口座番号は下4桁のみ保持
CREATE TABLE bank_accounts (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  bank_name TEXT, branch_name TEXT,
  account_type TEXT NOT NULL DEFAULT 'ordinary'
    CHECK(account_type IN ('ordinary','checking','savings','other')),
  account_last4 TEXT CHECK(account_last4 IS NULL OR
    (length(account_last4)=4 AND account_last4 NOT GLOB '*[^0-9]*')),
  csv_profile_json TEXT NOT NULL DEFAULT '{}',   -- 列マッピング。Rust 検証
  archived_at TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- 明細は取込後不変(memo と除外のみ可)。AUTOINCREMENT で id 再利用を防ぐ
CREATE TABLE bank_transactions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  bank_account_id INTEGER NOT NULL REFERENCES bank_accounts(id),
  booked_on TEXT NOT NULL CHECK(length(booked_on)=10),        -- YYYY-MM-DD
  direction TEXT NOT NULL CHECK(direction IN ('in','out')),
  amount INTEGER NOT NULL CHECK(amount >= 1),                  -- 円・正の整数
  description TEXT NOT NULL,                                   -- 生の摘要
  description_norm TEXT NOT NULL,                              -- §2.2 正規化
  balance_after INTEGER,
  source_file_sha256 TEXT NOT NULL CHECK(length(source_file_sha256)=64),
  source_file_name TEXT NOT NULL,
  source_row_no INTEGER NOT NULL CHECK(source_row_no >= 1),
  dedupe_key TEXT NOT NULL CHECK(length(dedupe_key)=64),
  memo TEXT,
  excluded_at TEXT, exclude_reason TEXT, exclude_note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(bank_account_id, dedupe_key),
  CHECK((excluded_at IS NULL) = (exclude_reason IS NULL))
);
CREATE INDEX idx_bank_tx_account_day ON bank_transactions(bank_account_id, booked_on, id);
CREATE INDEX idx_bank_tx_file ON bank_transactions(source_file_sha256);

-- 消込ヘッダ。source_kind は将来 'platform_payout' を追加(列は ADD COLUMN で足す)
CREATE TABLE reconciliations (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  source_kind TEXT NOT NULL DEFAULT 'bank_transaction',
  bank_transaction_id INTEGER REFERENCES bank_transactions(id),
  status TEXT NOT NULL DEFAULT 'staged'
    CHECK(status IN ('staged','confirmed','discarded','voided')),
  origin TEXT NOT NULL DEFAULT 'manual' CHECK(origin IN ('manual','suggested')),
  stage_digest TEXT NOT NULL CHECK(length(stage_digest)=64),
  note TEXT,
  staged_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  confirmed_at TEXT, discarded_at TEXT, voided_at TEXT, void_reason TEXT,
  CHECK(source_kind <> 'bank_transaction' OR bank_transaction_id IS NOT NULL),
  CHECK(status <> 'staged' OR (confirmed_at IS NULL AND voided_at IS NULL AND discarded_at IS NULL)),
  CHECK(status <> 'confirmed' OR (confirmed_at IS NOT NULL AND voided_at IS NULL)),
  CHECK(status <> 'voided' OR (confirmed_at IS NOT NULL AND voided_at IS NOT NULL AND void_reason IS NOT NULL))
);
-- 1 明細につき有効な消込は 1 件(DB 側の最終防壁)
CREATE UNIQUE INDEX idx_reconciliations_active_tx
  ON reconciliations(bank_transaction_id) WHERE status IN ('staged','confirmed');

-- 充当行。Wave 11 の kind は 'receipt' | 'transfer_fee' | 'withholding'
CREATE TABLE payment_allocations (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  reconciliation_id INTEGER NOT NULL REFERENCES reconciliations(id),
  line_no INTEGER NOT NULL CHECK(line_no >= 1),
  kind TEXT NOT NULL,
  order_id INTEGER,                       -- 履歴リンク。意図的に FK なし
  amount INTEGER NOT NULL CHECK(amount >= 1),
  allow_overpayment INTEGER NOT NULL DEFAULT 0 CHECK(allow_overpayment IN (0,1)),
  payment_id INTEGER,                     -- 確定時の payment_records.id。FK なし
  UNIQUE(reconciliation_id, line_no),
  UNIQUE(reconciliation_id, kind, order_id)
);
CREATE INDEX idx_payment_allocations_order ON payment_allocations(order_id);
CREATE INDEX idx_payment_allocations_payment ON payment_allocations(payment_id);

-- 提案専用ルール。action は 'customer' | 'exclude'
CREATE TABLE classification_rules (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  priority INTEGER NOT NULL DEFAULT 100 CHECK(priority BETWEEN 0 AND 9999),
  enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
  bank_account_id INTEGER REFERENCES bank_accounts(id),     -- NULL = 全口座
  direction TEXT NOT NULL DEFAULT 'any' CHECK(direction IN ('in','out','any')),
  match_type TEXT NOT NULL DEFAULT 'contains' CHECK(match_type IN ('contains','prefix','exact')),
  pattern TEXT NOT NULL,
  pattern_norm TEXT NOT NULL CHECK(length(pattern_norm) >= 2),
  amount_min INTEGER CHECK(amount_min IS NULL OR amount_min >= 0),
  amount_max INTEGER CHECK(amount_max IS NULL OR amount_max >= 0),
  action TEXT NOT NULL,
  customer_id INTEGER REFERENCES customers(id) ON DELETE CASCADE,  -- 最終防壁。§4
  exclude_reason TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CHECK(amount_min IS NULL OR amount_max IS NULL OR amount_min <= amount_max)
);
CREATE INDEX idx_classification_rules_order ON classification_rules(enabled, priority, id);

-- (B) 行なし = open。reopened = 要再締め
CREATE TABLE period_closures (
  id INTEGER PRIMARY KEY,
  period_kind TEXT NOT NULL CHECK(period_kind IN ('month','year')),
  period_key TEXT NOT NULL,                                   -- 'YYYY-MM' / 'YYYY'
  status TEXT NOT NULL CHECK(status IN ('soft_closed','hard_locked','reopened')),
  closed_at TEXT, close_note TEXT, filed_on TEXT,
  reopened_at TEXT, reopen_reason TEXT,
  reopen_trigger TEXT CHECK(reopen_trigger IS NULL OR reopen_trigger IN ('manual','override')),
  unlock_backup_sha256 TEXT,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(period_kind, period_key),
  CHECK((period_kind='month' AND length(period_key)=7) OR (period_kind='year' AND length(period_key)=4)),
  CHECK(status = 'reopened' OR closed_at IS NOT NULL),
  CHECK(status <> 'reopened' OR (reopened_at IS NOT NULL AND reopen_reason IS NOT NULL))
);

-- (C) 出力バッチ。format は Format::key()
CREATE TABLE export_batches (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  format TEXT NOT NULL,
  period_from TEXT NOT NULL CHECK(length(period_from)=10),
  period_to TEXT NOT NULL CHECK(length(period_to)=10),
  mode TEXT NOT NULL CHECK(mode IN ('diff','full')),
  status TEXT NOT NULL DEFAULT 'issued' CHECK(status IN ('issued','voided')),
  hash_version INTEGER NOT NULL DEFAULT 1,
  journal_count INTEGER NOT NULL CHECK(journal_count >= 0),
  debit_total INTEGER NOT NULL CHECK(debit_total >= 0),
  credit_total INTEGER NOT NULL,
  filename TEXT NOT NULL,
  csv_sha256 TEXT NOT NULL CHECK(length(csv_sha256)=64),
  csv_text TEXT NOT NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  voided_at TEXT, void_reason TEXT,
  CHECK(credit_total = debit_total),
  CHECK(period_from <= period_to AND substr(period_from,1,4) = substr(period_to,1,4)),
  CHECK((status='voided') = (voided_at IS NOT NULL)),
  CHECK(status <> 'voided' OR void_reason IS NOT NULL)
);
CREATE INDEX idx_export_batches_format ON export_batches(format, status, id);

CREATE TABLE export_batch_items (
  id INTEGER PRIMARY KEY,
  batch_id INTEGER NOT NULL REFERENCES export_batches(id),
  journal_key TEXT NOT NULL,              -- '{source}:{source_id}:{date}:{seq}'
  source TEXT NOT NULL, source_id INTEGER NOT NULL, journal_date TEXT NOT NULL,
  change_kind TEXT NOT NULL CHECK(change_kind IN ('new','changed','unchanged','removed')),
  content_sha256 TEXT NOT NULL CHECK(length(content_sha256)=64),  -- removed は直前出力時の値
  memo TEXT NOT NULL,
  amount INTEGER NOT NULL CHECK(amount >= 0),                     -- 借方合計
  UNIQUE(batch_id, journal_key)
);
CREATE INDEX idx_export_batch_items_key ON export_batch_items(journal_key, batch_id);
