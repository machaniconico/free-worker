CREATE TABLE attachment_inbox (
  id                   INTEGER PRIMARY KEY AUTOINCREMENT,
  attachment_id        INTEGER NOT NULL UNIQUE REFERENCES attachments(id),
  status               TEXT    NOT NULL DEFAULT 'pending'
                       CHECK (status IN ('pending','filed','skipped')),
  candidates_json      TEXT    NOT NULL
                       DEFAULT '{"dates":[],"amounts":[],"textLayer":"none","truncated":false}',
  resolved_action      TEXT    CHECK (resolved_action IS NULL OR resolved_action IN
                       ('linkExpense','createExpense','linkDeduction','linkInvoice','linkReceipt')),
  resolved_entity_type TEXT,
  resolved_entity_id   INTEGER,
  created_at           TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  resolved_at          TEXT,
  CHECK ((status = 'filed')   = (resolved_action IS NOT NULL)),
  CHECK ((status = 'pending') = (resolved_at IS NULL))
);
CREATE INDEX idx_attachment_inbox_status_id ON attachment_inbox(status, id);

CREATE TABLE form_drafts (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  form_type    TEXT    NOT NULL CHECK (form_type IN ('expense','order','quote')),
  target_id    INTEGER NOT NULL DEFAULT 0 CHECK (target_id >= 0),   -- 0 = 新規
  version      INTEGER NOT NULL DEFAULT 1 CHECK (version >= 1),
  payload_json TEXT    NOT NULL CHECK (length(CAST(payload_json AS BLOB)) <= 65536),
  created_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at   TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE (form_type, target_id)
);

CREATE TABLE idempotency_keys (
  scope           TEXT    NOT NULL,
  key             TEXT    NOT NULL CHECK (length(key) BETWEEN 8 AND 128),
  request_hash    TEXT    NOT NULL CHECK (length(request_hash) = 64),
  response_status INTEGER NOT NULL CHECK (response_status BETWEEN 200 AND 299),
  response_json   TEXT    NOT NULL,
  entity_type     TEXT,
  entity_id       INTEGER,
  created_at      TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (scope, key)
) WITHOUT ROWID;

CREATE TABLE pending_deletions (
  id                 INTEGER PRIMARY KEY AUTOINCREMENT,
  entity_type        TEXT    NOT NULL CHECK (entity_type IN ('expense','order')),
  entity_id          INTEGER NOT NULL,
  entity_fingerprint TEXT    NOT NULL CHECK (length(entity_fingerprint) = 64),
  status             TEXT    NOT NULL DEFAULT 'pending'
                     CHECK (status IN ('pending','cancelled','committed','failed')),
  requested_at_ms    INTEGER NOT NULL,
  due_at_ms          INTEGER NOT NULL CHECK (due_at_ms > requested_at_ms),
  resolved_at_ms     INTEGER,
  failure_code       TEXT,
  created_at         TEXT    NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CHECK ((status = 'pending') = (resolved_at_ms IS NULL)),
  CHECK ((status = 'failed')  = (failure_code IS NOT NULL))
);
CREATE UNIQUE INDEX uq_pending_deletions_active
  ON pending_deletions(entity_type, entity_id) WHERE status = 'pending';
CREATE INDEX idx_pending_deletions_status_due ON pending_deletions(status, due_at_ms);

ALTER TABLE products    ADD COLUMN tax_rate_bps INTEGER
  CHECK (tax_rate_bps IS NULL OR tax_rate_bps IN (0, 800, 1000));
ALTER TABLE order_items ADD COLUMN tax_rate_bps INTEGER
  CHECK (tax_rate_bps IS NULL OR tax_rate_bps IN (0, 800, 1000));
ALTER TABLE quote_items ADD COLUMN tax_rate_bps INTEGER
  CHECK (tax_rate_bps IS NULL OR tax_rate_bps IN (0, 800, 1000));
ALTER TABLE orders ADD COLUMN category TEXT
  CHECK (category IS NULL OR length(category) BETWEEN 1 AND 100);
ALTER TABLE orders ADD COLUMN expected_payment_method TEXT
  CHECK (expected_payment_method IS NULL OR length(expected_payment_method) BETWEEN 1 AND 100);
