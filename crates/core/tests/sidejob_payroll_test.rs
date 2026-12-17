use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
};
use serde_json::{json, Value};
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

fn post(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let r = dispatch(conn, ctx, "POST", path, Some(body));
    (r.status, r.body)
}
fn get(conn: &mut rusqlite::Connection, ctx: &RouterContext, path: &str) -> (u16, Value) {
    let r = dispatch(conn, ctx, "GET", path, None);
    (r.status, r.body)
}
fn put(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let r = dispatch(conn, ctx, "PUT", path, Some(body));
    (r.status, r.body)
}

fn make_profile(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    side_job: bool,
    payroll: bool,
) -> i64 {
    let (status, body) = post(
        conn,
        ctx,
        "/api/profile",
        json!({
            "tradeName": "Synthetic",
            "blueReturnEnabled": true,
            "sideJobEnabled": side_job,
            "payrollEnabled": payroll,
        }),
    );
    assert_eq!(status, 201, "profile create failed: {:?}", body);
    body["id"].as_i64().unwrap()
}

#[test]
fn sidejob_payroll_disabled_flags_return_empty_and_409_on_cud() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, profile) = post(
        &mut conn,
        &ctx,
        "/api/profile",
        json!({"tradeName": "Synthetic"}),
    );
    assert_eq!(status, 201, "{profile}");
    let profile_id = profile["id"].as_i64().unwrap();
    assert_eq!(profile["sideJobEnabled"], false);
    assert_eq!(profile["payrollEnabled"], false);

    let routes = [
        "/api/salary-withholding-slips",
        "/api/payroll-workers",
        "/api/payroll-payments",
    ];
    for route in routes {
        let (status, rows) = get(&mut conn, &ctx, route);
        assert_eq!(status, 200, "{rows}");
        assert_eq!(rows, json!([]));
        let item_route = format!("{route}/1");
        for (verb, path, body) in [
            ("POST", route, Some(json!({}))),
            ("PUT", item_route.as_str(), Some(json!({}))),
            ("DELETE", item_route.as_str(), None),
        ] {
            let reply = dispatch(&mut conn, &ctx, verb, path, body);
            assert_eq!(reply.status, 409, "{verb} {path} {}", reply.body);
        }
    }

    let profile_route = format!("/api/profile/{profile_id}");
    let (status, body) = put(
        &mut conn,
        &ctx,
        &profile_route,
        json!({"sideJobEnabled": true}),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["sideJobEnabled"], true);
    assert_eq!(body["payrollEnabled"], false);
    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/payroll-workers",
        json!({"name": "Synthetic", "workerType": "employee"}),
    );
    assert_eq!(status, 409, "{body}");

    let (status, body) = put(
        &mut conn,
        &ctx,
        &profile_route,
        json!({"sideJobEnabled": false, "payrollEnabled": true}),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["sideJobEnabled"], false);
    assert_eq!(body["payrollEnabled"], true);
    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({"fiscalYear": 2026, "employerName": "Synthetic", "grossSalary": 1000000}),
    );
    assert_eq!(status, 409, "{body}");
}

#[test]
fn sidejob_payroll_single_slip_under_threshold_zero() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, true, false);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2025,
            "employerName": "Acme",
            "grossSalary": 650999,
        }),
    );
    assert_eq!(status, 201, "{:?}", body);

    let (status, summary) = get(&mut conn, &ctx, "/api/sidejob-payroll/summary?year=2025");
    assert_eq!(status, 200);
    assert_eq!(summary["salaryIncome"], json!(0));
}

#[test]
fn sidejob_payroll_split_employers_do_not_apply_deduction_per_employer() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, true, false);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Acme",
            "grossSalary": 600000,
        }),
    );
    assert_eq!(status, 201);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Beta",
            "grossSalary": 400000,
        }),
    );
    assert_eq!(status, 201);

    let (status, summary) = get(&mut conn, &ctx, "/api/sidejob-payroll/summary?year=2026");
    assert_eq!(status, 200, "{:?}", summary);
    assert_eq!(summary["salaryGross"], json!(1000000));
    assert_eq!(summary["salaryIncome"], json!(260000));
}

#[test]
fn sidejob_payroll_summary_keys_and_reserve_exact_fields() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, true, false);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Synthetic",
            "grossSalary": 3000000,
            "withheldIncomeTax": 10000,
            "socialInsurancePaid": 120000,
            "totalIncomeDeductions": 500000,
            "incomeAfterSalaryDeduction": 2019999,
        }),
    );
    assert_eq!(status, 201, "{body}");

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/tax-reserve/deductions",
        json!({
            "fiscalYear": 2026,
            "deductionType": "health_ins",
            "label": "Synthetic",
            "paidAmount": 120000,
        }),
    );
    assert_eq!(status, 201, "{body}");

    let (status, summary) = get(
        &mut conn,
        &ctx,
        "/api/sidejob-payroll/summary?year=2026&asOf=2026-12-31",
    );
    assert_eq!(status, 200);
    for key in [
        "sideJobEnabled",
        "payrollEnabled",
        "salaryGross",
        "salaryIncome",
        "salaryWithheld",
        "eligibleFamilySalary",
        "remittances",
        "warnings",
    ] {
        assert!(summary.get(key).is_some(), "missing key: {}", key);
    }

    let (status, reserve) = get(
        &mut conn,
        &ctx,
        "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31",
    );
    assert_eq!(status, 200, "{reserve}");
    let exact = &reserve["exactFields"];
    assert_eq!(exact["salaryGross"], 3000000);
    assert_eq!(exact["salaryIncome"], 2020000);
    assert_eq!(exact["combinedIncome"], 2020000);
    assert_eq!(exact["salarySocialInsuranceAdded"], 0);
    assert_eq!(exact["withholdingCredit"], 10000);
    assert_eq!(
        exact["incomeTaxBalance"].as_i64().unwrap(),
        exact["incomeTaxTotal"].as_i64().unwrap() - 10000
    );
    assert_eq!(summary["warnings"].as_array().unwrap().len(), 1);
}

#[test]
fn sidejob_payroll_social_insurance_distinguishes_reported_overlap_from_distinct_payments() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, true, false);
    let (status, slip) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Synthetic",
            "grossSalary": 3000000,
            "socialInsurancePaid": 120000,
        }),
    );
    assert_eq!(status, 201, "{slip}");
    let (status, deduction) = post(
        &mut conn,
        &ctx,
        "/api/tax-reserve/deductions",
        json!({
            "fiscalYear": 2026,
            "deductionType": "health_ins",
            "label": "Synthetic national health premiums",
            "paidAmount": 120000,
        }),
    );
    assert_eq!(status, 201, "{deduction}");

    let endpoint = "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31";
    let (status, default) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{default}");
    assert_eq!(default["exactFields"]["salarySocialInsuranceAdded"], 0);
    let default_deductions = default["exactFields"]["totalDeductions"].as_i64().unwrap();
    for (overlap, expected_added) in [(0, 120000), (60000, 60000), (120000, 0)] {
        let (status, estimate) = get(
            &mut conn,
            &ctx,
            &format!("{endpoint}&salarySlipSocialInsuranceOverlap={overlap}"),
        );
        assert_eq!(status, 200, "{estimate}");
        assert_eq!(
            estimate["exactFields"]["salarySocialInsuranceAdded"],
            expected_added
        );
        assert_eq!(
            estimate["exactFields"]["totalDeductions"],
            default_deductions + expected_added
        );
    }
    for invalid in ["-1", "120001"] {
        let (status, rejected) = get(
            &mut conn,
            &ctx,
            &format!("{endpoint}&salarySlipSocialInsuranceOverlap={invalid}"),
        );
        assert_eq!(status, 400, "{rejected}");
    }
}

#[test]
fn sidejob_payroll_persists_after_disable_but_summary_zero() {
    let (_dir, ctx, mut conn) = setup!();
    let profile_id = make_profile(&mut conn, &ctx, true, false);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Acme",
            "grossSalary": 600000,
        }),
    );
    assert_eq!(status, 201, "{body}");

    let (status, _) = put(
        &mut conn,
        &ctx,
        &format!("/api/profile/{}", profile_id),
        json!({"sideJobEnabled": false}),
    );
    assert_eq!(status, 200);

    let (status, summary) = get(&mut conn, &ctx, "/api/sidejob-payroll/summary?year=2026");
    assert_eq!(status, 200);
    assert_eq!(summary["salaryIncome"], json!(0));
    assert_eq!(summary["salaryGross"], json!(0));
    let (status, rows) = get(&mut conn, &ctx, "/api/salary-withholding-slips?year=2026");
    assert_eq!(status, 200, "{rows}");
    assert_eq!(rows, json!([]));

    let (status, body) = put(
        &mut conn,
        &ctx,
        &format!("/api/profile/{profile_id}"),
        json!({"sideJobEnabled": true}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, rows) = get(&mut conn, &ctx, "/api/salary-withholding-slips?year=2026");
    assert_eq!(status, 200, "{rows}");
    assert_eq!(rows.as_array().unwrap().len(), 1);
}

#[test]
fn sidejob_payroll_worker_and_payment_lifecycle_with_agenda_alert() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);

    let (status, worker) = post(
        &mut conn,
        &ctx,
        "/api/payroll-workers",
        json!({
            "name": "Taro",
            "workerType": "employee",
            "specialPaymentDeliveryEnabled": true,
            "hiredOn": "2025-01-01",
        }),
    );
    assert_eq!(status, 201, "{:?}", worker);
    let worker_id = worker["id"].as_i64().unwrap();

    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        json!({
            "workerId": worker_id,
            "fiscalYear": 2026,
            "payMonth": "2026-06",
            "paidOn": "2026-06-30",
            "grossPay": 100000,
            "nonTaxableCommute": 5000,
            "incomeTaxWithheld": 720,
            "netPay": 99280,
            "withholdingRemittancePeriod": "special_h1",
        }),
    );
    assert_eq!(status, 201, "{:?}", payment);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        json!({
            "workerId": worker_id,
            "fiscalYear": 2026,
            "payMonth": "2026-06",
            "paidOn": "2026-06-30",
            "grossPay": 100000,
            "nonTaxableCommute": 5000,
            "incomeTaxWithheld": 720,
            "netPay": 400,
            "withholdingRemittancePeriod": "special_h1",
        }),
    );
    assert_eq!(status, 400);

    let (status, payments) = get(&mut conn, &ctx, "/api/payroll-payments?year=2026");
    assert_eq!(status, 200);
    assert_eq!(payments.as_array().unwrap().len(), 1);

    let (status, agenda) = get(&mut conn, &ctx, "/api/agenda?today=2026-07-01");
    assert_eq!(status, 200, "{:?}", agenda);
    let items = agenda["alerts"].as_array().unwrap();
    let found = items.iter().any(|it| {
        it["kind"] == json!("payroll_withholding")
            && it["dueDate"]
                .as_str()
                .map(|d| d.starts_with("2026-07-10"))
                .unwrap_or(false)
    });
    assert!(found, "payroll_withholding alert not found: {:?}", agenda);
}

#[test]
fn sidejob_payroll_filing_counts_unadjusted_pay_in_the_200k_boundary() {
    let (_dir, ctx, mut conn) = setup!();
    let profile_id = make_profile(&mut conn, &ctx, true, false);
    let (status, profile) = put(
        &mut conn,
        &ctx,
        &format!("/api/profile/{profile_id}"),
        json!({"blueDeductionTier": 0}),
    );
    assert_eq!(status, 200, "{profile}");
    let (status, sale) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({
            "orderNo": "Synthetic-2026-01",
            "orderedAt": "2026-04-10",
            "channel": "direct",
            "subtotalTaxIncluded": 100000,
            "paymentStatus": "paid",
        }),
    );
    assert_eq!(status, 201, "{sale}");

    let (status, adjusted) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Synthetic main",
            "grossSalary": 3000000,
            "yearEndAdjusted": true,
        }),
    );
    assert_eq!(status, 201, "{adjusted}");
    let (status, additional) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Synthetic secondary",
            "grossSalary": 100000,
            "yearEndAdjusted": false,
        }),
    );
    assert_eq!(status, 201, "{additional}");

    let endpoint = "/api/sidejob-payroll/summary?year=2026&asOf=2026-12-31";
    let (status, summary) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{summary}");
    let filing = &summary["filing"];
    assert_eq!(filing["nonSalaryIncome"], 100000);
    assert_eq!(filing["filingThreshold"], 200000);
    assert_eq!(filing["liableSum"], 200000);
    assert_eq!(filing["status"], "possible_exemption");
    assert_eq!(filing["residentTaxWarning"], true);

    let additional_id = additional["id"].as_i64().unwrap();
    let (status, updated) = put(
        &mut conn,
        &ctx,
        &format!("/api/salary-withholding-slips/{additional_id}"),
        json!({"grossSalary": 100001}),
    );
    assert_eq!(status, 200, "{updated}");
    let (status, summary) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["filing"]["liableSum"], 200001);
    assert_eq!(summary["filing"]["status"], "filing_likely_required");
}

#[test]
fn sidejob_payroll_filing_boundary_excludes_blue_deduction_that_requires_filing() {
    let (_dir, ctx, mut conn) = setup!();
    let profile_id = make_profile(&mut conn, &ctx, true, false);
    let (status, profile) = put(
        &mut conn,
        &ctx,
        &format!("/api/profile/{profile_id}"),
        json!({"blueDeductionTier": 650000}),
    );
    assert_eq!(status, 200, "{profile}");
    let (status, slip) = post(
        &mut conn,
        &ctx,
        "/api/salary-withholding-slips",
        json!({
            "fiscalYear": 2026,
            "employerName": "Synthetic employer",
            "grossSalary": 3000000,
            "yearEndAdjusted": true,
        }),
    );
    assert_eq!(status, 201, "{slip}");

    for (order_no, incremental_sale, profit, filing_base, expected_status) in [
        (
            "Synthetic-2026-01",
            300000,
            300000,
            200000,
            "possible_exemption",
        ),
        (
            "Synthetic-2026-02",
            1,
            300001,
            200001,
            "filing_likely_required",
        ),
    ] {
        let (status, sale) = post(
            &mut conn,
            &ctx,
            "/api/sales",
            json!({
                "orderNo": order_no,
                "orderedAt": "2026-04-10",
                "channel": "direct",
                "subtotalTaxIncluded": incremental_sale,
                "paymentStatus": "paid",
            }),
        );
        assert_eq!(status, 201, "{sale}");
        let (status, estimate) = get(
            &mut conn,
            &ctx,
            "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31",
        );
        assert_eq!(status, 200, "{estimate}");
        assert_eq!(estimate["exactFields"]["profitBeforeBlue"], profit);
        assert_eq!(estimate["exactFields"]["blueDeductionApplied"], profit);
        assert_eq!(estimate["exactFields"]["businessIncome"], 0);
        let filing = &estimate["sideJobFiling"];
        assert_eq!(filing["nonSalaryIncome"], filing_base);
        assert_eq!(filing["liableSum"], filing_base);
        assert_eq!(filing["status"], expected_status);
        assert_eq!(filing["residentTaxWarning"], filing_base == 200000);
    }
}

fn family_worker(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    notification: Option<&str>,
) -> i64 {
    let (status, worker) = post(
        conn,
        ctx,
        "/api/payroll-workers",
        json!({
            "name": "Synthetic relative",
            "workerType": "blue_family",
            "hiredOn": "2025-01-01",
            "blueFamilyNotificationFiledOn": notification,
            "blueFamilyEligibilityConfirmed": true,
        }),
    );
    assert_eq!(status, 201, "{worker}");
    worker["id"].as_i64().unwrap()
}

fn family_payment(worker_id: i64) -> Value {
    json!({
        "workerId": worker_id,
        "fiscalYear": 2026,
        "paidOn": "2026-04-30",
        "payMonth": "2026-04",
        "grossPay": 100000,
    })
}

#[test]
fn sidejob_payroll_spouse_deduction_can_link_and_unlink_on_update() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, Some("2026-02-01"));
    let (status, deduction) = post(
        &mut conn,
        &ctx,
        "/api/tax-reserve/deductions",
        json!({
            "fiscalYear": 2026,
            "deductionType": "spouse",
            "label": "Synthetic spouse",
            "paidAmount": 380000,
        }),
    );
    assert_eq!(status, 201, "{deduction}");
    let deduction_id = deduction["id"].as_i64().unwrap();
    let endpoint = format!("/api/tax-reserve/deductions/{deduction_id}");
    let (status, linked) = put(
        &mut conn,
        &ctx,
        &endpoint,
        json!({"payrollWorkerId": worker_id}),
    );
    assert_eq!(status, 200, "{linked}");
    assert_eq!(linked["payrollWorkerId"], worker_id);
    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        family_payment(worker_id),
    );
    assert_eq!(status, 409, "{payment}");

    let (status, unlinked) = put(&mut conn, &ctx, &endpoint, json!({"payrollWorkerId": null}));
    assert_eq!(status, 200, "{unlinked}");
    assert_eq!(unlinked["payrollWorkerId"], Value::Null);
    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        family_payment(worker_id),
    );
    assert_eq!(status, 201, "{payment}");
    let (status, rejected) = put(
        &mut conn,
        &ctx,
        &endpoint,
        json!({"payrollWorkerId": worker_id}),
    );
    assert_eq!(status, 409, "{rejected}");
}

#[test]
fn sidejob_payroll_disabled_deduction_writes_cannot_create_a_conflict() {
    let (_dir, ctx, mut conn) = setup!();
    let profile_id = make_profile(&mut conn, &ctx, false, true);
    let profile = format!("/api/profile/{profile_id}");
    let worker_id = family_worker(&mut conn, &ctx, Some("2026-02-01"));
    let deductions = "/api/tax-reserve/deductions";
    let deduction_body = json!({
        "fiscalYear": 2026,
        "deductionType": "dependent",
        "label": "Synthetic dependent",
        "paidAmount": 0,
        "payrollWorkerId": worker_id,
    });
    let (status, deduction) = post(&mut conn, &ctx, deductions, deduction_body.clone());
    assert_eq!(status, 201, "{deduction}");
    let deduction_id = deduction["id"].as_i64().unwrap();
    let linked = format!("{deductions}/{deduction_id}");
    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        family_payment(worker_id),
    );
    assert_eq!(status, 201, "{payment}");

    let (status, disabled) = put(&mut conn, &ctx, &profile, json!({"payrollEnabled": false}));
    assert_eq!(status, 200, "{disabled}");
    let estimate = "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31";
    let (status, off) = get(&mut conn, &ctx, estimate);
    assert_eq!(status, 200, "{off}");
    assert_eq!(off["exactFields"]["senjushaSalary"], 0);

    let (status, rejected_update) = put(&mut conn, &ctx, &linked, json!({"paidAmount": 380000}));
    assert_eq!(status, 409, "{rejected_update}");
    let mut positive = deduction_body;
    positive["paidAmount"] = json!(380000);
    let (status, rejected_create) = post(&mut conn, &ctx, deductions, positive);
    assert_eq!(status, 409, "{rejected_create}");

    let (status, unchanged) = get(&mut conn, &ctx, &linked);
    assert_eq!(status, 200, "{unchanged}");
    assert_eq!(unchanged["paidAmount"], 0);
    assert_eq!(unchanged["payrollWorkerId"], worker_id);
    let (status, enabled) = put(&mut conn, &ctx, &profile, json!({"payrollEnabled": true}));
    assert_eq!(status, 200, "{enabled}");
    let (status, on) = get(&mut conn, &ctx, estimate);
    assert_eq!(status, 200, "{on}");
    assert_eq!(on["exactFields"]["senjushaSalary"], 100000);
}

#[test]
fn sidejob_payroll_linked_family_expense_is_counted_once_and_requires_eligibility() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, None);
    let (status, expense) = post(
        &mut conn,
        &ctx,
        "/api/expenses",
        json!({
            "spentAt": "2026-04-30",
            "category": "other",
            "amountTaxIncluded": 100000,
        }),
    );
    assert_eq!(status, 201, "{expense}");
    let mut body = family_payment(worker_id);
    body["expenseId"] = expense["id"].clone();
    let (status, payment) = post(&mut conn, &ctx, "/api/payroll-payments", body);
    assert_eq!(status, 201, "{payment}");

    let endpoint = "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31";
    let (status, estimate) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{estimate}");
    assert_eq!(estimate["exactFields"]["senjushaSalary"], 0);
    assert_eq!(estimate["exactFields"]["projectedExpenses"], 0);
    assert!(!estimate["optionalModuleWarnings"]
        .as_array()
        .unwrap()
        .is_empty());

    let (status, worker) = put(
        &mut conn,
        &ctx,
        &format!("/api/payroll-workers/{worker_id}"),
        json!({"blueFamilyNotificationFiledOn": "2026-02-01"}),
    );
    assert_eq!(status, 200, "{worker}");
    let (status, estimate) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{estimate}");
    assert_eq!(estimate["exactFields"]["senjushaSalary"], 100000);
    assert_eq!(estimate["exactFields"]["projectedExpenses"], 0);
    assert_eq!(estimate["exactFields"]["profitBeforeBlue"], -100000);
}

#[test]
fn sidejob_payroll_linked_family_expense_cannot_move_to_a_different_fiscal_year() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, Some("2026-02-01"));
    let mut new_expense = |date| {
        let (status, expense) = post(
            &mut conn,
            &ctx,
            "/api/expenses",
            json!({"spentAt": date, "category": "other", "amountTaxIncluded": 100000}),
        );
        assert_eq!(status, 201, "{expense}");
        expense["id"].as_i64().unwrap()
    };
    let previous_year_expense = new_expense("2025-12-31");
    let same_year_expense = new_expense("2026-04-30");
    let payments = "/api/payroll-payments";
    let mut body = family_payment(worker_id);
    body["expenseId"] = json!(previous_year_expense);
    let (status, rejected) = post(&mut conn, &ctx, payments, body.clone());
    assert!(matches!(status, 400 | 409), "{status} {rejected}");

    body["expenseId"] = json!(same_year_expense);
    let (status, payment) = post(&mut conn, &ctx, payments, body);
    assert_eq!(status, 201, "{payment}");
    let payment_id = payment["id"].as_i64().unwrap();
    let endpoint = format!("{payments}/{payment_id}");
    let (status, rejected) = put(
        &mut conn,
        &ctx,
        &endpoint,
        json!({"expenseId": previous_year_expense}),
    );
    assert!(matches!(status, 400 | 409), "{status} {rejected}");

    let expense = format!("/api/expenses/{same_year_expense}");
    let (status, rejected) = put(&mut conn, &ctx, &expense, json!({"spentAt": "2025-12-31"}));
    assert!(matches!(status, 400 | 409), "{status} {rejected}");
    let (status, unchanged) = get(&mut conn, &ctx, &expense);
    assert_eq!(status, 200, "{unchanged}");
    assert_eq!(unchanged["spentAt"], "2026-04-30");
    let (status, unchanged) = get(&mut conn, &ctx, &endpoint);
    assert_eq!(status, 200, "{unchanged}");
    assert_eq!(unchanged["expenseId"], same_year_expense);
}

#[test]
fn sidejob_payroll_year_end_reminder_stops_at_recorded_termination() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let mut employee = |name, terminated_on| {
        let (status, worker) = post(
            &mut conn,
            &ctx,
            "/api/payroll-workers",
            json!({
                "name": name, "workerType": "employee", "withholdingColumn": "kou",
                "hiredOn": "2026-01-01", "terminatedOn": terminated_on, "isActive": true,
            }),
        );
        assert_eq!(status, 201, "{worker}");
        worker["id"].as_i64().unwrap()
    };
    let retired = employee("Synthetic retired", Some("2026-06-30"));
    let current = employee("Synthetic current", None);
    let (status, agenda) = get(&mut conn, &ctx, "/api/agenda?today=2026-11-30");
    assert_eq!(status, 200, "{agenda}");
    let year_end_worker_ids: Vec<_> = agenda["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "payroll_year_end")
        .filter_map(|row| row["ref"]["workerId"].as_i64())
        .collect();
    assert!(year_end_worker_ids.contains(&current), "{agenda}");
    assert!(!year_end_worker_ids.contains(&retired), "{agenda}");
}

#[test]
fn sidejob_payroll_salary_income_discards_fractional_yen_after_calculation() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, true, false);
    for year in [2025, 2026] {
        let (status, slip) = post(
            &mut conn,
            &ctx,
            "/api/salary-withholding-slips",
            json!({"fiscalYear": year, "employerName": "Synthetic", "grossSalary": 6600001}),
        );
        assert_eq!(status, 201, "{slip}");
        let (status, summary) = get(
            &mut conn,
            &ctx,
            &format!("/api/sidejob-payroll/summary?year={year}"),
        );
        assert_eq!(status, 200, "{summary}");
        assert_eq!(summary["salaryIncome"], 4840000, "{year} {summary}");
    }
}

#[test]
fn sidejob_payroll_monthly_holiday_special_h2_and_prior_year_are_distinct() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, Some("2025-02-01"));
    let mut pay = |date: &str, year: i32, period: &str| {
        post(
            &mut conn,
            &ctx,
            "/api/payroll-payments",
            json!({
                "workerId": worker_id, "fiscalYear": year, "paidOn": date,
                "payMonth": &date[..7], "grossPay": 100000, "incomeTaxWithheld": 720,
                "withholdingRemittancePeriod": period,
            }),
        )
    };
    let (status, prior) = pay("2025-12-25", 2025, "monthly");
    assert_eq!(status, 201, "{prior}");
    let (status, unapproved) = pay("2026-12-25", 2026, "special_h2");
    assert_eq!(status, 400, "{unapproved}");
    let (status, monthly) = pay("2026-12-25", 2026, "monthly");
    assert_eq!(status, 201, "{monthly}");
    let (status, worker) = put(
        &mut conn,
        &ctx,
        &format!("/api/payroll-workers/{worker_id}"),
        json!({"specialPaymentDeliveryEnabled": true}),
    );
    assert_eq!(status, 200, "{worker}");
    let (status, special) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        json!({
            "workerId": worker_id, "fiscalYear": 2026, "paidOn": "2026-12-26",
            "payMonth": "2026-12", "grossPay": 100000, "incomeTaxWithheld": 720,
            "withholdingRemittancePeriod": "special_h2",
        }),
    );
    assert_eq!(status, 201, "{special}");

    let (status, summary) = get(
        &mut conn,
        &ctx,
        "/api/sidejob-payroll/summary?year=2026&asOf=2026-12-31",
    );
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["payrollPaidGross"], 200000);
    let due = summary["remittances"].as_array().unwrap();
    assert_eq!(due.len(), 2);
    assert_eq!(due[0]["dueDate"], "2027-01-12");
    assert_eq!(due[0]["period"], "monthly");
    assert_eq!(due[0]["amount"], 720);
    assert_eq!(due[1]["dueDate"], "2027-01-20");
    assert_eq!(due[1]["period"], "special_h2");
    assert_eq!(due[1]["amount"], 720);

    let (status, agenda) = get(&mut conn, &ctx, "/api/agenda?today=2026-12-31");
    assert_eq!(status, 200, "{agenda}");
    let alerts = agenda["alerts"].as_array().unwrap();
    assert!(alerts
        .iter()
        .any(|row| row["kind"] == "payroll_year_end" && row["dueDate"] == "2026-12-31"));
    assert!(alerts
        .iter()
        .any(|row| row["kind"] == "payroll_salary_report" && row["dueDate"] == "2027-02-01"));
}

#[test]
fn sidejob_payroll_manual_family_salary_only_conflicts_when_payroll_is_in_use() {
    let (_dir, ctx, mut conn) = setup!();
    let profile_id = make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, Some("2026-02-01"));
    let endpoint = "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&senjushaSalary=42000";
    let (status, estimate) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{estimate}");
    assert_eq!(estimate["exactFields"]["senjushaSalary"], 42000);

    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        family_payment(worker_id),
    );
    assert_eq!(status, 201, "{payment}");
    let (status, estimate) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 400, "{estimate}");

    let (status, profile) = put(
        &mut conn,
        &ctx,
        &format!("/api/profile/{profile_id}"),
        json!({"payrollEnabled": false}),
    );
    assert_eq!(status, 200, "{profile}");
    let (status, estimate) = get(&mut conn, &ctx, endpoint);
    assert_eq!(status, 200, "{estimate}");
    assert_eq!(estimate["exactFields"]["senjushaSalary"], 42000);
    assert_eq!(estimate["exactFields"]["payrollPaidGross"], 0);
    let (status, agenda) = get(&mut conn, &ctx, "/api/agenda?today=2026-12-31");
    assert_eq!(status, 200, "{agenda}");
    assert!(agenda["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| { !row["kind"].as_str().unwrap().starts_with("payroll_") }));
}

#[test]
fn sidejob_payroll_payment_records_audit_and_preserves_replaced_values() {
    let (_dir, ctx, mut conn) = setup!();
    make_profile(&mut conn, &ctx, false, true);
    let worker_id = family_worker(&mut conn, &ctx, Some("2026-02-01"));
    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payroll-payments",
        family_payment(worker_id),
    );
    assert_eq!(status, 201, "{payment}");
    let payment_id = payment["id"].as_i64().unwrap();
    let endpoint = format!("/api/payroll-payments/{payment_id}");
    let (status, updated) = put(&mut conn, &ctx, &endpoint, json!({"grossPay": 120000}));
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["netPay"], 120000);
    let deleted = dispatch(&mut conn, &ctx, "DELETE", &endpoint, None);
    assert_eq!(deleted.status, 204, "{}", deleted.body);
    let (status, _) = get(&mut conn, &ctx, &endpoint);
    assert_eq!(status, 404);

    let entries = free_worker_core::audit::list_audit(&conn, &Default::default()).unwrap();
    let mut payment_entries = entries
        .iter()
        .filter(|row| row.entity_type == "payroll_payments");
    let delete = payment_entries.next().unwrap();
    let update = payment_entries.next().unwrap();
    let create = payment_entries.next().unwrap();
    assert!(payment_entries.next().is_none());
    assert_eq!(delete.action, "delete");
    assert_eq!(update.action, "update");
    assert_eq!(create.action, "create");

    let backups = entries
        .iter()
        .filter(|row| row.entity_type == "row_backup")
        .map(|row| {
            conn.query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                [row.entity_id.as_deref()],
                |row| {
                    let record: String = row.get(0)?;
                    Ok(serde_json::from_str::<Value>(&record).unwrap())
                },
            )
            .unwrap()["grossPay"]
                .as_i64()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(backups, vec![120000, 100000]);
}
