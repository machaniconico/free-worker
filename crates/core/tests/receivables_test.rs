use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};

struct Ledger(Connection);
impl Ledger {
    fn new() -> Self {
        Self(bootstrap_in_memory(false).unwrap())
    }
    fn call(&mut self, m: &str, path: &str, b: Value, status: u16) -> Value {
        let ctx = RouterContext {
            data_dir: Default::default(),
            db_file: Default::default(),
        };
        let r = dispatch(&mut self.0, &ctx, m, path, Some(b));
        assert_eq!(r.status, status, "{path} {}", r.body);
        r.body
    }
    fn get(&mut self, path: &str) -> Value {
        self.call("GET", path, Value::Null, 200)
    }
    fn order(&mut self, no: &str, date: &str, total: i64) -> i64 {
        self.call("POST","/api/sales",json!({"orderNo":no,"orderedAt":date,"channel":"direct","subtotalTaxIncluded":total,"withholdingTax":1000.min(total)}),201)["id"].as_i64().unwrap()
    }
    fn pay(&mut self, id: i64, d: &str, cash: i64, fee: i64, tax: i64) -> i64 {
        self.call(
            "POST",
            "/api/payments",
            json!({"orderId":id,"paidOn":d,"amount":cash,"feeAmount":fee,"withholdingApplied":tax}),
            201,
        )["id"]
            .as_i64()
            .unwrap()
    }
    fn compare(&mut self, date: &str, amount: i64, count: usize) -> Value {
        let sales = self.get(&format!("/api/sales/summary?asOf={date}"));
        let aging = self.get(&format!("/api/sales/aging?asOf={date}"));
        let cf = self.get(&format!("/api/cashflow/summary?asOf={date}&months=1"));
        let sum = |rows: &Value, k: &str| {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|x| x[k].as_i64().unwrap())
                .sum::<i64>()
        };
        assert_eq!(sum(&sales, "uncollectedAmount"), amount);
        assert_eq!(aging["total"], json!({"amount":amount,"count":count}));
        let auto: Vec<_> = cf["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["source"] == "receivable")
            .collect();
        assert_eq!(auto.len(), count);
        assert_eq!(
            auto.iter()
                .map(|x| x["amount"].as_i64().unwrap())
                .sum::<i64>(),
            amount
        );
        let orders = self.get("/api/sales");
        let mut total = 0;
        for o in orders.as_array().unwrap() {
            total += self.get(&format!("/api/payments?orderId={}&asOf={date}", o["id"]))["summary"]
                ["unpaidAmount"]
                .as_i64()
                .unwrap();
        }
        assert_eq!(total, amount);
        aging
    }
    fn scalar(&self, q: &str) -> i64 {
        self.0.query_row(q, [], |r| r.get(0)).unwrap()
    }
}
const DAY: &str = "2026-06-20";
#[test]
fn fees_and_override() {
    let mut l = Ledger::new();
    let id = l.order("A", "2026-06-01", 10000);
    l.compare(DAY, 10000, 1);
    l.pay(id, DAY, 3000, 500, 1000);
    l.compare(DAY, 5500, 1);
    let s = &l.get("/api/payments?orderId=1")["summary"];
    assert_eq!(s["paidTotal"], 3000);
    assert_eq!(s["settledTotal"], 4500);
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM expenses WHERE amount_tax_included=500"),
        1
    );
    l.call("POST","/api/cashflow/schedules",json!({"linkedOrderId":id,"direction":"inflow","category":"sales","title":"合成","expectedDate":DAY,"amount":5000}),201);
    let c = l.get("/api/cashflow/summary?asOf=2026-06-20&months=1");
    assert_eq!(c["entries"].as_array().unwrap().len(), 1);
    assert_eq!(c["entries"][0]["source"], "manual");
    assert_eq!(c["entries"][0]["amount"], 5000);
    l.call(
        "PUT",
        "/api/cashflow/schedules/1",
        json!({"status":"cancelled"}),
        200,
    );
    l.compare(DAY, 5500, 1);
}
#[test]
fn thresholds() {
    let mut l = Ledger::new();
    l.order("A", DAY, 10000);
    for (cash, remaining, over) in [(9999, 1, 0), (1, 0, 0), (200, 0, 200)] {
        l.pay(1, DAY, cash, 0, 0);
        l.compare(DAY, remaining, usize::from(remaining > 0));
        assert_eq!(
            l.get("/api/payments?orderId=1")["summary"]["overpaidAmount"],
            over
        );
    }
    l.order("B", DAY, 1000);
    l.compare(DAY, 1000, 1);
    l.order("C", DAY, 10000);
    l.pay(3, DAY, 9000, 0, 1000);
    l.compare(DAY, 1000, 1);
}
#[test]
fn cutoffs() {
    let mut l = Ledger::new();
    l.order("A", "2026-06-01", 10000);
    l.pay(1, "2026-06-10", 3900, 100, 0);
    l.pay(1, DAY, 6000, 0, 0);
    l.order("B", "2026-06-21", 10000);
    for (day, a) in [(9, 10000), (10, 6000), (19, 6000), (20, 0)] {
        l.compare(&format!("2026-06-{day:02}"), a, usize::from(a > 0));
    }
    let mut l = Ledger::new();
    l.order("A", "2026-05-31", 10000);
    l.pay(1, "2026-06-01", 4000, 0, 0);
    for (d, a) in [("2026-05-31", 10000), ("2026-06-01", 6000)] {
        assert_eq!(
            l.get(&format!("/api/sales/summary?month=2026-05&asOf={d}"))[0]["uncollectedAmount"],
            a
        );
    }
    let mut l = Ledger::new();
    for n in [0, 30, 31, 60, 61, 90, 91] {
        l.order(
            &n.to_string(),
            &free_worker_core::util::dates::add_days(DAY, -n).unwrap(),
            100,
        );
    }
    let r = l.compare(DAY, 700, 7);
    for (i, n) in [2, 2, 2, 1].into_iter().enumerate() {
        assert_eq!(r["buckets"][i]["count"], n);
        assert_eq!(r["buckets"][i]["amount"], 100 * n);
    }
}
#[test]
fn dated_states() {
    let mut l = Ledger::new();
    for (n, (route, status)) in [
        ("payment", "paid"),
        ("payment", "cancelled"),
        ("refund", "refunded"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = l.order(&n.to_string(), "2026-06-01", 10000);
        l.pay(id, "2026-06-10", 4000, 0, 0);
        l.call(
            "POST",
            &format!("/api/sales/{id}/{route}"),
            json!({"status":status,"effectiveOn":DAY}),
            200,
        );
        if n != 0 {
            assert_eq!(
                l.call(
                    "POST",
                    "/api/payments",
                    json!({"orderId":id,"amount":1,"paidOn":DAY}),
                    409
                )["error"],
                "terminal_order"
            )
        }
    }
    l.compare("2026-06-19", 18000, 3);
    l.compare(DAY, 0, 0);
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"paymentStatus":"pending","effectiveOn":"2026-06-22"}),
        200,
    );
    l.compare("2026-06-21", 0, 0);
    l.compare("2026-06-22", 6000, 1);
}
#[test]
fn refunds_and_atomicity() {
    let mut l = Ledger::new();
    l.order("R", "2026-06-01", 10000);
    l.pay(1, "2026-06-10", 4000, 0, 0);
    let path = "/api/sales/1/refund";
    for (d, a, b) in [
        (DAY, -1, 0),
        (DAY, 0, -1),
        (DAY, 10001, 0),
        (DAY, 1000, 4001),
        ("2026-06-09", 1, 1),
        ("2026-02-29", 1, 0),
    ] {
        l.call(
            "POST",
            path,
            json!({"status":"partial","effectiveOn":d,"claimReduction":a,"cashRefund":b}),
            400,
        );
    }
    assert_eq!(l.scalar("SELECT COUNT(*) FROM order_receivable_events"), 0);
    for _ in 0..2 {
        l.call(
            "POST",
            path,
            json!({"status":"partial","effectiveOn":DAY,"claimReduction":3000}),
            200,
        );
    }
    assert_eq!(l.scalar("SELECT COUNT(*) FROM order_receivable_events"), 1);
    l.compare("2026-06-19", 6000, 1);
    l.compare(DAY, 3000, 1);
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"refundStatus":"partial","effectiveOn":DAY,"claimReduction":3000,"cashRefund":1000}),
        200,
    );
    l.compare(DAY, 4000, 1);
    assert_eq!(
        l.get("/api/payments?orderId=1")["summary"]["settledTotal"],
        3000
    );
    assert_eq!(l.get("/api/sales/summary")[0]["refundAmount"], 1000);
    let audit = l.scalar("SELECT COUNT(*) FROM audit_logs");
    l.call("DELETE", "/api/payments/1", Value::Null, 400);
    l.0.execute_batch("CREATE TRIGGER abort_post BEFORE INSERT ON payment_records BEGIN SELECT RAISE(ABORT,'synthetic'); END;").unwrap();
    l.call(
        "POST",
        "/api/payments",
        json!({"orderId":1,"amount":100,"feeAmount":10,"paidOn":DAY}),
        400,
    );
    assert_eq!(l.scalar("SELECT COUNT(*) FROM expenses"), 0);
    assert_eq!(l.scalar("SELECT COUNT(*) FROM payment_records"), 1);
    assert_eq!(l.scalar("SELECT COUNT(*) FROM audit_logs"), audit);
    l.compare(DAY, 4000, 1);
}
#[test]
fn deletion() {
    let mut l = Ledger::new();
    l.order("D", DAY, 10000);
    l.pay(1, DAY, 9500, 500, 0);
    l.compare(DAY, 0, 0);
    assert_eq!(l.scalar("SELECT COUNT(*) FROM expenses"), 1);
    l.call("DELETE", "/api/payments/1", Value::Null, 204);
    l.compare(DAY, 10000, 1);
    assert_eq!(l.get("/api/sales/1")["paymentStatus"], "pending");
    assert_eq!(l.scalar("SELECT COUNT(*) FROM expenses"), 0);
    assert_eq!(l.scalar("SELECT COUNT(*) FROM audit_logs WHERE action='delete' AND entity_type='payment_record'"),1);
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM app_settings WHERE key LIKE 'row_backup:payment_record:%'"),
        1
    );
}
#[test]
fn legacy_and_ranges() {
    let mut l = Ledger::new();
    for path in [
        "/api/sales/summary?",
        "/api/sales/aging?",
        "/api/payments?orderId=1&",
        "/api/cashflow/summary?",
    ] {
        assert_eq!(
            l.call("GET", &format!("{path}asOf=2026-02-29"), Value::Null, 400)["error"],
            "invalid_asof"
        );
    }
    l.get("/api/sales/summary?asOf=2024-02-29");
    assert_eq!(
        l.call("GET", "/api/payments?orderId=1", Value::Null, 404)["error"],
        "order_not_found"
    );
    l.order("L", "2026-06-10T12:00:00Z", 10000);
    l.0.execute_batch("UPDATE orders SET refund_status='partial'; INSERT INTO payment_records(order_id,paid_on,amount) VALUES(1,'2026-06-10T12:00:00Z',4000);").unwrap();
    l.compare("2026-06-10", 6000, 1);
    assert_eq!(
        l.get("/api/payments?orderId=1")["summary"]["warnings"],
        json!(["unknown_refund_amount"])
    );
    let s = l.get("/api/sales/summary");
    assert_eq!(s[0]["refundAmount"], 0);
    assert_eq!(s[0]["unknownRefundCount"], 1);
    l.0.execute_batch(
        "UPDATE payment_records SET paid_on='bad'; UPDATE orders SET refund_status='none'",
    )
    .unwrap();
    l.compare(DAY, 10000, 1);
    assert_eq!(
        l.get("/api/payments?orderId=1")["summary"]["warnings"],
        json!(["invalid_payment_date"])
    );
    l.0.execute_batch("UPDATE orders SET ordered_at='bad'")
        .unwrap();
    assert_eq!(
        l.compare(DAY, 0, 0)["warnings"].as_array().unwrap().len(),
        2
    );
    l.order("MAX", DAY, i64::MAX);
    l.order("PLUS", DAY, 1);
    for p in ["/api/sales/summary", "/api/sales/aging"] {
        assert_eq!(
            l.call("GET", p, Value::Null, 400)["error"],
            "amount_out_of_range"
        );
    }
}

#[test]
fn legacy_baseline_and_manual_reopening() {
    let mut l = Ledger::new();
    l.order("old", "2026-06-01", 10000);
    l.pay(1, "2026-06-10", 4000, 0, 0);
    l.0.execute("UPDATE orders SET payment_status=?1", ["paid"])
        .unwrap();
    let previous = "/api/payments?orderId=1&asOf=2026-06-19";
    assert_eq!(
        l.get(previous)["summary"]["warnings"],
        json!(["unknown_payment_date"])
    );
    l.call(
        "PATCH",
        "/api/sales/1/payment",
        json!({"status":"pending","effectiveOn":DAY}),
        200,
    );
    l.compare("2026-06-19", 0, 0);
    l.compare(DAY, 6000, 1);
    l.call(
        "PATCH",
        "/api/sales/1/payment",
        json!({"status":"paid","effectiveOn":DAY}),
        200,
    );
    l.pay(1, DAY, 7000, 0, 0);
    assert_eq!(
        l.get("/api/payments?orderId=1&asOf=2026-06-20")["summary"]["overpaidAmount"],
        0
    );
    l.call("DELETE", "/api/payments/2", Value::Null, 204);
    assert_eq!(l.get("/api/sales/1")["paymentStatus"], "paid");
    l.compare(DAY, 0, 0);
}

#[test]
fn equal_cash_refund_and_reduction_after_full_settlement() {
    let mut l = Ledger::new();
    l.order("full", "2026-06-01", 10000);
    l.pay(1, "2026-06-10", 10000, 0, 0);
    l.call(
        "PATCH",
        "/api/sales/1/refund",
        json!({"status":"partial","effectiveOn":DAY,"claimReduction":3000,"cashRefund":3000}),
        200,
    );
    l.compare("2026-06-09", 10000, 1);
    l.compare(DAY, 0, 0);
    let summary = &l.get("/api/payments?orderId=1&asOf=2026-06-20")["summary"];
    assert_eq!(summary["paidTotal"], 10000);
    assert_eq!(summary["settledTotal"], 7000);
    assert_eq!(summary["overpaidAmount"], 0);
}

#[test]
fn payment_dates_and_future_order_manual_schedule() {
    let mut l = Ledger::new();
    l.order("later", "2026-06-21", 10000);
    l.pay(1, "2026-06-22", 10000, 0, 0);
    assert_eq!(l.get("/api/sales/1")["paymentStatus"], "paid");
    let details = l.get("/api/payments?orderId=1&asOf=2026-06-21");
    assert_eq!(details["payments"], json!([]));
    assert_eq!(details["summary"]["unpaidAmount"], 10000);
    l.compare(DAY, 0, 0);
    l.call("POST","/api/cashflow/schedules",json!({"linkedOrderId":1,"direction":"inflow","category":"sales","title":"合成","expectedDate":"2026-06-22","amount":5000}),201);
    let cf = l.get("/api/cashflow/summary?asOf=2026-06-20&months=1");
    assert_eq!(cf["entries"][0]["source"], "manual");
    assert_eq!(cf["entries"][0]["amount"], 5000);
}

#[test]
fn frozen_node_backup_upgrades_once_and_preserves_route_results() {
    use free_worker_core::db::{bootstrap, migrate};
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/parity");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(fixtures.join("node-v1-backup.json")).unwrap())
            .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let ctx = RouterContext {
        data_dir: temp.path().to_owned(),
        db_file: temp.path().join("app.db"),
    };
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();
    let result = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/backup/restore",
        Some(json!({
            "filePath":fixtures.join("node-v1-backup.fwbak").canonicalize().unwrap(),
            "passphrase":manifest["passphrase"],"confirmOverwrite":true
        })),
    );
    assert_eq!(result.status, 200, "{}", result.body);
    assert_eq!(manifest["migrations"], 16);
    assert_eq!(result.body["migrations"], free_worker_core::db::MIGRATION_COUNT);
    let version = migrate(&mut conn).unwrap();
    assert_eq!(version.already_at_version, free_worker_core::db::MIGRATION_COUNT as usize);
    assert!(version.applied.is_empty());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM order_receivable_events", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    for golden in manifest["routeGoldens"].as_array().unwrap() {
        let response = dispatch(
            &mut conn,
            &ctx,
            "GET",
            golden["path"].as_str().unwrap(),
            None,
        );
        assert_eq!(response.status, golden["status"].as_u64().unwrap() as u16);
        assert_eq!(response.body, golden["body"]);
    }
}

#[test]
fn omitted_change_date_is_today_not_retroactive() {
    use free_worker_core::util::dates::{add_days, today_iso};
    let today = today_iso();
    let yesterday = add_days(&today, -1).unwrap();
    let mut l = Ledger::new();
    l.order("default", &yesterday, 10000);
    l.pay(1, &yesterday, 4000, 0, 0);
    l.call("PUT", "/api/sales/1", json!({"paymentStatus":"paid"}), 200);
    l.compare(&yesterday, 6000, 1);
    l.compare(&today, 0, 0);
}

#[test]
fn later_order_date_moves_initial_and_legacy_states() {
    let mut l = Ledger::new();
    l.call(
        "POST",
        "/api/sales",
        json!({"orderNo":"A","orderedAt":"2026-06-01","channel":"direct",
               "subtotalTaxIncluded":10000,"paymentStatus":"paid"}),
        201,
    );
    let moved = l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-05"}),
        200,
    );
    assert_eq!(moved["orderedAt"], "2026-06-05");
    assert_eq!(moved["paymentStatus"], "paid");
    l.compare("2026-06-05", 0, 0);

    l.call(
        "POST",
        "/api/sales",
        json!({"orderNo":"B","orderedAt":"2026-06-01","channel":"direct",
               "subtotalTaxIncluded":10000,"paymentStatus":"cancelled","refundStatus":"refunded"}),
        201,
    );
    l.order("legacy", "2026-06-01T12:00:00Z", 10000);
    l.0.execute("UPDATE orders SET payment_status='paid' WHERE id=?1", [3])
        .unwrap();
    for id in [2, 3] {
        l.call(
            "PUT",
            &format!("/api/sales/{id}"),
            json!({"orderedAt":"2026-06-05"}),
            200,
        );
    }
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM order_receivable_events WHERE effective_on='2026-06-05'"),
        4
    );
    l.compare("2026-06-05", 0, 0);
}

#[test]
fn earlier_then_later_order_date_keeps_initial_state_in_step() {
    let mut l = Ledger::new();
    l.call(
        "POST",
        "/api/sales",
        json!({"orderNo":"A","orderedAt":"2026-06-01","channel":"direct",
               "subtotalTaxIncluded":10000,"paymentStatus":"paid"}),
        201,
    );
    let earlier = l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-05-25"}),
        200,
    );
    assert_eq!(earlier["orderedAt"], "2026-05-25");
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM order_receivable_events WHERE effective_on='2026-05-25'"),
        1
    );
    l.compare("2026-05-28", 0, 0);

    let later = l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-05"}),
        200,
    );
    assert_eq!(later["orderedAt"], "2026-06-05");
    assert_eq!(later["paymentStatus"], "paid");
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM order_receivable_events WHERE effective_on='2026-06-05'"),
        1
    );
    l.compare("2026-06-05", 0, 0);
}

#[test]
fn later_order_date_rejects_real_receipts_and_explicit_events() {
    let mut l = Ledger::new();
    let id = l.order("receipt", "2026-06-01", 10000);
    l.pay(id, "2026-06-03", 4000, 0, 0);
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-05"}),
        400,
    );
    assert_eq!(l.get("/api/sales/1")["orderedAt"], "2026-06-01");
    l.compare("2026-06-03", 6000, 1);

    for day in ["2026-06-01", "2026-06-03"] {
        let id = l.order(day, "2026-06-01", 10000);
        let path = format!("/api/sales/{id}");
        l.call(
            "PUT",
            &path,
            json!({"paymentStatus":"paid","effectiveOn":day}),
            200,
        );
        l.call("PUT", &path, json!({"orderedAt":"2026-06-05"}), 400);
        assert_eq!(l.get(&path)["orderedAt"], "2026-06-01");
    }
}

#[test]
fn later_order_date_rolls_back_initial_state_when_refund_would_predate_order() {
    let mut l = Ledger::new();
    l.call(
        "POST",
        "/api/sales",
        json!({"orderNo":"mixed","orderedAt":"2026-06-01","channel":"direct",
               "subtotalTaxIncluded":10000,"paymentStatus":"paid"}),
        201,
    );
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"refundStatus":"partial","claimReduction":1000,"effectiveOn":"2026-06-03"}),
        200,
    );
    let audits = l.scalar("SELECT COUNT(*) FROM audit_logs");
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-05"}),
        400,
    );
    assert_eq!(l.scalar("SELECT COUNT(*) FROM audit_logs"), audits);
    assert_eq!(l.scalar("SELECT COUNT(*) FROM order_receivable_events WHERE kind='payment' AND effective_on='2026-06-01'"), 1);
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-03"}),
        200,
    );
    assert_eq!(
        l.scalar("SELECT COUNT(*) FROM order_receivable_events WHERE effective_on='2026-06-03'"),
        2
    );
}

#[test]
fn later_order_date_preserves_settlement_on_actual_receipt_day() {
    let mut l = Ledger::new();
    let id = l.order("settled", "2026-06-01", 10000);
    l.pay(id, "2026-06-06", 10000, 0, 0);
    l.call(
        "PUT",
        "/api/sales/1",
        json!({"orderedAt":"2026-06-05"}),
        200,
    );
    l.compare("2026-06-05", 10000, 1);
    l.compare("2026-06-06", 0, 0);
    assert_eq!(
        l.get("/api/payments?orderId=1&asOf=2026-06-06")["summary"]["warnings"],
        json!([])
    );
}
