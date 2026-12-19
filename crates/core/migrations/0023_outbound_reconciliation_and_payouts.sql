ALTER TABLE reconciliations ADD COLUMN payout_batch_id INTEGER REFERENCES platform_payout_batches(id);
CREATE UNIQUE INDEX idx_reconciliations_active_payout ON reconciliations(payout_batch_id)
  WHERE payout_batch_id IS NOT NULL AND status IN ('staged','confirmed');

CREATE TRIGGER trg_bank_transactions_immutable
BEFORE UPDATE OF bank_account_id, booked_on, direction, amount, description, description_norm,
                 balance_after, source_file_sha256, source_file_name, source_row_no, dedupe_key
ON bank_transactions
BEGIN SELECT RAISE(ABORT, 'bank_transaction_immutable'); END;

CREATE TABLE withdrawal_allocations (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  reconciliation_id INTEGER NOT NULL REFERENCES reconciliations(id),
  line_no INTEGER NOT NULL CHECK(line_no >= 1),
  kind TEXT NOT NULL CHECK(kind IN ('expense','subcontract_payment','tax_remittance','owner_draw','transfer')),
  amount INTEGER NOT NULL CHECK(amount >= 1),
  expense_id INTEGER,              -- 履歴リンク。意図的に FK なし(payment_allocations.payment_id と同方針)
  subcontract_order_id INTEGER,    -- 同上
  note TEXT CHECK(note IS NULL OR length(note) <= 1000),
  active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),    -- 親が staged/confirmed の間だけ 1
  applied INTEGER NOT NULL DEFAULT 0 CHECK(applied IN (0,1)),  -- confirm で対象の状態を書き換えたか
  prev_status TEXT, prev_paid_on TEXT, prev_payment_method TEXT, -- void 用スナップショット
  UNIQUE(reconciliation_id, line_no),
  CHECK((kind = 'expense') = (expense_id IS NOT NULL)),
  CHECK(kind <> 'subcontract_payment' OR subcontract_order_id IS NOT NULL),
  CHECK(kind IN ('subcontract_payment','tax_remittance') OR subcontract_order_id IS NULL),
  CHECK(applied = 0 OR kind IN ('subcontract_payment','tax_remittance'))
);
CREATE INDEX idx_withdrawal_alloc_recon ON withdrawal_allocations(reconciliation_id);
CREATE UNIQUE INDEX idx_withdrawal_alloc_expense_active
  ON withdrawal_allocations(expense_id) WHERE expense_id IS NOT NULL AND active = 1;
CREATE UNIQUE INDEX idx_withdrawal_alloc_subcontract_active
  ON withdrawal_allocations(kind, subcontract_order_id) WHERE subcontract_order_id IS NOT NULL AND active = 1;

ALTER TABLE classification_rules ADD COLUMN vendor_id INTEGER REFERENCES vendors(id) ON DELETE SET NULL;
ALTER TABLE classification_rules ADD COLUMN expense_category TEXT CHECK(expense_category IS NULL OR length(expense_category) BETWEEN 1 AND 100);
ALTER TABLE classification_rules ADD COLUMN invoice_status TEXT CHECK(invoice_status IS NULL OR invoice_status IN ('qualified','non_qualified','tax_exempt_or_out_of_scope'));
ALTER TABLE classification_rules ADD COLUMN tax_rate_bps INTEGER CHECK(tax_rate_bps IS NULL OR tax_rate_bps IN (0,800,1000));
ALTER TABLE classification_rules ADD COLUMN withdrawal_kind TEXT CHECK(withdrawal_kind IS NULL OR withdrawal_kind IN ('owner_draw','transfer','tax_remittance'));

CREATE TABLE platform_payout_batches (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  platform_key TEXT NOT NULL CHECK(length(platform_key) BETWEEN 1 AND 32),
  statement_ref TEXT NOT NULL CHECK(length(statement_ref) BETWEEN 1 AND 100),
  period_start TEXT NOT NULL CHECK(length(period_start) = 10),
  period_end   TEXT NOT NULL CHECK(length(period_end) = 10),
  gross_total INTEGER NOT NULL CHECK(gross_total >= 0),
  fee_total INTEGER NOT NULL CHECK(fee_total >= 0),
  refund_total INTEGER NOT NULL CHECK(refund_total >= 0),
  withholding_total INTEGER NOT NULL CHECK(withholding_total >= 0),
  payout_amount INTEGER NOT NULL CHECK(payout_amount >= 1),
  fee_vendor TEXT,
  fee_invoice_status TEXT CHECK(fee_invoice_status IS NULL OR fee_invoice_status IN ('qualified','non_qualified','tax_exempt_or_out_of_scope')),
  fee_supplier_invoice_no TEXT,
  fee_tax_rate_bps INTEGER CHECK(fee_tax_rate_bps IS NULL OR fee_tax_rate_bps IN (0,800,1000)),
  bank_transaction_id INTEGER REFERENCES bank_transactions(id),
  content_sha256 TEXT NOT NULL CHECK(length(content_sha256) = 64),
  source_file_sha256 TEXT CHECK(source_file_sha256 IS NULL OR length(source_file_sha256) = 64),
  source_file_name TEXT,
  status TEXT NOT NULL DEFAULT 'staged' CHECK(status IN ('staged','confirmed','discarded','voided')),
  stage_digest TEXT NOT NULL CHECK(length(stage_digest) = 64),
  paid_on TEXT,
  fee_expense_id INTEGER,            -- 履歴リンク、FK なし
  note TEXT CHECK(note IS NULL OR length(note) <= 1000),
  staged_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  confirmed_at TEXT, discarded_at TEXT, voided_at TEXT, void_reason TEXT,
  CHECK(period_start <= period_end),
  CHECK(status <> 'staged'    OR (confirmed_at IS NULL AND discarded_at IS NULL AND voided_at IS NULL)),
  CHECK(status <> 'confirmed' OR (confirmed_at IS NOT NULL AND voided_at IS NULL AND paid_on IS NOT NULL AND bank_transaction_id IS NOT NULL)),
  CHECK(status <> 'discarded' OR (discarded_at IS NOT NULL AND confirmed_at IS NULL)),
  CHECK(status <> 'voided'    OR (confirmed_at IS NOT NULL AND voided_at IS NOT NULL AND void_reason IS NOT NULL))
);
CREATE UNIQUE INDEX idx_payout_batches_active_ref ON platform_payout_batches(platform_key, statement_ref) WHERE status IN ('staged','confirmed');
CREATE UNIQUE INDEX idx_payout_batches_active_content ON platform_payout_batches(content_sha256) WHERE status IN ('staged','confirmed');
CREATE UNIQUE INDEX idx_payout_batches_active_bank_tx ON platform_payout_batches(bank_transaction_id) WHERE bank_transaction_id IS NOT NULL AND status IN ('staged','confirmed');

CREATE TABLE platform_payout_lines (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  batch_id INTEGER NOT NULL REFERENCES platform_payout_batches(id),
  line_no INTEGER NOT NULL CHECK(line_no >= 1),
  kind TEXT NOT NULL CHECK(kind IN ('sale','refund')),
  order_id INTEGER NOT NULL,          -- 履歴リンク、FK なし
  external_ref TEXT,
  gross_amount INTEGER NOT NULL CHECK(gross_amount >= 1),
  withholding_amount INTEGER NOT NULL DEFAULT 0 CHECK(withholding_amount >= 0),
  payment_id INTEGER, receivable_event_id INTEGER,   -- confirm で設定、void で NULL に戻す
  UNIQUE(batch_id, line_no),
  UNIQUE(batch_id, kind, order_id),
  CHECK(withholding_amount < gross_amount),
  CHECK(kind = 'sale' OR withholding_amount = 0),
  CHECK(payment_id IS NULL OR kind = 'sale'),
  CHECK(receivable_event_id IS NULL OR kind = 'refund')
);
CREATE INDEX idx_payout_lines_order ON platform_payout_lines(order_id);
CREATE INDEX idx_payout_lines_payment ON platform_payout_lines(payment_id);

CREATE TRIGGER trg_reconciliations_kind_ins BEFORE INSERT ON reconciliations
BEGIN
  SELECT CASE
    WHEN NEW.source_kind NOT IN ('bank_transaction','bank_withdrawal','platform_payout')
      THEN RAISE(ABORT,'reconciliation_source_kind_invalid')
    WHEN (NEW.source_kind='platform_payout') <> (NEW.payout_batch_id IS NOT NULL)
      OR (NEW.source_kind='bank_withdrawal' AND NOT EXISTS(
        SELECT 1 FROM bank_transactions WHERE id=NEW.bank_transaction_id AND direction='out'))
      OR (NEW.source_kind='platform_payout' AND NOT EXISTS(
        SELECT 1 FROM bank_transactions WHERE id=NEW.bank_transaction_id AND direction='in'))
      THEN RAISE(ABORT,'reconciliation_kind_mismatch')
  END;
END;

CREATE TRIGGER trg_reconciliations_identity_upd
BEFORE UPDATE OF source_kind,bank_transaction_id,payout_batch_id ON reconciliations
WHEN OLD.source_kind IS NOT NEW.source_kind OR OLD.bank_transaction_id IS NOT NEW.bank_transaction_id
  OR OLD.payout_batch_id IS NOT NEW.payout_batch_id
BEGIN SELECT RAISE(ABORT,'reconciliation_identity_immutable'); END;

CREATE TRIGGER trg_payout_batches_confirm_guard BEFORE UPDATE OF status ON platform_payout_batches
WHEN NEW.status='confirmed'
BEGIN
  SELECT CASE
    WHEN max(NEW.gross_total,NEW.fee_total,NEW.refund_total,NEW.withholding_total,NEW.payout_amount)>999999999999999
      THEN RAISE(ABORT,'payout_amount_out_of_range')
    WHEN NEW.gross_total-NEW.fee_total-NEW.refund_total-NEW.withholding_total<>NEW.payout_amount
      THEN RAISE(ABORT,'payout_identity_mismatch')
  END;
END;
