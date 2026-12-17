CREATE TABLE accounting_account_mappings (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year = 0 OR fiscal_year BETWEEN 2000 AND 2100),
  source_category TEXT NOT NULL,
  account_name TEXT NOT NULL,
  sub_account TEXT,
  default_tax_category TEXT NOT NULL DEFAULT 'auto',
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(fiscal_year, source_category)
);

INSERT INTO accounting_account_mappings (fiscal_year,source_category,account_name) VALUES
  (0,'receivable','売掛金'), (0,'revenue','売上高'), (0,'bank','普通預金'),
  (0,'cash','現金'), (0,'credit_card','未払金'), (0,'payment_fee','支払手数料'),
  (0,'owner_draw','事業主貸'), (0,'owner_fund','事業主借'), (0,'withheld_income','事業主貸'),
  (0,'subcontract','外注工賃'), (0,'withholding_deposit','預り金'),
  (0,'depreciation','減価償却費'), (0,'fixed_asset','固定資産'),
  (0,'expense:default','雑費');
