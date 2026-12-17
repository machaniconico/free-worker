# free-worker Phase 3–4 マスター設計書（法改正対応ルールパック・完全フリーランス実務・Tauri v2）

作成日: 2026-11-28 / 対象基盤: `crates/core` (Rust) + `src-tauri` (Tauri v2) + `packages/web` (React SPA)
着手時点の前提: Phase 1–2（Tauri v2 + Rust コア移植）完了済み（`0001`〜`0006` マイグレーション、全 265 TS テスト + Rust ワークスペーステスト green）。

---

## 0. 不変条件（全ストーリーで厳守）

1. **実行時ネットワークゼロ**: すべての新機能・ルールパック・電帳法証憑・印刷・通知は 100% ローカル／オフラインで動作する。`src-tauri/tauri.conf.json` の CSP および `src-tauri/capabilities/default.json` に外部 HTTP 通信や任意シェル実行権限を追加しない。
2. **金額・割合は完全整数演算**: 金額はすべて `i64`（円、`i128` 中間演算）、税率・按分率・みなし仕入率・経過措置率はすべて **ベーシスポイント (`bps`, `10_000 = 100.00%`)** の整数で保持し、`crates/core/src/util/money.rs` に集約する（金額計算での `f64`/`f32` 使用禁止）。
3. **非破壊マイグレーション（Dual-Runtime 互換）**: `0001`〜`0006` を一切変更せず、`packages/core/migrations/0007_*.sql`〜`0016_*.sql` を追記し、必ず `crates/core/src/db.rs::MIGRATIONS` にも登録する（Node `vitest` の動的マイグレータと Rust 埋め込みマイグレータの双方で `PRAGMA foreign_keys = ON` 下で成功すること）。
4. **パラメータ化 SQL と監査ログ**: SQL は `?1, ?2, ...` のみ使用。全 create / update / delete / import / snapshot 遷移は `audit_logs` へ記録する。
5. **機密情報の保護**: 税番号・インボイス登録番号（`invoice_registration_number`, `supplier_invoice_no`, `vendors.invoice_reg_no`）は監査ログ出力時に SHA-256 へ置換。**マイナンバー平文は DB に一切保存しない**（受領フラグ・受領日のみ保持）。
6. **法務・税務免責**: 本アプリは計算・管理・期限気づきの補助ツールであり、最終申告・法務判断は税務署・税理士・社労士・弁護士・公式窓口での確認を前提とする。概算項目と厳密算式項目を API レスポンスと UI 上で明示分離する。

---

## 1. 共通整数演算プリミティブ (`crates/core/src/util/money.rs`)

```rust
pub const BPS_DENOM: i128 = 10_000;

/// 0 <= bps <= 10_000 を検証し、符号対称に `amount * bps / 10_000` を丸める。
pub fn apply_bps(amount: i64, bps: i64, mode: RoundMode) -> CoreResult<i64> {
    if !(0..=10_000).contains(&bps) {
        return Err(CoreError::validation("bps must be between 0 and 10000"));
    }
    let sign = if amount < 0 { -1i64 } else { 1i64 };
    let mag = div_round((amount as i128).abs() * (bps as i128), BPS_DENOM, mode);
    Ok(sign * mag)
}

/// 課税標準/課税所得(unit=1_000)や納付税額(unit=100)の端数切り捨て。
pub fn floor_to_unit(amount: i64, unit: i64) -> i64 {
    if amount <= 0 { 0 } else { (amount / unit) * unit }
}
```

---

## 2. 追加法令・公的出典 (`S16`〜`S25`)

`crates/core/src/seed.rs` および `docs/compliance_sources.md` に追加（既存の `S1`〜`S15` は維持）。

| ID | 機関・出典 | URL | アプリ管理対象 |
|---|---|---|---|
| **S16** | 国税庁 電子帳簿保存法（電子取引データ保存） | `https://www.nta.go.jp/law/joho-zeikaishaku/sonota/jirei/index.htm` | 電子取引3要件検索（日付・金額・取引先）・SHA-256・論理削除・7年保存 |
| **S17** | 国税庁 インボイス経過措置(80%/70%/50%/30%)・2割／3割特例・簡易課税への移行 | `https://www.nta.go.jp/taxes/shiraberu/zeimokubetsu/shohi/keigenzeiritsu/invoice-review/index.htm` | 消費税方式比較・経過措置期限アラート・簡易課税選択届出の原則期限と移行特例 |
| **S18** | 国税庁 減価償却(No.2100)・一括(No.5403)・少額特例(No.5408) / 総務省 償却資産税 | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2100.htm` | 固定資産台帳・少額資産特例の取得日別基準・年300万円上限・定額法・償却資産申告の年度別免税点 |
| **S19** | 国税庁 印紙税 第17号文書（受取書 No.7105・No.7141・電子非課税） | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/inshi/7105.htm` | 領収書印紙アラート（電子PDF非課税・紙5万円以上200円〜・クレカ非課税） |
| **S20** | 国税庁 法定調書・支払調書(No.7431)・源泉徴収(No.2792)・納期特例(No.2505) | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/hotei/7431.htm` | 外注源泉徴収・翌月10日納付 vs 納期特例(7/10,1/20)・支払調書5万円超判定 |
| **S21** | 総務省 個人事業税 / 国税庁 予定納税(No.2040) | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2040.htm` | 個人事業税（290万控除・青色控除前所得）＆予定納税（7/31, 11/30） |
| **S22** | 国税庁 所得税の税率(No.2260)・基礎控除(No.1199)・所得控除(No.1100)・小規模企業共済等掛金(No.1135) | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2260.htm` | 累進税率・復興特別所得税2.1%・所得控除・控除証明書トラッカー |
| **S23** | 国税庁 副業の確定申告(No.1900)・給与所得控除(No.1410) / 総務省 個人住民税 | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1900.htm` | 副業給与合算・20万円ルール（住民税申告要の注意）・住民税普通徴収確認 |
| **S24** | 国税庁 青色事業専従者給与(No.2075)・年末調整(No.2662) | `https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2075.htm` | 任意給与モジュール：専従者届出・控除重複禁止・年末調整チェック |
| **S25** | 厚生労働省 国民健康保険の保険料・保険税 | `https://www.mhlw.go.jp/stf/newpage_21517.html` | 国民健康保険料の概算・賦課限度額・社会保険料控除 |

---

## 3. 追加 SQLite マイグレーション (`0007`〜`0014`)

すべて `packages/core/migrations/` に配置し、`crates/core/src/db.rs::MIGRATIONS` に昇順登録する。

### `0007_rule_packs.sql` — 年度別ルールパック・上書き・確定スナップショット
```sql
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
```

### `0008_tax_calendar_deductions_reserves.sql` — 年間税務カレンダー統合・所得控除・納税積立
```sql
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
```

### `0009_ebookkeeping_attachments.sql` — 電帳法 3要件検索・論理削除
```sql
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
```

### `0010_expense_tax_and_payment_fees.sql` — インボイス区分・家事按分・手数料差引消込・事業者税務設定
```sql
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
```

### `0011_fixed_assets_and_documents.sql` — 固定資産台帳・帳票発行台帳（印紙税判定含む）
```sql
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
  status TEXT NOT NULL DEFAULT 'issued' CHECK(status IN ('draft','issued','voided')),
  note TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX idx_issued_documents_type_date ON issued_documents(doc_type, issued_on);
CREATE INDEX idx_issued_documents_order ON issued_documents(order_id);
```

### `0012_cashflow_and_subcontractors.sql` — 資金繰り・外注管理・フリーランス法・支払調書突合
```sql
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
```

### `0013_accounting_mappings.sql` — 会計ソフト仕訳 CSV 勘定科目マッピング
```sql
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
```

### `0014_sidejob_and_payroll.sql` — 副業源泉徴収票 & 専従者/給与（任意モジュール）
```sql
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
```

---

## 4. 法改正対応「年度別ルールパック」エンジン (`crates/core/src/rules/`)

### モジュール構成
- `crates/core/rules/jp-sole-2025-v1.json` / `jp-sole-2026-v1.json`（`include_str!` で完全オフライン同梱）
- `crates/core/src/rules/schema.rs`: `RulePackV1` 強型定義（すべて整数円・`bps`）
- `crates/core/src/rules/canonical.rs`: `BTreeMap` による決定論的 JSON 正規化と `sha256` 検証（トップレベル `sha256` フィールドを除いた canonical JSON のハッシュ）
- `crates/core/src/rules/loader.rs`: 起動時冪等シード + ローカル JSON インポート検証 + `audit_logs`
- `crates/core/src/rules/resolver.rs`: 優先順位解決（① `fiscal_year_snapshots.locked = 1` → 過去申告年の値を完全凍結、② `tax_rule_packs.is_active = 1` + `tax_rule_overrides` パッチ適用 → 再デシリアライズ検証）
- 修正申告は前回のロック済みルールを引き継ぎ、その時点の年分集計を新しいスナップショットに記録する。同日の修正は登録順で解決し、過去のスナップショットを保持する。
- `crates/core/src/rules/calendar.rs`: 祝日・土日翌営業日繰下げ + `obligations` への冪等展開

### `RulePackV1` に格納する可変パラメータ
- **消費税**: `standardRateBps (1000)`, `reducedRateBps (800)`, `invoiceTransitionalSchedule` (`2023-10-01..=2026-09-30: 8000`, `2026-10-01..=2028-09-30: 7000`, `2028-10-01..=2030-09-30: 5000`, `2030-10-01..=2031-09-30: 3000`, `2031-10-01..: 0`), `twoTenthsSpecial` (`effectiveFrom`, `effectiveUntil`, `soleProprietorFinalFiscalYear: 2026`, `taxBurdenBps: 2000`), `threeTenthsSpecial`（対象年分 2027–2028、`taxBurdenBps: 3000`）、`transitionalSupplierAnnualCaps`（税込、2024-10-01〜2026-09-30に開始する課税期間は10億円、2026-10-01以後に開始する課税期間は1億円）、`simplifiedDeemedPurchaseBps` (`1..=6`: `9000/8000/7000/6000/5000/4000`), `simplifiedSalesLimit (50_000_000)`
- **所得税・住民税・事業税・国保**: `incomeTaxBrackets` (7段階累進・速算控除), `reconstructionSurtaxBps (2025・2026年分は210。2027年分以降は復興特別所得税の改正と防衛特別所得税を反映した当該年度のパックが必要)`, `basicDeductionNationalSchedule`（2025・2026年分で異なる通常申告用の控除表） / `basicDeductionResident (430_000)`, `blueReturnDeductions`（2025・2026年分は650_000/550_000/100_000。2027年分以降は当該年度のパックで適用条件と控除額を確認）, `salaryDeductionBrackets`（2025年分の最低保障65万円、2026年分は74万円。金額表の区分と端数処理も年分別）, `residentTaxRateBps (1000)` + `perCapitaYen (5_000)`, `businessTaxOwnerDeduction (2_900_000)`, `kokuhoDefaultParams`（自治体の料率は概算の入力値。2026年度に子ども・子育て支援金分を追加し、賦課限度額を年度別に保持）, `sideJobFilingThresholdYen (200_000)`
- 参照資料は [国税庁の基礎控除表](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1199.htm) と [源泉所得税の改正のあらまし](https://www.nta.go.jp/publication/pamph/gensen/2026kaisei.pdf)。2026年11月30日以前の死亡・出国に伴う準確定申告は対象外。
- **源泉・固定資産・印紙・フリーランス法**: `remunerationBrackets (1021/2042 bps)`, `shiharaiChoshoThresholdYen (50_000)`, `smallAssetSpecial`（取得価額は2026-03-31まで30万円未満、2026-04-01から2029-03-31まで40万円未満。年300万円上限）, `straightLineRateBpsByLife` (国税庁定額法償却率表 2〜50年), `depreciableAssetTaxExemptionYen`（2026年度まで150万円、2027年度以後180万円）, `stampDutyReceiptTiers`, `freelanceActMaxPaymentDays (60)`
- **年間カレンダー & 法改正期限アラート**: `calendar.holidays`, `calendar.templates`, `transitions`（`invoice_2wari_expiry`, `invoice_80_to_50_stepdown`, `blue_small_asset_300k_expiry`）

---

## 5. 暗号化バックアップ v2 (`FWBKP002`) 仕様

`FWBKP001`（DB 単体・既存互換）の読み込み・復元・テストを 100% 維持しつつ、電帳法証憑フォルダ（`attachments/`、**論理削除済みファイルも含む**）を DB と一括で暗号化保存する。

- **追加クレート**: `tar = "0.4"`, `flate2 = { version = "1", default-features = false, features = ["rust_backend"] }`（純 Rust・外部依存なし）
- **ワイヤ形式**: `MAGIC("FWBKP002", 8B) || HEADER_LEN(u32 BE) || HEADER_JSON || STREAM_CHUNKS`
  - 鍵導出: `scrypt(logN=14, r=8, p=1, dkLen=32)`
  - チャンク `i` (`1 MiB` 単位): `nonce = baseNonce[0..8] || i.to_be_bytes()`, `AAD = HEADER_BYTES || i.to_be_bytes() || is_final_byte(0x00|0x01)`（O(1) メモリ・順序改ざん/途中切り詰め検知）
- **内部 `tar.gz` 構成**: `manifest.json` + `database.sqlite`（`VACUUM INTO` による WAL 整合スナップショット） + `attachments/YYYY/MM/<sha256>.<ext>`
- **安全な復元**: ① 展開時に絶対パス・`..`・シンボリックリンクを全拒否、② `manifest.json` の DB・全添付の SHA-256 + `PRAGMA integrity_check` + `PRAGMA foreign_key_check` を検証、③ 既存 DB がある場合は自動で `kind='pre_restore'` を作成してからアトミック入替。

---

## 6. 日本の個人事業・フリーランス ドメイン計算仕様（要点）

### 6.1 家事按分
- `deductible_amount = apply_bps(amount_tax_included, business_use_ratio_bps, Floor)`
- `private_amount = amount_tax_included - deductible_amount`（事業主貸）
- `deductible_tax = apply_bps(raw_tax, business_use_ratio_bps, Floor)`（常に切り捨て）
- カテゴリ既定ルールの変更は既存 `expenses` を勝手に書き換えず、明示操作時のみ監査ログ付き更新。

### 6.2 消費税方式比較シミュレータ (S17)
- キャンセル・全額返金注文を除外。年度途中インボイス登録時は `date >= invoice_registered_on` のみ対象とし注記を返す。
- 売上国税（割戻し）: `base_10 = floor_to_unit(div_round(S10 * 100, 110, Floor), 1_000)` → `nat_out = div_round(base_10 * 78, 1_000, Floor) + div_round(base_8 * 624, 10_000, Floor)`
- **本則**: 適格仕入れの事業分消費税額を合計してから国税分78%を算出。非適格仕入れは帳簿積上げ方式で、取引ごとの対象税込仕入額に税率別の国税比率（標準7.8/110、軽減6.24/108）と `spent_at` に対応する `invoiceTransitionalSchedule` の控除率を乗じてから円未満を切り捨てる。相手先単位の年間税込仕入上限は2024-10-01以後に開始する課税期間から10億円、2026-10-01以後に開始する課税期間から1億円。課税期間開始日で判定し、上限超過部分は控除対象から外す。相手先を特定できない場合は上限を確定できない旨を返す。 [国税庁 仕入税額の計算](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6391.htm) [国税庁 経過措置の計算](https://www.nta.go.jp/taxes/shiraberu/zeimokubetsu/shohi/keigenzeiritsu/pdf/qa/01-16.pdf)
- 2023-09-30までの課税期間内の仕入れは、インボイス制度開始前の割戻し方式により税率別に集計する。標準10%・軽減8%を比較の前提とし、2027年4月〜2029年3月の飲食料品に係る臨時税率引下げ案と簡易課税特例案は該当年分で試算の対象外と表示する。 [国税庁 飲食料品に係る税率引下げの案内](https://www.nta.go.jp/taxes/shiraberu/zeimokubetsu/shohi/keigenzeiritsu/zeiritsuhikisage.htm)
- **簡易**: `base_period_taxable_sales <= 50_000_000` 判定 + 業種 1〜6 種みなし仕入率（90%〜40%）。
- **2割特例**: 2023〜2026年分の対象個人事業者は仕入控除80%。登録による課税転換、基準期間課税売上高1,000万円以下、その他の適用除外を確認し、不明な条件は要確認と表示する。
- **3割特例**: 2027・2028年分の対象個人事業者は仕入控除70%。登録による課税転換、基準期間課税売上高1,000万円以下、その他の適用除外を確認し、不明な条件は要確認と表示する。
- **簡易課税への移行**: 原則は適用を受ける課税期間の初日前日。2割・3割特例を適用した翌課税期間は、要件を満たせば当該期間の申告期限まで選択届出が可能。翌課税期間が2026-09-30以前に終わる場合は同期間の末日まで。 [国税庁 簡易課税制度](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6505.htm)
- 納付額確定は、国税の100円未満を切り捨て、その税額を基に地方消費税の22/78を計算して100円未満を切り捨てる。還付は絶対値の円未満を切り捨て、正の還付額が1円未満なら1円とする。 [国税庁の端数計算](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6371.htm)

### 6.3 所得控除 & 納税積立シミュレータ (S21, S22, S25)
- **事業所得**: `profit_before_blue = sales - deductible_expenses - depreciation_total - blue_senjusha_salary`。青色特別控除は `profit_before_blue > 0` の範囲で上限適用（赤字拡大不可）。
- **所得税+復興税(厳密算式)**: 課税所得千円未満切捨 → 7 段階累進税率 → 復興税 2.1% 切捨 → 源泉徴収済額を差し引き、正の申告納税額の100円未満を切り捨て → 予定納税と精算（還付は1円単位）。積立試算は納付済みの予定納税額、申告書は通知された予定納税額を使う。 [国税庁 確定申告の手引き](https://www.nta.go.jp/taxes/shiraberu/shinkoku/tebiki/2025/pdf/060.pdf)
- **個人事業税(厳密算式)**: **青色特別控除前の `profit_before_blue`** から事業主控除 290 万円（開業初年は月割切上げ）を差し引き、業種税率（3/4/5%）適用。
- **住民税・国民健康保険(明確に概算表示)**: 国保は `estimate | manual_annual | exempt_or_other` の 3 モード対応。
- **予定納税判定**: 予定納税基準額 `>= 150_000` なら 7/31・11/30 に各 1/3（100 円未満切捨）。積立の所得税等の枠には、年分の納付残額と予定納税の未納見込み額の大きい方を用いる。

### 6.4 手数料差引消込
- `settled_total = SUM(amount + fee_amount + withholding_applied)` で `orders.payment_status` を自動消込（`fee_amount == 0 && withholding_applied == 0` の既存動作と 100% 互換）。
- `fee_amount > 0` 時は同一トランザクションで `支払手数料` 経費を自動生成し `fee_expense_id` で紐付け。入金削除時は既定で連動経費も同時削除、経費側の直接削除は `409 Conflict` で誤削除防止。

### 6.5 固定資産・減価償却・償却資産税 (S18)
- `< 10万`: `immediate_expense`（消耗品費ガイド）
- `10万〜20万未満`: `lump_sum_3y`（**月割なし・備忘価額なし**、3年目に 1〜2 円端数吸収）
- 青色・対象期間内の取得価額10万円以上（上限未満、2026-03-31まで30万円、2026-04-01〜2029-03-31は40万円）: `blue_small_asset`（年間合計 **300万円上限**チェック・開業初年は月割）。**償却資産税の申告対象**として警告・集計。
- 通常の償却: `straight_line`（国税庁定額法償却率表 `bps`、初年度・除却年は事業供用期間の暦月数を使い、1か月未満の端数を期間全体で一度だけ切り上げる。**備忘価額 1 円残し**）。 [所得税法施行令第132条](https://laws.e-gov.go.jp/law/340CO0000000096#Mp-At_132)
- 家事按分: `deductible_dep = apply_bps(raw_dep, business_use_ratio_bps, Floor)`（帳簿価額は常に 100% `raw_dep` で減額）。
- 償却資産申告（1/1 保有・原則1/31 期限）: `lump_sum_3y` / `software` / `vehicle` を除外し、`blue_small_asset` + 有形 `straight_line` を合算、2026年度まで150万円、2027年度以後は180万円の免税点ガイドを出力。年度パックがない場合も、改正後の年度は180万円で試算する。 [長崎市 償却資産に対する課税](https://www.city.nagasaki.lg.jp/page/2542.html)

### 6.6 領収書・納品書・発注書 & 印紙税 (S19, S7)
- **領収書**: 電子 PDF 交付なら印紙税 0 円（非課税注記出力）。紙交付かつクレジット決済でない場合、消費税区分記載時は税抜金額で 5 万円以上 200 円〜の印紙税アラート。適格請求書 6 要件の欠落チェック付き。
- **発注書**: 外注発注から生成し、フリーランス法第 3 条の必須明示項目と 60 日支払期日を検証。

### 6.7 資金繰り表 & ランウェイ
- 口座期首残高 + 入金予定（未収注文・定期請求・手動予定） − 出金予定（未払外注・固定費・法定納税/国保カレンダー）を月次展開。
- **可処分キャッシュ** = `現預金 − 納税積立必要額 − 未払外注買掛`。
- **ランウェイ月数**: 整数 10 倍表現 `x10`（例: `65` = `"6.5ヶ月"`）で浮動小数ゼロ。

### 6.8 会計ソフト仕訳 CSV 仕様
- UTF-8 BOM 付・CRLF・全額正の整数（返金/取消は貸借逆転で表現し `-` によるフォーミュラ誤検知を防止）・`借方合計 == 貸方合計` を自動テスト保証。
  1. **freee (17列、ヘッダーあり、YYYY/MM/DD)**: 公式の「他社会計ソフトインポート」の振替伝票用CSV。表題・明細マーカーを1列目に置き、日付、伝票番号、決算整理仕訳、借方と貸方の勘定科目・補助科目・取引先・税区分・金額・税額、摘要を出力する。 [freee 公式の仕訳データ取込仕様](https://support.freee.co.jp/hc/ja/articles/204847430)
  2. **マネーフォワード クラウド確定申告 (19列, header有, `YYYY/MM/DD`)**: `取引No, 取引日, 借方勘定科目, 借方補助科目, 借方部門, 借方取引先, 借方税区分, 借方インボイス, 借方金額(円), 借方税額, 貸方勘定科目, 貸方補助科目, 貸方部門, 貸方取引先, 貸方税区分, 貸方インボイス, 貸方金額(円), 貸方税額, 摘要`
  3. **弥生会計 / やよいの青色申告 (25列, header無標準, `YYYY/MM/DD`)**: 識別フラグ（`2000`単一 / `2110`複合先頭 / `2100`中間 / `2101`末尾）〜調整列までの 25 列準拠。

### 6.9 外注管理・フリーランス法・支払調書・突合 (S7, S20)
- 既存データを保つ追加移行 `0015_subcontract_terms.sql` で、納品予定日・場所・検査期日・支払方法、各支払の特例承認、支払確定日・調書対象額と発注時の源泉区分を保存する。調書の対象額は税込を原則とし、区分記載した消費税を除く場合はその額を入力する。
- **フリーランス法 60 日チェック**: 給付受領日を1日目とし、暦日差59日が60日目、60日差は61日目として警告する。検査完了日は起算日としない。個人外注の期限と取引条件明示日（`terms_notified_on`）を点検する。 [公正取引委員会 Q&A 問44](https://www.jftc.go.jp/flpa_1.pdf)
- **源泉納付期限の罠防止**: 法令上源泉徴収が必要な原稿料・デザイン料等（`general_204`）は原則翌月10日。一定の士業等（`professional_tokurei`）と給与は、承認を受けた場合に7/10・翌年1/20を使う。 [国税庁 No.2505](https://www.nta.go.jp/taxes/shiraberu/taxanswer/gensen/2505.htm)
- **支払調書・法定調書合計表**: 対象区分の個人外注報酬を支払確定年で集計し、未払額を内書き用に集計する。年間の対象報酬が `> 50,000` 円かを判定し、実際の支払年による支払実績も確認できるようにする。 [国税庁 源泉徴収のあらまし（令和8年版）](https://www.nta.go.jp/publication/pamph/gensen/aramashi2026/pdf/13.pdf)
- **受注側 支払調書突合**: 発生ベース（`ordered_at`）と現金ベース（`paid_on`）の双方で照合し、年跨ぎタイミング差（`timing_diff_likely`）と真の不一致（`discrepancy`）を判別。 `0016_received_report_resolution.sql` は手動確認時の計算根拠と日時を保存し、後で台帳が変わった場合に再確認を表示する。

### 6.10 副業（源泉徴収票）& 専従者/給与（任意モジュール、既定 OFF）(S23, S24)
- **副業**: 源泉徴収票を年ごとに合算し、給与所得控除を合計額に一度適用する。社会保険料を控除記録にも登録した場合は両方に含まれる額を指定でき、指定しない場合は少ない方の合計を重複とみなす。年末調整済みの主たる給与など所定の要件を満たす場合は、年末調整外の給与収入と事業所得の合計で 20 万円の目安を表示する。令和7・8年分の判定には期限内申告が要件の青色申告特別控除 55 万円・65 万円を含めず、適用可能な 10 万円までを使う。住民税申告と、給与・公的年金等以外の所得に対する「自分で納付」の選択を案内する。[国税庁 No.1410](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1410.htm)・[国税庁 No.1900](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/1900.htm)・[所得税基本通達121-6](https://www.nta.go.jp/law/tsutatsu/kihon/shotoku/kaisei/111226/01.pdf)・[国税庁 No.2072](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2072.htm)
- **専従者・給与**: 青色申告、期限内の届出、適用条件の自己確認を満たす記録済み給与を合算する。同じ従業員に紐付く配偶者控除・扶養控除との併用および給与の二重計上を防ぐ。源泉納付は原則翌月 10 日で、承認済みの納期特例は 7/10・1/20。年末調整（11〜12月）と給与支払報告書（1/31）のチェックを表示する。[国税庁 No.2075](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shotoku/2075.htm)・[国税庁 No.2505](https://www.nta.go.jp/taxes/shiraberu/taxanswer/gensen/2505.htm)

### 6.11 当日アジェンダ (`today_agenda`) 拡張
- `rule_pack_stale`（確認日から 300 日超 `due_soon` / 365 日超 `overdue`）
- `rule_pack_missing_year`（対象年のルールパック未登録・11月以降は翌年予告）
- `law_transition`（2割特例終了と3割特例開始・80%→70%→50%→30%→0% の切替・少額減価償却資産の特例期限・簡易課税選択届出の原則期限と移行特例の案内）
- 簡易課税選択届出の通常の期限は課税期間初日の前日。個人事業の暦年では12月31日で、休日による繰下げは適用されない。[国税庁 No.6629 注2](https://www.nta.go.jp/taxes/shiraberu/taxanswer/shohi/6629.htm)
- `freelance_act_60day` / `withholding_remittance` / `cash_shortage`

---

## 7. Tauri v2 ネイティブコマンド & UI 構成

### 追加 IPC コマンド (`src-tauri/src/lib.rs`)
- `import_attachment_file`: 許可拡張子（`pdf|png|jpg|jpeg|webp|csv|txt`）・50 MiB 上限検証 → `data_dir/attachments/YYYY/MM/<sha256>.<ext>` へアトミックコピー
- `open_attachment_file`: `data_dir/attachments` 配下へ厳密パス閉じ込め（`..`・絶対パス・symlink escape・実行形式全拒否）→ OS 標準ビューア起動（Windows `ShellExecuteW` の `open` 動詞 / macOS `open --` / Linux `xdg-open`）
- Windows の取込にはローカルドライブ上の通常ファイルを使用する。共有・リンク・クラウド管理パスの証憑は、ローカルの通常ファイルとして保存したコピーを取り込む。
- `import_rule_pack_file`: `.json`（<= 2 MiB）読込 → canonical SHA-256 & スキーマ検証 → DB 保存
- `export_text_file`: `utf8` / `utf8-bom` 対応ネイティブ保存ダイアログ
- `export_pdf_print`: `window.print()` 呼出（WebView2 / WKWebView 原生印刷・PDF 保存）
- **起動時オフライン通知**: 1 日 1 回ガード付きで `today_agenda` をチェックし、期限超過/間近があれば OS 通知（`startup_notify_enabled` で ON/OFF）

### React SPA 5 セクション・サイドバー構成 (`packages/web/src/App.tsx`)
1. **経営・ダッシュボード**: ホーム / ダッシュボード / 資金繰り（NEW）
2. **取引・売上**: 商品管理 / 見積書 / 売上・請求（手数料・領収書/納品書リンク追加） / 定期請求 / 顧客・同意 / コンテンツ
3. **経費・証憑・資産**: 経費管理（按分・インボイス区分追加） / 証憑ストレージ（NEW・電帳法3要件） / 固定資産（NEW） / 外注・支払調書（NEW）
4. **税務・法令・申告**: チェックリスト（年間税務カレンダータブ追加） / 確定申告（控除・納税積立・インボイス比較・副業給与タブ追加） / 会計CSV出力（NEW） / 文書・規約 / ルールパック（NEW）
5. **システム・設定**: 事業プロフィール / バックアップ（v2 証憑同梱対応） / 監査ログ / 設定（起動通知・副業/給与モジュール切替）
