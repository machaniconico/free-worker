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

fn account_body(
    name: &str,
    kind: &str,
    opening: i64,
    as_of: &str,
    buffer: i64,
    active: bool,
) -> Value {
    json!({"name": name, "accountType": kind, "openingBalance": opening, "balanceAsOf": as_of,
           "safetyBufferAmount": buffer, "isActive": active})
}
fn schedule_body(
    acct: Option<i64>,
    dir: &str,
    cat: &str,
    title: &str,
    date: &str,
    amount: i64,
    rec: &str,
    status: &str,
) -> Value {
    json!({"cashAccountId": acct, "direction": dir, "category": cat, "title": title,
           "expectedDate": date, "amount": amount, "recurrence": rec, "status": status})
}

#[test]
fn cashflow_accounts_crud_create_list_get_put_delete() {
    let (_d, ctx, mut conn) = setup!();
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("メイン銀行", "bank", 1_000_000, "2026-11-15", 100_000, true),
    );
    assert_eq!(s, 201);
    let id = b["id"].as_i64().unwrap();

    let (s, b) = get(&mut conn, &ctx, "/api/cashflow/accounts");
    assert_eq!(s, 200);
    assert!(b.as_array().unwrap().iter().any(|a| a["id"] == id));

    let (s, b) = get(&mut conn, &ctx, &format!("/api/cashflow/accounts/{id}"));
    assert_eq!(s, 200);
    assert_eq!(b["name"], "メイン銀行");

    let (s, b) = put(
        &mut conn,
        &ctx,
        &format!("/api/cashflow/accounts/{id}"),
        account_body(
            "メイン銀行2",
            "bank",
            1_000_000,
            "2026-11-15",
            120_000,
            true,
        ),
    );
    assert_eq!(s, 200);
    assert_eq!(b["name"], "メイン銀行2");

    let s = del(&mut conn, &ctx, &format!("/api/cashflow/accounts/{id}"));
    assert_eq!(s, 204);
    let (s, _) = get(&mut conn, &ctx, &format!("/api/cashflow/accounts/{id}"));
    assert_eq!(s, 404);
}

#[test]
fn cashflow_schedules_crud_create_list_get_put_delete() {
    let (_d, ctx, mut conn) = setup!();
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "rent",
            "家賃",
            "2026-12-01",
            80_000,
            "once",
            "planned",
        ),
    );
    assert_eq!(s, 201);
    let id = b["id"].as_i64().unwrap();

    let (s, b) = get(&mut conn, &ctx, "/api/cashflow/schedules");
    assert_eq!(s, 200);
    assert!(b.as_array().unwrap().iter().any(|x| x["id"] == id));

    let (s, b) = put(
        &mut conn,
        &ctx,
        &format!("/api/cashflow/schedules/{id}"),
        schedule_body(
            None,
            "outflow",
            "rent",
            "家賃改",
            "2026-12-05",
            90_000,
            "once",
            "planned",
        ),
    );
    assert_eq!(s, 200);
    assert_eq!(b["title"], "家賃改");

    let s = del(&mut conn, &ctx, &format!("/api/cashflow/schedules/{id}"));
    assert_eq!(s, 204);
    let (s, _) = get(&mut conn, &ctx, &format!("/api/cashflow/schedules/{id}"));
    assert_eq!(s, 404);
}

#[test]
fn cashflow_accounts_audit_logged_on_update_and_delete() {
    let (_d, ctx, mut conn) = setup!();
    let (_, b) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("現金", "cash", 50_000, "2026-11-15", 0, true),
    );
    let id = b["id"].as_i64().unwrap();

    put(
        &mut conn,
        &ctx,
        &format!("/api/cashflow/accounts/{id}"),
        account_body("現金B", "cash", 50_000, "2026-11-15", 10_000, true),
    );
    del(&mut conn, &ctx, &format!("/api/cashflow/accounts/{id}"));

    let cnt: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type='cash_accounts' AND entity_id=?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(cnt >= 2);
    let before: String = conn.query_row(
        "SELECT before_json FROM audit_logs WHERE entity_type='cash_accounts' AND entity_id=?1 ORDER BY id DESC LIMIT 1",
        [id], |r| r.get(0)).unwrap();
    assert!(before.contains("現金B") || before.contains("現金"));
}

#[test]
fn cashflow_schedules_audit_logged_on_update_and_delete() {
    let (_d, ctx, mut conn) = setup!();
    let (_, b) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "inflow",
            "sales",
            "売上予定",
            "2026-12-10",
            200_000,
            "once",
            "planned",
        ),
    );
    let id = b["id"].as_i64().unwrap();

    put(
        &mut conn,
        &ctx,
        &format!("/api/cashflow/schedules/{id}"),
        schedule_body(
            None,
            "inflow",
            "sales",
            "売上予定B",
            "2026-12-10",
            210_000,
            "once",
            "planned",
        ),
    );
    del(&mut conn, &ctx, &format!("/api/cashflow/schedules/{id}"));

    let cnt: i64 = conn.query_row(
        "SELECT COUNT(*) FROM audit_logs WHERE entity_type='cashflow_schedules' AND entity_id=?1",
        [id], |r| r.get(0)).unwrap();
    assert!(cnt >= 2);
}

#[test]
fn cashflow_summary_cash_on_hand_includes_active_accounts_only() {
    let (_d, ctx, mut conn) = setup!();
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("銀行", "bank", 1_000_000, "2026-11-15", 0, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("カード", "credit_card", -150_000, "2026-11-15", 0, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("現金(休止)", "cash", 50_000, "2026-11-15", 0, false),
    );

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15",
    );
    assert_eq!(s, 200);
    assert_eq!(b["cashOnHand"], 1_000_000);
}

#[test]
fn cashflow_summary_monthly_recurrence_anchors_to_month_end() {
    let (_d, ctx, mut conn) = setup!();
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("銀行", "bank", 1_000_000, "2026-01-15", 0, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "subs",
            "サブスク",
            "2026-01-31",
            100_000,
            "monthly",
            "planned",
        ),
    );

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-01&months=3&asOf=2026-01-15",
    );
    assert_eq!(s, 200);
    let months = b["months"].as_array().unwrap();
    assert_eq!(months[0]["month"], "2026-01");
    assert_eq!(months[0]["outflow"], 100_000);
    assert_eq!(months[1]["month"], "2026-02");
    assert_eq!(months[1]["outflow"], 100_000);
    assert_eq!(months[2]["month"], "2026-03");
    assert_eq!(months[2]["outflow"], 100_000);
    let dates: Vec<String> = b["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["expectedDate"].as_str().unwrap().to_string())
        .collect();
    assert!(dates.contains(&"2026-01-31".to_string()));
    assert!(dates.contains(&"2026-02-28".to_string()));
    assert!(dates.contains(&"2026-03-31".to_string()));

    let (s2, b2) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-10&months=1&asOf=2026-11-15",
    );
    assert_eq!(s2, 200);
    let hist = &b2["months"][0];
    assert_eq!(hist["month"], "2026-10");
    assert!(hist["openingBalance"].is_null());
    assert!(hist["inflow"].is_null());
    assert!(hist["outflow"].is_null());
    assert!(hist["closingBalance"].is_null());
}

#[test]
fn cashflow_summary_runway_predictable_case() {
    let (_d, ctx, mut conn) = setup!();
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("銀行", "bank", 1_000_000, "2026-11-15", 0, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "fixed",
            "固定費",
            "2026-11-30",
            100_000,
            "monthly",
            "planned",
        ),
    );

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-11&months=3&asOf=2026-11-15",
    );
    assert_eq!(s, 200);
    assert_eq!(b["runwayX10"], 100);
}

#[test]
fn cashflow_summary_planned_overdue_rolls_forward_and_settled_excluded() {
    let (_d, ctx, mut conn) = setup!();
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("銀行", "bank", 500_000, "2026-11-15", 0, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "misc",
            "滞留支払",
            "2026-10-05",
            200_000,
            "once",
            "planned",
        ),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "inflow",
            "sales",
            "既に回収済",
            "2026-11-10",
            500_000,
            "once",
            "settled",
        ),
    );

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15",
    );
    assert_eq!(s, 200);
    let nov = &b["months"][0];
    assert_eq!(nov["month"], "2026-11");
    assert_eq!(nov["outflow"], 200_000);
    assert_ne!(nov["inflow"], json!(500_000));
}

#[test]
fn cashflow_summary_paid_order_reduces_unpaid_subcontract() {
    let (_d, ctx, mut conn) = setup!();
    conn.execute(
        "INSERT INTO vendors (name, is_individual, withholding_required, withholding_category, payment_terms_days) \
         VALUES (?1, 1, 1, 'general_204', 30)",
        ["下請け業者"],
    ).unwrap();
    let vendor_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO subcontractor_orders (order_no, vendor_id, title, ordered_on, due_date, \
         gross_amount, withholding_tax, net_payable, status) \
         VALUES (?1, ?2, '案件A', '2026-11-01', '2026-11-30', 330000, 0, 330000, 'ordered')",
        (&"SO-CF-1", vendor_id),
    )
    .unwrap();
    let order_id = conn.last_insert_rowid();

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15",
    );
    assert_eq!(s, 200);
    assert_eq!(b["unpaidSubcontract"], 330_000);

    let updated = conn
        .execute(
            "UPDATE subcontractor_orders SET status = 'paid', paid_on = ?1 WHERE id = ?2",
            ("2026-11-15", order_id),
        )
        .unwrap();
    assert_eq!(updated, 1);

    let (s, b) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15",
    );
    assert_eq!(s, 200);
    assert_eq!(b["unpaidSubcontract"], 0);
}

#[test]
fn cashflow_agenda_cash_shortage_boundary_day60_inclusive_strict_below() {
    let (_d, ctx, mut conn) = setup!();
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("銀行", "bank", 100_000, "2026-11-15", 100_000, true),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "misc",
            "60日先払い",
            "2027-01-14",
            10_000,
            "once",
            "planned",
        ),
    );
    post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        schedule_body(
            None,
            "outflow",
            "misc",
            "61日先払い",
            "2027-01-15",
            10_000,
            "once",
            "planned",
        ),
    );

    let (s, b) = get(&mut conn, &ctx, "/api/agenda?today=2026-11-15");
    assert_eq!(s, 200);
    let alerts: Vec<&Value> = b["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["kind"] == "cash_shortage")
        .collect();
    assert!(alerts.iter().any(|a| a["dueDate"] == "2027-01-14"));
    assert!(!alerts.iter().any(|a| a["dueDate"] == "2027-01-15"));
    if alerts.len() > 1 {
        let first = alerts[0]["dueDate"].as_str().unwrap();
        assert!(alerts
            .iter()
            .all(|a| a["dueDate"].as_str().unwrap() >= first));
    }
}

#[test]
fn cashflow_summary_receivable_net_of_payment_and_withholding_then_manual_link_replaces_it() {
    let (_d, ctx, mut conn) = setup!();

    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({"orderNo": "ORDER-A", "orderedAt": "2026-11-01", "channel": "direct",
               "subtotalTaxIncluded": 330_000, "withholdingTax": 30_000}),
    );
    assert!(s == 200 || s == 201, "sales create failed: {s} {b}");
    let order_id = b["id"].as_i64().expect("sales response must contain id");

    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/payments",
        json!({"orderId": order_id, "paidOn": "2026-11-10",
               "amount": 110_000, "withholdingApplied": 30_000}),
    );
    assert!(s == 200 || s == 201, "payment create failed: {s} {b}");

    let path = "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15";
    let entries_of = |b: &Value| -> Vec<Value> {
        b["entries"]
            .as_array()
            .or_else(|| b["months"][0]["entries"].as_array())
            .cloned()
            .unwrap_or_default()
    };

    // 330,000 − 源泉 30,000 − 入金 110,000 = 190,000 が未回収
    let (s, b) = get(&mut conn, &ctx, path);
    assert_eq!(s, 200);
    assert_eq!(b["months"][0]["inflow"], 190_000);
    let entries = entries_of(&b);
    assert!(
        entries
            .iter()
            .any(|e| e["source"] == "receivable" && e["amount"] == 190_000),
        "receivable entry missing: {entries:?}"
    );

    // 同じ受注に紐付く手動の入金予定を作ると、自動の売掛は置き換わる
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        json!({"linkedOrderId": order_id, "direction": "inflow", "category": "sales",
               "title": "manual", "expectedDate": "2026-11-30", "amount": 180_000}),
    );
    assert!(s == 200 || s == 201, "schedule create failed: {s} {b}");
    assert_eq!(b["status"], "planned");
    assert_eq!(b["recurrence"], "once");

    let (s, b) = get(&mut conn, &ctx, path);
    assert_eq!(s, 200);
    assert_eq!(b["months"][0]["inflow"], 180_000);
    let entries = entries_of(&b);
    assert!(!entries.iter().any(|e| e["source"] == "receivable"));
    let inflows: Vec<&Value> = entries
        .iter()
        .filter(|e| e["direction"] == "inflow")
        .collect();
    assert_eq!(inflows.len(), 1);
    assert_eq!(inflows[0]["amount"], 180_000);
}
#[test]
fn cashflow_manually_paid_order_with_posted_partial_payment_is_not_forecast() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, order) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({"orderNo": "CF-MANUAL-PAID", "orderedAt": "2026-11-01",
               "channel": "direct", "subtotalTaxIncluded": 100_000}),
    );
    assert_eq!(status, 201, "{order}");
    let id = order["id"].as_i64().unwrap();
    let (status, payment) = post(
        &mut conn,
        &ctx,
        "/api/payments",
        json!({"orderId": id, "paidOn": "2026-11-10", "amount": 40_000}),
    );
    assert_eq!(status, 201, "{payment}");

    let path = "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15";
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["months"][0]["inflow"], 60_000);

    let (status, order) = put(
        &mut conn,
        &ctx,
        &format!("/api/sales/{id}"),
        json!({"paymentStatus": "paid", "effectiveOn": "2026-11-15"}),
    );
    assert_eq!(status, 200, "{order}");
    assert_eq!(order["paymentStatus"], "paid");
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["months"][0]["inflow"], 0);
    assert!(!summary["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| { entry["source"] == "receivable" && entry["referenceId"] == id }));
}

#[test]
fn cashflow_cancelling_linked_plan_restores_automatic_receivable() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, order) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({"orderNo": "CF-RESTORE-RECEIVABLE", "orderedAt": "2026-11-01",
               "channel": "direct", "subtotalTaxIncluded": 100_000}),
    );
    assert_eq!(status, 201, "{order}");
    let order_id = order["id"].as_i64().unwrap();
    let (status, plan) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/schedules",
        json!({"linkedOrderId": order_id, "direction": "inflow", "category": "sales",
               "title": "合成入金予定", "expectedDate": "2026-11-30", "amount": 90_000}),
    );
    assert_eq!(status, 201, "{plan}");

    let path = "/api/cashflow/summary?from=2026-11&months=1&asOf=2026-11-15";
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["months"][0]["inflow"], 90_000);
    assert_eq!(summary["entries"][0]["source"], "manual");

    let plan_id = plan["id"].as_i64().unwrap();
    let (status, plan) = put(
        &mut conn,
        &ctx,
        &format!("/api/cashflow/schedules/{plan_id}"),
        json!({"status": "cancelled"}),
    );
    assert_eq!(status, 200, "{plan}");
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["months"][0]["inflow"], 100_000);
    let entries = summary["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["source"], "receivable");
    assert_eq!(entries[0]["referenceId"], order_id);
}

fn cashflow_create_tax_calendar(conn: &mut rusqlite::Connection, ctx: &RouterContext) -> Value {
    let (status, order) = post(
        conn,
        ctx,
        "/api/sales",
        json!({"orderNo": "CF-STATUTORY-TAX", "orderedAt": "2026-04-10",
               "channel": "direct", "subtotalTaxIncluded": 6_000_000,
               "paymentStatus": "paid"}),
    );
    assert_eq!(status, 201, "{order}");
    let (status, calendar) = post(
        conn,
        ctx,
        "/api/tax-calendar/generate",
        json!({"fiscalYear": 2026}),
    );
    assert_eq!(status, 200, "{calendar}");
    calendar
}

fn cashflow_calendar_id(calendar: &Value, rule: &str) -> i64 {
    calendar["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["ruleKey"] == rule)
        .and_then(|item| item["id"].as_i64())
        .unwrap_or_else(|| panic!("missing calendar rule {rule}: {calendar}"))
}

#[test]
fn cashflow_income_tax_advances_and_final_return_count_the_remaining_tax_once() {
    let (_dir, ctx, mut conn) = setup!();
    let calendar = cashflow_create_tax_calendar(&mut conn, &ctx);
    let (status, snapshot) = post(
        &mut conn,
        &ctx,
        "/api/tax-reserve/snapshots",
        json!({"fiscalYear": 2026, "asOf": "2026-07-15", "priorAssessmentBasis": 150_000,
               "prepaymentPaid": 20_000, "kokuhoMode": "exempt_or_other", "consumptionTaxManual": 0}),
    );
    assert_eq!(status, 201, "{snapshot}");
    let tax = &snapshot["breakdown"]["exactFields"];
    let remaining_after_posted = tax["incomeTaxPaymentDue"].as_i64().unwrap();
    assert!(remaining_after_posted > 80_000, "{snapshot}");
    assert_eq!(tax["prepayment"]["installmentAmount"], 50_000);

    let (status, summary) = get(
        &mut conn,
        &ctx,
        "/api/cashflow/summary?from=2026-07&months=9&asOf=2026-07-15",
    );
    assert_eq!(status, 200, "{summary}");
    let entries = summary["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3, "{summary}");
    let expected = [
        ("estimated_income_tax_1", "2026-07-31", 30_000),
        ("estimated_income_tax_2", "2026-11-30", 50_000),
        (
            "income_tax_return",
            "2027-03-15",
            remaining_after_posted - 80_000,
        ),
    ];
    for ((rule, due_date, amount), entry) in expected.into_iter().zip(entries) {
        assert_eq!(entry["source"], "tax_calendar");
        assert_eq!(entry["referenceId"], cashflow_calendar_id(&calendar, rule));
        assert_eq!(entry["expectedDate"], due_date);
        assert_eq!(entry["amount"], amount);
    }
    let outflow: i64 = summary["months"]
        .as_array()
        .unwrap()
        .iter()
        .map(|month| month["outflow"].as_i64().unwrap())
        .sum();
    assert_eq!(outflow, remaining_after_posted);
}

#[test]
fn cashflow_new_year_retains_prior_reserve_until_its_open_return_is_done() {
    let (_dir, ctx, mut conn) = setup!();
    let calendar = cashflow_create_tax_calendar(&mut conn, &ctx);
    let (status, account) = post(
        &mut conn,
        &ctx,
        "/api/cashflow/accounts",
        account_body("合成銀行", "bank", 1_000_000, "2026-12-31", 0, true),
    );
    assert_eq!(status, 201, "{account}");
    let (status, snapshot) = post(
        &mut conn,
        &ctx,
        "/api/tax-reserve/snapshots",
        json!({"fiscalYear": 2026, "asOf": "2026-12-31", "priorAssessmentBasis": 0,
               "kokuhoMode": "exempt_or_other", "consumptionTaxManual": 0}),
    );
    assert_eq!(status, 201, "{snapshot}");
    let reserve = snapshot["totalTaxReserveNeeded"].as_i64().unwrap();
    assert!(reserve > 0, "{snapshot}");

    let path = "/api/cashflow/summary?from=2027-01&months=3&asOf=2027-01-01";
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert_eq!(summary["taxReserveFiscalYear"], 2026);
    assert_eq!(summary["taxReserveNeeded"], reserve);
    assert_eq!(summary["usableCash"], 1_000_000 - reserve);

    let return_id = cashflow_calendar_id(&calendar, "income_tax_return");
    let (status, obligation) = post(
        &mut conn,
        &ctx,
        &format!("/api/obligations/{return_id}/status"),
        json!({"status": "done"}),
    );
    assert_eq!(status, 200, "{obligation}");
    let (status, summary) = get(&mut conn, &ctx, path);
    assert_eq!(status, 200, "{summary}");
    assert!(summary["taxReserveFiscalYear"].is_null());
    assert!(summary["taxReserveNeeded"].is_null());
    assert_eq!(summary["usableCash"], 1_000_000);
}
#[test]
fn cashflow_as_of_before_last_posted_customer_payment_keeps_the_balance_open() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, order) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({"orderNo": "CF-HISTORICAL-RECEIVABLE", "orderedAt": "2026-11-01",
               "channel": "direct", "subtotalTaxIncluded": 100_000}),
    );
    assert_eq!(status, 201, "{order}");
    let order_id = order["id"].as_i64().unwrap();
    for (day, amount, fee) in [("2026-11-10", 39_000, 1_000), ("2026-11-20", 60_000, 0)] {
        let (status, payment) = post(
            &mut conn,
            &ctx,
            "/api/payments",
            json!({"orderId": order_id, "paidOn": day, "amount": amount, "feeAmount": fee}),
        );
        assert_eq!(status, 201, "{payment}");
    }
    let (status, order) = get(&mut conn, &ctx, &format!("/api/sales/{order_id}"));
    assert_eq!(status, 200, "{order}");
    assert_eq!(order["paymentStatus"], "paid");

    for (as_of, outstanding) in [("2026-11-15", 60_000), ("2026-11-20", 0)] {
        let (status, summary) = get(
            &mut conn,
            &ctx,
            &format!("/api/cashflow/summary?from=2026-11&months=1&asOf={as_of}"),
        );
        assert_eq!(status, 200, "{summary}");
        assert_eq!(summary["months"][0]["inflow"], outstanding, "{as_of}");
    }
}
