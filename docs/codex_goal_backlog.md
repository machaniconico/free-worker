# Codex `/goal` 実行バックログ — free-worker Phase 3–4 (Wave 4〜Wave 8)

本ドキュメントは `docs/phase34_master_design.md` を **Codex `/goal` で安全に順次自動実装・自動検証するためのストーリー計画書** です。

---

## Codex `/goal` 起動用プロンプト（そのまま貼り付け可）

```text
/goal
Read AGENTS.md, docs/phase34_master_design.md, and docs/codex_goal_backlog.md first.
Execute Wave 4 through Wave 8 strictly in story order (S4-01 -> S8-02).
Rules:
1. Follow every invariant in AGENTS.md and Section 0 of docs/phase34_master_design.md (zero runtime network, integer yen + bps only, parameterized SQL, audit_logs on all writes, no raw My Number, no destructive edits to migrations 0001..0006).
2. For each story, modify ONLY its listed touchedFiles (unless a compiler/test fix strictly requires touching a directly coupled file, which you must note).
3. Register every new SQL migration in BOTH packages/core/migrations/ AND crates/core/src/db.rs::MIGRATIONS.
4. Run `git add -N` on all new files and run the story's exact `verify` command until 100% green with zero warnings before moving to the next story.
5. At every Wave Gate, run the full verification suite (`cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check`) and confirm zero scratch files remain.
Do not stop until S8-02 and the Wave 8 Final Release Gate are completely green.
```

---

## Wave 4 — 法改正ルールパック基盤・年間税務カレンダー・電帳法証憑・Backup v2

### `S4-01`: 整数演算拡張・出典 `S16`〜`S25`・年度別ルールパック基盤 & 5セクションサイドバー
- **Dependencies**: なし
- **touchedFiles**:
  - `packages/core/migrations/0007_rule_packs.sql` *(NEW)*
  - `crates/core/rules/jp-sole-2025-v1.json` *(NEW)*
  - `crates/core/rules/jp-sole-2026-v1.json` *(NEW)*
  - `crates/core/src/util/money.rs`
  - `crates/core/src/db.rs`
  - `crates/core/src/seed.rs`
  - `crates/core/src/rules/mod.rs` *(NEW)*
  - `crates/core/src/rules/schema.rs` *(NEW)*
  - `crates/core/src/rules/canonical.rs` *(NEW)*
  - `crates/core/src/rules/loader.rs` *(NEW)*
  - `crates/core/src/rules/resolver.rs` *(NEW)*
  - `crates/core/src/lib.rs`
  - `crates/core/src/router.rs`
  - `src-tauri/src/lib.rs`
  - `packages/web/src/api.ts`
  - `packages/web/src/App.tsx`
  - `packages/web/src/styles.css`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/RulePacksPage.tsx` *(NEW)*
  - `docs/compliance_sources.md`
  - `crates/core/tests/rule_packs_test.rs` *(NEW)*
- **acceptance**:
  - `money.rs` に `BPS_DENOM`, `apply_bps`（符号対称・範囲検証 `0..=10_000`）, `floor_to_unit` を実装し単体テスト通過。
  - `seed_sources` が `S1`〜`S25` を冪等投入（既存テスト互換維持）。
  - `0007_rule_packs.sql` 適用後、同梱 `jp-sole-2025-v1.json` / `jp-sole-2026-v1.json` が canonical SHA-256 検証付きで冪等シードされる。
  - `GET /api/rule-packs`, `GET /api/rule-packs/active?year=YYYY`, `POST /api/rule-packs/import`, `POST /api/rule-packs/:id/activate`, `DELETE /api/rule-packs/:id`（active/bundled は `409`）, `GET/PUT/DELETE /api/rule-packs/overrides`, `GET/POST /api/fiscal-snapshots`（`locked=1` 時は履歴解決が最優先）が動作し `audit_logs` 記録。
  - Tauri コマンド `import_rule_pack_file` と `App.tsx` 5セクションサイドバー・`RulePacksPage` がビルド通過。
- **verify**: `cargo test --workspace -- rule_packs && npm run typecheck && npm run test && npm run desktop:check`

### `S4-02`: 年間税務カレンダー自動展開・法改正期限アラート & Tauri 起動時 OS 通知
- **Dependencies**: `S4-01`
- **touchedFiles**:
  - `packages/core/migrations/0008_tax_calendar_deductions_reserves.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/rules/calendar.rs` *(NEW)*
  - `crates/core/src/rules/mod.rs`
  - `crates/core/src/services/agenda.rs`
  - `crates/core/src/settings.rs`
  - `crates/core/src/router.rs`
  - `src-tauri/src/lib.rs`
  - `packages/web/src/pages/ChecklistPage.tsx`
  - `packages/web/src/pages/SettingsPage.tsx`
  - `crates/core/tests/tax_calendar_test.rs` *(NEW)*
- **acceptance**:
  - `POST /api/tax-calendar/generate` がルールパックの `calendar.templates` + `holidays` を用いて土日祝翌営業日繰下げ付きで `obligations` へ冪等展開する（再実行で重複ゼロ）。
  - `today_agenda()` が `rule_pack_stale`（300日超 `due_soon` / 365日超 `overdue`）、`rule_pack_missing_year`、`law_transition`（2割特例終了と3割特例開始・80%→70%→50%→30%→0% の切替・少額減価償却資産の特例期限・簡易課税選択届出の原則期限と移行特例の案内）を検出し、既存アラート順を壊さない。
  - `src-tauri/src/lib.rs` 起動時に 1 日 1 回オフライン通知を実行（`startup_notify_enabled` 設定で ON/OFF 可能）。
  - `ChecklistPage` に「年間税務カレンダー」タブ・生成ボタン、`SettingsPage` に起動通知トグルを追加。
- **verify**: `cargo test --workspace -- tax_calendar && npm run typecheck && npm run test && npm run desktop:check`

### `S4-03`: 電帳法 証憑ストレージ・3要件検索・SHA-256 検証・OS ビューア起動
- **Dependencies**: `S4-01`
- **touchedFiles**:
  - `packages/core/migrations/0009_ebookkeeping_attachments.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/attachments.rs` *(NEW)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `src-tauri/src/lib.rs`
  - `packages/web/src/api.ts`
  - `packages/web/src/App.tsx`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/AttachmentsPage.tsx` *(NEW)*
  - `crates/core/tests/attachments_test.rs` *(NEW)*
- **acceptance**:
  - `ingest_attachment_file` が許可拡張子（`pdf|png|jpg|jpeg|webp|csv|txt`）・50 MiB 上限を検証し、`data_dir/attachments/YYYY/MM/<sha256>.<ext>` へアトミック保存。
  - `resolve_confined_attachment_path` が `../`・絶対パス・symlink escape・実行形式（`.exe`/`.sh`/`.bat` 等）をすべて拒否する単体テスト通過。
  - `GET /api/attachments` が取引年月日範囲・金額範囲・取引先名（電帳法 3 要件）で検索でき、`GET /api/attachments/export` で索引簿 CSV 出力。
  - `PUT /api/attachments/:id` は `sha256` 不変で変更監査記録、`DELETE /api/attachments/:id` は `deletionReason` 必須の論理削除 + `audit_logs`。
  - `GET /api/attachments/:id/verify` がディスク改ざん・欠損を検知。`AttachmentsPage` で取込・検索・検証・OS ビューア起動・論理削除が可能。
- **verify**: `cargo test --workspace -- attachments && npm run typecheck && npm run test && npm run desktop:check`

### `S4-04`: 暗号化バックアップ v2 (`FWBKP002` — DB + 電帳法証憑一括暗号化同梱)
- **Dependencies**: `S4-03`
- **touchedFiles**:
  - `Cargo.toml`
  - `crates/core/Cargo.toml`
  - `crates/core/src/services/backup.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/BackupPage.tsx`
  - `crates/core/tests/backup_v2_test.rs` *(NEW)*
- **acceptance**:
  - `tar` + `flate2 (rust_backend)` を追加し、`create_backup_v2` が `FWBKP002`（chunked AES-256-GCM STREAM + `tar.gz` + `manifest.json` + DB `VACUUM INTO` + `attachments/` 論理削除分含む）を生成。
  - `restore_backup_v2` および `run_restore_test` が `FWBKP001` と `FWBKP002` の**両方**を自動判別して復元・整合性検証（DB + 全添付 SHA-256 + `PRAGMA foreign_key_check`）。
  - テストで ① `FWBKP001` 後方互換、② `FWBKP002` DB+添付往復、③ ヘッダ改ざん・チャンク途中切り詰め検知、④ tar パストラバーサル拒否、⑤ pre_restore 自動退避を検証。
  - `BackupPage` に v2 添付件数表示・証憑整合性リンクを追加。
- **verify**: `cargo test --workspace -- backup && npm run typecheck && npm run test && npm run desktop:check`

> **Wave 4 Gate**: `cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check` が全 green であること。

---

## Wave 5 — 家事按分・インボイス区分・手数料差引消込・控除＆納税積立・消費税方式比較

### `S5-01`: 経費インボイス区分・家事按分ルール & 入金手数料差引消込
- **Dependencies**: Wave 4 Gate
- **touchedFiles**:
  - `packages/core/migrations/0010_expense_tax_and_payment_fees.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/expenses.rs`
  - `crates/core/src/services/apportionment.rs` *(NEW)*
  - `crates/core/src/services/payments.rs`
  - `crates/core/src/services/profile.rs`
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/ExpensesPage.tsx`
  - `packages/web/src/pages/SalesPage.tsx`
  - `packages/web/src/pages/ProfilePage.tsx`
  - `crates/core/tests/apportionment_and_fees_test.rs` *(NEW)*
- **acceptance**:
  - 経費に `invoice_status` / `supplier_invoice_no`（監査ログ時 SHA-256 マスク）/ `tax_rate_bps` / `business_use_ratio_bps` / `deductible_amount_tax_included` を保存し、既存 CSV 往復と後方互換維持。
  - `apportionment_rules` CRUD + `GET /api/expenses/apportionment-summary?year=YYYY` が整数演算で按分前後・事業主貸を集計。
  - `payment_records` の `fee_amount` / `withholding_applied` による自動消込（`amount + fee_amount + withholding_applied >= order_total` → `paid`）と、同一 TX での `支払手数料` 経費自動生成・削除時連動ロールバック・経費直接削除の `409 Conflict` ガードが動作。
  - `ProfilePage` で課税方式・インボイス登録日・簡易課税業種・青色控除区分・事業税率を編集可能。
- **verify**: `cargo test --workspace -- apportionment && npm run typecheck && npm run test && npm run desktop:check`

### `S5-02`: 所得控除・控除証明書トラッカー & 納税積立シミュレータ
- **Dependencies**: `S4-02`, `S5-01`
- **touchedFiles**:
  - `crates/core/src/services/tax_reserve.rs` *(NEW)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/TaxReportPage.tsx`
  - `crates/core/tests/tax_reserve_test.rs` *(NEW)*
- **acceptance**:
  - `deduction_records` / `tax_reserve_transfers` / `tax_reserve_snapshots` の CRUD + 控除証明書受領チェック。
  - `GET /api/tax-reserve/estimate?year=YYYY` がルールパック駆動・整数演算のみで以下を算出：
    - 事業所得（青色控除は黒字上限・赤字拡大なし）
    - 所得税（7段階累進・課税所得千円未満切捨）＋復興特別所得税2.1% − 源泉徴収済額。正の申告納税額は100円未満切り捨て後に予定納税と精算し、積立試算には実際の納付済み額を使う
    - **個人事業税（青色控除前の所得 − 290万 × 業種税率）**
    - 住民税概算 & 国民健康保険料概算（`estimate | manual_annual | exempt_or_other`）
    - 予定納税判定（基準額 15 万円以上 → 7/31, 11/30 各 1/3）
    - `exactFields` / `estimatedFields` / 免責文言を明示返却。
  - `TaxReportPage` に「所得控除・納税積立」タブを追加。
- **verify**: `cargo test --workspace -- tax_reserve && npm run typecheck && npm run test && npm run desktop:check`

### `S5-03`: 消費税方式比較シミュレータ（本則 / 簡易課税 / 年分別の2割・3割特例）
- **Dependencies**: `S4-01`, `S5-01`
- **touchedFiles**:
  - `crates/core/src/services/invoice_tax_sim.rs` *(NEW)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/TaxReportPage.tsx`
  - `crates/core/tests/invoice_tax_sim_test.rs` *(NEW)*
- **acceptance**:
  - `GET /api/tax-sim/invoice?year=YYYY&businessClass=1..6` が、本則（適格100%・非適格の `spent_at` 日付別 80%/70%/50%/30%/0% 経過措置適用）・簡易（1〜6種みなし仕入率・5,000万上限判定）・年分別の特例（2割は2026年分まで、3割は2027・2028年分）の比較を国税＋地方消費税（22/78、100円未満切捨）で厳密整数比較。
  - テストで 2026-09-30（80%）と 2026-10-01（70%）の境界日と後続の50%・30%・0%への切替、相手先別上限、還付（負値・1円単位）、2割特例の終了と2027・2028年の3割特例を検証。
  - `TaxReportPage` に「インボイス比較」タブを追加。
- **verify**: `cargo test --workspace -- invoice_tax_sim && npm run typecheck && npm run test && npm run desktop:check`

> **Wave 5 Gate**: `cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check`。`apportionment.rs`, `tax_reserve.rs`, `invoice_tax_sim.rs` に金額計算用の `f64`/`f32` が存在しないことを確認。

---

## Wave 6 — 帳票印刷（領収書/納品書）・固定資産＆償却資産・資金繰り表

### `S6-01`: 領収書・納品書 印刷ビュー（印紙税・適格要件チェック）& ネイティブ印刷/保存コマンド
- **Dependencies**: `S4-01`, `S5-01`
- **touchedFiles**:
  - `packages/core/migrations/0011_fixed_assets_and_documents.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/print_views.rs` *(NEW)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `src-tauri/src/lib.rs`
  - `packages/web/src/api.ts`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/ReceiptPrintPage.tsx` *(NEW)*
  - `packages/web/src/pages/DeliveryNotePrintPage.tsx` *(NEW)*
  - `packages/web/src/pages/InvoicePrintPage.tsx`
  - `packages/web/src/pages/SalesPage.tsx`
  - `crates/core/tests/print_views_test.rs` *(NEW)*
- **acceptance**:
  - Tauri コマンド `export_text_file`（`utf8` / `utf8-bom`）と `export_pdf_print` を追加。
  - 領収書ビューが ① 電子 PDF 交付＝印紙税非課税注記、② 紙交付かつ非クレカ決済時は税抜 5 万円以上 200 円〜の印紙税アラート、③ 適格請求書 6 要件の欠落チェック、④ `issued_documents` 発番履歴記録を提供。
  - `SalesPage` に「領収書」「納品書」ボタンを追加し、印刷ページは `api.printCurrentView()` を使用。
- **verify**: `cargo test --workspace -- print_views && npm run typecheck && npm run test && npm run desktop:check`

### `S6-02`: 固定資産台帳・減価償却スケジュール & 償却資産申告リスト
- **Dependencies**: `S6-01`
- **touchedFiles**:
  - `crates/core/src/services/fixed_assets.rs` *(NEW)*
  - `crates/core/src/services/tax_reserve.rs` *(減価償却費合計を事業所得へ自動反映)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/App.tsx`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/FixedAssetsPage.tsx` *(NEW)*
  - `packages/web/src/pages/TaxReportPage.tsx` *(減価償却費の自動集計表示・手入力上書きの案内)*
  - `crates/core/tests/fixed_assets_test.rs` *(NEW)*
- **acceptance**:
  - `immediate_expense`（<10万）、`lump_sum_3y`（月割なし・3年目端数吸収）、`blue_small_asset`（青色・取得日別30万円未満／40万円未満と2029-03-31期限・300万円年間上限チェック・開業初年月割）、`straight_line`（国税庁償却率表・初年度/除却年月割・備忘価額1円残し）を整数計算。
  - 家事按分適用時も帳簿価額は 100% 償却額で減額。
  - `GET /api/fixed-assets/depreciable-tax?year=YYYY` が 1/1 保有資産のうち `blue_small_asset` + 有形 `straight_line` を抽出し（`lump_sum_3y`/`software`/`vehicle` 除外）、年度別の免税点ガイド（2026年度まで150万円、2027年度以後180万円）を返す。
  - `FixedAssetsPage` で台帳 CRUD・年次償却表・償却資産対象一覧を表示。
- **verify**: `cargo test --workspace -- fixed_assets && npm run typecheck && npm run test && npm run desktop:check`

### `S6-03`: 資金繰り表（キャッシュフロー予測・可処分キャッシュ・ランウェイ）& ダッシュボード統合
- **Dependencies**: `S4-02`, `S5-02`, `S6-02`
- **touchedFiles**:
  - `packages/core/migrations/0012_cashflow_and_subcontractors.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/cashflow.rs` *(NEW)*
  - `crates/core/src/services/agenda.rs` *(cash_shortage アラート追加)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/App.tsx`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/CashflowPage.tsx` *(NEW)*
  - `packages/web/src/pages/DashboardPage.tsx`
  - `crates/core/tests/cashflow_test.rs` *(NEW)*
- **acceptance**:
  - `cash_accounts` / `cashflow_schedules` CRUD + `GET /api/cashflow/summary?from=YYYY-MM&months=12` が月次残高推移、可処分キャッシュ（現預金 − 納税積立 − 未払外注）、ランウェイ `x10`（整数）を算出。
  - 60 日以内に残高が `safety_buffer_amount` を下回る場合、`today_agenda()` に `cash_shortage` 警告を出力。
  - `CashflowPage` 新設および `DashboardPage` へ納税積立・資金繰りカード統合。
- **verify**: `cargo test --workspace -- cashflow && npm run typecheck && npm run test && npm run desktop:check`

> **Wave 6 Gate**: `cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check`。

---

## Wave 7 — 外注管理（フリーランス法）・支払調書＆突合・会計ソフト仕訳 CSV

### `S7-01`: 外注先マスタ・発注管理（フリーランス法 60 日 & 翌月 10 日源泉）・発注書印刷
- **Dependencies**: `S6-01`, `S6-03`
- **touchedFiles**:
  - `packages/core/migrations/0015_subcontract_terms.sql` *(NEW。既存0012へ追記せずに書面・源泉特例・支払確定を保存)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/subcontracts.rs` *(NEW)*
  - `crates/core/src/services/print_views.rs`
  - `crates/core/src/services/agenda.rs`
  - `crates/core/src/services/cashflow.rs` *(未払外注買掛を出金予定・可処分キャッシュへ連動)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/App.tsx`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/DashboardPage.tsx`、`packages/web/src/pages/CashflowPage.tsx` *(外注警告・源泉出金の表示)*
  - `packages/web/src/pages/SubcontractorsPage.tsx` *(NEW)*
  - `packages/web/src/pages/PurchaseOrderPrintPage.tsx` *(NEW)*
  - `crates/core/tests/subcontracts_test.rs` *(NEW)*
- **acceptance**:
  - `vendors`（マイナンバー平文非保存・`invoice_reg_no` 監査マスク）と `subcontractor_orders` CRUD。
  - 個人外注の `delivered_on` を1日目と数える。暦日差59日が60日目、60日差から超過警告。 `terms_notified_on` 未記入警告。
  - `general_204` 外注報酬の未納付源泉は翌月 10 日期限として `today_agenda()` へ警告（納期特例と厳密区別）。
  - `GET /api/print/purchase-order/:id` が第 3 条必須項目チェック付きで `PurchaseOrderPrintPage` を描画。
- **verify**: `cargo test --workspace -- subcontracts && npm run typecheck && npm run test && npm run desktop:check`

### `S7-02`: 支払調書・法定調書合計表集計（発注側）& 受注側支払調書突合
- **Dependencies**: `S7-01`
- **touchedFiles**:
  - `packages/core/migrations/0016_received_report_resolution.sql` *(NEW。照合を確認した時点の根拠を保存)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/subcontracts.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/SubcontractorsPage.tsx`
  - `crates/core/tests/shiharai_chosho_test.rs` *(NEW)*
- **acceptance**:
  - 発注側: `GET /api/subcontract-orders/shiharai-chosho?year=YYYY` が対象報酬の支払確定年で個人外注別に集計し、未払額の内書き、5万円超の提出対象判定、CSV出力を行う。実支払年の実績集計も確認できる。
  - 受注側: `received_withholding_reports` CRUD + 自動突合（発生ベース・現金ベース両方と比較し `matched` / `timing_diff_likely` / `discrepancy` 判定）。
  - `SubcontractorsPage` に「支払調書集計」「受領支払調書突合」タブを追加。
- **verify**: `cargo test --workspace -- shiharai_chosho && npm run typecheck && npm run test && npm run desktop:check`

### `S7-03`: 会計ソフト仕訳 CSV 出力（freee 17列 / MF 19列 / 弥生 25列）
- **Dependencies**: `S5-01`, `S6-02`, `S7-01`
- **touchedFiles**:
  - `packages/core/migrations/0013_accounting_mappings.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/accounting_export.rs` *(NEW)*
  - `crates/core/src/util/csv.rs` *(各形式で共通のCSVセル保護を使用)*
  - `crates/core/src/services/invoice_tax_sim.rs` *(経過措置率を共通化)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/App.tsx`
  - `packages/web/src/main.tsx`
  - `packages/web/src/pages/SubcontractorsPage.tsx` *(会計書き出しで参照する関連経費の指定)*
  - `packages/web/src/pages/AccountingExportPage.tsx` *(NEW)*
  - `crates/core/tests/accounting_export_test.rs` *(NEW)*
- **acceptance**:
  - 売上・入金（手数料/源泉複合仕訳）・按分経費（事業主貸分割）・外注支払（外注工賃/預り金）・減価償却の仕訳を生成し、全仕訳で `借方合計 == 貸方合計` かつ全額正の整数であることをテストで検証。
  - `freee` (表題・明細マーカーを含む振替伝票の17列)、`mf_cloud` (19列)、`yayoi` (25列・識別フラグ `2000/2110/2100/2101`)、`standard_journal` の各ゴールデンテスト通過。
  - `AccountingExportPage` で勘定科目マッピング編集・プレビュー・UTF-8 BOM 付 CSV 出力が可能。
- **verify**: `cargo test --workspace -- accounting_export && npm run typecheck && npm run test && npm run desktop:check`

> **Wave 7 Gate**: `cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check`。

---

## Wave 8 — 副業（源泉徴収票）& 専従者/給与（任意モジュール）& 最終リリース検証

### `S8-01`: 副業（年末調整後源泉徴収票）& 専従者/給与・年末調整チェック（任意モジュール）
- **Dependencies**: `S4-02`, `S5-02`
- **touchedFiles**:
  - `packages/core/migrations/0014_sidejob_and_payroll.sql` *(NEW)*
  - `crates/core/src/db.rs`
  - `crates/core/src/services/sidejob_payroll.rs` *(NEW)*
  - `crates/core/src/services/subcontracts.rs` *(個人番号の入力検査を共用)*
  - `crates/core/rules/jp-sole-2025-v1.json` *(給与所得控除後の金額表)*
  - `crates/core/src/services/expenses.rs` *(給与と関連経費の年分の整合性)*
  - `crates/core/src/services/tax_reserve.rs` *(副業給与合算・専従者給与控除・重複防止を統合)*
  - `crates/core/src/services/agenda.rs` *(納期特例 7/10・1/20、年末調整 11-12月、給与支払報告書 1/31 を連動)*
  - `crates/core/src/services/mod.rs`
  - `crates/core/src/router.rs`
  - `packages/web/src/pages/SettingsPage.tsx`
  - `packages/web/src/pages/TaxReportPage.tsx`
  - `packages/web/src/pages/SidejobPayrollPanel.tsx` *(NEW)*
  - `packages/web/src/pages/DashboardPage.tsx` *(給与の期限通知)*
  - `crates/core/tests/sidejob_payroll_test.rs` *(NEW)*
- **acceptance**:
  - 既定 OFF（`business_profiles.side_job_enabled = 0`, `payroll_enabled = 0`）。OFF の間は UI 非表示かつ税額試算に影響しない。
  - 副業 ON 時: `salary_withholding_slips` CRUD、給与合算試算、20 万円ルール（住民税申告要の警告）、普通徴収チェックリストが機能。
  - 専従者/給与 ON 時: `payroll_workers` / `payroll_payments` CRUD、専従者届出確認、配偶者/扶養控除との重複禁止エラー、年末調整チェック & 納期特例（7/10, 1/20）アラートが機能。
- **verify**: `cargo test --workspace -- sidejob_payroll && npm run typecheck && npm run test && npm run desktop:check`

### `S8-02`: Phase 3–4 総合 E2E テスト・ドキュメント同期 & リリース最終点検
- **Dependencies**: `S4-04`, `S6-03`, `S7-02`, `S7-03`, `S8-01`
- **touchedFiles**:
  - `crates/core/tests/phase34_e2e_test.rs` *(NEW)*
  - `packages/web/src/pages/HomePage.tsx`
  - `docs/data_model.md`
  - `docs/spec.md`
  - `docs/threat_model.md`
  - `README.md`
- **acceptance**:
  - `phase34_e2e_test.rs` が完全オフラインで「DB起動 → ルールパック確認 → 年間カレンダー展開 → 見積→注文→手数料差引消込→領収書判定 → 電帳法証憑取込/検索/検証 → 家事按分経費 → 固定資産償却 → 外注60日チェック/支払調書 → 納税積立/消費税方式比較/資金繰り/会計CSV(freee/MF/弥生) → 副業＆専従者 → FWBKP002 暗号化バックアップ＆復元テスト → 監査ログ検証」の全フローを通過。
  - `HomePage` に有効ルールパック年度・マイグレーション数を表示、`docs/*`・`README.md` を最新状態へ更新。
  - `src-tauri/tauri.conf.json` と `capabilities/default.json` に外部通信権限が無いことを確認。
- **verify**: `cargo test --workspace && npm run typecheck && npm run test && npm run build && npm run desktop:check`

> **Wave 8 Final Release Gate**: S8-02 の verify が全項目合格し、作業ツリーに検証用の一時ファイルが残っていないことを確認する。
