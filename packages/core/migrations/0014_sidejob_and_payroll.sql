CREATE TABLE salary_withholding_slips (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  employer_name TEXT NOT NULL,
  year_end_adjusted INTEGER NOT NULL DEFAULT 1 CHECK(year_end_adjusted IN (0,1)),
  gross_salary INTEGER NOT NULL CHECK(gross_salary >= 0),
  income_after_salary_deduction INTEGER CHECK(income_after_salary_deduction IS NULL OR income_after_salary_deduction >= 0),
  total_income_deductions INTEGER NOT NULL DEFAULT 0 CHECK(total_income_deductions >= 0),
  withheld_income_tax INTEGER NOT NULL DEFAULT 0 CHECK(withheld_income_tax >= 0),
  social_insurance_paid INTEGER NOT NULL DEFAULT 0 CHECK(social_insurance_paid >= 0),
  resident_tax_self_collection_checked INTEGER NOT NULL DEFAULT 0 CHECK(resident_tax_self_collection_checked IN (0,1)),
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_salary_withholding_slips_fy ON salary_withholding_slips(fiscal_year);

CREATE TABLE payroll_workers (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  worker_type TEXT NOT NULL CHECK(worker_type IN ('blue_family','employee','part_time')),
  withholding_column TEXT NOT NULL DEFAULT 'kou' CHECK(withholding_column IN ('kou','otsu')),
  dependents_count INTEGER NOT NULL DEFAULT 0 CHECK(dependents_count >= 0),
  special_payment_delivery_enabled INTEGER NOT NULL DEFAULT 0 CHECK(special_payment_delivery_enabled IN (0,1)),
  blue_family_notification_filed_on TEXT,
  blue_family_eligibility_confirmed INTEGER NOT NULL DEFAULT 0 CHECK(blue_family_eligibility_confirmed IN (0,1)),
  hired_on TEXT,
  terminated_on TEXT,
  is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE payroll_payments (
  id INTEGER PRIMARY KEY,
  worker_id INTEGER NOT NULL REFERENCES payroll_workers(id),
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  pay_month TEXT NOT NULL,
  paid_on TEXT NOT NULL,
  gross_pay INTEGER NOT NULL CHECK(gross_pay >= 0),
  non_taxable_commute INTEGER NOT NULL DEFAULT 0 CHECK(non_taxable_commute >= 0),
  social_insurance_withheld INTEGER NOT NULL DEFAULT 0 CHECK(social_insurance_withheld >= 0),
  income_tax_withheld INTEGER NOT NULL DEFAULT 0 CHECK(income_tax_withheld >= 0),
  resident_tax_withheld INTEGER NOT NULL DEFAULT 0 CHECK(resident_tax_withheld >= 0),
  net_pay INTEGER NOT NULL CHECK(net_pay >= 0),
  withholding_remittance_period TEXT
    CHECK(withholding_remittance_period IS NULL OR withholding_remittance_period IN ('monthly','special_h1','special_h2')),
  withholding_remitted_on TEXT,
  year_end_adjustment_done INTEGER NOT NULL DEFAULT 0 CHECK(year_end_adjustment_done IN (0,1)),
  expense_id INTEGER REFERENCES expenses(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CHECK(net_pay = gross_pay - social_insurance_withheld - income_tax_withheld - resident_tax_withheld)
);
CREATE INDEX idx_payroll_payments_worker_fy ON payroll_payments(worker_id, fiscal_year, pay_month);
CREATE INDEX idx_payroll_payments_remittance
  ON payroll_payments(fiscal_year, withholding_remittance_period, withholding_remitted_on);

ALTER TABLE deduction_records ADD COLUMN payroll_worker_id INTEGER REFERENCES payroll_workers(id) ON DELETE SET NULL;

CREATE TRIGGER trg_payroll_expense_year_update
BEFORE UPDATE OF spent_at ON expenses
WHEN EXISTS (
  SELECT 1 FROM payroll_payments
   WHERE expense_id = OLD.id AND printf('%04d', fiscal_year) <> substr(NEW.spent_at, 1, 4)
)
BEGIN
  SELECT RAISE(ABORT, 'payroll_expense_year_mismatch');
END;
