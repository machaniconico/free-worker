# data_model.md — free-worker

データ設計の要約ドキュメント。厳密なDDLは `packages/core/migrations/*.sql`(適用順)が正、`docs/reference/data_model.sql` は出典パック策定時点(2026-06-09)の初期スキーマ参照用スナップショット。本ファイルはmigrationの追加に追随して更新する。

## 方針
- SQLite。金額はすべて整数(円・税込)で保持し、丸め/税計算は `packages/core/src/util/money.ts` に集約する(独自の丸めをUI/サーバで行わない)。
- 日付は ISO 8601 (`YYYY-MM-DD`)文字列。
- 主要な作成・更新・削除・状態遷移(例: 見積の変換、定期請求の生成)は `audit_logs` に記録する。
- 法令チェックリスト等の出典参照は `sources` テーブル(S1〜S15、`docs/compliance_sources.md`)。

## migration一覧

| migration | 内容 |
|---|---|
| `0001_init.sql` | 出典パック策定時点の初期スキーマ(`docs/reference/data_model.sql` と同内容) |
| `0002_app_extensions.sql` | アプリ運用に必要な追加テーブル(下記) |
| `0003_withholding_tax.sql` | `orders.withholding_tax` カラム追加(源泉徴収税額) |
| `0004_quotes.sql` | `quotes` / `quote_items`(見積書) |
| `0005_recurring_billings.sql` | `recurring_billings`(定期請求) |
| `0006_payment_records.sql` | `payment_records`(入金記録・部分入金対応) |

## 0001_init.sql — 初期スキーマ(概要)

| テーブル | 用途 |
|---|---|
| `business_profiles` | 屋号・公開方針・税務署・開業日・青色申告・インボイス登録番号 |
| `sources` | 法令等の出典(S1〜S15) |
| `obligations` | 法令・税務チェックリスト項目(期限・出典・証跡) |
| `attachments` | 添付ファイルのメタ情報(ローカルパス・ハッシュ・機密度) |
| `products` | 商品(SKU・価格税込・ライセンス・動作環境) |
| `subscription_plans` | 商品に紐づくサブスクプラン(課金周期・解約条件) |
| `customers` | 顧客(表示名・メールはハッシュ/暗号化して保持) |
| `consents` | 顧客同意の記録・撤回 |
| `orders` | 注文(税込小計・税額・支払/配送/返金状況) |
| `order_items` | 注文明細 |
| `invoices` | 請求書(適格請求書フラグ・税率区分) |
| `expenses` | 経費(税込金額・税額・証憑添付) |
| `content_projects` | コンテンツ制作プロジェクト(権利確認状態) |
| `tasks` | プロジェクトに紐づくタスク |
| `risks` | リスク登録簿 |
| `audit_logs` | 監査ログ(before/after JSON) |

列定義の詳細は `docs/reference/data_model.sql` を参照。

## 0002_app_extensions.sql — アプリ拡張テーブル

| テーブル | 用途 |
|---|---|
| `app_settings` | キー/バリュー設定(AI補助アダプタ設定含む。既定はAI=OFF) |
| `document_versions` | 契約・規約の版管理(特商法表記/利用規約/プライバシーポリシー/契約テンプレ等。`doc_type`・`state`・`next_review_date`) |
| `backup_history` | バックアップ実行履歴(sha256・暗号化有無) |
| `restore_test_logs` | 復元テストの結果ログ(整合性チェック・復元行数) |

## 0003_withholding_tax.sql

`orders` に `withholding_tax INTEGER`(nullable)を追加。報酬型取引の源泉徴収税額(10.21%/20.42%)を注文単位で保持し、確定申告レポート(EPIC-15)の月次集計に使う。

## quotes / quote_items(EPIC-13 見積書)

`0004_quotes.sql` で新設。受注前の見積を管理し、承認後に `orders` へ変換する。

**quotes**

| カラム | 型/制約 | 説明 |
|---|---|---|
| `id` | INTEGER PK | |
| `quote_no` | TEXT UNIQUE NOT NULL | 見積番号 |
| `customer_id` | INTEGER REFERENCES customers(id) | 顧客(任意) |
| `issued_at` | TEXT NOT NULL | 発行日 |
| `valid_until` | TEXT | 有効期限 |
| `status` | TEXT NOT NULL DEFAULT 'draft' | `draft`/`sent`/`accepted`/`declined`/`expired`/`converted` |
| `subtotal_tax_included` | INTEGER NOT NULL DEFAULT 0 | 税込小計(品目から算出) |
| `tax_amount` | INTEGER | 税額(任意) |
| `note` | TEXT | 備考 |
| `converted_order_id` | INTEGER REFERENCES orders(id) | 変換後の注文(変換前はNULL) |
| `created_at` | TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP | |

インデックス: `idx_quotes_status`(`status`)。

**quote_items**

| カラム | 型/制約 | 説明 |
|---|---|---|
| `id` | INTEGER PK | |
| `quote_id` | INTEGER NOT NULL REFERENCES quotes(id) ON DELETE CASCADE | |
| `product_id` | INTEGER REFERENCES products(id) | 商品参照(NULL可=フリーテキスト行。ただし`convertQuoteToOrder`はNULL品目が1件でもあると変換を拒否する) |
| `description` | TEXT | フリーテキスト行の説明 |
| `quantity` | INTEGER NOT NULL DEFAULT 1 | |
| `unit_price_tax_included` | INTEGER NOT NULL | 税込単価 |

`converted_order_id` は見積→注文変換(`convertQuoteToOrder`)時に設定され、同時に `quotes.status` が `converted` になる。

## recurring_billings(EPIC-14 定期請求)

`0005_recurring_billings.sql` で新設。月額/年額の継続契約を管理し、期日到来分の注文を自動生成する。

| カラム | 型/制約 | 説明 |
|---|---|---|
| `id` | INTEGER PK | |
| `customer_id` | INTEGER REFERENCES customers(id) | 顧客(任意) |
| `product_id` | INTEGER NOT NULL REFERENCES products(id) | 契約対象の商品 |
| `plan_name` | TEXT NOT NULL | プラン名 |
| `amount_tax_included` | INTEGER NOT NULL | 税込金額(1回あたり) |
| `tax_amount` | INTEGER | 税額(任意) |
| `billing_period` | TEXT NOT NULL | `monthly`/`yearly` |
| `start_date` | TEXT NOT NULL | 契約開始日 |
| `next_billing_date` | TEXT NOT NULL | 次回請求日(バッチが前進させる) |
| `status` | TEXT NOT NULL DEFAULT 'active' | `active`/`paused`/`ended` |
| `last_generated_order_id` | INTEGER REFERENCES orders(id) | 直近生成した注文 |
| `note` | TEXT | 備考 |
| `created_at` | TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP | |

インデックス: `idx_recurring_billings_next`(`next_billing_date`)、`idx_recurring_billings_status`(`status`)。

`generateDueBillings(asOf)` が `status='active'` かつ `next_billing_date <= asOf` の契約について、`next_billing_date` が `asOf` を超えるまでcatch-up生成する(1契約あたり最大36回/実行)。生成される注文の `order_no` は `RB-{billingId}-{billingDate}` で冪等(同一キーの既存注文があれば再利用し重複生成しない)。

## payment_records(EPIC-19 入金記録・消込)

`0006_payment_records.sql` で新設。注文に対する入金を複数回記録し、部分入金を合計値で表現する。

| カラム | 型/制約 | 説明 |
|---|---|---|
| `id` | INTEGER PK | |
| `order_id` | INTEGER NOT NULL REFERENCES orders(id) | 対象注文 |
| `paid_on` | TEXT NOT NULL | 入金日 |
| `amount` | INTEGER NOT NULL CHECK(amount > 0) | 入金額(正の整数) |
| `method` | TEXT | 入金方法(任意) |
| `note` | TEXT | 備考 |
| `created_at` | TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP | |

入金記録の作成・削除のたびに `orders.payment_status` を再計算する(`payment_records` の合計が `orders.subtotal_tax_included` 以上になれば `paid` へ、`paid` だったものが削除等でそれ未満に戻れば `pending` へ戻す(`paid` 以外の状態はそのまま維持))。キャンセル・返金済み(`payment_status='cancelled'` または `refund_status='refunded'`)の注文には入金を記録できない。
