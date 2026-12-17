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
fn del(conn: &mut rusqlite::Connection, ctx: &RouterContext, path: &str) -> u16 {
    dispatch(conn, ctx, "DELETE", path, None).status
}

fn vendor(conn: &mut rusqlite::Connection, ctx: &RouterContext, name: &str, cat: &str) -> i64 {
    let (status, body) = post(
        conn,
        ctx,
        "/api/vendors",
        json!({
            "name": name, "isIndividual": true, "withholdingCategory": cat
        }),
    );
    assert_eq!(status, 201, "{body}");
    body["id"].as_i64().unwrap()
}

fn order(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    vendor_id: i64,
    order_no: &str,
    gross: i64,
    wh: i64,
    confirmed: Option<&str>,
    reportable: Option<i64>,
    status: &str,
    paid_on: Option<&str>,
) -> Value {
    let mut b = json!({
        "orderNo": order_no, "vendorId": vendor_id, "title": "テスト業務",
        "orderedOn": confirmed.filter(|day| *day < "2026-01-01").unwrap_or("2026-01-01"),
        "dueDate": "2026-12-31",
        "grossAmount": gross, "withholdingTax": wh, "status": status
    });
    if let Some(c) = confirmed {
        b["obligationConfirmedOn"] = json!(c);
    }
    if let Some(r) = reportable {
        b["reportableReward"] = json!(r);
    }
    if let Some(p) = paid_on {
        b["paidOn"] = json!(p);
    }
    let (st, body) = post(conn, ctx, "/api/subcontract-orders", b);
    assert_eq!(st, 201, "{body}");
    body
}

fn customer(conn: &mut rusqlite::Connection, ctx: &RouterContext, name: &str) -> i64 {
    let (st, body) = post(conn, ctx, "/api/customers", json!({ "displayName": name }));
    assert_eq!(st, 201, "{body}");
    body["id"].as_i64().unwrap()
}

fn sale(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_no: &str,
    ordered_at: &str,
    subtotal: i64,
    wh: i64,
    customer_id: i64,
) -> Value {
    let (st, body) = post(
        conn,
        ctx,
        "/api/sales",
        json!({
            "orderNo": order_no, "orderedAt": ordered_at, "subtotalTaxIncluded": subtotal,
            "withholdingTax": wh, "customerId": customer_id, "channel": "direct"
        }),
    );
    assert_eq!(st, 201, "{body}");
    body
}

#[test]
fn shiharai_chosho_confirmed_basis_includes_unpaid_excludes_paid_only() {
    let (_dir, ctx, mut conn) = setup!();
    let v = vendor(&mut conn, &ctx, "甲野太郎", "general_204");
    order(
        &mut conn,
        &ctx,
        v,
        "O-1",
        60000,
        6126,
        Some("2026-12-31"),
        Some(60000),
        "ordered",
        None,
    );
    order(
        &mut conn,
        &ctx,
        v,
        "O-2",
        30000,
        0,
        None,
        None,
        "paid",
        Some("2026-04-01"),
    );

    let (st, body) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026",
    );
    assert_eq!(st, 200);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["vendorId"].as_i64().unwrap(), v);
    assert_eq!(rows[0]["orderCount"].as_i64().unwrap(), 1);
    assert_eq!(rows[0]["subject"], true);
    assert_eq!(rows[0]["unpaidAmount"], 60_000);
    assert_eq!(rows[0]["uncollectedTax"], 6_126);
    assert_eq!(body["missing"]["confirmedOnNull"], 1);
    assert_eq!(body["missing"]["reportableRewardNull"], 1);
    assert_eq!(body["totals"]["unclassifiedCount"], 1);
}

#[test]
fn shiharai_chosho_cash_basis_subject_not_applicable() {
    let (_dir, ctx, mut conn) = setup!();
    let v = vendor(&mut conn, &ctx, "乙川花子", "professional_tokurei");
    order(
        &mut conn,
        &ctx,
        v,
        "O-3",
        80000,
        7656,
        Some("2025-12-01"),
        Some(80_000),
        "paid",
        Some("2026-01-15"),
    );

    order(
        &mut conn,
        &ctx,
        v,
        "O-3-unknown",
        80_000,
        0,
        None,
        None,
        "paid",
        Some("2026-01-20"),
    );
    let (st, body) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026&basis=cash",
    );
    assert_eq!(st, 200);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["totalAmount"], 80_000);
    assert_eq!(rows[0]["unpaidAmount"], 0);
    assert!(rows[0]["subject"].is_null());
    assert!(body["totals"]["subjectCount"].is_null());
    assert!(body["totalsTable"].is_null());
    assert!(body["label"].as_str().unwrap().contains("参考"));
    assert_eq!(body["missing"]["reportableRewardNull"].as_i64().unwrap(), 1);
}

#[test]
fn shiharai_chosho_vendor_category_change_keeps_old_orders_grouped_historically() {
    let (_dir, ctx, mut conn) = setup!();
    let v = vendor(&mut conn, &ctx, "丙山次郎", "general_204");
    order(
        &mut conn,
        &ctx,
        v,
        "O-4",
        20000,
        2042,
        Some("2026-02-01"),
        Some(20000),
        "ordered",
        None,
    );

    let (st, _) = put(
        &mut conn,
        &ctx,
        &format!("/api/vendors/{}", v),
        json!({
            "name": "丙山次郎", "isIndividual": true, "withholdingCategory": "professional_tokurei"
        }),
    );
    assert_eq!(st, 200);

    order(
        &mut conn,
        &ctx,
        v,
        "O-5",
        90000,
        8609,
        Some("2026-05-01"),
        Some(90000),
        "ordered",
        None,
    );

    let (st, body) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026",
    );
    assert_eq!(st, 200);
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let cats: Vec<&str> = rows
        .iter()
        .map(|r| r["withholdingCategory"].as_str().unwrap())
        .collect();
    assert!(cats.contains(&"general_204"));
    assert!(cats.contains(&"professional_tokurei"));
    assert_eq!(
        body["totalsTable"],
        json!([
            {
                "withholdingCategory":"general_204",
                "overall":{"recipientCount":1,"totalAmount":20_000,"withholdingTax":2_042},
                "aboveThreshold":{"recipientCount":0,"totalAmount":0,"withholdingTax":0}
            },
            {
                "withholdingCategory":"professional_tokurei",
                "overall":{"recipientCount":1,"totalAmount":90_000,"withholdingTax":8_609},
                "aboveThreshold":{"recipientCount":1,"totalAmount":90_000,"withholdingTax":8_609}
            }
        ])
    );
}

#[test]
fn shiharai_chosho_invalid_year_returns_400() {
    let (_dir, ctx, mut conn) = setup!();
    let (st, _) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=20266",
    );
    assert_eq!(st, 400);
}

#[test]
fn shiharai_chosho_as_of_outside_year_is_invalid() {
    let (_dir, ctx, mut conn) = setup!();
    let (st, _) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026&asOf=2027-06-30",
    );
    assert_eq!(st, 400);
}

#[test]
fn shiharai_chosho_subject_threshold_is_exclusive_fifty_thousand() {
    let (_dir, ctx, mut conn) = setup!();
    let v = vendor(&mut conn, &ctx, "境界商店", "general_204");
    order(
        &mut conn,
        &ctx,
        v,
        "O-6",
        50000,
        0,
        Some("2026-01-05"),
        Some(50000),
        "ordered",
        None,
    );

    let (st, body) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026",
    );
    assert_eq!(st, 200);
    assert_eq!(body["rows"][0]["subject"].as_bool().unwrap(), false);
}

#[test]
fn shiharai_chosho_csv_has_bom_crlf_formula_guard_no_my_number() {
    let (_dir, ctx, mut conn) = setup!();
    let v = vendor(&mut conn, &ctx, "=SUM(\"A1\")", "general_204");
    order(
        &mut conn,
        &ctx,
        v,
        "O-7",
        60000,
        6126,
        Some("2026-01-05"),
        Some(60000),
        "ordered",
        None,
    );

    let (st, body) = get(
        &mut conn,
        &ctx,
        "/api/subcontract-orders/shiharai-chosho?year=2026&format=csv",
    );
    assert_eq!(st, 200);
    let text = body
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| body["content"].as_str().unwrap_or("").to_string());
    assert!(text.starts_with('\u{feff}'));
    assert!(text.contains("\r\n"));
    assert!(text.contains("\"'=SUM(\"\"A1\"\")\""));
    assert!(!text.contains("マイナンバー") && !text.contains("個人番号"));
    assert!(text.contains("提出準備用"));
    assert!(text.contains("源泉徴収義務"));
}

#[test]
fn shiharai_chosho_received_report_accrual_exact_match() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先A");
    sale(&mut conn, &ctx, "S-1", "2026-03-10", 100000, 10210, c);

    let (st, body) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先A", "customerId": c,
            "reportedGrossAmount": 100000, "reportedWithholdingTax": 10210
        }),
    );
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["liveStatus"], "matched");
    assert!(body["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("cash_missing")));
    assert_eq!(body["accrual"]["gross"].as_i64().unwrap(), 100000);
}

#[test]
fn shiharai_chosho_received_report_cash_only_prior_year_order() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先B");
    let sale_body = sale(&mut conn, &ctx, "S-2", "2025-12-20", 50000, 5105, c);
    let order_id = sale_body["id"].as_i64().unwrap();
    let (stp, _) = post(
        &mut conn,
        &ctx,
        "/api/payments",
        json!({
            "orderId": order_id, "paidOn": "2026-01-10", "amount": 44895, "withholdingApplied": 5105
        }),
    );
    assert_eq!(stp, 201);

    let (st, body) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先B", "customerId": c,
            "reportedGrossAmount": 50000, "reportedWithholdingTax": 5105
        }),
    );
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["cash"]["gross"], 50_000);
    assert_eq!(body["cash"]["withholding"], 5_105);
    assert_eq!(body["liveStatus"], "timing_diff_likely");
}

#[test]
fn shiharai_chosho_received_report_amount_discrepancy() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先C");
    sale(&mut conn, &ctx, "S-3", "2026-02-01", 80000, 8160, c);

    let (st, body) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先C", "customerId": c,
            "reportedGrossAmount": 70000, "reportedWithholdingTax": 7140
        }),
    );
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["liveStatus"].as_str().unwrap(), "discrepancy");
    assert!(!body["reasons"].as_array().unwrap().is_empty());
}

#[test]
fn shiharai_chosho_received_report_without_customer_id_is_pending_even_if_name_matches() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先D");
    sale(&mut conn, &ctx, "S-4", "2026-04-01", 60000, 6120, c);

    let (st, body) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先D",
            "reportedGrossAmount": 60000, "reportedWithholdingTax": 6120
        }),
    );
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["liveStatus"], "pending");
    assert!(body["customerId"].is_null());
}

#[test]
fn shiharai_chosho_received_report_manual_resolve_requires_note_and_sticks_until_edit() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先E");
    sale(&mut conn, &ctx, "S-5", "2026-05-01", 40000, 4080, c);

    let (st, _) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先E", "customerId": c,
            "reportedGrossAmount": 39000, "reportedWithholdingTax": 4080, "reconciliationStatus": "resolved"
        }),
    );
    assert_eq!(st, 400);

    let (st2, body2) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先E", "customerId": c,
            "reportedGrossAmount": 39000, "reportedWithholdingTax": 4080, "reconciliationStatus": "resolved", "note": "手数料差額確認済み"
        }),
    );
    assert_eq!(st2, 201, "{body2}");
    let id = body2["id"].as_i64().unwrap();
    assert_eq!(body2["reconciliationStatus"].as_str().unwrap(), "resolved");

    sale(&mut conn, &ctx, "S-5b", "2026-05-02", 1000, 100, c);
    let (st3, body3) = get(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports?year=2026",
    );
    assert_eq!(st3, 200);
    let row = body3
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(id))
        .unwrap();
    assert_eq!(row["reconciliationStatus"], "resolved");
    assert_eq!(row["staleResolution"], true);

    let (st4, body4) = put(
        &mut conn,
        &ctx,
        &format!("/api/received-withholding-reports/{}", id),
        json!({
            "fiscalYear": 2026, "payerName": "得意先E", "customerId": c,
            "reportedGrossAmount": 10000, "reportedWithholdingTax": 1021
        }),
    );
    assert_eq!(st4, 200);
    assert_eq!(body4["liveStatus"], "discrepancy");
    assert_eq!(body4["reconciliationStatus"], "discrepancy");
    assert_eq!(body4["staleResolution"], false);
}

#[test]
fn shiharai_chosho_received_report_invalid_withholding_rejected() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先F");
    let (st, _) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先F", "customerId": c,
            "reportedGrossAmount": 10000, "reportedWithholdingTax": 10001
        }),
    );
    assert_eq!(st, 400);
}

#[test]
fn shiharai_chosho_received_report_date_and_attachment_validation() {
    let (_dir, ctx, mut conn) = setup!();
    let mut request = json!({
        "fiscalYear": 2025, "payerName": "得意先G",
        "reportedGrossAmount": 30_000, "reportedWithholdingTax": 3_060,
        "receivedOn": "2100-01-01"
    });
    let (future, _) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        request.clone(),
    );
    assert_eq!(future, 400);

    request["receivedOn"] = json!("2026-01-01");
    request["attachmentId"] = json!(999);
    let (unknown_attachment, _) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        request.clone(),
    );
    assert_eq!(unknown_attachment, 400);

    conn.execute(
        "INSERT INTO attachments (file_path,label) VALUES (?1,?2)",
        ["synthetic-report.pdf", "合成報告"],
    )
    .unwrap();
    let attachment_id = conn.last_insert_rowid();
    request["attachmentId"] = json!(attachment_id);
    let (created, report) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        request,
    );
    assert_eq!(created, 201, "{report}");
    assert_eq!(report["attachmentId"], attachment_id);
    assert_eq!(report["receivedOn"], "2026-01-01");

    let path = format!("/api/received-withholding-reports/{}", report["id"]);
    assert_eq!(del(&mut conn, &ctx, &path), 204);
    assert_eq!(get(&mut conn, &ctx, &path).0, 404);
}

#[test]
fn shiharai_chosho_received_report_cash_basis_includes_fee_adjustment() {
    let (_dir, ctx, mut conn) = setup!();
    let c = customer(&mut conn, &ctx, "得意先H");
    let sale_body = sale(&mut conn, &ctx, "S-7", "2026-07-01", 100000, 10210, c);
    let order_id = sale_body["id"].as_i64().unwrap();
    let (stp, _) = post(
        &mut conn,
        &ctx,
        "/api/payments",
        json!({
            "orderId": order_id, "paidOn": "2026-07-20", "amount": 89290,
            "feeAmount": 500, "withholdingApplied": 10210
        }),
    );
    assert_eq!(stp, 201);

    let (st, body) = post(
        &mut conn,
        &ctx,
        "/api/received-withholding-reports",
        json!({
            "fiscalYear": 2026, "payerName": "得意先H", "customerId": c,
            "reportedGrossAmount": 100000, "reportedWithholdingTax": 10210
        }),
    );
    assert_eq!(st, 201, "{body}");
    assert_eq!(body["cash"]["gross"], 100_000);
    assert_eq!(body["cash"]["withholding"], 10_210);
}

const RECEIVED_REPORTS: &str = "/api/received-withholding-reports";
const OUTGOING_REPORT: &str = "/api/subcontract-orders/shiharai-chosho";

fn record_payment(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order: &Value,
    paid_on: &str,
) {
    let (status, body) = post(
        conn,
        ctx,
        "/api/payments",
        json!({
            "orderId":order["id"], "paidOn":paid_on, "amount":99_400,
            "feeAmount":600, "withholdingApplied":10_000
        }),
    );
    assert_eq!(status, 201, "{body}");
}

fn report(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    year: i32,
    customer_id: i64,
    gross: i64,
    withholding: i64,
) -> Value {
    let (status, body) = post(
        conn,
        ctx,
        RECEIVED_REPORTS,
        json!({
            "fiscalYear":year, "customerId":customer_id, "payerName":"合成支払者",
            "reportedGrossAmount":gross, "reportedWithholdingTax":withholding
        }),
    );
    assert_eq!(status, 201, "{body}");
    body
}

#[test]
fn shiharai_chosho_refund_flag_preserves_dated_amounts_and_discloses_unknown_refund() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    let order = sale(
        &mut conn,
        &ctx,
        "refund",
        "2025-12-10",
        110_000,
        10_000,
        customer_id,
    );
    record_payment(&mut conn, &ctx, &order, "2025-12-19");
    let before = report(&mut conn, &ctx, 2025, customer_id, 110_000, 10_000);
    assert_eq!(before["liveStatus"], "matched");

    let (status, body) = post(
        &mut conn,
        &ctx,
        &format!("/api/sales/{}/refund", order["id"]),
        json!({"status":"refunded"}),
    );
    assert_eq!(status, 200, "{body}");
    let (status, next) = get(
        &mut conn,
        &ctx,
        &format!("{RECEIVED_REPORTS}/{}", before["id"]),
    );
    assert_eq!(status, 200, "{next}");
    assert_eq!(
        next["accrual"],
        json!({"gross":110_000,"withholding":10_000})
    );
    assert_eq!(next["cash"], json!({"gross":110_000,"withholding":10_000}));
    assert_eq!(next["liveStatus"], "discrepancy");
    assert_eq!(next["limitations"], json!(["refunds_unquantified"]));
}

#[test]
fn shiharai_chosho_empty_cash_is_not_timing_evidence() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    sale(
        &mut conn,
        &ctx,
        "unpaid",
        "2025-12-10",
        110_000,
        10_000,
        customer_id,
    );
    let result = report(&mut conn, &ctx, 2025, customer_id, 0, 0);
    assert_eq!(result["liveStatus"], "discrepancy");
    assert!(result["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("cash_missing")));
}

#[test]
fn shiharai_chosho_resolved_delete_audit_has_original_evidence() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    sale(
        &mut conn,
        &ctx,
        "resolved",
        "2025-12-10",
        110_000,
        10_000,
        customer_id,
    );
    let created = report(&mut conn, &ctx, 2025, customer_id, 110_000, 10_000);
    let id = created["id"].as_i64().unwrap();
    let path = format!("{RECEIVED_REPORTS}/{id}");
    let (status, resolved) = put(
        &mut conn,
        &ctx,
        &path,
        json!({"reconciliationStatus":"resolved","note":"根拠を確認済み"}),
    );
    assert_eq!(status, 200, "{resolved}");
    let stored: String = conn
        .query_row(
            "SELECT resolved_comparison_json FROM received_withholding_reports WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();

    assert_eq!(del(&mut conn, &ctx, &path), 204);
    let preimage: String = conn
        .query_row(
            "SELECT before_json FROM audit_logs
          WHERE action='delete' AND entity_type='received_withholding_reports' AND entity_id=?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    let preimage: Value = serde_json::from_str(&preimage).unwrap();
    assert_eq!(preimage["resolvedComparisonJson"], stored);
    assert_eq!(preimage["reconciliationStatus"], "resolved");
    assert_eq!(preimage["resolvedAt"], resolved["resolvedAt"]);
}

#[test]
fn shiharai_chosho_last_supported_year_accepts_next_year_preparation() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, data) = get(
        &mut conn,
        &ctx,
        &format!("{OUTGOING_REPORT}?year=2100&preparedOn=2101-01-31"),
    );
    assert_eq!(status, 200, "{data}");
    assert_eq!(data["asOf"], "2100-12-31");
    assert_eq!(data["preparedOn"], "2101-01-31");
}

#[test]
fn shiharai_chosho_cancelled_order_keeps_posted_cash_separate_from_accrual() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    let order = sale(
        &mut conn,
        &ctx,
        "cancelled",
        "2025-12-10",
        110_000,
        10_000,
        customer_id,
    );
    record_payment(&mut conn, &ctx, &order, "2025-12-19");
    let (status, body) = post(
        &mut conn,
        &ctx,
        &format!("/api/sales/{}/payment", order["id"]),
        json!({"status":"cancelled"}),
    );
    assert_eq!(status, 200, "{body}");

    let result = report(&mut conn, &ctx, 2025, customer_id, 110_000, 10_000);
    assert_eq!(result["accrual"], json!({"gross":0,"withholding":0}));
    assert_eq!(
        result["cash"],
        json!({"gross":110_000,"withholding":10_000})
    );
    assert_eq!(
        result["limitations"],
        json!(["cancelled_with_posted_payment"])
    );
}

#[test]
fn shiharai_chosho_legacy_month_only_order_is_flagged_in_its_year() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    sale(
        &mut conn,
        &ctx,
        "legacy-month",
        "2025-01",
        110_000,
        10_000,
        customer_id,
    );
    let result = report(&mut conn, &ctx, 2025, customer_id, 0, 0);
    assert_eq!(result["liveStatus"], "discrepancy");
    assert!(result["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("ordered_date_incomplete")));
}

#[test]
fn shiharai_chosho_legacy_month_only_payment_is_not_valid_cash_evidence() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    let order = sale(
        &mut conn,
        &ctx,
        "legacy-payment",
        "2025-01-05",
        110_000,
        10_000,
        customer_id,
    );
    record_payment(&mut conn, &ctx, &order, "2026-01-19");
    let before = report(&mut conn, &ctx, 2026, customer_id, 110_000, 10_000);
    assert_eq!(before["liveStatus"], "timing_diff_likely");
    conn.execute(
        "UPDATE payment_records SET paid_on=?1 WHERE order_id=?2",
        rusqlite::params!["2026-01", order["id"].as_i64().unwrap()],
    )
    .unwrap();
    let (status, after) = get(
        &mut conn,
        &ctx,
        &format!("{RECEIVED_REPORTS}/{}", before["id"]),
    );
    assert_eq!(status, 200, "{after}");
    assert_eq!(after["liveStatus"], "discrepancy");
    assert!(after["cash"].is_null());
    assert_eq!(after["cashIncomplete"], true);
}

#[test]
fn shiharai_chosho_tax_difference_is_only_a_clue() {
    let (_dir, ctx, mut conn) = setup!();
    let customer_id = customer(&mut conn, &ctx, "合成支払者");
    let (status, order) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({
            "orderNo":"tax-difference","customerId":customer_id,"orderedAt":"2025-12-10",
            "subtotalTaxIncluded":110_000,"taxAmount":10_000,"withholdingTax":10_000,"channel":"direct"
        }),
    );
    assert_eq!(status, 201, "{order}");
    let result = report(&mut conn, &ctx, 2025, customer_id, 100_000, 10_000);
    assert_eq!(result["liveStatus"], "discrepancy");
    assert!(result["reasons"]
        .as_array()
        .unwrap()
        .contains(&json!("tax_excluded_likely")));
}

#[test]
fn shiharai_chosho_separate_tax_confirmation_cutoff_and_preparation_date() {
    let (_dir, ctx, mut conn) = setup!();
    let vendor_id = vendor(&mut conn, &ctx, "合成外注先", "general_204");
    for (order_no, confirmed, paid) in [
        ("accepted", "2025-12-31", "2026-01-15"),
        ("next-year", "2026-01-05", "2025-12-20"),
    ] {
        let (status, body) = post(
            &mut conn,
            &ctx,
            "/api/subcontract-orders",
            json!({
                "orderNo":order_no,"vendorId":vendor_id,"title":"原稿料","status":"paid",
                "orderedOn":"2025-12-01","dueDate":"2026-01-31","paidOn":paid,
                "obligationConfirmedOn":confirmed,"grossAmount":55_000,"taxAmount":5_000,
                "reportableReward":50_000,"withholdingTax":5_105
            }),
        );
        assert_eq!(status, 201, "{body}");
    }
    let (status, before) = get(
        &mut conn,
        &ctx,
        &format!("{OUTGOING_REPORT}?year=2025&asOf=2025-12-30"),
    );
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["rows"], json!([]));

    let (status, year_end) = get(&mut conn, &ctx, &format!("{OUTGOING_REPORT}?year=2025"));
    assert_eq!(status, 200, "{year_end}");
    assert_eq!(year_end["rows"][0]["orderCount"], 1);
    assert_eq!(year_end["rows"][0]["totalAmount"], 55_000);
    assert_eq!(year_end["rows"][0]["unpaidAmount"], 55_000);
    assert_eq!(year_end["rows"][0]["uncollectedTax"], 5_105);

    let (status, prepared) = get(
        &mut conn,
        &ctx,
        &format!("{OUTGOING_REPORT}?year=2025&preparedOn=2026-01-15&taxExcluded=true"),
    );
    assert_eq!(status, 200, "{prepared}");
    let first = &prepared["rows"][0];
    assert_eq!(first["totalAmount"], 50_000);
    assert_eq!(first["unpaidAmount"], 0);
    assert_eq!(first["uncollectedTax"], 0);
    assert_eq!(first["consumptionTax"], 5_000);
    assert_eq!(first["thresholdAmount"], 55_000);
    assert_eq!(first["subject"], true);
}
