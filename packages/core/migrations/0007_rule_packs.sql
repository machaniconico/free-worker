CREATE TABLE tax_rule_packs (
  id INTEGER PRIMARY KEY,
  pack_id TEXT UNIQUE NOT NULL,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  version TEXT NOT NULL,
  schema_version INTEGER NOT NULL DEFAULT 1 CHECK(schema_version = 1),
  effective_from TEXT NOT NULL,
  effective_until TEXT,
  checked_on TEXT NOT NULL,
  source_origin TEXT NOT NULL DEFAULT 'bundled' CHECK(source_origin IN ('bundled','imported')),
  sha256 TEXT NOT NULL,
  rules_json TEXT NOT NULL,
  is_active INTEGER NOT NULL DEFAULT 1 CHECK(is_active IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_tax_rule_packs_fy ON tax_rule_packs(fiscal_year, is_active);
CREATE UNIQUE INDEX idx_tax_rule_packs_active_fy
  ON tax_rule_packs(fiscal_year) WHERE is_active = 1;

CREATE TABLE tax_rule_overrides (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  rule_path TEXT NOT NULL,
  override_value_json TEXT NOT NULL,
  reason TEXT NOT NULL,
  source_url TEXT,
  effective_from TEXT,
  effective_until TEXT,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE(fiscal_year, rule_path)
);
CREATE INDEX idx_tax_rule_overrides_fy ON tax_rule_overrides(fiscal_year, enabled);

CREATE TABLE fiscal_year_snapshots (
  id INTEGER PRIMARY KEY,
  fiscal_year INTEGER NOT NULL CHECK(fiscal_year BETWEEN 2000 AND 2100),
  snapshot_kind TEXT NOT NULL CHECK(snapshot_kind IN ('draft','filed','amended')),
  rule_pack_id TEXT NOT NULL REFERENCES tax_rule_packs(pack_id),
  resolved_rules_json TEXT NOT NULL,
  resolved_rules_sha256 TEXT NOT NULL,
  summary_json TEXT NOT NULL,
  summary_sha256 TEXT NOT NULL,
  locked INTEGER NOT NULL DEFAULT 0 CHECK(locked IN (0,1)),
  filed_on TEXT,
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_fiscal_year_snapshots_fy
  ON fiscal_year_snapshots(fiscal_year, snapshot_kind, created_at);
