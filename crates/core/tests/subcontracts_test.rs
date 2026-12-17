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

fn vendor_json(name: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut v = json!({ "name": name });
    for (k, val) in extra {
        v[k] = val;
    }
    v
}

fn order_json(vendor_id: &i64, order_no: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut v = json!({
        "orderNo": order_no,
        "vendorId": vendor_id,
        "title": "製造委託",
        "orderedOn": "2026-01-01",
        "dueDate": "2026-03-01",
        "grossAmount": 100000
    });
    for (k, val) in extra {
        v[k] = val;
    }
    v
}

fn mk_vendor(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    extra: Vec<(&str, Value)>,
) -> Value {
    let (s, b) = post(
        conn,
        ctx,
        "/api/vendors",
        vendor_json("外注先テスト", extra),
    );
    assert_eq!(s, 201);
    b
}

#[test]
fn subcontracts_vendor_crud_and_defaults() {
    let (_d, ctx, mut conn) = setup!();
    let v = mk_vendor(&mut conn, &ctx, vec![]);
    assert_eq!(v["isIndividual"], json!(true));
    assert_eq!(v["withholdingRequired"], json!(false));
    let id = v["id"].as_i64().unwrap();
    let (s, _) = get(&mut conn, &ctx, &format!("/api/vendors/{id}"));
    assert_eq!(s, 200);
    let (s, b) = put(
        &mut conn,
        &ctx,
        &format!("/api/vendors/{id}"),
        json!({"paymentTermsDays": 30}),
    );
    assert_eq!(s, 200);
    assert_eq!(b["paymentTermsDays"], json!(30));
    assert_eq!(b["name"], json!("外注先テスト"));
    assert_eq!(del(&mut conn, &ctx, &format!("/api/vendors/{id}")), 204);
    let (s, _) = get(&mut conn, &ctx, &format!("/api/vendors/{id}"));
    assert_eq!(s, 404);
}

#[test]
fn subcontracts_vendor_rejects_my_number_and_terms() {
    let (_d, ctx, mut conn) = setup!();
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        vendor_json("A", vec![("myNumber", json!("123456789012"))]),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        vendor_json("B", vec![("note", json!("連絡先 123456789012 です"))]),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        vendor_json("C", vec![("paymentTermsDays", json!(0))]),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        vendor_json("D", vec![("paymentTermsDays", json!(61))]),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        vendor_json("E", vec![("paymentTermsDays", json!(60))]),
    );
    assert_eq!(s, 201);
}

#[test]
fn subcontracts_order_crud_and_net_payable() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-1",
            vec![
                ("taxAmount", json!(10000)),
                ("withholdingTax", json!(10210)),
                ("netPayable", json!(89790)),
            ],
        ),
    );
    assert_eq!(s, 201);
    assert_eq!(b["netPayable"], json!(89790));
    let id = b["id"].as_i64().unwrap();
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-2",
            vec![
                ("taxAmount", json!(10000)),
                ("withholdingTax", json!(10210)),
                ("netPayable", json!(1)),
            ],
        ),
    );
    assert_eq!(s, 400);
    let (s, _) = get(&mut conn, &ctx, &format!("/api/subcontract-orders/{id}"));
    assert_eq!(s, 200);
    let (s, b) = put(
        &mut conn,
        &ctx,
        &format!("/api/subcontract-orders/{id}"),
        json!({"title": "改訂版"}),
    );
    assert_eq!(s, 200);
    assert_eq!(b["title"], json!("改訂版"));
    assert_eq!(
        del(&mut conn, &ctx, &format!("/api/subcontract-orders/{id}")),
        204
    );
    let (s, _) = get(&mut conn, &ctx, &format!("/api/subcontract-orders/{id}"));
    assert_eq!(s, 404);
}

#[test]
fn subcontracts_order_payment_due_60_days() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-59",
            vec![
                ("deliveredOn", json!("2026-01-01")),
                ("dueDate", json!("2026-03-01")),
            ],
        ),
    );
    assert_eq!(s, 201);
    assert!(!b["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w == "payment_due_exceeds_60_days"));
    assert_eq!(b["deadlineIsEstimated"], json!(false));
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-60",
            vec![
                ("deliveredOn", json!("2026-01-01")),
                ("dueDate", json!("2026-03-02")),
            ],
        ),
    );
    assert_eq!(s, 201);
    assert!(b["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w == "payment_due_exceeds_60_days"));
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-est",
            vec![("expectedDeliveryOn", json!("2026-01-01"))],
        ),
    );
    assert_eq!(s, 201, "{}", b);
    assert_eq!(b["deadlineIsEstimated"], json!(true));
}

#[test]
fn subcontracts_order_terms_not_notified_warning() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (_s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-nt", vec![]),
    );
    assert!(b["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w == "terms_not_notified"));
    let (_s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-ok",
            vec![("termsNotifiedOn", json!("2026-01-01"))],
        ),
    );
    assert!(!b["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w == "terms_not_notified"));
}

#[test]
fn subcontracts_order_invalid_amount_and_duplicate() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-neg", vec![("grossAmount", json!(0))]),
    );
    assert_eq!(s, 400);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-dup", vec![]),
    );
    assert_eq!(s, 201);
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-dup", vec![]),
    );
    assert_eq!(s, 409);
}

#[test]
fn subcontracts_print_purchase_order_missing_and_complete() {
    let (_d, ctx, mut conn) = setup!();
    let (s, _) = post(
        &mut conn,
        &ctx,
        "/api/profile",
        json!({"tradeName": "カマチ工房"}),
    );
    assert_eq!(s, 201);
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (_s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-miss", vec![]),
    );
    let id = b["id"].as_i64().unwrap();
    let (s, p) = get(&mut conn, &ctx, &format!("/api/print/purchase-order/{id}"));
    assert_eq!(s, 200);
    assert_eq!(p["issuerName"], json!("カマチ工房"));
    assert_eq!(p["article3"]["complete"], json!(false));
    assert!(p["article3"]["missing"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "delivery_place"));
    let (_s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-full",
            vec![
                ("expectedDeliveryOn", json!("2026-02-01")),
                ("deliveryPlace", json!("本社")),
                ("inspectionRequired", json!(true)),
                ("inspectionDueOn", json!("2026-02-15")),
                ("paymentMethod", json!("bank_transfer")),
            ],
        ),
    );
    let id2 = b["id"].as_i64().unwrap();
    let (_s, p2) = get(&mut conn, &ctx, &format!("/api/print/purchase-order/{id2}"));
    assert_eq!(p2["article3"]["complete"], json!(true));
    assert_eq!(p2["article3"]["missing"], json!([]));
    let (s, _) = get(&mut conn, &ctx, "/api/print/purchase-order/9999");
    assert_eq!(s, 404);
}

#[test]
fn subcontracts_agenda_withholding_general_nontokurei() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(
        &mut conn,
        &ctx,
        vec![
            ("withholdingRequired", json!(true)),
            ("withholdingCategory", json!("general_204")),
        ],
    )["id"]
        .as_i64()
        .unwrap();
    let (_s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-g1",
            vec![
                ("status", json!("paid")),
                ("paidOn", json!("2026-05-15")),
                ("withholdingTax", json!(1000)),
                ("obligationConfirmedOn", json!("2026-05-15")),
            ],
        ),
    );
    let id = b["id"].as_i64().unwrap();
    let (s, a) = get(&mut conn, &ctx, "/api/agenda?today=2026-06-01");
    assert_eq!(s, 200);
    let items = a["alerts"].as_array().unwrap();
    let item = items
        .iter()
        .find(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(id))
        .unwrap();
    assert_eq!(item["dueDate"], json!("2026-06-10"));
}

#[test]
fn subcontracts_agenda_withholding_professional_tokurei() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(
        &mut conn,
        &ctx,
        vec![
            ("withholdingRequired", json!(true)),
            ("withholdingCategory", json!("professional_tokurei")),
        ],
    )["id"]
        .as_i64()
        .unwrap();
    let (s, b1) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-p1",
            vec![
                ("status", json!("paid")),
                ("paidOn", json!("2026-03-10")),
                ("withholdingTax", json!(500)),
                ("withholdingSpecialApproved", json!(true)),
                ("obligationConfirmedOn", json!("2026-03-10")),
            ],
        ),
    );
    assert_eq!(s, 201, "{}", b1);
    let id1 = b1["id"].as_i64().unwrap();
    let (s, a1) = get(&mut conn, &ctx, "/api/agenda?today=2026-07-01");
    assert_eq!(s, 200, "{}", a1);
    let i1 = a1["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(id1))
        .unwrap();
    assert_eq!(i1["dueDate"], json!("2026-07-10"));

    let (s, b2) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-p2",
            vec![
                ("status", json!("paid")),
                ("paidOn", json!("2026-09-10")),
                ("withholdingTax", json!(500)),
                ("withholdingSpecialApproved", json!(true)),
                ("obligationConfirmedOn", json!("2026-09-10")),
            ],
        ),
    );
    assert_eq!(s, 201, "{}", b2);
    let id2 = b2["id"].as_i64().unwrap();
    let (s, a2) = get(&mut conn, &ctx, "/api/agenda?today=2027-01-10");
    assert_eq!(s, 200, "{}", a2);
    let i2 = a2["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(id2))
        .unwrap();
    assert_eq!(i2["dueDate"], json!("2027-01-20"));

    let (s, b3) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-p3",
            vec![
                ("status", json!("paid")),
                ("paidOn", json!("2026-05-01")),
                ("withholdingTax", json!(500)),
                ("withholdingSpecialApproved", json!(false)),
                ("obligationConfirmedOn", json!("2026-05-01")),
            ],
        ),
    );
    assert_eq!(s, 201, "{}", b3);
    let id3 = b3["id"].as_i64().unwrap();
    let (s, a3) = get(&mut conn, &ctx, "/api/agenda?today=2026-06-01");
    assert_eq!(s, 200, "{}", a3);
    let i3 = a3["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(id3))
        .unwrap();
    assert_eq!(i3["dueDate"], json!("2026-06-10"));
}

#[test]
fn subcontracts_withholding_before_paid_and_after_remitted() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(
        &mut conn,
        &ctx,
        vec![
            ("withholdingRequired", json!(true)),
            ("withholdingCategory", json!("general_204")),
        ],
    )["id"]
        .as_i64()
        .unwrap();
    let (_s, unpaid) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(&vid, "SO-np", vec![("withholdingTax", json!(500))]),
    );
    let unpaid_id = unpaid["id"].as_i64().unwrap();
    let (_s, a) = get(&mut conn, &ctx, "/api/agenda?today=2026-07-01");
    assert!(
        !a["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "subcontract_withholding"
                && i["ref"]["orderId"] == json!(unpaid_id))
    );

    let (_s, remitted) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-rem",
            vec![
                ("status", json!("paid")),
                ("paidOn", json!("2026-05-01")),
                ("withholdingTax", json!(500)),
                ("withholdingRemittedOn", json!("2026-06-05")),
                ("obligationConfirmedOn", json!("2026-05-01")),
            ],
        ),
    );
    let rid = remitted["id"].as_i64().unwrap();
    let (_s, a_before) = get(&mut conn, &ctx, "/api/agenda?today=2026-06-01");
    assert!(a_before["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(rid)));
    let (_s, a_after) = get(&mut conn, &ctx, "/api/agenda?today=2026-07-01");
    assert!(!a_after["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["kind"] == "subcontract_withholding" && i["ref"]["orderId"] == json!(rid)));
}

#[test]
fn subcontracts_confirmed_2026_paid_2027_preserve_dates() {
    let (_d, ctx, mut conn) = setup!();
    let vid = mk_vendor(&mut conn, &ctx, vec![])["id"].as_i64().unwrap();
    let (s, b) = post(
        &mut conn,
        &ctx,
        "/api/subcontract-orders",
        order_json(
            &vid,
            "SO-split",
            vec![
                ("obligationConfirmedOn", json!("2026-12-20")),
                ("status", json!("paid")),
                ("withholdingTax", json!(500)),
                ("paidOn", json!("2027-01-05")),
                ("withholdingRemittedOn", json!("2027-02-05")),
            ],
        ),
    );
    assert_eq!(s, 201);
    let id = b["id"].as_i64().unwrap();
    let (_s, got) = get(&mut conn, &ctx, &format!("/api/subcontract-orders/{id}"));
    assert_eq!(got["obligationConfirmedOn"], json!("2026-12-20"));
    assert_eq!(got["paidOn"], json!("2027-01-05"));
    assert_eq!(got["withholdingRemittedOn"], json!("2027-02-05"));
}

#[test]
fn subcontracts_date_effective_holiday_overrides_are_applied_per_deadline() {
    use free_worker_core::{
        db::bootstrap_in_memory,
        router::{dispatch, RouterContext},
        rules::resolver::{put_override, OverrideInput},
    };
    use serde_json::json;

    let mut conn = bootstrap_in_memory(true).unwrap();
    let ctx = RouterContext {
        data_dir: std::env::temp_dir(),
        db_file: std::env::temp_dir().join("unused-s701-holiday.db"),
    };
    let holiday_override: OverrideInput = serde_json::from_value(json!({
        "fiscalYear": 2026,
        "rulePath": "calendar.holidays",
        "value": ["2026-09-10"],
        "reason": "Synthetic closure for independent review",
        "effectiveFrom": "2026-07-01"
    }))
    .unwrap();
    put_override(&mut conn, holiday_override, "test").unwrap();

    let vendor = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/vendors",
        Some(json!({ "name": "Synthetic vendor" })),
    );
    assert_eq!(vendor.status, 201, "{}", vendor.body);

    let mut ids = Vec::new();
    for (no, paid) in [("earlier", "2026-01-10"), ("later", "2026-08-10")] {
        let order = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/subcontract-orders",
            Some(json!({
                "vendorId": vendor.body["id"], "orderNo": no, "title": no,
                "orderedOn": "2026-01-01", "dueDate": paid, "paidOn": paid,
                "status": "paid", "grossAmount": 100000, "withholdingTax": 10210
            })),
        );
        assert_eq!(order.status, 201, "{}", order.body);
        ids.push(order.body["id"].as_i64().unwrap());
    }

    let forecast = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/cashflow/summary?from=2026-01&months=12&asOf=2026-01-01",
        None,
    );
    assert_eq!(forecast.status, 200, "{}", forecast.body);
    let entries = forecast.body["entries"].as_array().unwrap();
    for (id, due) in [(ids[0], "2026-02-10"), (ids[1], "2026-09-11")] {
        let entry = entries
            .iter()
            .find(|entry| {
                entry["source"] == "subcontract_withholding" && entry["referenceId"] == id
            })
            .unwrap_or_else(|| panic!("missing withholding forecast for order {id}"));
        assert_eq!(entry["expectedDate"], due);
        assert_eq!(entry["amount"], 10210);
    }
}

#[test]
fn subcontracts_audit_precedes_mutation_and_legacy_ciphertext_is_backed_up_locally() {
    use free_worker_core::{
        db::bootstrap_in_memory,
        router::{dispatch, RouterContext},
    };
    use serde_json::json;

    let mut conn = bootstrap_in_memory(true).unwrap();
    let ctx = RouterContext {
        data_dir: std::env::temp_dir(),
        db_file: std::env::temp_dir().join("unused-s701-audit.db"),
    };
    let ciphertext = "synthetic-ciphertext-for-s701-test";
    let invoice = "T0123456789012";
    conn.execute(
        "INSERT INTO vendors (id, name, invoice_reg_no, email_encrypted) VALUES (42, ?1, ?2, ?3)",
        ["Synthetic vendor", invoice, ciphertext],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TEMP TRIGGER verify_vendor_update_preimage
         BEFORE UPDATE ON main.vendors
         BEGIN
           SELECT CASE WHEN NOT EXISTS (
             SELECT 1 FROM audit_logs
             WHERE entity_type = 'vendors' AND entity_id = CAST(OLD.id AS TEXT)
               AND action = 'update' AND json_extract(before_json, '$.name') = OLD.name
               AND json_extract(after_json, '$.name') = NEW.name
           ) THEN RAISE(ABORT, 'missing vendor audit preimage before UPDATE') END;
         END;",
    )
    .unwrap();

    let updated = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        "/api/vendors/42",
        Some(json!({ "name": "Updated synthetic vendor" })),
    );
    assert_eq!(updated.status, 200, "{}", updated.body);
    assert!(!updated.body.to_string().contains(ciphertext));
    let fetched = dispatch(&mut conn, &ctx, "GET", "/api/vendors/42", None);
    assert_eq!(fetched.status, 200, "{}", fetched.body);
    assert!(!fetched.body.to_string().contains(ciphertext));

    assert_eq!(
        dispatch(&mut conn, &ctx, "DELETE", "/api/vendors/42", None).status,
        204
    );
    for name in ["Synthetic vendor", "Updated synthetic vendor"] {
        let backup: String = conn
            .query_row(
                "SELECT value FROM app_settings
                 WHERE key LIKE 'row_backup:vendors:42:%' AND json_extract(value, '$.name') = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            backup.contains(ciphertext),
            "missing legacy ciphertext for {name}"
        );
    }
    for raw in [invoice, ciphertext] {
        let appears_in_audit: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_logs
                   WHERE instr(COALESCE(before_json, ''), ?1) > 0
                      OR instr(COALESCE(after_json, ''), ?1) > 0)",
                [raw],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!appears_in_audit);
    }
}

#[test]
fn subcontracts_cashflow_counts_net_and_withholding_once_on_their_own_dates() {
    use free_worker_core::{
        db::bootstrap_in_memory,
        router::{dispatch, RouterContext},
    };
    use serde_json::json;

    let mut conn = bootstrap_in_memory(true).unwrap();
    let ctx = RouterContext {
        data_dir: std::env::temp_dir(),
        db_file: std::env::temp_dir().join("unused-s701-cashflow.db"),
    };
    let bank = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/cashflow/accounts",
        Some(json!({
            "name": "Synthetic bank", "accountType": "bank",
            "openingBalance": 300000, "balanceAsOf": "2026-05-01"
        })),
    );
    assert_eq!(bank.status, 201, "{}", bank.body);
    let vendor = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/vendors",
        Some(json!({ "name": "Synthetic vendor" })),
    );
    assert_eq!(vendor.status, 201, "{}", vendor.body);
    let order = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/subcontract-orders",
        Some(json!({
            "vendorId": vendor.body["id"], "orderNo": "cash-review", "title": "Synthetic order",
            "orderedOn": "2026-05-01", "dueDate": "2026-05-15", "paidOn": "2026-05-15",
            "status": "paid", "grossAmount": 100000, "withholdingTax": 10210
        })),
    );
    assert_eq!(order.status, 201, "{}", order.body);
    let order_id = order.body["id"].as_i64().unwrap();
    let forecast_path = |as_of| format!("/api/cashflow/summary?from=2026-05&months=2&asOf={as_of}");

    let forecast = dispatch(&mut conn, &ctx, "GET", &forecast_path("2026-05-01"), None);
    assert_eq!(forecast.status, 200, "{}", forecast.body);
    let entries: Vec<_> = forecast.body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| {
            matches!(
                entry["source"].as_str(),
                Some("subcontract" | "subcontract_withholding")
            )
        })
        .collect();
    assert_eq!(entries.len(), 2);
    for (entry, source, date, amount) in [
        (entries[0], "subcontract", "2026-05-15", 89790),
        (entries[1], "subcontract_withholding", "2026-06-10", 10210),
    ] {
        assert_eq!(entry["referenceId"], order_id);
        assert_eq!(entry["source"], source);
        assert_eq!(entry["direction"], "outflow");
        assert_eq!(entry["expectedDate"], date);
        assert_eq!(entry["amount"], amount);
    }
    assert_eq!(forecast.body["months"][0]["openingBalance"], 300000);
    assert_eq!(forecast.body["months"][0]["outflow"], 89790);
    assert_eq!(forecast.body["months"][1]["outflow"], 10210);
    assert_eq!(forecast.body["months"][1]["closingBalance"], 200000);

    let after_payment = dispatch(&mut conn, &ctx, "GET", &forecast_path("2026-05-16"), None);
    assert_eq!(after_payment.status, 200, "{}", after_payment.body);
    assert_eq!(after_payment.body["months"][0]["outflow"], 0);
    assert_eq!(after_payment.body["months"][1]["outflow"], 10210);

    let remitted = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/subcontract-orders/{order_id}"),
        Some(json!({ "withholdingRemittedOn": "2026-06-04" })),
    );
    assert_eq!(remitted.status, 200, "{}", remitted.body);
    let after_remittance = dispatch(&mut conn, &ctx, "GET", &forecast_path("2026-06-04"), None);
    assert_eq!(after_remittance.status, 200, "{}", after_remittance.body);
    assert_eq!(after_remittance.body["months"][1]["outflow"], 0);
    assert!(!after_remittance.body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| matches!(
            entry["source"].as_str(),
            Some("subcontract" | "subcontract_withholding")
        )));
}
