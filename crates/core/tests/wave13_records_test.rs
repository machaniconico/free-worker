//! Exercise workflow boundaries with synthetic rows in the existing ledger schema.
use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};

fn request(c: &mut Connection, method: &str, path: &str, body: Value, status: u16) -> Value {
    let ctx = RouterContext {
        data_dir: Default::default(),
        db_file: Default::default(),
    };
    let r = dispatch(c, &ctx, method, path, Some(body));
    assert_eq!(r.status, status, "{method} {path}: {}", r.body);
    r.body
}

#[test]
fn imported_candidate_and_atomic_rollback_of_invalid_override() {
    let mut c = bootstrap_in_memory(true).unwrap();
    let v = request(
        &mut c,
        "POST",
        "/api/vendors",
        json!({"name":"Synthetic Studio"}),
        201,
    );
    let order = request(
        &mut c,
        "POST",
        "/api/subcontract-orders",
        json!({"vendorId":v["id"],"orderNo":"PO1","title":"sample","orderedOn":"2025-08-01","dueDate":"2025-08-31","status":"paid","paidOn":"2025-08-30","grossAmount":150000}),
        201,
    );
    let path = format!("/api/subcontract-orders/{}/expense-proposal", order["id"]);
    let e = request(
        &mut c,
        "POST",
        "/api/expenses",
        json!({"spentAt":"2025-08-30","vendor":"synthetic　studio","amountTaxIncluded":150000,"category":"外注費"}),
        201,
    );
    c.execute("INSERT INTO import_batches(profile_snapshot_json,target,source_key,file_name,file_sha256,file_size_bytes,detected_encoding,preview_digest,row_count,status,confirmed_at)
        VALUES('{}','expenses','sample','sample.csv',?1,1,'utf-8',?2,1,'confirmed',CURRENT_TIMESTAMP)",["a".repeat(64),"b".repeat(64)]).unwrap();
    let batch = c.last_insert_rowid();
    c.execute("INSERT INTO import_row_links(batch_id,row_no,row_status,expense_id) VALUES(?1,1,'imported',?2)",[batch,e["id"].as_i64().unwrap()]).unwrap();
    let preview = request(&mut c, "GET", &path, Value::Null, 200);
    let candidate = &preview["duplicateCandidates"][0];
    assert_eq!(candidate["source"], "csv_import");
    assert_eq!(candidate["importBatchId"], batch);
    assert_eq!(candidate["vendorMatch"], true);
    request(
        &mut c,
        "POST",
        "/api/closing/periods/2025-08/close",
        json!({"confirm":true}),
        200,
    );
    let snapshot = |c: &Connection| {
        c.query_row("SELECT (SELECT count(*) FROM audit_logs),(SELECT count(*) FROM expenses),status FROM period_closures WHERE period_key='2025-08'",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?))).unwrap()
    };
    let before = snapshot(&c);
    request(
        &mut c,
        "POST",
        &format!("{path}/confirm"),
        json!({"confirm":true,"resolution":"create","acknowledgeDuplicates":true,
        "previewDigest":preview["previewDigest"],"closingOverride":{"confirm":true,"reason":"合成データ訂正"},"overrides":{"taxRateBps":123}}),
        400,
    );
    assert_eq!(before, snapshot(&c));
    assert_eq!(request(&mut c, "GET", &path, Value::Null, 200), preview);
}

#[test]
fn blue_cap_in_opening_year_is_shared_with_promotion() {
    let mut c = bootstrap_in_memory(true).unwrap();
    c.execute("INSERT INTO business_profiles(trade_name,blue_return_enabled,business_start_date) VALUES(?1,1,?2)",["Synthetic","2026-12-01"]).unwrap();
    for (amount, available) in [(250001, false), (250000, true)] {
        let e = request(
            &mut c,
            "POST",
            "/api/expenses",
            json!({"spentAt":"2026-12-02","amountTaxIncluded":amount,"category":"備品"}),
            201,
        );
        let path = format!("/api/expenses/{}/asset-promotion", e["id"]);
        let v = request(&mut c, "GET", &path, Value::Null, 200);
        assert_eq!(v["blueSmallAsset"]["remainingYen"], 250000);
        let option = &v["candidate"]["options"][0];
        assert_eq!(option["available"], available);
        if !available {
            assert_eq!(option["unavailableReason"], "annual_cap_exceeded")
        }
        request(
            &mut c,
            "POST",
            &path,
            json!({"method":"blue_small_asset","assetCode":"A","name":"合成資産"}),
            if available { 201 } else { 409 },
        );
    }
    let v = request(
        &mut c,
        "GET",
        "/api/fixed-assets/promotion-candidates?year=2026",
        Value::Null,
        200,
    );
    assert_eq!(v["blueSmallAsset"]["remainingYen"], 0);
    assert_eq!(v["blueSmallAsset"]["usedYen"], 250000);
}

#[test]
fn staged_reconciliation_blocks_default_hard_close() {
    let mut c = bootstrap_in_memory(true).unwrap();
    c.execute("INSERT INTO bank_accounts(name) VALUES(?1)", ["Synthetic"])
        .unwrap();
    c.execute("INSERT INTO bank_transactions(bank_account_id,booked_on,direction,amount,description,description_norm,source_file_sha256,source_file_name,source_row_no,dedupe_key)
        VALUES(?1,'2025-08-15','in',1,'sample','sample',?2,'sample.csv',1,?3)",rusqlite::params![c.last_insert_rowid(),"a".repeat(64),"b".repeat(64)]).unwrap();
    c.execute("INSERT INTO reconciliations(bank_transaction_id,status,stage_digest) VALUES(?1,'staged',?2)",rusqlite::params![c.last_insert_rowid(),"c".repeat(64)]).unwrap();
    for (mode, status) in [("hard", 409), ("soft", 200)] {
        request(
            &mut c,
            "PUT",
            "/api/settings/closing-policy",
            json!({"monthDefaultMode":mode}),
            200,
        );
        let v = request(
            &mut c,
            "POST",
            "/api/closing/periods/2025-08/close",
            json!({"confirm":true}),
            status,
        );
        if status == 409 {
            assert_eq!(v["error"], "period_has_staged_work")
        } else {
            assert_eq!(v["warnings"][0], "period_has_staged_work")
        }
    }
}

#[test]
fn locked_year_allows_followup_and_cost_changes_with_row_backups() {
    let mut c = bootstrap_in_memory(true).unwrap();
    c.execute("INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included) VALUES(?1,'2025-12-01','direct',1000)",["Synthetic"]).unwrap();
    let order = c.last_insert_rowid();
    request(
        &mut c,
        "POST",
        "/api/closing/periods/2025/close",
        json!({"confirm":true}),
        200,
    );
    for (path, entity, body) in [
        (
            "/api/ar-followups",
            "ar_followups",
            json!({"orderId":order,"contactedOn":"2025-12-05","channel":"email"}),
        ),
        (
            "/api/cashflow/fixed-costs",
            "cashflow_fixed_costs",
            json!({"name":"合成家賃","category":"家賃","amount":1000,"dayOfMonth":31,"startMonth":"2025-12"}),
        ),
    ] {
        let row = request(&mut c, "POST", path, body, 201);
        let item = format!("{path}/{}", row["id"]);
        request(&mut c, "PUT", &item, json!({"note":"synthetic"}), 200);
        request(&mut c, "DELETE", &item, Value::Null, 200);
        let count:i64=c.query_row("SELECT count(*) FROM app_settings WHERE key LIKE ?1 AND json_extract(value,'$.note')=?2",
            rusqlite::params![format!("row_backup:{entity}:{}:%",row["id"]),"synthetic"],|r|r.get(0)).unwrap();
        assert_eq!(count, 1);
        for action in ["create", "update", "delete"] {
            let n: i64 = c
                .query_row(
                    "SELECT count(*) FROM audit_logs WHERE entity_type=?1 AND action=?2",
                    [entity, action],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1);
        }
    }
}

fn payment_fee_expense(c: &mut Connection) -> i64 {
    let sale = request(
        c,
        "POST",
        "/api/sales",
        json!({"orderNo":"FEE-1","orderedAt":"2024-08-01","channel":"direct","subtotalTaxIncluded":10000000}),
        201,
    );
    let payment = request(
        c,
        "POST",
        "/api/payments",
        json!({"orderId":sale["id"],"paidOn":"2024-08-30","amount":9850000,"feeAmount":150000}),
        201,
    );
    payment["feeExpenseId"].as_i64().unwrap()
}

#[test]
fn promotion_excludes_month_only_payment_fee_and_skips_invalid_dates() {
    let mut c = bootstrap_in_memory(true).unwrap();
    let fee = payment_fee_expense(&mut c);
    let fee_preview = request(
        &mut c,
        "GET",
        &format!("/api/expenses/{fee}/asset-promotion"),
        Value::Null,
        200,
    );
    assert_eq!(fee_preview["excludedReason"], "linked_to_other_record");
    assert_eq!(fee_preview.get("candidate"), Some(&Value::Null));

    let expense = request(
        &mut c,
        "POST",
        "/api/expenses",
        json!({"spentAt":"2024-08","category":"備品","amountTaxIncluded":150000}),
        201,
    );
    let preview = request(
        &mut c,
        "GET",
        &format!("/api/expenses/{}/asset-promotion", expense["id"]),
        Value::Null,
        200,
    );
    assert_eq!(preview["excludedReason"], "invalid_spent_at");
    assert_eq!(preview.get("candidate"), Some(&Value::Null));
    let list = request(
        &mut c,
        "GET",
        "/api/fixed-assets/promotion-candidates?year=2024",
        Value::Null,
        200,
    );
    assert_eq!(list["candidates"], json!([]));
    for excluded in [fee_preview, preview] {
        assert_eq!(excluded["year"], 2024);
        assert_eq!(excluded["thresholds"], list["thresholds"]);
        assert_eq!(excluded["sourceIds"], json!(["S18"]));
        for key in ["sourcesCheckedOn", "disclaimer"] {
            assert!(excluded[key].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(excluded[key], list[key]);
        }
    }

    c.execute(
        "INSERT INTO expenses(spent_at,category,amount_tax_included) VALUES(?1,'備品',150000)",
        ["不明"],
    )
    .unwrap();
    let path = format!("/api/expenses/{}/asset-promotion", c.last_insert_rowid());
    let fallback = request(&mut c, "GET", &path, Value::Null, 200);
    assert_eq!(fallback["year"], chrono::Datelike::year(&chrono::Local::now()));
    assert_eq!(fallback["excludedReason"], "invalid_spent_at");
    assert_eq!(fallback.get("candidate"), Some(&Value::Null));
}

#[test]
fn subcontract_warns_about_asset_fee_and_payroll_expenses_but_rejects_linking() {
    let mut c = bootstrap_in_memory(true).unwrap();
    let fee = payment_fee_expense(&mut c);
    request(
        &mut c,
        "PUT",
        &format!("/api/expenses/{fee}"),
        json!({"spentAt":"2024-08-30"}),
        200,
    );
    let expense = request(
        &mut c,
        "POST",
        "/api/expenses",
        json!({"spentAt":"2024-08-30","amountTaxIncluded":150000,"category":"備品"}),
        201,
    );
    let asset_expense = expense["id"].as_i64().unwrap();
    let payroll = request(
        &mut c,
        "POST",
        "/api/expenses",
        json!({"spentAt":"2024-08-30","amountTaxIncluded":150000,"category":"給与"}),
        201,
    );
    let payroll = payroll["id"].as_i64().unwrap();
    c.execute(
        "INSERT INTO payroll_workers(name,worker_type) VALUES(?1,'employee')",
        ["Synthetic"],
    )
    .unwrap();
    c.execute(
        "INSERT INTO payroll_payments(worker_id,fiscal_year,pay_month,paid_on,gross_pay,net_pay,expense_id)
         VALUES(?1,2024,'2024-08','2024-08-30',150000,150000,?2)",
        [c.last_insert_rowid(), payroll],
    )
    .unwrap();
    request(
        &mut c,
        "POST",
        &format!("/api/expenses/{asset_expense}/asset-promotion"),
        json!({"method":"lump_sum_3y","assetCode":"A","name":"合成資産"}),
        201,
    );
    let vendor = request(
        &mut c,
        "POST",
        "/api/vendors",
        json!({"name":"Synthetic"}),
        201,
    );
    let order = request(
        &mut c,
        "POST",
        "/api/subcontract-orders",
        json!({"vendorId":vendor["id"],"orderNo":"PO1","title":"sample","orderedOn":"2024-08-01","dueDate":"2024-08-31","status":"paid","paidOn":"2024-08-30","grossAmount":150000}),
        201,
    );
    let path = format!("/api/subcontract-orders/{}", order["id"]);
    let proposal = format!("{path}/expense-proposal");
    let preview = request(&mut c, "GET", &proposal, Value::Null, 200);
    let candidates = preview["duplicateCandidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 3);
    let error = request(
        &mut c,
        "POST",
        &format!("{proposal}/confirm"),
        json!({"confirm":true,"resolution":"create","previewDigest":preview["previewDigest"]}),
        409,
    );
    assert_eq!(error["error"], "duplicate_candidates_unacknowledged");
    let stale = request(
        &mut c,
        "POST",
        &format!("{proposal}/confirm"),
        json!({"confirm":true,"resolution":"link_existing","expenseId":fee,"previewDigest":"stale"}),
        409,
    );
    assert_eq!(stale["error"], "preview_stale");
    for id in [asset_expense, fee, payroll] {
        assert!(candidates.iter().any(|x| x["expenseId"] == id));
        let error = request(
            &mut c,
            "POST",
            &format!("{proposal}/confirm"),
            json!({"confirm":true,"resolution":"link_existing","expenseId":id,"previewDigest":preview["previewDigest"]}),
            409,
        );
        assert_eq!(error["error"], "expense_already_linked");
        let error = request(&mut c, "PUT", &path, json!({"expenseId":id}), 409);
        assert_eq!(error["error"], "expense_already_linked");
    }
    assert_eq!(request(&mut c, "GET", &proposal, Value::Null, 200), preview);

    // A legacy duplicate may be kept, but unlinking it affects later depreciation years.
    c.execute(
        "UPDATE subcontractor_orders SET expense_id=?1 WHERE id=?2",
        [asset_expense, order["id"].as_i64().unwrap()],
    )
    .unwrap();
    let kept = request(&mut c, "PUT", &path, json!({"title":"updated"}), 200);
    assert_eq!(kept["expenseId"], asset_expense);
    request(
        &mut c,
        "POST",
        "/api/closing/periods/2025/close",
        json!({"confirm":true}),
        200,
    );
    let locked = request(&mut c, "PUT", &path, json!({"expenseId":null}), 409);
    assert_eq!(locked["error"], "period_locked");
}

#[test]
fn cashflow_history_includes_timestamped_refund_on_cutoff_day() {
    let mut c = bootstrap_in_memory(true).unwrap();
    c.execute(
        "INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included)
         VALUES(?1,'2026-04-01','direct',1000)",
        ["Synthetic"],
    )
    .unwrap();
    let order = c.last_insert_rowid();
    for (date, amount) in [("2026-04-30T15:00:00Z", 300), ("2026-05-01", 500)] {
        c.execute(
            "INSERT INTO order_receivable_events(order_id,kind,effective_on,status,cash_refund)
             VALUES(?1,'refund',?2,'partial',?3)",
            rusqlite::params![order, date, amount],
        )
        .unwrap();
    }
    let history = request(
        &mut c,
        "GET",
        "/api/cashflow/history?months=1&asOf=2026-04-30",
        Value::Null,
        200,
    );
    assert_eq!(history["months"][0]["outflow"], 300);
    assert_eq!(history["totals"]["net"], -300);
}
