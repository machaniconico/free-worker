CREATE TABLE cash_accounts (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  account_type TEXT NOT NULL CHECK(account_type IN ('bank','cash','credit_card','e_money','other')),
  opening_balance INTEGER NOT NULL DEFAULT 0,
  balance_as_of TEXT NOT NULL,
  safety_buffer_amount INTEGER NOT NULL DEFAULT 0 CHECK(safety_buffer_amount >= 0),
  is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE cashflow_schedules (
  id INTEGER PRIMARY KEY,
  cash_account_id INTEGER REFERENCES cash_accounts(id) ON DELETE SET NULL,
  direction TEXT NOT NULL CHECK(direction IN ('inflow','outflow')),
  category TEXT NOT NULL,
  title TEXT NOT NULL,
  expected_date TEXT NOT NULL,
  amount INTEGER NOT NULL CHECK(amount > 0),
  recurrence TEXT NOT NULL DEFAULT 'once' CHECK(recurrence IN ('once','monthly','quarterly','yearly')),
  status TEXT NOT NULL DEFAULT 'planned' CHECK(status IN ('planned','settled','cancelled')),
  linked_order_id INTEGER REFERENCES orders(id) ON DELETE SET NULL,
  linked_expense_id INTEGER REFERENCES expenses(id) ON DELETE SET NULL,
  linked_obligation_id INTEGER REFERENCES obligations(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_cashflow_schedules_date_status ON cashflow_schedules(expected_date, status);

CREATE TABLE vendors (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  is_individual INTEGER NOT NULL DEFAULT 1 CHECK(is_individual IN (0,1)),
  invoice_reg_no TEXT,
  withholding_required INTEGER NOT NULL DEFAULT 0 CHECK(withholding_required IN (0,1)),
  withholding_category TEXT NOT NULL DEFAULT 'general_204'
    CHECK(withholding_category IN ('general_204','professional_tokurei')),
  payment_terms_days INTEGER NOT NULL DEFAULT 30 CHECK(payment_terms_days BETWEEN 1 AND 60),
  my_number_collected INTEGER NOT NULL DEFAULT 0 CHECK(my_number_collected IN (0,1)),
  my_number_collected_on TEXT,
  email_encrypted TEXT,
  bank_note TEXT,
  is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_vendors_active_name ON vendors(is_active, name);

CREATE TABLE subcontractor_orders (
  id INTEGER PRIMARY KEY,
  order_no TEXT UNIQUE NOT NULL,
  vendor_id INTEGER NOT NULL REFERENCES vendors(id),
  title TEXT NOT NULL,
  ordered_on TEXT NOT NULL,
  terms_notified_on TEXT,
  delivered_on TEXT,
  accepted_on TEXT,
  due_date TEXT NOT NULL,
  gross_amount INTEGER NOT NULL CHECK(gross_amount > 0),
  tax_amount INTEGER CHECK(tax_amount IS NULL OR tax_amount >= 0),
  withholding_tax INTEGER NOT NULL DEFAULT 0 CHECK(withholding_tax >= 0),
  net_payable INTEGER NOT NULL CHECK(net_payable >= 0),
  status TEXT NOT NULL DEFAULT 'ordered'
    CHECK(status IN ('draft','ordered','delivered','accepted','paid','cancelled')),
  paid_on TEXT,
  withholding_remitted_on TEXT,
  payment_record_note TEXT,
  expense_id INTEGER REFERENCES expenses(id) ON DELETE SET NULL,
  terms_attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  shiharai_chosho_issued INTEGER NOT NULL DEFAULT 0 CHECK(shiharai_chosho_issued IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CHECK(net_payable = gross_amount - withholding_tax)
);
CREATE INDEX idx_subcontractor_orders_vendor ON subcontractor_orders(vendor_id);
CREATE INDEX idx_subcontractor_orders_due_status ON subcontractor_orders(due_date, status);
CREATE INDEX idx_subcontractor_orders_paid_on ON subcontractor_orders(paid_on);

ALTER TABLE issued_documents ADD COLUMN subcontractor_order_id INTEGER
  REFERENCES subcontractor_orders(id) ON DELETE SET NULL;
CREATE INDEX idx_issued_documents_subcontractor ON issued_documents(subcontractor_order_id);

-- 受注側としての取引先発行「支払調書」突合テーブル
CREATE TABLE received_withholding_reports (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  customer_id INTEGER REFERENCES customers(id) ON DELETE SET NULL,
  payer_name TEXT NOT NULL,
  reported_gross_amount INTEGER NOT NULL CHECK(reported_gross_amount >= 0),
  reported_withholding_tax INTEGER NOT NULL CHECK(reported_withholding_tax >= 0),
  received_on TEXT,
  reconciliation_status TEXT NOT NULL DEFAULT 'pending'
    CHECK(reconciliation_status IN ('pending','matched','timing_diff_likely','discrepancy','resolved')),
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_received_withholding_fy ON received_withholding_reports(fiscal_year);
