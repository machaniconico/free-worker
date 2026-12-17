use free_worker_core::db::bootstrap;
use free_worker_core::router::{dispatch, RouterContext};
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn temp_ctx(dir: &TempDir) -> RouterContext {
    RouterContext {
        data_dir: dir.path().to_path_buf(),
        db_file: dir.path().join("app.db"),
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn sha256_hex(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn expense_rows(conn: &mut rusqlite::Connection, ctx: &RouterContext) -> Vec<serde_json::Value> {
    let r = dispatch(conn, ctx, "GET", "/api/expenses", None);
    assert_eq!(r.status, 200);
    r.body
        .as_array()
        .or_else(|| r.body["items"].as_array())
        .cloned()
        .expect("GET /api/expenses must return an array or {items: [...]}")
}

fn find_by_vendor<'a>(rows: &'a [serde_json::Value], vendor: &str) -> &'a serde_json::Value {
    rows.iter()
        .find(|e| e["vendor"] == json!(vendor))
        .unwrap_or_else(|| panic!("expense with vendor {vendor} not found"))
}

fn count(conn: &rusqlite::Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn minimal_order(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_no: &str,
    subtotal: i64,
) -> i64 {
    let r = dispatch(
        conn,
        ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": order_no,
            "orderedAt": "2026-01-10",
            "channel": "direct",
            "subtotalTaxIncluded": subtotal
        })),
    );
    assert_eq!(r.status, 201);
    r.body["id"].as_i64().unwrap()
}

// --- group 1: apportionment_rules CRUD + applyToExisting -------------------
#[test]
fn apportionment_rules_crud_and_apply_to_existing() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let create = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses/apportionment-rules",
        Some(json!({
            "category": "通信費",
            "businessUseRatioBps": 7000,
            "basisNote": "面積比に基づく事業利用割合"
        })),
    );
    assert_eq!(create.status, 201);
    let rule_id = create.body["id"].as_i64().unwrap();
    assert_eq!(create.body["category"], json!("通信費"));
    assert_eq!(create.body["businessUseRatioBps"], json!(7000));

    let list = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/expenses/apportionment-rules",
        None,
    );
    assert_eq!(list.status, 200);
    assert!(list.body.is_array());
    assert_eq!(list.body.as_array().unwrap().len(), 1);

    let get_one = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/expenses/apportionment-rules/{rule_id}"),
        None,
    );
    assert_eq!(get_one.status, 200);
    assert_eq!(get_one.body["id"], json!(rule_id));

    // 既存に紐づく按分対象経費を事前に作成(applyToExisting の確認対象)
    let exp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-06-12",
            "vendor": "Cloud Server",
            "category": "通信費",
            "amountTaxIncluded": 1001,
            "taxAmount": 91
        })),
    );
    assert_eq!(exp.status, 201);
    let exp_id = exp.body["id"].as_i64().unwrap();

    let updated = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/expenses/apportionment-rules/{rule_id}"),
        Some(json!({
            "category": "通信費",
            "businessUseRatioBps": 5000,
            "basisNote": "見直し後の割合",
            "applyToExisting": true
        })),
    );
    assert_eq!(updated.status, 200);
    assert_eq!(updated.body["businessUseRatioBps"], json!(5000));

    let exp_after = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/expenses/{exp_id}"),
        None,
    );
    assert_eq!(exp_after.status, 200);
    // 1001 * 5000bp = 500.5 -> Floor = 500
    assert_eq!(exp_after.body["deductibleAmountTaxIncluded"], json!(500));

    let deleted = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/expenses/apportionment-rules/{rule_id}"),
        None,
    );
    assert_eq!(deleted.status, 204);
    let gone = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/expenses/apportionment-rules/{rule_id}"),
        None,
    );
    assert_eq!(gone.status, 404);
}

// --- group 2: year summary + floor rounding ---------------------------------
#[test]
fn apportionment_year_summary_floor_rounding_and_overflow() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let rule = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses/apportionment-rules",
        Some(json!({
            "category": "通信費",
            "businessUseRatioBps": 7000,
            "basisNote": "固定7割"
        })),
    );
    assert_eq!(rule.status, 201);

    // 1001 * 7000bp = 700.7 -> Floor = 700
    let exp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-03-01",
            "vendor": "ISP",
            "category": "通信費",
            "amountTaxIncluded": 1001,
            "taxAmount": 91
        })),
    );
    assert_eq!(exp.status, 201);
    assert_eq!(exp.body["deductibleAmountTaxIncluded"], json!(700));

    let summary = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/expenses/apportionment-summary?year=2026",
        None,
    );
    assert_eq!(summary.status, 200);
    assert_eq!(summary.body["grossTotal"], json!(1001));
    assert_eq!(summary.body["deductibleTotal"], json!(700));
    assert_eq!(summary.body["ownerDrawTotal"], json!(301));
    // 税額 91 * 7000bp = 63.7 -> Floor = 63
    assert_eq!(summary.body["deductibleTaxTotal"], json!(63));

    // 年集計の桁あふれ確認: i64::MAX 相当の単発高額「給料」を複数件積み上げても整数演算で破綻しない
    let big = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-05-01",
            "vendor": "Payroll",
            "category": "給料",
            "amountTaxIncluded": 9_223_372_036_854_770_000i64,
            "taxAmount": 0
        })),
    );
    assert_eq!(big.status, 201);

    let big2 = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-05-02",
            "vendor": "Payroll",
            "category": "給料",
            "amountTaxIncluded": 10_000i64,
            "taxAmount": 0
        })),
    );
    assert_eq!(big2.status, 201);

    let summary2 = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/expenses/apportionment-summary?year=2026",
        None,
    );
    // 2件の合算が i64 を超える -> checked 加算で 400 を返し、黙って丸めたり panic しないこと
    assert_eq!(summary2.status, 400);
}

// --- group 3: expense invoice masking + audit -------------------------------
#[test]
fn apportionment_expense_invoice_masking_and_audit_log() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let exp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-06-12",
            "vendor": "Cloud Server",
            "category": "通信費",
            "amountTaxIncluded": 3300,
            "taxAmount": 300,
            "invoiceStatus": "qualified",
            "supplierInvoiceNo": "T1234567890123",
            "taxRateBps": 1000
        })),
    );
    assert_eq!(exp.status, 201);
    assert_eq!(exp.body["invoiceStatus"], json!("qualified"));
    assert_eq!(exp.body["taxRateBps"], json!(1000));

    let audit = dispatch(&mut conn, &ctx, "GET", "/api/audit", None);
    assert_eq!(audit.status, 200);
    let entries = audit.body.as_array().unwrap();
    let hit = entries
        .iter()
        .find(|e| e["entityType"] == json!("expense"))
        .expect("expense audit entry must exist");
    let after_raw = hit["afterJson"]
        .as_str()
        .expect("afterJson must be a JSON string");
    assert!(
        !after_raw.contains("T1234567890123"),
        "afterJson に生の登録番号を残さない"
    );
    if let Some(before_raw) = hit["beforeJson"].as_str() {
        assert!(
            !before_raw.contains("T1234567890123"),
            "beforeJson に生の登録番号を残さない"
        );
    }
    let after: serde_json::Value =
        serde_json::from_str(after_raw).expect("afterJson must parse as JSON");
    assert!(
        after.get("supplierInvoiceNo").is_none(),
        "生の supplierInvoiceNo キーは監査ログに出さない"
    );
    let masked = after["supplierInvoiceNoSha256"]
        .as_str()
        .expect("afterJson must carry supplierInvoiceNoSha256");
    assert!(is_sha256_hex(masked));
    // 前提: 無塩の SHA-256(小文字hex)。塩付きに設計する場合はこの行を基準作成側で差し替える
    assert_eq!(masked, sha256_hex("T1234567890123"));

    let count_row: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'expense'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(count_row >= 1);
}

// --- group 4: payment fee auto-reconcile + direct delete / amount guard ----
#[test]
fn apportionment_payment_fee_auto_reconcile_and_direct_delete_guard() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let order_id = minimal_order(&mut conn, &ctx, "ORD-FEE-1", 10000);

    let pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": "2026-01-15",
            "amount": 9700,
            "method": "card",
            "feeAmount": 300,
            "withholdingApplied": 0
        })),
    );
    assert_eq!(pay.status, 201);

    let order_after = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/sales/{order_id}"),
        None,
    );
    // amount(9700) + feeAmount(300) + withholdingApplied(0) >= order_total(10000) -> paid
    assert_eq!(order_after.body["paymentStatus"], json!("paid"));

    let fee_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM expenses WHERE category = '支払手数料'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fee_count, 1);

    let fee_expense_id: i64 = conn
        .query_row(
            "SELECT id FROM expenses WHERE category = '支払手数料'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // 手数料経費: 金額・計上日(入金月の YYYY-MM か YYYY-MM-DD)・支払との紐付け
    let payment_id = pay.body["id"].as_i64().unwrap();
    let fee_exp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/expenses/{fee_expense_id}"),
        None,
    );
    assert_eq!(fee_exp.status, 200);
    assert_eq!(fee_exp.body["amountTaxIncluded"], json!(300));
    let fee_spent = fee_exp.body["spentAt"]
        .as_str()
        .expect("fee spentAt must be a string");
    assert_eq!(
        fee_spent, "2026-01",
        "fee spentAt must be exactly the payment month: {fee_spent}"
    );
    assert_eq!(
        pay.body["id"],
        json!(payment_id),
        "payment response id must match payment_id"
    );
    assert!(!fee_exp.body["id"].is_null(), "fee expense must have an id");
    assert_eq!(
        pay.body["feeExpenseId"], fee_exp.body["id"],
        "payment feeExpenseId must link to the auto-created fee expense"
    );

    let direct_delete = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/expenses/{fee_expense_id}"),
        None,
    );
    assert_eq!(direct_delete.status, 409);

    let amount_change = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/expenses/{fee_expense_id}"),
        Some(json!({
            "spentAt": "2026-01-15",
            "vendor": "決済代行",
            "category": "支払手数料",
            "amountTaxIncluded": 999
        })),
    );
    assert_eq!(amount_change.status, 409);
}

// --- group 5: synthetic trigger abort -> rollback keeps payment & fee ------
#[test]
fn apportionment_fee_rollback_on_synthetic_trigger_abort() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let order_id = minimal_order(&mut conn, &ctx, "ORD-FEE-ROLLBACK", 10000);

    let pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": "2026-01-15",
            "amount": 9700,
            "method": "card",
            "feeAmount": 300,
            "withholdingApplied": 0
        })),
    );
    assert_eq!(pay.status, 201);
    let payment_id = pay.body["id"].as_i64().unwrap();

    let fee_expense_id: i64 = conn
        .query_row(
            "SELECT id FROM expenses WHERE category = '支払手数料'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // ベンチ用の無害な合成トリガー: 支払手数料カテゴリの削除を失敗させる
    conn.execute_batch(
        "CREATE TRIGGER test_abort_fee_delete
         BEFORE DELETE ON expenses
         WHEN OLD.category = '支払手数料'
         BEGIN SELECT RAISE(ABORT, 'synthetic test failure'); END;",
    )
    .unwrap();

    let settings_before = count(&conn, "SELECT COUNT(*) FROM app_settings");

    let delete_payment = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/payments/{payment_id}"),
        None,
    );
    assert!(delete_payment.status >= 400);
    assert_eq!(
        count(&conn, "SELECT COUNT(*) FROM app_settings"),
        settings_before,
        "中断時は削除前バックアップ行もロールバックされること"
    );

    let payment_still: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM payment_records WHERE id = ?1",
            [payment_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        payment_still, 1,
        "トリガー失敗でTX全体がロールバックされ支払が残ること"
    );

    let fee_still: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM expenses WHERE id = ?1",
            [fee_expense_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        fee_still, 1,
        "トリガー失敗でTX全体がロールバックされ手数料経費が残ること"
    );

    conn.execute_batch("DROP TRIGGER test_abort_fee_delete;")
        .unwrap();

    let delete_ok = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/payments/{payment_id}"),
        None,
    );
    assert_eq!(delete_ok.status, 204);

    let fee_gone: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM expenses WHERE id = ?1",
            [fee_expense_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fee_gone, 0);

    let payment_gone: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM payment_records WHERE id = ?1",
            [payment_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(payment_gone, 0, "支払と手数料経費の両方が消えること");
    assert!(
        count(&conn, "SELECT COUNT(*) FROM app_settings") > settings_before,
        "成功時は削除前のローカルバックアップ行が app_settings に残ること"
    );
}

// --- group 6: legacy net-only payments + settlement totals -----------------
#[test]
fn apportionment_legacy_net_only_payment_and_settlement_totals() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let order_id = minimal_order(&mut conn, &ctx, "ORD-LEGACY-1", 10000);

    // 旧形式: feeAmount/withholdingApplied を一切送らないネット額のみの支払
    let legacy_pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": "2026-01-20",
            "amount": 10000,
            "method": "bank"
        })),
    );
    assert_eq!(legacy_pay.status, 201);
    assert!(legacy_pay.body["feeAmount"].is_null() || legacy_pay.body["feeAmount"] == json!(0));
    assert!(
        legacy_pay.body["withholdingApplied"].is_null()
            || legacy_pay.body["withholdingApplied"] == json!(0)
    );

    let fee_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM expenses WHERE category = '支払手数料'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(fee_count, 0, "feeAmount未指定なら自動経費生成は行われない");

    let order_after = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/sales/{order_id}"),
        None,
    );
    assert_eq!(order_after.body["paymentStatus"], json!("paid"));

    // 2件目: 手数料・源泉込み入金で消込総額を確認
    let order_id2 = minimal_order(&mut conn, &ctx, "ORD-SETTLE-2", 10000);
    let pay_a = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id2,
            "paidOn": "2026-02-01",
            "amount": 8900,
            "method": "card",
            "feeAmount": 100,
            "withholdingApplied": 1000
        })),
    );
    assert_eq!(pay_a.status, 201);

    let settlement = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/payments?orderId={order_id2}"),
        None,
    );
    assert_eq!(settlement.status, 200);
    assert_eq!(settlement.body["summary"]["paidTotal"], json!(8900));
    assert_eq!(settlement.body["summary"]["settledTotal"], json!(10000));
    assert_eq!(settlement.body["summary"]["unpaidAmount"], json!(0));
}

// --- group 7: profile tax method simple field + simplified validation -----
#[test]
fn apportionment_profile_tax_method_simplified_requires_business_class() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let created = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "スタジオ灯台",
            "businessStartDate": "2026-01-10",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2026-01-10",
            "blueDeductionTier": 650000
        })),
    );
    assert_eq!(created.status, 201, "general は業種区分なしで有効");
    assert_eq!(created.body["taxationMethod"], json!("general"));
    assert!(
        created.body.get("taxMethod").is_none(),
        "キー名は taxationMethod のみ"
    );
    assert!(!created.body["blueDeductionTier"].is_null());
    let profile_id = created.body["id"].as_i64().unwrap();
    let profile_path = format!("/api/profile/{profile_id}");

    let simplified_missing_class = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &profile_path,
        Some(json!({
            "tradeName": "スタジオ灯台",
            "businessStartDate": "2026-01-10",
            "taxationMethod": "simplified"
        })),
    );
    assert_eq!(
        simplified_missing_class.status, 400,
        "simplified は業種区分必須"
    );

    let simplified_ok = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &profile_path,
        Some(json!({
            "tradeName": "スタジオ灯台",
            "businessStartDate": "2026-01-10",
            "taxationMethod": "simplified",
            "simplifiedBusinessClass": 3
        })),
    );
    assert_eq!(simplified_ok.status, 200);
    assert_eq!(simplified_ok.body["taxationMethod"], json!("simplified"));
    assert_eq!(simplified_ok.body["simplifiedBusinessClass"], json!(3));
    assert_eq!(
        simplified_ok.body["invoiceRegisteredOn"],
        json!("2026-01-10"),
        "PUT で省略した項目は保持"
    );
    assert_eq!(
        simplified_ok.body["blueDeductionTier"], created.body["blueDeductionTier"],
        "PUT で省略した項目は保持"
    );
}

// --- group 8: CSV legacy column order + year/month date variants ----------
#[test]
fn apportionment_csv_roundtrip_legacy_columns_and_date_variants() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let exp_month = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-07",
            "vendor": "Monthly SaaS",
            "category": "通信費",
            "amountTaxIncluded": 1100,
            "taxAmount": 100,
            "invoiceStatus": "qualified",
            "supplierInvoiceNo": "T1234567890123",
            "taxRateBps": 1000,
            "businessUseRatioBps": 5000
        })),
    );
    assert_eq!(exp_month.status, 201);

    let exp_day = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-07-15",
            "vendor": "One-off Supply",
            "category": "消耗品費",
            "amountTaxIncluded": 2200,
            "taxAmount": 200,
            "taxRateBps": 1000,
            "businessUseRatioBps": 10000
        })),
    );
    assert_eq!(exp_day.status, 201);

    let csv = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/expenses/export?format=csv",
        None,
    );
    assert_eq!(csv.status, 200);
    let text = csv.body.as_str().expect("csv export must be a text body");
    let header = text.lines().next().unwrap();
    // 旧カラム順(spentAt,vendor,category,amountTaxIncluded,taxAmount)が先頭に保持され、
    // 新規列は末尾に追記される後方互換を確認する
    let old_cols = [
        "spentAt",
        "vendor",
        "category",
        "amountTaxIncluded",
        "taxAmount",
    ];
    let mut last_idx = -1i64;
    for col in old_cols {
        let idx = header.find(col).map(|i| i as i64).unwrap_or(-1);
        assert!(
            idx > last_idx,
            "legacy column {col} must retain original relative order"
        );
        last_idx = idx;
    }
    assert!(text.contains("Monthly SaaS"));
    assert!(text.contains("One-off Supply"));

    // 往復: 新規の移行先DBへ取り込み、日付2形式と全項目が保たれる
    let src_rows = expense_rows(&mut conn, &ctx);
    let dest_dir = TempDir::new().unwrap();
    let dest_ctx = temp_ctx(&dest_dir);
    let mut dest_conn = bootstrap(&dest_ctx.db_file, true).unwrap();
    let imported = dispatch(
        &mut dest_conn,
        &dest_ctx,
        "POST",
        "/api/expenses/import",
        Some(json!({ "csv": text })),
    );
    assert!(
        imported.status == 200 || imported.status == 201,
        "import status {}",
        imported.status
    );
    let dest_rows = expense_rows(&mut dest_conn, &dest_ctx);
    assert_eq!(dest_rows.len(), 2);
    let fields = [
        "spentAt",
        "vendor",
        "category",
        "amountTaxIncluded",
        "taxAmount",
        "invoiceStatus",
        "supplierInvoiceNo",
        "taxRateBps",
        "businessUseRatioBps",
        "deductibleAmountTaxIncluded",
    ];
    for vendor in ["Monthly SaaS", "One-off Supply"] {
        let s = find_by_vendor(&src_rows, vendor);
        let d = find_by_vendor(&dest_rows, vendor);
        for f in fields {
            assert_eq!(
                d[f], s[f],
                "field {f} of {vendor} must survive CSV round trip"
            );
        }
    }
    let month = find_by_vendor(&dest_rows, "Monthly SaaS");
    assert_eq!(month["spentAt"], json!("2026-07"));
    assert_eq!(month["invoiceStatus"], json!("qualified"));
    assert_eq!(month["supplierInvoiceNo"], json!("T1234567890123"));
    assert_eq!(month["taxRateBps"], json!(1000));
    assert_eq!(month["businessUseRatioBps"], json!(5000));
    assert_eq!(month["deductibleAmountTaxIncluded"], json!(550));
    let day = find_by_vendor(&dest_rows, "One-off Supply");
    assert_eq!(day["spentAt"], json!("2026-07-15"));
    assert_eq!(day["businessUseRatioBps"], json!(10000));
    assert_eq!(day["deductibleAmountTaxIncluded"], json!(2200));
}

// --- group 9: sales delete cascades linked fee expense + local backup -----
#[test]
fn apportionment_sales_delete_removes_linked_fee_expense_and_keeps_backup() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let order_id = minimal_order(&mut conn, &ctx, "ORD-DEL-1", 10000);
    let pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": "2026-01-15",
            "amount": 9700,
            "method": "card",
            "feeAmount": 300,
            "withholdingApplied": 0
        })),
    );
    assert_eq!(pay.status, 201);
    let payment_id = pay.body["id"].as_i64().unwrap();
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM expenses WHERE category = '支払手数料'"
        ),
        1
    );
    let settings_before = count(&conn, "SELECT COUNT(*) FROM app_settings");

    let del = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/sales/{order_id}"),
        None,
    );
    assert_eq!(del.status, 204);

    let gone = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/sales/{order_id}"),
        None,
    );
    assert_eq!(gone.status, 404);
    assert_eq!(
        count(
            &conn,
            "SELECT COUNT(*) FROM expenses WHERE category = '支払手数料'"
        ),
        0,
        "紐付いた手数料経費も消えること"
    );
    let payment_left: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM payment_records WHERE id = ?1",
            [payment_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(payment_left, 0);
    assert!(
        count(&conn, "SELECT COUNT(*) FROM app_settings") > settings_before,
        "削除前のローカルバックアップ行が app_settings に残ること"
    );
}

// --- group 10: legacy CSV without new metadata columns ---------------------
#[test]
fn apportionment_legacy_csv_missing_metadata_imports_with_defaults() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    let legacy_csv = "spentAt,vendor,category,amountTaxIncluded,taxAmount\n2026-08-01,Legacy Shop,消耗品費,1100,100\n";
    let imported = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses/import",
        Some(json!({ "csv": legacy_csv })),
    );
    assert!(
        imported.status == 200 || imported.status == 201,
        "import status {}",
        imported.status
    );

    let rows = expense_rows(&mut conn, &ctx);
    assert_eq!(rows.len(), 1);
    let row = find_by_vendor(&rows, "Legacy Shop");
    assert_eq!(row["spentAt"], json!("2026-08-01"));
    assert_eq!(row["category"], json!("消耗品費"));
    assert_eq!(row["amountTaxIncluded"], json!(1100));
    assert_eq!(row["taxAmount"], json!(100));
    assert!(row["supplierInvoiceNo"].is_null(), "欠けた列は空のまま");
    // 按分ルールなし・割合列なし -> 全額(10000bp)扱い
    assert_eq!(row["deductibleAmountTaxIncluded"], json!(1100));
}

#[test]
fn apportionment_fee_csv_roundtrip_and_bulk_ratio_update_keeps_link() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();
    let order_id = minimal_order(&mut conn, &ctx, "ORD-APP-001", 11000);

    // 手数料付き入金 → 手数料経費が自動生成されリンクされる
    let pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": "2026-04-30",
            "amount": 11000,
            "feeAmount": 330
        })),
    );
    assert_eq!(pay.status, 201);
    let payment_id = pay.body["id"].as_i64().unwrap();
    let fee_id = pay.body["feeExpenseId"].as_i64().unwrap();

    let list_path = format!("/api/payments?orderId={order_id}");
    let before = dispatch(&mut conn, &ctx, "GET", &list_path, None);
    assert_eq!(before.status, 200);
    let payments = before.body["payments"].as_array().unwrap();
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0]["id"].as_i64().unwrap(), payment_id);
    assert_eq!(payments[0]["feeExpenseId"].as_i64().unwrap(), fee_id);
    let unpaid_before = before.body["summary"]["unpaidAmount"].as_i64().unwrap();

    // CSV 往復(同一DB) → 更新1件・新規0件
    let export = dispatch(&mut conn, &ctx, "GET", "/api/expenses/export", None);
    assert_eq!(export.status, 200);
    let import = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses/import",
        Some(json!({
            "csv": export.body.as_str().unwrap()
        })),
    );
    assert_eq!(import.status, 200);
    assert_eq!(import.body["created"].as_i64().unwrap(), 0);
    assert_eq!(import.body["updated"].as_i64().unwrap(), 1);

    // 按分ルール作成 → 50% に一括更新(既存にも適用)
    let rule = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses/apportionment-rules",
        Some(json!({
            "category": "支払手数料",
            "businessUseRatioBps": 10000
        })),
    );
    assert_eq!(rule.status, 201);
    let rule_id = rule.body["id"].as_i64().unwrap();

    let upd = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/expenses/apportionment-rules/{rule_id}"),
        Some(json!({ "businessUseRatioBps": 5000, "applyToExisting": true })),
    );
    assert_eq!(upd.status, 200);

    // 総額は不変、控除額は 165
    let fee = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/expenses/{fee_id}"),
        None,
    );
    assert_eq!(fee.status, 200);
    assert_eq!(fee.body["amountTaxIncluded"].as_i64().unwrap(), 330);
    assert_eq!(
        fee.body["deductibleAmountTaxIncluded"].as_i64().unwrap(),
        165
    );

    // リンク維持・重複なし・未収額不変
    let after = dispatch(&mut conn, &ctx, "GET", &list_path, None);
    assert_eq!(after.status, 200);
    let payments = after.body["payments"].as_array().unwrap();
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0]["id"].as_i64().unwrap(), payment_id);
    assert_eq!(payments[0]["feeExpenseId"].as_i64().unwrap(), fee_id);
    assert_eq!(
        after.body["summary"]["unpaidAmount"].as_i64().unwrap(),
        unpaid_before
    );
}
