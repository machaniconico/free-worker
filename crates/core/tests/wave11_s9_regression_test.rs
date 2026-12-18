//! Wave 11 S9 の期間ロック回帰テスト。各ケースに独立した合成 DB を使う。
use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

struct Env {
    db: Connection,
    ctx: RouterContext,
    _dir: TempDir,
}

impl Env {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().canonicalize().unwrap();
        let db_file = data_dir.join("test.sqlite");
        Self {
            db: bootstrap(&db_file, true).unwrap(),
            ctx: RouterContext { data_dir, db_file },
            _dir: dir,
        }
    }
    fn call(&mut self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let res = dispatch(
            &mut self.db,
            &self.ctx,
            method,
            path,
            (!body.is_null()).then_some(body),
        );
        assert_eq!(res.status, status, "{method} {path}: {}", res.body);
        res.body
    }
    fn create(&mut self, path: &str, body: Value) -> i64 {
        self.call("POST", path, body, 201)["id"].as_i64().unwrap()
    }
    fn close(&mut self, key: &str, mode: &str) {
        self.call(
            "POST",
            &format!("/api/closing/periods/{key}/close"),
            json!({"confirm":true,"mode":mode}),
            200,
        );
    }
    fn counts(&self) -> (i64, i64, i64) {
        self.db
            .query_row(
                "SELECT (SELECT count(*) FROM audit_logs),
                    (SELECT count(*) FROM backup_history),
                    (SELECT count(*) FROM order_receivable_events)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    }
    fn locked(&mut self, method: &str, path: &str, body: Value) {
        self.blocked(method, path, body, "period_locked");
    }
    fn blocked(&mut self, method: &str, path: &str, body: Value, code: &str) -> Value {
        let before = self.counts();
        let err = self.call(method, path, body, 409);
        assert_eq!(err["error"], code, "{path}: {err}");
        assert_eq!(self.counts(), before, "{method} {path}");
        err
    }
    fn scalar(&self, sql: &str) -> i64 {
        self.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }
    fn asset(&mut self, acquired: &str, in_service: &str, expense: Option<i64>) -> i64 {
        self.create(
            "/api/fixed-assets",
            json!({"assetCode":"A-9","name":"合成機材","category":"equipment","assetKind":"tangible",
            "acquisitionDate":acquired,"inServiceDate":in_service,"method":"straight_line",
            "costTaxIncluded":480000,"usefulLifeYears":4,"businessUseRatioBps":10000,
            "depreciableAssetTaxFlag":true,"expenseId":expense}),
        )
    }
    fn payroll_worker(&mut self) -> i64 {
        self.call(
            "POST",
            "/api/profile",
            json!({"tradeName":"Synthetic","payrollEnabled":true}),
            201,
        );
        self.create(
            "/api/payroll-workers",
            json!({"name":"合成従業員","workerType":"employee","hiredOn":"2026-01-01"}),
        )
    }
    fn payroll_body(worker: i64, paid_on: &str, expense: Option<i64>) -> Value {
        json!({"workerId":worker,"fiscalYear":2026,"payMonth":&paid_on[..7],"paidOn":paid_on,
            "grossPay":80000,"expenseId":expense})
    }
    fn expense(&mut self, day: &str) -> i64 {
        self.create(
            "/api/expenses",
            json!({"spentAt":day,"category":"備品","amountTaxIncluded":480000}),
        )
    }
    fn linked_body(&mut self, path: &str, day: &str, expense: i64) -> Value {
        if path == "/api/fixed-assets" {
            json!({"assetCode":"A-1","name":"合成PC","category":"equipment","assetKind":"tangible",
            "acquisitionDate":day,"inServiceDate":day,"method":"straight_line","costTaxIncluded":480000,
            "usefulLifeYears":4,"businessUseRatioBps":10000,"depreciableAssetTaxFlag":true,"expenseId":expense})
        } else {
            let vendor = self.create("/api/vendors", json!({"name":"合成外注先"}));
            json!({"orderNo":"PO-1","vendorId":vendor,"title":"制作委託","orderedOn":day,"dueDate":day,
            "grossAmount":480000,"status":"paid","paidOn":day,"obligationConfirmedOn":day,"expenseId":expense})
        }
    }
}

fn check_links(path: &str) {
    let mut env = Env::new();
    let locked = env.expense("2025-12-20");
    let open = env.expense("2026-01-10");
    let body = env.linked_body(path, "2026-01-10", locked);
    env.close("2025", "hard");
    env.locked("POST", path, body.clone());
    let mut other = body;
    other["expenseId"] = json!(open);
    let id = env.create(path, other);
    env.locked("PUT", &format!("{path}/{id}"), json!({"expenseId":locked}));

    let mut env = Env::new();
    let locked = env.expense("2025-12-20");
    let body = env.linked_body(path, "2026-01-10", locked);
    let id = env.create(path, body);
    env.close("2025", "hard");
    env.locked("PUT", &format!("{path}/{id}"), json!({"expenseId":null}));
    env.locked("DELETE", &format!("{path}/{id}"), Value::Null);

    let mut env = Env::new();
    let open = env.expense("2026-01-10");
    let body = env.linked_body(path, "2025-12-20", open);
    env.create(path, body);
    env.close("2025", "hard");
    let expense = format!("/api/expenses/{open}");
    env.locked("PUT", &expense, json!({"amountTaxIncluded":480001}));
    env.locked("DELETE", &expense, Value::Null);
}

#[test]
fn asset_links_guard_both_directions() {
    check_links("/api/fixed-assets");
}

#[test]
fn subcontract_links_guard_both_directions() {
    check_links("/api/subcontract-orders");
}

// SPEC §2.5: 入金・返金状態の変更は effective_on だけで判定する(受注日のロックは見ない)。
#[test]
fn same_status_events_guard_effective_and_order_dates() {
    let mut env = Env::new();
    let [early, locked] = [("early", "2024-12-01"), ("locked", "2025-12-01")].map(|(no, day)| {
        env.create(
            "/api/sales",
            json!({"orderNo":no,"orderedAt":day,"channel":"direct","subtotalTaxIncluded":10000}),
        )
    });
    env.close("2025", "hard");
    // 適用日がロック年なら受注日が開いていても拒否する。
    env.locked(
        "PATCH",
        &format!("/api/sales/{early}/payment"),
        json!({"status":"pending","effectiveOn":"2025-12-20"}),
    );
    env.locked(
        "PATCH",
        &format!("/api/sales/{early}/refund"),
        json!({"status":"none","claimReduction":0,"effectiveOn":"2025-12-20"}),
    );
    // 受注日がロック年でも、適用日が開いた期間なら返金・支払状態変更は通る。
    env.call(
        "PATCH",
        &format!("/api/sales/{locked}/refund"),
        json!({"status":"none","claimReduction":0,"effectiveOn":"2026-01-10"}),
        200,
    );
    env.call(
        "PATCH",
        &format!("/api/sales/{locked}/payment"),
        json!({"status":"pending","effectiveOn":"2026-01-10"}),
        200,
    );
    // 適用日省略は当日(開いた期間)。
    env.call(
        "PATCH",
        &format!("/api/sales/{locked}/payment"),
        json!({"status":"paid"}),
        200,
    );
    assert_eq!(
        env.scalar("SELECT status='hard_locked' FROM period_closures WHERE period_key='2025'"),
        1
    );
}

// 既存行が同値の CSV 再取込はイベント追記もガードもせず、同じ CSV の新規行は作成される。
#[test]
fn sales_import_noop_rows_skip_guard() {
    let mut env = Env::new();
    let id = env.create(
        "/api/sales",
        json!({"orderNo":"S-1","orderedAt":"2025-12-01","channel":"direct","subtotalTaxIncluded":10000}),
    );
    env.close("2025", "hard");
    let events = env.scalar("SELECT count(*) FROM order_receivable_events");
    let csv = "orderNo,orderedAt,channel,subtotalTaxIncluded,paymentStatus\n\
               S-1,2025-12-01,direct,10000,pending\nN-1,2026-01-10,direct,5000,pending\n";
    let out = env.call("POST", "/api/sales/import", json!({"csv":csv}), 200);
    assert_eq!(out["created"], 1, "{out}");
    assert_eq!(env.scalar("SELECT count(*) FROM orders"), 2);
    assert_eq!(env.scalar("SELECT count(*) FROM order_receivable_events"), events);
    assert_eq!(
        env.scalar(&format!("SELECT subtotal_tax_included FROM orders WHERE id={id}")),
        10000
    );
    // 実質変更(金額・状態)はロック年の受注日・適用日で拒否され、全件ロールバックする。
    for row in ["S-1,2025-12-01,direct,10001,pending", "S-1,2025-12-01,direct,10000,paid"] {
        let csv = format!(
            "orderNo,orderedAt,channel,subtotalTaxIncluded,paymentStatus\n{row}\nN-2,2026-01-11,direct,5000,pending\n"
        );
        if row.ends_with("paid") {
            // 状態変更は適用日(当日)で判定されるため、開いた期間なら通る。
            env.call("POST", "/api/sales/import", json!({"csv":csv}), 200);
        } else {
            env.locked("POST", "/api/sales/import", json!({"csv":csv}));
            assert_eq!(env.scalar("SELECT count(*) FROM orders"), 2);
        }
    }
}

// 崩れた日付文字列でも先頭の年(と解釈できる月)でロックを判定する。
#[test]
fn malformed_dates_still_hit_locked_periods() {
    let mut env = Env::new();
    let order = env.create(
        "/api/sales",
        json!({"orderNo":"M-1","orderedAt":"2025-12-01","channel":"direct","subtotalTaxIncluded":10000}),
    );
    let expense = env.expense("2025-12-20");
    env.db
        .execute("UPDATE orders SET ordered_at='2025-12-1' WHERE id=?1", [order])
        .unwrap();
    env.db
        .execute("UPDATE expenses SET spent_at='2025-12-32' WHERE id=?1", [expense])
        .unwrap();
    env.close("2025", "hard");
    let err = env.blocked(
        "PUT",
        &format!("/api/sales/{order}"),
        json!({"channel":"BOOTH"}),
        "period_locked",
    );
    assert!(err["periods"].as_array().unwrap().iter().any(|p| p["key"] == "2025"), "{err}");
    env.locked("DELETE", &format!("/api/expenses/{expense}"), Value::Null);

    // 月キーも抽出する("2026-10-32" → 2026-10)。
    let mut env = Env::new();
    let order = env.create(
        "/api/sales",
        json!({"orderNo":"M-2","orderedAt":"2026-10-10","channel":"direct","subtotalTaxIncluded":10000}),
    );
    env.db
        .execute("UPDATE orders SET ordered_at='2026-10-32' WHERE id=?1", [order])
        .unwrap();
    env.close("2026-10", "soft");
    let err = env.blocked(
        "PUT",
        &format!("/api/sales/{order}"),
        json!({"channel":"BOOTH"}),
        "period_soft_closed",
    );
    assert!(err["periods"].as_array().unwrap().iter().any(|p| p["key"] == "2026-10"), "{err}");
}

// 固定資産は供用日・除却日(旧・新)と、影響する締め年・12 月・除却月を判定する。
#[test]
fn asset_guard_checks_service_disposal_and_affected_months() {
    // 供用日が締めた月。
    let mut env = Env::new();
    let asset = env.asset("2026-01-10", "2026-01-10", None);
    env.close("2026-10", "soft");
    let path = format!("/api/fixed-assets/{asset}");
    env.blocked("PUT", &path, json!({"inServiceDate":"2026-10-05"}), "period_soft_closed");
    // 除却日(新)が締めた月。
    env.blocked("PUT", &path, json!({"disposedDate":"2026-10-20"}), "period_soft_closed");

    // 除却日(旧)が締めた月。
    let mut env = Env::new();
    let asset = env.asset("2026-01-10", "2026-01-10", None);
    let path = format!("/api/fixed-assets/{asset}");
    env.call("PUT", &path, json!({"disposedDate":"2026-10-20"}), 200);
    env.close("2026-10", "soft");
    env.blocked("PUT", &path, json!({"disposedDate":"2026-11-20"}), "period_soft_closed");

    // 年末償却月(YYYY-12)だけを締めても、取得年以降の資産編集は止まる。
    let mut env = Env::new();
    let asset = env.asset("2025-03-01", "2025-03-01", None);
    env.close("2025-12", "soft");
    let err = env.blocked(
        "PUT",
        &format!("/api/fixed-assets/{asset}"),
        json!({"name":"合成機材(改)"}),
        "period_soft_closed",
    );
    assert!(err["periods"].as_array().unwrap().iter().any(|p| p["key"] == "2025-12"), "{err}");
    env.blocked("DELETE", &format!("/api/fixed-assets/{asset}"), Value::Null, "period_soft_closed");

    // 供用年がロック年で取得年より後でも、ロック年を判定する。
    let mut env = Env::new();
    let asset = env.asset("2024-12-20", "2025-01-10", None);
    env.close("2025", "hard");
    env.locked("PUT", &format!("/api/fixed-assets/{asset}"), json!({"name":"合成機材(改)"}));
}

// 経費の一括カテゴリ変更・更新は、紐づく固定資産の償却年と給与支払の期間も判定する。
#[test]
fn expense_guard_covers_bulk_assets_and_payroll() {
    // 固定資産(2024 取得、2025 ロック)に紐づく 2026 年の経費。
    let mut env = Env::new();
    let expense = env.expense("2026-01-10");
    env.asset("2024-06-01", "2024-06-01", Some(expense));
    env.close("2025", "hard");
    env.locked("PUT", &format!("/api/expenses/{expense}"), json!({"amountTaxIncluded":480001}));
    env.locked(
        "PATCH",
        "/api/expenses/bulk-category",
        json!({"items":[{"id":expense,"expectedCategory":"備品"}],"category":"消耗品費"}),
    );

    // 給与支払(締めた月に支払)に紐づく経費。
    let mut env = Env::new();
    let worker = env.payroll_worker();
    let expense = env.expense("2026-11-05");
    env.create("/api/payroll-payments", Env::payroll_body(worker, "2026-10-30", Some(expense)));
    env.close("2026-10", "soft");
    env.blocked(
        "PUT",
        &format!("/api/expenses/{expense}"),
        json!({"amountTaxIncluded":480001}),
        "period_soft_closed",
    );
    env.blocked(
        "PATCH",
        "/api/expenses/bulk-category",
        json!({"items":[{"id":expense,"expectedCategory":"備品"}],"category":"消耗品費"}),
        "period_soft_closed",
    );
}

// 給与支払の保存・削除は紐づく経費(旧・新)の計上日も判定する。
#[test]
fn payroll_payment_guard_includes_linked_expense_dates() {
    let mut env = Env::new();
    let worker = env.payroll_worker();
    let closed = env.expense("2026-10-15");
    let open = env.expense("2026-11-05");
    let id = env.create("/api/payroll-payments", Env::payroll_body(worker, "2026-11-30", Some(closed)));
    let other = env.create("/api/payroll-payments", Env::payroll_body(worker, "2026-11-30", Some(open)));
    env.close("2026-10", "soft");
    let path = format!("/api/payroll-payments/{id}");
    // 旧の紐付け先が締めた月。
    env.blocked("PUT", &path, Env::payroll_body(worker, "2026-11-30", Some(open)), "period_soft_closed");
    env.blocked("DELETE", &path, Value::Null, "period_soft_closed");
    // 新の紐付け先が締めた月。
    env.blocked(
        "PUT",
        &format!("/api/payroll-payments/{other}"),
        Env::payroll_body(worker, "2026-11-30", Some(closed)),
        "period_soft_closed",
    );
    env.blocked(
        "POST",
        "/api/payroll-payments",
        Env::payroll_body(worker, "2026-11-30", Some(closed)),
        "period_soft_closed",
    );
}

#[test]
fn rejected_month_reopen_has_no_backup_side_effects() {
    let mut env = Env::new();
    env.close("2025-12", "soft");
    env.close("2025", "hard");
    let dir = env.ctx.data_dir.join("backups");
    std::fs::create_dir_all(&dir).unwrap();
    env.locked(
        "POST",
        "/api/closing/periods/2025-12/reopen",
        json!({"confirm":true,"reason":"合成訂正","passphrase":"synthetic-passphrase"}),
    );
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
}

#[test]
fn hard_lock_checks_month_prefix_and_any_four_digit_year() {
    for (key, day) in [("2026-10", "2026-1031"), ("1999", "1999-12-32")] {
        let mut env = Env::new();
        let expense = env.expense("2026-01-05");
        env.db
            .execute("UPDATE expenses SET spent_at=?1 WHERE id=?2", rusqlite::params![day, expense])
            .unwrap();
        env.close(key, "hard");
        env.locked("PUT", &format!("/api/expenses/{expense}"), json!({"amountTaxIncluded":480001}));
    }
}

#[test]
fn hard_lock_checks_payment_date_after_fee_expense_moves() {
    let mut env = Env::new();
    let order = env.create(
        "/api/sales",
        json!({"orderNo":"F-1","orderedAt":"2025-12-01","channel":"direct","subtotalTaxIncluded":10000}),
    );
    let payment = env.call(
        "POST",
        "/api/payments",
        json!({"orderId":order,"paidOn":"2025-12-15","amount":9700,"feeAmount":300}),
        201,
    );
    let path = format!("/api/expenses/{}", payment["feeExpenseId"].as_i64().unwrap());
    let moved = env.call("PUT", &path, json!({"spentAt":"2026-01-05"}), 200);
    assert_eq!(moved["spentAt"], "2026-01-05");
    env.close("2025", "hard");
    env.locked("PUT", &path, json!({"purpose":"合成訂正"}));
}
