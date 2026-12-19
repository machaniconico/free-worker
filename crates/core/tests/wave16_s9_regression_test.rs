use base64::{engine::general_purpose::STANDARD, Engine as _};
use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
    services::receivables,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

const EXEMPT: &str = "tax_exempt_or_out_of_scope";

struct Env {
    db: Connection,
    ctx: RouterContext,
    _dir: TempDir,
    account: i64,
}

impl Env {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().canonicalize().unwrap();
        let db_file = data_dir.join("free-worker.sqlite");
        let mut env = Self {
            db: bootstrap(&db_file, true).unwrap(),
            ctx: RouterContext { data_dir, db_file },
            _dir: dir,
            account: 0,
        };
        env.account = env.create("/api/bank/accounts", json!({
            "name":"合成口座","csvProfile":{"headerRow":1,"encoding":"auto",
            "columns":{"bookedOn":"日付","description":"摘要","deposit":"入金","withdrawal":"出金","balance":"残高"}}
        }));
        env
    }

    fn call(&mut self, method: &str, path: &str, body: Value, status: u16) -> Value {
        let r = dispatch(
            &mut self.db,
            &self.ctx,
            method,
            path,
            (!body.is_null()).then_some(body),
        );
        assert_eq!(r.status, status, "{method} {path} {}", r.body);
        r.body
    }

    fn create(&mut self, path: &str, body: Value) -> i64 {
        self.call("POST", path, body, 201)["id"].as_i64().unwrap()
    }

    fn get(&mut self, path: &str) -> Value {
        self.call("GET", path, Value::Null, 200)
    }

    fn bank(&mut self, day: &str, name: &str, amount: i64) -> i64 {
        let cells = if amount > 0 {
            format!("{amount},")
        } else {
            format!(",{}", -amount)
        };
        let csv = format!("日付,摘要,入金,出金,残高\n{day},{name},{cells},\n");
        let result = self.call(
            "POST",
            &format!("/api/bank/accounts/{}/import", self.account),
            json!({"fileName":"synthetic-s9.csv","contentBase64":STANDARD.encode(csv)}),
            201,
        );
        assert_eq!(result["inserted"], 1);
        self.db
            .query_row(
                "SELECT id FROM bank_transactions WHERE description=?1",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn order(&mut self, no: &str) -> i64 {
        self.create("/api/sales",json!({"orderNo":no,"orderedAt":"2026-10-01","channel":"direct","subtotalTaxIncluded":33000}))
    }

    fn paid(&mut self) -> i64 {
        let id = self.order("original");
        self.create(
            "/api/payments",
            json!({"orderId":id,"paidOn":"2026-10-10","amount":33000}),
        );
        id
    }

    fn payout(&mut self, day: &str, refund: Option<(i64, i64)>, status: u16) -> (i64, Value) {
        let sale = self.order(day);
        let mut lines = vec![json!({"kind":"sale","orderId":sale,"grossAmount":33000})];
        let (amount, fee) = if let Some((id, amount)) = refund {
            lines.push(json!({"kind":"refund","orderId":id,"grossAmount":amount}));
            (amount, 0)
        } else {
            (0, 1100)
        };
        let net = 33000 - amount - fee;
        let tid = self.bank(day, day, net);
        let mut body = json!({"platform":"booth","statementRef":day,"periodStart":"2026-10-01",
            "periodEnd":"2026-10-31","grossTotal":33000,"refundTotal":amount,"feeTotal":fee,
            "withholdingTotal":0,"payoutAmount":net,"bankTransactionId":tid,"lines":lines});
        if fee > 0 {
            body["fee"] = json!({"invoiceStatus":EXEMPT,"vendor":"合成手数料"});
        }
        let staged = self.call("POST", "/api/platform-payouts", body, 201);
        let id = staged["id"].as_i64().unwrap();
        let result = self.call(
            "POST",
            &format!("/api/platform-payouts/{id}/confirm"),
            json!({"confirm":true,"stageDigest":staged["digest"]}),
            status,
        );
        if status == 409 {
            assert_eq!(result["error"], "payout_confirm_failed");
            assert!(
                result["failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|f| f["code"] == "payout_line_refund_invalid"),
                "{result}"
            );
        }
        (id, result)
    }

    fn void(&mut self, id: i64, status: u16) {
        let out = self.call(
            "POST",
            &format!("/api/platform-payouts/{id}/void"),
            json!({"confirm":true,"reason":"合成データ訂正"}),
            status,
        );
        if status == 409 {
            assert_eq!(out["error"], "payout_state_diverged");
        }
    }

    fn check_refund(&self, id: i64, total: i64) {
        let r = receivables::for_order(
            &self.db,
            id,
            receivables::resolve_as_of(Some("2026-12-31")).unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (r.claim_reduction, r.cash_refund, r.settled_amount),
            (total, total, 33000 - total)
        );
        if total == 0 {
            let remaining: i64 = self
                .db
                .query_row(
                    "SELECT COUNT(*) FROM order_receivable_events WHERE order_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(remaining, 0);
        }
        let flags: (String, String) = self
            .db
            .query_row(
                "SELECT payment_status,refund_status FROM orders WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(flags, (r.payment_status, r.refund_status));
        assert_eq!(
            flags.1,
            match total {
                0 => "none",
                33000 => "refunded",
                _ => "partial",
            }
        );
        if total < 33000 {
            assert_eq!(flags.0, "paid");
        }
    }
}

#[test]
fn cumulative_refunds_reject_excess_and_void_in_reverse_order() {
    let mut e = Env::new();
    let id = e.paid();
    let (first, _) = e.payout("2026-11-10", Some((id, 20000)), 200);
    let (second, _) = e.payout("2026-11-20", Some((id, 10000)), 200);
    e.check_refund(id, 30000);
    e.payout("2026-11-25", Some((id, 23000)), 409);
    e.void(first, 409);
    e.check_refund(id, 30000);
    e.void(second, 200);
    e.check_refund(id, 20000);
    e.void(first, 200);
    e.check_refund(id, 0);
}

#[test]
fn equal_refunds_accumulate_and_full_refund_syncs_payment_status() {
    let mut e = Env::new();
    let id = e.paid();
    let (a, _) = e.payout("2026-11-10", Some((id, 10000)), 200);
    let (b, _) = e.payout("2026-11-20", Some((id, 10000)), 200);
    e.check_refund(id, 20000);
    let (c, _) = e.payout("2026-11-23", Some((id, 13000)), 200);
    e.check_refund(id, 33000);
    for (batch, total) in [(c, 20000), (b, 10000), (a, 0)] {
        e.void(batch, 200);
        e.check_refund(id, total);
    }
}

#[test]
fn backdated_refunds_are_rejected_even_when_cash_would_cover_both() {
    let mut e = Env::new();
    let id = e.paid();
    let (batch, _) = e.payout("2026-11-20", Some((id, 25000)), 200);
    e.payout("2026-11-05", Some((id, 25000)), 409);
    e.payout("2026-11-06", Some((id, 1000)), 409);
    e.check_refund(id, 25000);
    e.void(batch, 200);
    e.check_refund(id, 0);
}

#[test]
fn withdrawal_blocks_reverse_subcontract_links_and_candidate() {
    let mut e = Env::new();
    let vendor = e.create(
        "/api/vendors",
        json!({"name":"合成外注先","isIndividual":false,"withholdingRequired":false}),
    );
    let sub = e.create(
        "/api/subcontract-orders",json!({"vendorId":vendor,"orderNo":"sub-1","title":"制作",
        "orderedOn":"2026-10-01","dueDate":"2026-11-30","status":"paid","paidOn":"2026-11-10",
        "obligationConfirmedOn":"2026-11-10","reportableReward":11000,"grossAmount":11000,"withholdingTax":0}));
    let path = format!("/api/subcontract-orders/{sub}");
    let proposal = format!("{path}/expense-proposal");
    let expense = e.create(
        "/api/expenses",json!({"vendor":"合成外注先","category":"外注費","spentAt":"2026-11-10","amountTaxIncluded":11000}));
    let initial = e.get(&proposal);
    assert_eq!(initial["duplicateCandidates"][0]["expenseId"], expense);
    let tid = e.bank("2026-11-10", "OUT", -11000);
    let staged = e.call(
        "POST",
        "/api/bank/withdrawal-reconciliations",
        json!({"bankTransactionId":tid,
        "lines":[{"kind":"expense","amount":11000,"expenseId":expense}]}),
        201,
    );
    for confirmed in [false, true] {
        if confirmed {
            e.call(
                "POST",
                "/api/bank/withdrawal-reconciliations/confirm",
                json!({"confirm":true,
            "items":[{"id":staged["id"],"digest":staged["digest"]}]}),
                200,
            );
        }
        assert_eq!(
            e.call("PUT", &path, json!({"expenseId":expense}), 409)["error"],
            "expense_already_linked"
        );
        let p = e.get(&proposal);
        assert_eq!(p["duplicateCandidates"], json!([]));
        for preview in [&initial, &p] {
            let error = e.call(
                "POST",
                &format!("{proposal}/confirm"),
                json!({"confirm":true, "resolution":"link_existing",
                    "expenseId":expense, "previewDigest":preview["previewDigest"]}),
                409,
            );
            assert_eq!(error["error"], "expense_already_linked");
        }
    }
}

fn check_exempt(expense: &Value) {
    assert_eq!(expense["invoiceStatus"], EXEMPT);
    assert_eq!(expense["taxAmount"], 0);
    assert_eq!(expense["taxRateBps"], 0);
}

#[test]
fn exempt_fee_without_rate() {
    let mut e = Env::new();
    let (_, out) = e.payout("2026-11-10", None, 200);
    check_exempt(&e.get(&format!("/api/expenses/{}", out["feeExpenseId"])));
}

#[test]
fn exempt_withdrawal_preview_and_confirm_without_rate() {
    let mut e = Env::new();
    e.create(
        "/api/bank/rules",
        json!({"name":"合成提案","pattern":"SHOP","action":"expense_proposal",
        "direction":"out","expenseCategory":"通信費","invoiceStatus":EXEMPT}),
    );
    let tid = e.bank("2026-11-10", "SHOP", -11000);
    let path = format!("/api/bank/withdrawals/{tid}/expense-proposal");
    let p = e.get(&path);
    check_exempt(&p["draft"]);
    let out = e.call(
        "POST",
        &format!("{path}/confirm"),
        json!({"confirm":true,"resolution":"create","previewDigest":p["previewDigest"]}),
        201,
    );
    check_exempt(&e.get(&format!("/api/expenses/{}", out["expenseId"])));
}

#[test]
fn withdrawal_confirm_recalculates_exempt_override() {
    let mut e = Env::new();
    let tid = e.bank("2026-11-10", "OTHER", -11000);
    let path = format!("/api/bank/withdrawals/{tid}/expense-proposal");
    let p = e.get(&path);
    assert_eq!(p["draft"]["taxAmount"], 1000);
    let out = e.call(
        "POST",
        &format!("{path}/confirm"),
        json!({"confirm":true,"resolution":"create","previewDigest":p["previewDigest"],
            "overrides":{"category":"通信費","invoiceStatus":EXEMPT}}),
        201,
    );
    check_exempt(&e.get(&format!("/api/expenses/{}", out["expenseId"])));
}
