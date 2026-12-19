use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
};
use serde_json::json;
use tempfile::TempDir;

macro_rules! setup {
    () => {{
        let dir = TempDir::new().unwrap();
        let ctx = RouterContext {
            data_dir: dir.path().to_path_buf(),
            db_file: dir.path().join("app.db"),
        };
        let conn = bootstrap(&ctx.db_file, true).unwrap();
        (dir, ctx, conn)
    }};
}

#[test]
fn invoice_tax_sim_general_qualified_full_credit_and_sale_tax() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2020-01-01",
            "basePeriodTaxableSales": 3000000
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-05-01",
            "vendor": "VendorQ",
            "category": "consumables",
            "amountTaxIncluded": 11000,
            "taxAmount": 1000,
            "invoiceStatus": "qualified"
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "S1",
            "orderedAt": "2026-05-01",
            "channel": "direct",
            "subtotalTaxIncluded": 11000,
            "taxAmount": 1000
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["general"]["inputCreditNational"], json!(780));
    assert_eq!(resp.body["general"]["nationalTax"], json!(0));
    assert_eq!(resp.body["general"]["localTax"], json!(0));
    assert_eq!(resp.body["sales"]["grossStandard"], json!(11000));
}

#[test]
fn invoice_tax_sim_general_nonqualified_transition_sum_2026() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2020-01-01",
            "basePeriodTaxableSales": 3000000
        })),
    );
    assert_eq!(resp.status, 201);

    for spent_at in ["2026-05-01", "2026-11-01"] {
        let resp = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/expenses",
            Some(json!({
                "spentAt": spent_at,
                "vendor": "VendorNQ",
                "category": "consumables",
                "amountTaxIncluded": 11000,
                "taxAmount": 1000,
                "invoiceStatus": "non_qualified"
            })),
        );
        assert_eq!(resp.status, 201);
    }

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["general"]["inputCreditNational"], json!(1170));
}

#[test]
fn invoice_tax_sim_general_supplier_cap_2027() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2020-01-01",
            "basePeriodTaxableSales": 3000000
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2027-04-01",
            "vendor": "VendorCap",
            "category": "consumables",
            "amountTaxIncluded": 99000000,
            "taxAmount": 9000000,
            "invoiceStatus": "non_qualified"
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2027-06-01",
            "vendor": "VendorCap",
            "category": "consumables",
            "amountTaxIncluded": 11000000,
            "taxAmount": 1000000,
            "invoiceStatus": "non_qualified"
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2027&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["general"]["inputCreditNational"], json!(4963636));
}

#[test]
fn invoice_tax_sim_simplified_registration_phase_eligibility() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2025-10-01",
            "basePeriodTaxableSales": 8000000
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["simplified"]["potentiallyEligible"], json!(true));
    assert_eq!(resp.body["twoTenths"]["potentiallyEligible"], json!(true));

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2027&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["threeTenths"]["potentiallyEligible"], json!(true));

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2029&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["twoTenths"]["potentiallyEligible"], json!(false));
    assert_eq!(
        resp.body["threeTenths"]["potentiallyEligible"],
        json!(false)
    );
}

#[test]
fn invoice_tax_sim_simplified_class6_deemed_purchase_and_threshold() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2020-01-01",
            "basePeriodTaxableSales": 50000001
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=6",
        None,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body["simplified"]["deemedPurchaseBps"], json!(4000));
    assert_eq!(resp.body["simplified"]["potentiallyEligible"], json!(false));
}

#[test]
fn invoice_tax_sim_registration_mid_year_boundary_warning() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2026-10-15",
            "basePeriodTaxableSales": 3000000
        })),
    );
    assert_eq!(resp.status, 201);

    for spent_at in ["2026-10-14", "2026-10", "2026-10-15"] {
        let resp = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/expenses",
            Some(json!({
                "spentAt": spent_at,
                "vendor": "VendorM",
                "category": "consumables",
                "amountTaxIncluded": 11000,
                "taxAmount": 1000,
                "invoiceStatus": "qualified"
            })),
        );
        assert_eq!(resp.status, 201);
    }

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 200);
    let warnings = resp.body["warnings"].as_array().unwrap();
    assert!(!warnings.is_empty());
    assert_eq!(resp.body["general"]["inputCreditNational"], json!(780));
}

#[test]
fn invoice_tax_sim_invalid_query_params_400() {
    let (_dir, ctx, mut conn) = setup!();

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=abc&businessClass=1",
        None,
    );
    assert_eq!(resp.status, 400);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=9",
        None,
    );
    assert_eq!(resp.status, 400);
}

fn post_profile(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    registered_on: &str,
    base: i64,
) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": registered_on,
            "basePeriodTaxableSales": base
        })),
    );
    assert_eq!(resp.status, 201);
}

fn post_expense(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    spent_at: &str,
    vendor: &str,
    gross: i64,
    tax: i64,
    status: &str,
) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": spent_at,
            "vendor": vendor,
            "category": "consumables",
            "amountTaxIncluded": gross,
            "taxAmount": tax,
            "invoiceStatus": status
        })),
    );
    assert_eq!(resp.status, 201);
}

fn get_sim(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    year: i32,
    class: i32,
) -> serde_json::Value {
    let resp = dispatch(
        conn,
        ctx,
        "GET",
        &format!("/api/tax-sim/invoice?year={year}&businessClass={class}"),
        None,
    );
    assert_eq!(resp.status, 200);
    resp.body
}

#[test]
fn invoice_tax_sim_general_sale_only_rounding() {
    let (_dir, ctx, mut conn) = setup!();
    post_profile(&mut conn, &ctx, "2020-01-01", 3000000);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "S1",
            "orderedAt": "2026-05-01",
            "channel": "direct",
            "subtotalTaxIncluded": 11000,
            "taxAmount": 1000
        })),
    );
    assert_eq!(resp.status, 201);

    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(body["general"]["nationalTax"], json!(700));
    assert_eq!(body["general"]["localTax"], json!(100));
}

#[test]
fn invoice_tax_sim_general_qualified_refund_nets_to_zero() {
    let (_dir, ctx, mut conn) = setup!();
    post_profile(&mut conn, &ctx, "2020-01-01", 3000000);
    post_expense(&mut conn, &ctx, "2026-05-01", "VendorR", 22, 2, "qualified");
    post_expense(
        &mut conn,
        &ctx,
        "2026-05-02",
        "VendorR",
        -22,
        -2,
        "qualified",
    );

    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(body["general"]["inputCreditNational"], json!(0));
}

#[test]
fn invoice_tax_sim_general_supplier_cap_2026() {
    let (_dir, ctx, mut conn) = setup!();
    post_profile(&mut conn, &ctx, "2020-01-01", 3000000);
    post_expense(
        &mut conn,
        &ctx,
        "2026-04-01",
        "VendorCap",
        990_000_000,
        90_000_000,
        "non_qualified",
    );
    post_expense(
        &mut conn,
        &ctx,
        "2026-06-01",
        "VendorCap",
        110_000_000,
        10_000_000,
        "non_qualified",
    );

    // 上限 10 億 → 1e9*10/110 = 90909090 → ×78/100 = 70909090 → ×80% = 56727272
    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(body["general"]["inputCreditNational"], json!(56727272));
}

#[test]
fn invoice_tax_sim_special_2028_three_tenths() {
    let (_dir, ctx, mut conn) = setup!();
    post_profile(&mut conn, &ctx, "2025-10-01", 8000000);

    let body = get_sim(&mut conn, &ctx, 2028, 1);
    assert_eq!(body["threeTenths"]["potentiallyEligible"], json!(true));
    assert_eq!(body["twoTenths"]["potentiallyEligible"], json!(false));
}

macro_rules! transitional_boundary {
    ($name:ident, $date:expr, $year:expr, $expected:expr) => {
        #[test]
        fn $name() {
            let (_dir, ctx, mut conn) = setup!();
            post_expense(
                &mut conn,
                &ctx,
                $date,
                "VendorT",
                11000,
                1000,
                "non_qualified",
            );
            let body = get_sim(&mut conn, &ctx, $year, 1);
            assert_eq!(
                body["general"]["transitionalCreditNational"],
                json!($expected)
            );
        }
    };
}

transitional_boundary!(
    invoice_tax_sim_transitional_2026_09_30_is_80pct,
    "2026-09-30",
    2026,
    624
);
transitional_boundary!(
    invoice_tax_sim_transitional_2026_10_01_is_70pct,
    "2026-10-01",
    2026,
    546
);
transitional_boundary!(
    invoice_tax_sim_transitional_2028_09_30_is_70pct,
    "2028-09-30",
    2028,
    546
);
transitional_boundary!(
    invoice_tax_sim_transitional_2028_10_01_is_50pct,
    "2028-10-01",
    2028,
    390
);
transitional_boundary!(
    invoice_tax_sim_transitional_2030_09_30_is_50pct,
    "2030-09-30",
    2030,
    390
);
transitional_boundary!(
    invoice_tax_sim_transitional_2030_10_01_is_30pct,
    "2030-10-01",
    2030,
    234
);
transitional_boundary!(
    invoice_tax_sim_transitional_2031_09_30_is_30pct,
    "2031-09-30",
    2031,
    234
);
transitional_boundary!(
    invoice_tax_sim_transitional_2031_10_01_is_0pct,
    "2031-10-01",
    2031,
    0
);

// ===== 受け入れテスト(R3・実装非参照で作成)=====
// レスポンス JSON のパスは仕様書由来の想定。実装の形が異なる場合はここだけ修正する。
const P_NATIONAL: &str = "/general/nationalTax";
const P_LOCAL: &str = "/general/localTax";
const P_TOTAL: &str = "/general/totalTax";
const P_CREDIT_NATIONAL: &str = "/general/inputCreditNational";
const P_PRE_INVOICE_CREDIT_NATIONAL: &str = "/general/preInvoiceCreditNational";
const P_CAP_CREDIT_NATIONAL: &str = "/general/transitionalCreditNational";
const P_BASE_SALES: &str = "/basePeriodTaxableSales";
const P_TWO_TENTHS_POTENTIAL: &str = "/twoTenths/potentiallyEligible";
const P_SIMPLIFIED_POTENTIAL: &str = "/simplified/potentiallyEligible";

fn at<'a>(v: &'a serde_json::Value, ptr: &str) -> &'a serde_json::Value {
    v.pointer(ptr)
        .unwrap_or_else(|| panic!("JSON pointer {ptr} が見つからない: {v}"))
}

fn at_i64(v: &serde_json::Value, ptr: &str) -> i64 {
    at(v, ptr)
        .as_i64()
        .unwrap_or_else(|| panic!("{ptr} が整数でない: {}", at(v, ptr)))
}

fn at_bool(v: &serde_json::Value, ptr: &str) -> bool {
    at(v, ptr)
        .as_bool()
        .unwrap_or_else(|| panic!("{ptr} が bool でない: {}", at(v, ptr)))
}

// (1) 適格 22/2・売上なし → 国税 -1, 地方税 -1, 合計 -2
#[test]
fn invoice_tax_sim_qualified_single_small_expense_no_sales_2026() {
    let (_dir, ctx, mut conn) = setup!();
    post_expense(&mut conn, &ctx, "2026-05-10", "仕入先A", 22, 2, "qualified");
    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(at_i64(&body, P_NATIONAL), -1, "{body}");
    assert_eq!(at_i64(&body, P_LOCAL), -1, "{body}");
    assert_eq!(at_i64(&body, P_TOTAL), -2, "{body}");
}

// (2) 非適格 22/2・2026年9月(80%経過措置)→ 控除 1, 国税 -1, 地方税 -1
#[test]
fn invoice_tax_sim_nonqualified_september_2026_transitional_80pct() {
    let (_dir, ctx, mut conn) = setup!();
    post_expense(
        &mut conn,
        &ctx,
        "2026-09-30",
        "仕入先B",
        22,
        2,
        "non_qualified",
    );
    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(at_i64(&body, P_CREDIT_NATIONAL), 1, "{body}");
    assert_eq!(at_i64(&body, P_NATIONAL), -1, "{body}");
    assert_eq!(at_i64(&body, P_LOCAL), -1, "{body}");
}

// (3) 適格 22/2 を別日に 2 件 → 税額合算後に計算して国税控除 3(1+1=2 ではない)
#[test]
fn invoice_tax_sim_qualified_two_expenses_summed_before_rounding() {
    let (_dir, ctx, mut conn) = setup!();
    post_expense(&mut conn, &ctx, "2026-03-01", "仕入先C", 22, 2, "qualified");
    post_expense(&mut conn, &ctx, "2026-04-01", "仕入先D", 22, 2, "qualified");
    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(at_i64(&body, P_CREDIT_NATIONAL), 3, "{body}");
}

// (4) 2023-09-30(インボイス制度開始前)非適格 11000/1000 → 全額控除 780, 合計還付 -1000
#[test]
fn invoice_tax_sim_pre_invoice_nonqualified_full_credit_2023() {
    let (_dir, ctx, mut conn) = setup!();
    post_expense(
        &mut conn,
        &ctx,
        "2023-09-30",
        "仕入先E",
        11000,
        1000,
        "non_qualified",
    );
    let body = get_sim(&mut conn, &ctx, 2023, 1);
    assert_eq!(at_i64(&body, P_PRE_INVOICE_CREDIT_NATIONAL), 780, "{body}");
    assert_eq!(at_i64(&body, P_TOTAL), -1000, "{body}");
}

// (5) 基準期間売上が未設定のプロフィール → null、2割特例/簡易課税の可能性は false。
//     クエリで basePeriodTaxableSales=0 を明示すると true。
#[test]
fn invoice_tax_sim_missing_base_period_sales_is_null_and_not_eligible() {
    let (_dir, ctx, mut conn) = setup!();
    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2025-10-01"
        })),
    );
    assert_eq!(resp.status, 201);

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1&becameTaxableViaInvoice=true",
        None,
    );
    assert_eq!(resp.status, 200);
    let body = resp.body;
    assert!(at(&body, P_BASE_SALES).is_null(), "{body}");
    assert!(!at_bool(&body, P_TWO_TENTHS_POTENTIAL), "{body}");
    assert!(!at_bool(&body, P_SIMPLIFIED_POTENTIAL), "{body}");

    let resp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/invoice?year=2026&businessClass=1&becameTaxableViaInvoice=true&basePeriodTaxableSales=0",
        None,
    );
    assert_eq!(resp.status, 200);
    let body = resp.body;
    assert_eq!(at_i64(&body, P_BASE_SALES), 0, "{body}");
    assert!(at_bool(&body, P_TWO_TENTHS_POTENTIAL), "{body}");
    assert!(at_bool(&body, P_SIMPLIFIED_POTENTIAL), "{body}");
}

// (6) 2027年・同一仕入先(大文字小文字違い)。登録番号なし 99m/9m と登録番号あり 11m/1m。
//     少額特例・控除上限の判定で名寄せされ、上限控除 4963636 になること。
#[test]
fn invoice_tax_sim_same_vendor_case_insensitive_cap_2027() {
    let (_dir, ctx, mut conn) = setup!();
    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2027-02-01",
            "vendor": "Vendor Alpha",
            "category": "consumables",
            "amountTaxIncluded": 99_000_000i64,
            "taxAmount": 9_000_000i64,
            "invoiceStatus": "non_qualified"
        })),
    );
    assert_eq!(resp.status, 201);
    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2027-03-01",
            "vendor": "vendor alpha",
            "category": "consumables",
            "amountTaxIncluded": 11_000_000i64,
            "taxAmount": 1_000_000i64,
            "invoiceStatus": "non_qualified",
            "supplierInvoiceNo": "T1234567890123"
        })),
    );
    assert_eq!(resp.status, 201);

    let body = get_sim(&mut conn, &ctx, 2027, 1);
    assert_eq!(at_i64(&body, P_CAP_CREDIT_NATIONAL), 4_963_636, "{body}");
}

#[test]
fn invoice_tax_sim_mixed_sale_respects_both_recorded_tax_amounts() {
    let (_dir, ctx, mut conn) = setup!();
    let resp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "MIXED-1",
            "orderedAt": "2026-05-01",
            "channel": "direct",
            "subtotalTaxIncluded": 2180,
            "taxAmount": 179,
            "invoice": {
                "invoiceNo": "INV-MIXED-1",
                "issuedAt": "2026-05-01",
                "taxRateSummary": r#"{"10":99,"8":80}"#
            }
        })),
    );
    assert_eq!(resp.status, 201, "{}", resp.body);

    let body = get_sim(&mut conn, &ctx, 2026, 1);
    assert_eq!(body["sales"]["grossStandard"], json!(1099));
    assert_eq!(body["sales"]["grossReduced"], json!(1081));
    assert_eq!(body["sales"]["nationalOutputTax"], json!(62));
    assert_eq!(body["general"]["nationalTax"], json!(0));
}

fn assert_projected_supplier_cap_matches_twin(standard_date: &str, reduced_date: &str) {
    let (_dir, ctx, mut conn) = setup!();
    let (_twin_dir, twin_ctx, mut twin) = setup!();
    for (db, context, year) in [(&mut conn, &ctx, 2026), (&mut twin, &twin_ctx, 2027)] {
        for (suffix, gross, tax, rate) in [
            (standard_date, 66_000_000, 6_000_000, 1000),
            (reduced_date, 54_000_000, 4_000_000, 800),
        ] {
            let resp = dispatch(
                db,
                context,
                "POST",
                "/api/expenses",
                Some(json!({
                    "spentAt": format!("{year}-{suffix}"),
                    "vendor": "Vendor Alpha",
                    "category": "consumables",
                    "amountTaxIncluded": gross,
                    "taxAmount": tax,
                    "taxRateBps": rate,
                    "invoiceStatus": "non_qualified"
                })),
            );
            assert_eq!(resp.status, 201, "{}", resp.body);
        }
    }
    let transition = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/tax-sim/year-transition?fromYear=2026&businessClass=1",
        None,
    );
    assert_eq!(transition.status, 200);
    let expected = get_sim(&mut twin, &twin_ctx, 2027, 1);
    assert_eq!(transition.body["projected"], expected);
}

#[test]
fn projected_supplier_cap_orders_legacy_month_with_full_date() {
    assert_projected_supplier_cap_matches_twin("04-01", "11");
}

#[test]
fn projected_supplier_cap_orders_same_day_by_time_before_id() {
    assert_projected_supplier_cap_matches_twin("04-01T15:00:00", "04-01T09:00:00");
}
