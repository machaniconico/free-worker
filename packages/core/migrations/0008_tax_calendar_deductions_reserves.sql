CREATE TABLE deduction_records (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  deduction_type TEXT NOT NULL CHECK(deduction_type IN (
    'pension','health_ins','shokibo_kyosai','safety_kyosai','ideco',
    'life_ins_general','life_ins_care','life_ins_pension','quake_ins',
    'medical','furusato','spouse','dependent','disability',
    'widow_single_parent','basic_override','blue_override','other'
  )),
  label TEXT NOT NULL,
  paid_amount INTEGER NOT NULL CHECK(paid_amount >= 0),
  deductible_amount INTEGER CHECK(deductible_amount IS NULL OR deductible_amount >= 0),
  paid_on TEXT,
  certificate_received_flag INTEGER NOT NULL DEFAULT 0 CHECK(certificate_received_flag IN (0,1)),
  attachment_id INTEGER REFERENCES attachments(id) ON DELETE SET NULL,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_deduction_records_fy_type ON deduction_records(fiscal_year, deduction_type);

ALTER TABLE obligations ADD COLUMN rule_key TEXT;
ALTER TABLE obligations ADD COLUMN fiscal_year INTEGER
  CHECK(fiscal_year IS NULL OR fiscal_year BETWEEN 2000 AND 2100);
ALTER TABLE obligations ADD COLUMN auto_generated INTEGER NOT NULL DEFAULT 0 CHECK(auto_generated IN (0,1));
CREATE UNIQUE INDEX idx_obligations_rule_fy
  ON obligations(rule_key, fiscal_year)
  WHERE rule_key IS NOT NULL AND fiscal_year IS NOT NULL;

CREATE TABLE tax_reserve_snapshots (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  as_of_date TEXT NOT NULL,
  rule_pack_id TEXT REFERENCES tax_rule_packs(pack_id),
  projected_revenue INTEGER NOT NULL,
  projected_expenses INTEGER NOT NULL,
  projected_deductions INTEGER NOT NULL,
  est_income_tax INTEGER NOT NULL CHECK(est_income_tax >= 0),
  est_resident_tax INTEGER NOT NULL CHECK(est_resident_tax >= 0),
  est_business_tax INTEGER NOT NULL CHECK(est_business_tax >= 0),
  est_consumption_tax INTEGER NOT NULL CHECK(est_consumption_tax >= 0),
  est_kokuho INTEGER NOT NULL DEFAULT 0 CHECK(est_kokuho >= 0),
  withholding_credit INTEGER NOT NULL DEFAULT 0 CHECK(withholding_credit >= 0),
  total_tax_reserve_needed INTEGER NOT NULL CHECK(total_tax_reserve_needed >= 0),
  monthly_reserve_target INTEGER NOT NULL CHECK(monthly_reserve_target >= 0),
  breakdown_json TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_tax_reserve_snapshots_fy_date ON tax_reserve_snapshots(fiscal_year, as_of_date);

CREATE TABLE tax_reserve_transfers (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  transfer_date TEXT NOT NULL,
  amount INTEGER NOT NULL CHECK(amount > 0),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_tax_reserve_transfers_fy ON tax_reserve_transfers(fiscal_year, transfer_date);
