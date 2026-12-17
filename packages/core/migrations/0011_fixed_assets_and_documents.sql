CREATE TABLE fixed_assets (
  id INTEGER PRIMARY KEY,
  asset_code TEXT UNIQUE NOT NULL,
  name TEXT NOT NULL,
  category TEXT NOT NULL,
  asset_kind TEXT NOT NULL DEFAULT 'tangible' CHECK(asset_kind IN ('tangible','software','vehicle')),
  acquisition_date TEXT NOT NULL,
  in_service_date TEXT NOT NULL,
  cost_tax_included INTEGER NOT NULL CHECK(cost_tax_included > 0),
  method TEXT NOT NULL CHECK(method IN ('immediate_expense','blue_small_asset','lump_sum_3y','straight_line')),
  useful_life_years INTEGER CHECK(useful_life_years IS NULL OR useful_life_years BETWEEN 2 AND 50),
  business_use_ratio_bps INTEGER NOT NULL DEFAULT 10000 CHECK(business_use_ratio_bps BETWEEN 0 AND 10000),
  salvage_value INTEGER NOT NULL DEFAULT 1 CHECK(salvage_value >= 0),
  disposed_date TEXT,
  disposal_proceeds INTEGER CHECK(disposal_proceeds IS NULL OR disposal_proceeds >= 0),
  depreciable_asset_tax_flag INTEGER NOT NULL DEFAULT 1 CHECK(depreciable_asset_tax_flag IN (0,1)),
  expense_id INTEGER REFERENCES expenses(id) ON DELETE SET NULL,
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_fixed_assets_in_service ON fixed_assets(in_service_date);
CREATE INDEX idx_fixed_assets_method ON fixed_assets(method);

CREATE TABLE issued_documents (
  id INTEGER PRIMARY KEY,
  doc_type TEXT NOT NULL CHECK(doc_type IN (
    'receipt','delivery_note','purchase_order','payment_notice','shiharai_chosho'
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
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_issued_documents_type_date ON issued_documents(doc_type, issued_on);
CREATE INDEX idx_issued_documents_order ON issued_documents(order_id);

-- Issuance and the audit row share the same write transaction.
CREATE UNIQUE INDEX uq_issued_documents_current_order
  ON issued_documents(order_id, doc_type) WHERE status = 'issued' AND order_id IS NOT NULL;

CREATE TABLE document_sequences (
  doc_type TEXT NOT NULL,
  calendar_year INTEGER NOT NULL CHECK(calendar_year BETWEEN 2000 AND 2100),
  last_no INTEGER NOT NULL CHECK(last_no > 0),
  PRIMARY KEY (doc_type, calendar_year)
);
