ALTER TABLE audit_logs ADD COLUMN prev_hash TEXT;
ALTER TABLE audit_logs ADD COLUMN entry_hash TEXT;
CREATE UNIQUE INDEX uq_audit_logs_prev_hash  ON audit_logs(prev_hash)  WHERE prev_hash  IS NOT NULL;
CREATE UNIQUE INDEX uq_audit_logs_entry_hash ON audit_logs(entry_hash) WHERE entry_hash IS NOT NULL;

CREATE TABLE audit_chain_anchor (
  id               INTEGER PRIMARY KEY CHECK(id = 1),
  anchor_last_id   INTEGER NOT NULL CHECK(anchor_last_id >= 0),
  anchor_row_count INTEGER NOT NULL CHECK(anchor_row_count >= 0),
  anchor_hash      TEXT,          -- NULL = 未封印
  anchored_at      TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
INSERT INTO audit_chain_anchor(id, anchor_last_id, anchor_row_count)
SELECT 1, COALESCE(MAX(id), 0), COUNT(*) FROM audit_logs;

CREATE TABLE issued_documents_new (
  id INTEGER PRIMARY KEY,
  doc_type TEXT NOT NULL CHECK(doc_type IN (
    'receipt','delivery_note','purchase_order','payment_notice','shiharai_chosho','credit_note','corrected_invoice'
  )),
  doc_no TEXT UNIQUE NOT NULL,
  issued_on TEXT NOT NULL,
  counterparty_name TEXT NOT NULL,
  amount_tax_included INTEGER NOT NULL CHECK(amount_tax_included >= 0),
  tax_amount INTEGER CHECK(tax_amount IS NULL OR tax_amount >= 0),
  delivery_channel TEXT NOT NULL DEFAULT 'electronic' CHECK(delivery_channel IN ('electronic','paper')),
  payment_method TEXT,
  stamp_duty_required INTEGER NOT NULL DEFAULT 0 CHECK(stamp_duty_required IN (0,1)),
  stamp_duty_checked INTEGER NOT NULL DEFAULT 0 CHECK(stamp_duty_checked IN (0,1)),
  stamp_duty_amount INTEGER NOT NULL DEFAULT 0 CHECK(stamp_duty_amount >= 0),
  order_id INTEGER REFERENCES orders(id) ON DELETE SET NULL,
  invoice_id INTEGER REFERENCES invoices(id) ON DELETE SET NULL,
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  snapshot_json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'issued' CHECK(status IN ('draft','issued','voided')),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  subcontractor_order_id INTEGER REFERENCES subcontractor_orders(id) ON DELETE SET NULL,
  original_document_id INTEGER REFERENCES issued_documents(id) ON DELETE RESTRICT,
  original_doc_no TEXT,
  refund_event_id INTEGER REFERENCES order_receivable_events(id) ON DELETE SET NULL,
  CHECK ((doc_type IN ('credit_note','corrected_invoice')) = (original_document_id IS NOT NULL)),
  CHECK ((original_document_id IS NULL) = (original_doc_no IS NULL)),
  CHECK (refund_event_id IS NULL OR doc_type = 'credit_note')
);

INSERT INTO issued_documents_new (id, doc_type, doc_no, issued_on, counterparty_name, amount_tax_included, tax_amount, delivery_channel, payment_method, stamp_duty_required, stamp_duty_checked, stamp_duty_amount, order_id, invoice_id, attachment_id, snapshot_json, status, note, created_at, subcontractor_order_id)
SELECT id, doc_type, doc_no, issued_on, counterparty_name, amount_tax_included, tax_amount, delivery_channel, payment_method, stamp_duty_required, stamp_duty_checked, stamp_duty_amount, order_id, invoice_id, attachment_id, snapshot_json, status, note, created_at, subcontractor_order_id FROM issued_documents;

CREATE TEMP TABLE check_document_copy (matched INTEGER CHECK(matched = 1));
INSERT INTO check_document_copy SELECT
  (SELECT COUNT(*) FROM issued_documents) = (SELECT COUNT(*) FROM issued_documents_new);
DROP TABLE temp.check_document_copy;
DROP TABLE issued_documents;
ALTER TABLE issued_documents_new RENAME TO issued_documents;

CREATE INDEX idx_issued_documents_type_date ON issued_documents(doc_type, issued_on);
CREATE INDEX idx_issued_documents_order ON issued_documents(order_id);
CREATE INDEX idx_issued_documents_subcontractor ON issued_documents(subcontractor_order_id);
CREATE UNIQUE INDEX uq_issued_documents_current_order ON issued_documents(order_id, doc_type)
  WHERE status='issued' AND order_id IS NOT NULL AND doc_type NOT IN ('credit_note','corrected_invoice');
CREATE UNIQUE INDEX uq_issued_documents_refund_event ON issued_documents(refund_event_id)
  WHERE refund_event_id IS NOT NULL;
CREATE INDEX idx_issued_documents_original ON issued_documents(original_document_id);
