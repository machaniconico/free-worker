ALTER TABLE expenses ADD COLUMN invoice_status TEXT NOT NULL DEFAULT 'qualified'
  CHECK(invoice_status IN ('qualified','non_qualified','tax_exempt_or_out_of_scope'));
ALTER TABLE expenses ADD COLUMN supplier_invoice_no TEXT;
ALTER TABLE expenses ADD COLUMN tax_rate_bps INTEGER NOT NULL DEFAULT 1000
  CHECK(tax_rate_bps IN (0, 800, 1000));
ALTER TABLE expenses ADD COLUMN business_use_ratio_bps INTEGER NOT NULL DEFAULT 10000
  CHECK(business_use_ratio_bps BETWEEN 0 AND 10000);
ALTER TABLE expenses ADD COLUMN deductible_amount_tax_included INTEGER
  CHECK(deductible_amount_tax_included IS NULL OR deductible_amount_tax_included >= 0);
CREATE INDEX idx_expenses_invoice_status ON expenses(invoice_status);

CREATE TABLE apportionment_rules (
  id INTEGER PRIMARY KEY,
  category TEXT UNIQUE NOT NULL,
  business_use_ratio_bps INTEGER NOT NULL CHECK(business_use_ratio_bps BETWEEN 0 AND 10000),
  basis_note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

ALTER TABLE payment_records ADD COLUMN fee_amount INTEGER NOT NULL DEFAULT 0 CHECK(fee_amount >= 0);
ALTER TABLE payment_records ADD COLUMN withholding_applied INTEGER NOT NULL DEFAULT 0 CHECK(withholding_applied >= 0);
ALTER TABLE payment_records ADD COLUMN fee_expense_id INTEGER REFERENCES expenses(id) ON DELETE SET NULL;
CREATE INDEX idx_payment_records_order ON payment_records(order_id);
CREATE INDEX idx_payment_records_fee_expense ON payment_records(fee_expense_id);

ALTER TABLE business_profiles ADD COLUMN taxation_method TEXT NOT NULL DEFAULT 'exempt'
  CHECK(taxation_method IN ('general','simplified','two_tenths','three_tenths','exempt'));
ALTER TABLE business_profiles ADD COLUMN invoice_registered_on TEXT;
ALTER TABLE business_profiles ADD COLUMN was_taxable_in_base_period INTEGER NOT NULL DEFAULT 0 CHECK(was_taxable_in_base_period IN (0,1));
ALTER TABLE business_profiles ADD COLUMN base_period_taxable_sales INTEGER NOT NULL DEFAULT 0 CHECK(base_period_taxable_sales >= 0);
ALTER TABLE business_profiles ADD COLUMN simplified_business_class INTEGER
  CHECK(simplified_business_class IS NULL OR simplified_business_class BETWEEN 1 AND 6);
ALTER TABLE business_profiles ADD COLUMN business_tax_rate_bps INTEGER NOT NULL DEFAULT 500
  CHECK(business_tax_rate_bps BETWEEN 0 AND 1000);
ALTER TABLE business_profiles ADD COLUMN blue_deduction_tier INTEGER NOT NULL DEFAULT 650000
  CHECK(blue_deduction_tier IN (0, 100000, 550000, 650000));
ALTER TABLE business_profiles ADD COLUMN side_job_enabled INTEGER NOT NULL DEFAULT 0 CHECK(side_job_enabled IN (0,1));
ALTER TABLE business_profiles ADD COLUMN payroll_enabled INTEGER NOT NULL DEFAULT 0 CHECK(payroll_enabled IN (0,1));
