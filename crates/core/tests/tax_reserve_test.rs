use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

fn setup() -> (TempDir, Connection, RouterContext) {
    let dir = TempDir::new().unwrap();
    let ctx = RouterContext {
        data_dir: dir.path().to_path_buf(),
        db_file: dir.path().join("app.db"),
    };
    let conn = bootstrap(&ctx.db_file, true).unwrap();
    (dir, conn, ctx)
}

fn call(
    conn: &mut Connection,
    ctx: &RouterContext,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> Value {
    let resp = dispatch(conn, ctx, method, path, body);
    assert!(
        resp.status < 500,
        "unexpected 5xx on {} {}: {:?}",
        method,
        path,
        resp.body
    );
    resp.body
}

fn create_profile(conn: &mut Connection, ctx: &RouterContext, business_start_date: Option<&str>) {
    let mut body = json!({
        "tradeName": "テスト商店",
        "blueReturnEnabled": true,
        "blueDeductionTier": 650000,
        "businessTaxRateBps": 500
    });
    if let Some(d) = business_start_date {
        body["businessStartDate"] = json!(d);
    }
    let resp = dispatch(conn, ctx, "POST", "/api/profile", Some(body));
    assert_eq!(resp.status, 201, "{:?}", resp.body);
}

fn create_sale(conn: &mut Connection, ctx: &RouterContext, withholding: i64) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "S-2026-001",
            "orderedAt": "2026-04-10",
            "channel": "direct",
            "subtotalTaxIncluded": 6000000,
            "paymentStatus": "paid",
            "withholdingTax": withholding
        })),
    );
    assert_eq!(resp.status, 201, "{:?}", resp.body);
}

fn create_expense(conn: &mut Connection, ctx: &RouterContext) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-05-01",
            "category": "supplies",
            "amountTaxIncluded": 1500000
        })),
    );
    assert_eq!(resp.status, 201, "{:?}", resp.body);
}

fn add_deduction(conn: &mut Connection, ctx: &RouterContext, dtype: &str, amount: i64) -> Value {
    call(
        conn,
        ctx,
        "POST",
        "/api/tax-reserve/deductions",
        Some(json!({
            "fiscalYear": 2026,
            "deductionType": dtype,
            "label": dtype,
            "paidAmount": amount,
            "deductibleAmount": amount
        })),
    )
}

#[test]
fn tax_reserve_income_tax_balance_due_floored_to_100() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);
    add_deduction(&mut conn, &ctx, "pension", 200000);
    add_deduction(&mut conn, &ctx, "health_ins", 300000);

    let body = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other",
        None,
    );
    let ex = &body["exactFields"];
    assert_eq!(ex["businessIncome"].as_i64().unwrap(), 3850000);
    assert_eq!(ex["taxableIncome"].as_i64().unwrap(), 2310000);
    assert_eq!(ex["incomeTaxBeforeSurtax"].as_i64().unwrap(), 133500);
    assert_eq!(ex["reconstructionSurtax"].as_i64().unwrap(), 2803);
    assert_eq!(ex["incomeTaxTotal"].as_i64().unwrap(), 136303);
    assert_eq!(ex["incomeTaxBalance"].as_i64().unwrap(), 16303);
    assert_eq!(ex["incomeTaxPaymentDue"].as_i64().unwrap(), 16300);
}

#[test]
fn tax_reserve_income_tax_refund_kept_to_1_yen() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 140000);
    create_expense(&mut conn, &ctx);
    add_deduction(&mut conn, &ctx, "pension", 200000);
    add_deduction(&mut conn, &ctx, "health_ins", 300000);

    let body = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other",
        None,
    );
    let ex = &body["exactFields"];
    assert_eq!(ex["incomeTaxTotal"].as_i64().unwrap(), 136303);
    assert_eq!(ex["incomeTaxBalance"].as_i64().unwrap(), -3697);
    assert_eq!(ex["incomeTaxRefund"].as_i64().unwrap(), 3697);
    assert_eq!(ex["incomeTaxPaymentDue"].as_i64().unwrap_or(0), 0);
}

#[test]
fn tax_reserve_business_tax_uses_pre_blue_profit_full_year() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);

    let body = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other",
        None,
    );
    let ex = &body["exactFields"];
    assert_eq!(ex["profitBeforeBlue"].as_i64().unwrap(), 4500000);
    assert_eq!(ex["ownerDeductionApplied"].as_i64().unwrap(), 2900000);
    assert_eq!(ex["businessTaxBase"].as_i64().unwrap(), 1600000);
    assert_eq!(ex["businessTax"].as_i64().unwrap(), 80000);
}

#[test]
fn tax_reserve_business_tax_first_year_proration_matches_tokyo_table() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, Some("2026-09-01"));
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);

    let body = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other",
        None,
    );
    let ex = &body["exactFields"];
    assert_eq!(ex["ownerDeductionApplied"].as_i64().unwrap(), 967000);
    assert_eq!(ex["businessTaxBase"].as_i64().unwrap(), 3533000);
    assert_eq!(ex["businessTax"].as_i64().unwrap(), 176600);
}

#[test]
fn tax_reserve_prepayment_null_when_basis_absent_not_substituted_by_estimate() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);

    let without_basis = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&kokuhoMode=exempt_or_other",
        None,
    );
    assert!(without_basis["exactFields"]["prepayment"]["required"].is_null());

    let with_basis = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&priorAssessmentBasis=150000&prepaymentPaid=0&kokuhoMode=exempt_or_other",
        None,
    );
    let prepay = &with_basis["exactFields"]["prepayment"];
    assert_eq!(prepay["required"].as_bool().unwrap(), true);
    assert_eq!(prepay["basis"].as_i64().unwrap(), 150000);
    assert_eq!(prepay["installmentAmount"].as_i64().unwrap(), 50000);
    let due_dates = prepay["dueDates"].as_array().unwrap();
    assert_eq!(due_dates.len(), 2);
    assert_eq!(due_dates[0].as_str().unwrap(), "2026-07-31");
    assert_eq!(due_dates[1].as_str().unwrap(), "2026-11-30");
}

#[test]
fn tax_reserve_second_basic_or_blue_override_same_year_rejected_409() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);

    let first = add_deduction(&mut conn, &ctx, "basic_override", 1040000);
    let id = first["id"].as_i64().unwrap();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/tax-reserve/deductions",
        Some(json!({
            "fiscalYear": 2026,
            "deductionType": "basic_override",
            "label": "basic_override_dup",
            "paidAmount": 1040000,
            "deductibleAmount": 1040000
        })),
    );
    assert_eq!(resp.status, 409, "{:?}", resp.body);

    let list = call(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-reserve/deductions?year=2026",
        None,
    );
    assert_eq!(list.as_array().unwrap().len(), 1);

    let patched = call(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/tax-reserve/deductions/{}", id),
        Some(json!({ "label": "basic_override_renamed" })),
    );
    assert_eq!(patched["label"].as_str().unwrap(), "basic_override_renamed");

    let del = dispatch(
        &mut conn,
        &ctx,
        "DELETE",
        &format!("/api/tax-reserve/deductions/{}", id),
        None,
    );
    assert_eq!(del.status, 204, "{:?}", del.body);
}

#[test]
fn tax_reserve_snapshot_recompute_ignores_client_financials() {
    let (_dir, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);
    add_deduction(&mut conn, &ctx, "pension", 200000);
    add_deduction(&mut conn, &ctx, "health_ins", 300000);

    let transfer = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/tax-reserve/transfers",
        Some(json!({
            "fiscalYear": 2026,
            "transferDate": "2026-06-01",
            "amount": 130000,
            "note": "積立振替"
        })),
    );
    assert!(transfer["id"].as_i64().is_some());

    let query = "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&priorAssessmentBasis=150000&prepaymentPaid=0&kokuhoMode=manual_annual&kokuhoManualAnnual=300000";
    let estimate = call(&mut conn, &ctx, "GET", query, None);

    let snap = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/tax-reserve/snapshots",
        Some(json!({
            "fiscalYear": 2026,
            "asOf": "2026-07-01",
            "priorAssessmentBasis": 150000,
            "prepaymentPaid": 0,
            "kokuhoMode": "manual_annual",
            "kokuhoManualAnnual": 300000,
            "estIncomeTax": 1,
            "totalTaxReserveNeeded": 999999999
        })),
    );
    let snap_id = snap["id"].as_i64().unwrap();
    assert_eq!(
        snap["estIncomeTax"].as_i64().unwrap(),
        estimate["exactFields"]["incomeTaxTotal"].as_i64().unwrap()
    );
    assert_eq!(
        snap["totalTaxReserveNeeded"].as_i64().unwrap(),
        estimate["reserve"]["totalTaxReserveNeeded"]
            .as_i64()
            .unwrap()
    );
    assert_eq!(snap["breakdown"], estimate);

    let fetched = call(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/tax-reserve/snapshots/{}", snap_id),
        None,
    );
    assert_eq!(fetched["breakdown"], estimate);
    assert_eq!(
        fetched["totalTaxReserveNeeded"].as_i64().unwrap(),
        estimate["reserve"]["totalTaxReserveNeeded"]
            .as_i64()
            .unwrap()
    );
}

// S5-02 追加テスト差し替え版(既存 7 本は保持)。共通ヘルパーは既存ファイルのものを使う。
// 注意: 契約に記載のない文字列(控除 kind・channel・経費 POST のフィールド名)は既存テストの値に合わせること。
const Q_MANUAL: &str = "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&kokuhoMode=manual_annual&kokuhoManualAnnual=300000";
const PENSION_KIND: &str = "pension";

#[test]
fn tax_reserve_transfer_crud_updates_remaining_and_monthly_target() {
    let (_d, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);
    add_deduction(&mut conn, &ctx, PENSION_KIND, 200000);
    add_deduction(&mut conn, &ctx, "health_ins", 300000);

    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["estimatedFields"]["residentTax"], 297000);
    assert_eq!(est["estimatedFields"]["kokuho"], 300000);
    assert_eq!(est["reserve"]["totalTaxReserveNeeded"], 693300);

    let t = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/tax-reserve/transfers",
        Some(json!({"fiscalYear": 2026, "transferDate": "2026-06-01", "amount": 130000})),
    );
    let id = t["id"].as_i64().expect("transfer id は数値");
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["reserve"]["remainingNeeded"], 563300);
    assert_eq!(est["reserve"]["monthlyReserveTarget"], 93900);

    let path = format!("/api/tax-reserve/transfers/{id}");
    call(
        &mut conn,
        &ctx,
        "PUT",
        &path,
        Some(json!({"fiscalYear": 2026, "transferDate": "2026-06-01", "amount": 140000})),
    );
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["reserve"]["remainingNeeded"], 553300);

    // DELETE (204) 後は振替が消え、残額が総額に戻る
    call(&mut conn, &ctx, "DELETE", &path, None);
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["reserve"]["remainingNeeded"], 693300);
}

#[test]
fn tax_reserve_kokuho_modes_exempt_zero_and_care_component_increases() {
    let (_d, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    create_expense(&mut conn, &ctx);
    add_deduction(&mut conn, &ctx, PENSION_KIND, 200000);

    let base = "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01";
    let ex = call(
        &mut conn,
        &ctx,
        "GET",
        &format!("{base}&kokuhoMode=exempt_or_other"),
        None,
    );
    assert_eq!(ex["estimatedFields"]["kokuho"], 0);

    let no_care = call(
        &mut conn,
        &ctx,
        "GET",
        &format!("{base}&kokuhoMode=estimate&careComponent=false"),
        None,
    );
    let care = call(
        &mut conn,
        &ctx,
        "GET",
        &format!("{base}&kokuhoMode=estimate&careComponent=true"),
        None,
    );
    let (a, b) = (
        no_care["estimatedFields"]["kokuho"]
            .as_i64()
            .expect("kokuho 数値"),
        care["estimatedFields"]["kokuho"]
            .as_i64()
            .expect("kokuho 数値"),
    );
    assert!(
        b > a,
        "介護分ありの国保 {b} は介護分なし {a} より大きいこと"
    );
}

#[test]
fn tax_reserve_withholding_credit_from_payments_and_blue_cap() {
    // 実入金ベースの源泉控除: 旧来(受注側)の 120000 と二重計上しない
    let (_d, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    create_sale(&mut conn, &ctx, 120000);
    call(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({"orderId": 1, "paidOn": "2026-04-10", "amount": 100, "withholdingApplied": 1})),
    );
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["exactFields"]["withholdingCredit"], 1);

    // 青色控除の上限 = 控除前所得(ヘルパー create_sale は 6m 固定なので実 POST)
    let (_d2, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);
    call(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "S-CAP-1", "orderedAt": "2026-04-01",
            "channel": "direct", // 要確認: 既存テストの channel 値に合わせる
            "subtotalTaxIncluded": 100000
        })),
    );
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["exactFields"]["blueDeductionApplied"], 100000);
    assert_eq!(est["exactFields"]["businessIncome"], 0);

    call(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-04-02", "category": "supplies", "amountTaxIncluded": 200000
        })),
    );
    let est = call(&mut conn, &ctx, "GET", Q_MANUAL, None);
    assert_eq!(est["exactFields"]["blueDeductionApplied"], 0);
    assert_eq!(est["exactFields"]["businessIncome"], -100000);
}

#[test]
fn tax_reserve_deduction_certificate_toggle_and_snapshot_update_delete() {
    let (_d, mut conn, ctx) = setup();
    create_profile(&mut conn, &ctx, None);

    let d = add_deduction(&mut conn, &ctx, PENSION_KIND, 200000);
    let id = d["id"].as_i64().expect("deduction id は数値");
    let upd = call(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/tax-reserve/deductions/{id}"),
        Some(json!({"certificateReceivedFlag": true})),
    );
    assert_eq!(upd["certificateReceivedFlag"], true);
    // 他フィールドは変わらない
    for k in [
        "id",
        "deductionType",
        "label",
        "paidAmount",
        "deductibleAmount",
    ] {
        assert_eq!(upd[k], d[k], "{k} が変化した");
    }

    let snap = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/tax-reserve/snapshots",
        Some(json!({"fiscalYear": 2026, "asOf": "2026-07-01", "kokuhoMode": "exempt_or_other"})),
    );
    let sid = snap["id"].as_i64().expect("snapshot id は数値");
    let p = format!("/api/tax-reserve/snapshots/{sid}");
    let u = call(
        &mut conn,
        &ctx,
        "PUT",
        &p,
        Some(json!({"fiscalYear": 2026, "asOf": "2026-06-01", "kokuhoMode": "exempt_or_other"})),
    );
    assert_eq!(u["asOfDate"], "2026-06-01");
    let st = dispatch(&mut conn, &ctx, "DELETE", &p, None).status;
    assert_eq!(st, 204);
    let st = dispatch(&mut conn, &ctx, "GET", &p, None).status;
    assert_eq!(st, 404);
}

#[test]
fn tax_reserve_rounding_and_prepayment_refund() {
    let (_tmp, mut conn, ctx) = setup();
    let sale = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "ROUND",
            "orderedAt": "2026-04-20",
            "channel": "direct",
            "subtotalTaxIncluded": 2040000,
            "paymentStatus": "paid"
        })),
    );
    assert!(sale["id"].as_i64().is_some());

    let body = call(&mut conn, &ctx, "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other&prepaymentPaid=100000",
        None);
    let ef = &body["exactFields"];
    assert_eq!(ef["taxableIncome"], json!(1000000));
    assert_eq!(ef["incomeTaxTotal"], json!(51050));
    assert_eq!(ef["incomeTaxAssessmentBeforePrepayment"], json!(51000));
    assert_eq!(ef["incomeTaxRefund"], json!(49000));
    assert_eq!(ef["incomeTaxPaymentDue"], json!(0));
}

#[test]
fn tax_reserve_withholding_credit_respects_as_of() {
    let (_tmp, mut conn, ctx) = setup();
    let sale = call(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "ROUND",
            "orderedAt": "2026-04-20",
            "channel": "direct",
            "subtotalTaxIncluded": 2040000,
            "paymentStatus": "paid"
        })),
    );
    let id = sale["id"].as_i64().unwrap();

    for (paid_on, wh) in [("2026-05-31", 5000), ("2026-07-31", 10000)] {
        call(
            &mut conn,
            &ctx,
            "POST",
            "/api/payments",
            Some(json!({
                "orderId": id,
                "paidOn": paid_on,
                "amount": 100000,
                "withholdingApplied": wh
            })),
        );
    }

    for (as_of, expected) in [
        ("2026-05-30", 0),
        ("2026-05-31", 5000),
        ("2026-06-30", 5000),
        ("2026-07-31", 15000),
    ] {
        let path =
            format!("/api/tax-reserve/estimate?year=2026&asOf={as_of}&kokuhoMode=exempt_or_other");
        let body = call(&mut conn, &ctx, "GET", &path, None);
        assert_eq!(
            body["exactFields"]["withholdingCredit"],
            json!(expected),
            "asOf={as_of}"
        );
        assert_eq!(
            body["exactFields"]["projectedRevenue"],
            json!(2040000),
            "asOf={as_of}"
        );
    }
}

#[test]
fn tax_reserve_outstanding_prepayment_from_prior_basis() {
    let (_tmp, mut conn, ctx) = setup();

    let body = call(&mut conn, &ctx, "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&kokuhoMode=exempt_or_other&priorAssessmentBasis=150000",
        None);
    assert_eq!(body["exactFields"]["incomeTaxPaymentDue"], json!(0));
    assert_eq!(body["reserve"]["outstandingPrepayment"], json!(100000));
    assert_eq!(body["reserve"]["totalTaxReserveNeeded"], json!(100000));

    let body = call(&mut conn, &ctx, "GET",
        "/api/tax-reserve/estimate?year=2026&asOf=2026-07-01&kokuhoMode=exempt_or_other&priorAssessmentBasis=150000&prepaymentPaid=50000",
        None);
    assert_eq!(body["reserve"]["outstandingPrepayment"], json!(50000));
    assert_eq!(body["reserve"]["totalTaxReserveNeeded"], json!(50000));
}
