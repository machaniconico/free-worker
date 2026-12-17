ALTER TABLE attachments ADD COLUMN transaction_date TEXT;
ALTER TABLE attachments ADD COLUMN amount_tax_included INTEGER
  CHECK(amount_tax_included IS NULL OR amount_tax_included >= 0);
ALTER TABLE attachments ADD COLUMN counterparty TEXT;
ALTER TABLE attachments ADD COLUMN doc_category TEXT NOT NULL DEFAULT 'other'
  CHECK(doc_category IN (
    'invoice_issued','invoice_received','receipt','quote','contract',
    'delivery_note','purchase_order','bank_statement','tax_certificate',
    'withholding_slip','other'
  ));
ALTER TABLE attachments ADD COLUMN original_filename TEXT;
ALTER TABLE attachments ADD COLUMN mime_type TEXT;
ALTER TABLE attachments ADD COLUMN size_bytes INTEGER
  CHECK(size_bytes IS NULL OR size_bytes >= 0);
ALTER TABLE attachments ADD COLUMN deleted_at TEXT;
ALTER TABLE attachments ADD COLUMN deletion_reason TEXT;

CREATE INDEX idx_attachments_ebk_date ON attachments(transaction_date) WHERE deleted_at IS NULL;
CREATE INDEX idx_attachments_ebk_amount ON attachments(amount_tax_included) WHERE deleted_at IS NULL;
CREATE INDEX idx_attachments_ebk_counterparty ON attachments(counterparty) WHERE deleted_at IS NULL;
CREATE INDEX idx_attachments_ebk_3key
  ON attachments(transaction_date, amount_tax_included, counterparty) WHERE deleted_at IS NULL;
CREATE INDEX idx_attachments_doc_category ON attachments(doc_category) WHERE deleted_at IS NULL;
CREATE INDEX idx_attachments_sha256 ON attachments(sha256);
