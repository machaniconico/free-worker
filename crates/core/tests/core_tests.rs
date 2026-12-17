use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use free_worker_core::audit::{export_audit_csv, list_audit, AuditFilter};
use free_worker_core::db::{bootstrap, bootstrap_in_memory, migrate};
use free_worker_core::router::{dispatch, RouterContext};
use free_worker_core::seed::seed_checklist;
use free_worker_core::services::backup::{
    create_backup, list_backup_history, list_restore_test_logs, restore_backup, run_restore_test,
    CreateBackupOptions,
};
use free_worker_core::services::profile::{create_profile, CreateProfileInput};
use free_worker_core::util::csv::{parse_csv, serialize_csv};
use free_worker_core::util::dates::{add_months, diff_days, due_status, parse_iso_date, DueStatus};
use free_worker_core::util::money::{
    compute_withholding_tax, exclusive_from_inclusive_percent, format_yen,
    inclusive_from_exclusive_percent, tax_from_inclusive_percent, RoundMode,
};
use serde_json::json;
use tempfile::TempDir;

fn temp_ctx(dir: &TempDir) -> RouterContext {
    RouterContext {
        data_dir: dir.path().to_path_buf(),
        db_file: dir.path().join("free-worker.sqlite"),
    }
}

#[test]
fn money_utilities_exact_integer_math() {
    assert_eq!(tax_from_inclusive_percent(1100, 10, RoundMode::Floor), 100);
    assert_eq!(tax_from_inclusive_percent(1080, 8, RoundMode::Floor), 80);
    assert_eq!(tax_from_inclusive_percent(1000, 10, RoundMode::Floor), 90);
    assert_eq!(tax_from_inclusive_percent(1000, 10, RoundMode::Ceil), 91);
    assert_eq!(tax_from_inclusive_percent(1000, 10, RoundMode::Round), 91);
    assert_eq!(
        exclusive_from_inclusive_percent(1100, 10, RoundMode::Floor),
        1000
    );
    assert_eq!(
        inclusive_from_exclusive_percent(1000, 10, RoundMode::Floor),
        1100
    );
    assert_eq!(format_yen(1280), "¥1,280");
    assert_eq!(format_yen(-1234567), "-¥1,234,567");
    assert_eq!(compute_withholding_tax(0).unwrap(), 0);
    assert_eq!(compute_withholding_tax(100_000).unwrap(), 10_210);
    assert_eq!(compute_withholding_tax(1_000_000).unwrap(), 102_100);
    assert_eq!(compute_withholding_tax(1_500_000).unwrap(), 204_200);
    assert!(compute_withholding_tax(-1).is_err());
}

#[test]
fn date_utilities_and_month_clamping() {
    assert!(parse_iso_date("2026-02-28").is_ok());
    assert!(parse_iso_date("2026-02-30").is_err());
    assert!(parse_iso_date("2026-13-01").is_err());
    assert_eq!(add_months("2026-01-31", 1).unwrap(), "2026-02-28");
    assert_eq!(add_months("2024-01-31", 1).unwrap(), "2024-02-29");
    assert_eq!(diff_days("2026-06-15", "2026-06-01").unwrap(), 14);
    assert_eq!(
        due_status(Some("2026-05-31"), "2026-06-01", 14).unwrap(),
        DueStatus::Overdue
    );
    assert_eq!(
        due_status(Some("2026-06-15"), "2026-06-01", 14).unwrap(),
        DueStatus::DueSoon
    );
    assert_eq!(
        due_status(Some("2026-06-16"), "2026-06-01", 14).unwrap(),
        DueStatus::Upcoming
    );
}

#[test]
fn csv_formula_guard_roundtrip() {
    let cases = vec![
        "=SUM(A1:A2)",
        " =cmd|' /C calc'!A0",
        "'=1+1",
        "+123",
        "-456",
        "@mention",
        "\tleading_tab",
        "'hello",
        "normal,with \"quotes\"\nand newline",
    ];
    let rows: Vec<HashMap<String, String>> = cases
        .iter()
        .enumerate()
        .map(|(i, val)| {
            let mut m = HashMap::new();
            m.insert("id".into(), i.to_string());
            m.insert("val".into(), (*val).to_string());
            m
        })
        .collect();

    let csv_text = serialize_csv(&rows, Some(&["id", "val"]), true);
    assert!(csv_text.starts_with('\u{feff}'));
    // Must neutralize dangerous cells with leading single quote
    assert!(csv_text.contains("'=SUM(A1:A2)"));
    let parsed = parse_csv(&csv_text);
    assert_eq!(parsed.len(), cases.len());
    for (idx, expected) in cases.iter().enumerate() {
        assert_eq!(parsed[idx].get("val").unwrap(), expected);
    }
}

#[test]
fn db_migrations_and_checklist_seed_are_idempotent() {
    let mut conn = bootstrap_in_memory(true).unwrap();
    let res = migrate(&mut conn).unwrap();
    assert!(res.applied.is_empty());
    assert!(res.already_at_version >= 7);

    let source_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sources", [], |r| r.get(0))
        .unwrap();
    assert_eq!(source_count, 25);

    let first = seed_checklist(&mut conn, None).unwrap();
    assert!(first.inserted > 20);
    assert_eq!(first.updated, 0);

    let second = seed_checklist(&mut conn, None).unwrap();
    assert_eq!(second.inserted, 0);
    assert_eq!(second.updated, 0);
    assert_eq!(second.unchanged, first.total);
}

#[test]
fn encrypted_backup_create_restore_tamper_and_wrong_passphrase() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("app.sqlite");
    let backup_dir = dir.path().join("backups");
    let mut conn = bootstrap(&db_path, true).unwrap();

    create_profile(
        &mut conn,
        CreateProfileInput {
            trade_name: "テスト工房".into(),
            legal_name_public_policy: Some("請求があれば開示".into()),
            business_start_date: Some("2026-04-01".into()),
            tax_office: Some("渋谷税務署".into()),
            blue_return_enabled: Some(true),
            invoice_registration_number: Some("T1234567890123".into()),
        },
    )
    .unwrap();

    // Invoice registration number must NOT appear in plaintext in audit_logs
    let audits = list_audit(&conn, &AuditFilter::default()).unwrap();
    assert!(!audits.is_empty());
    let after_json = audits[0].after_json.as_deref().unwrap();
    assert!(!after_json.contains("T1234567890123"));
    drop(conn);

    let entry = create_backup(
        &db_path,
        "strong-passphrase-2026",
        &backup_dir,
        CreateBackupOptions {
            kind: Some("manual".into()),
            note: Some("定期テスト".into()),
        },
    )
    .unwrap();
    assert!(entry.encrypted);
    assert!(PathBuf::from(&entry.file_path).exists());

    // Restore test succeeds with correct passphrase
    let ok_log = run_restore_test(&PathBuf::from(&entry.file_path), "strong-passphrase-2026");
    assert_eq!(ok_log.result, "success");
    assert!(ok_log.success);
    assert_eq!(ok_log.integrity_check.as_deref(), Some("ok"));
    assert_eq!(
        ok_log
            .restored_row_counts
            .as_ref()
            .and_then(|c| c.get("business_profiles"))
            .copied(),
        Some(1)
    );

    // Wrong passphrase fails gracefully and logs failure
    let bad_log = run_restore_test(&PathBuf::from(&entry.file_path), "wrong-passphrase-999");
    assert_eq!(bad_log.result, "failure");
    assert!(!bad_log.success);

    // Header tampering is detected via GCM AAD
    let tampered_path = dir.path().join("tampered.sqlite.fwbak");
    let mut raw = fs::read(&entry.file_path).unwrap();
    // Flip a byte inside header JSON (after 8-byte magic + 4-byte length)
    raw[15] ^= 0x01;
    fs::write(&tampered_path, &raw).unwrap();
    let restore_target = dir.path().join("restored_tampered.sqlite");
    assert!(restore_backup(&tampered_path, "strong-passphrase-2026", &restore_target).is_err());

    let conn = bootstrap(&db_path, false).unwrap();
    assert_eq!(list_backup_history(&conn).unwrap().len(), 1);
    assert_eq!(list_restore_test_logs(&conn).unwrap().len(), 2);
}

#[test]
fn full_router_end_to_end_workflow() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    // 1. Health & AI Settings
    let h = dispatch(&mut conn, &ctx, "GET", "/api/health", None);
    assert_eq!(h.status, 200);
    assert_eq!(h.body["offline"], json!(true));

    let ai = dispatch(&mut conn, &ctx, "GET", "/api/settings/ai", None);
    assert_eq!(ai.status, 200);
    assert_eq!(ai.body["enabled"], json!(false));

    let bad_ai = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        "/api/settings/ai",
        Some(json!({ "provider": "openai_paid" })),
    );
    assert_eq!(bad_ai.status, 400);

    // 2. Profile
    let p = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "スタジオ灯台",
            "businessStartDate": "2026-01-10",
            "blueReturnEnabled": true,
            "invoiceRegistrationNumber": "T9876543210987"
        })),
    );
    assert_eq!(p.status, 201);

    // 3. Product + completeness warnings + subscription plan
    let prod = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/products",
        Some(json!({
            "sku": "MEM-001",
            "title": "開発者メンバーシップ",
            "productType": "membership",
            "priceTaxIncluded": 2980
        })),
    );
    assert_eq!(prod.status, 201);
    let prod_id = prod.body["id"].as_i64().unwrap();

    let comp = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/products/{prod_id}/completeness"),
        None,
    );
    assert_eq!(comp.status, 200);
    assert_eq!(comp.body["complete"], json!(false));
    assert!(comp.body["warnings"].as_array().unwrap().len() >= 4);

    // 4. Customer (email hashed, never stored in plaintext) + consent grant/revoke
    let cust = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/customers",
        Some(json!({
            "displayName": "株式会社サンプル",
            "email": "Alice@Example.com"
        })),
    );
    assert_eq!(cust.status, 201);
    let cust_id = cust.body["id"].as_i64().unwrap();
    assert!(cust.body["emailHash"].as_str().unwrap().len() == 64);
    assert!(!cust.body.to_string().contains("Alice@Example.com"));

    let consent = dispatch(
        &mut conn,
        &ctx,
        "POST",
        &format!("/api/customers/{cust_id}/consents"),
        Some(json!({ "consentType": "newsletter" })),
    );
    assert_eq!(consent.status, 201);
    let consent_id = consent.body["id"].as_i64().unwrap();
    let revoked = dispatch(
        &mut conn,
        &ctx,
        "POST",
        &format!("/api/customers/{cust_id}/consents/{consent_id}/revoke"),
        Some(json!({ "revokedAt": "2026-06-10T00:00:00Z" })),
    );
    assert_eq!(revoked.status, 200);
    assert!(revoked.body["revokedAt"].is_string());

    // 5. Quote -> Convert to Order -> Partial Payments -> Paid -> Invoice View
    let quote = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/quotes",
        Some(json!({
            "quoteNo": "Q-2026-001",
            "customerId": cust_id,
            "issuedAt": "2026-06-01",
            "items": [{ "productId": prod_id, "quantity": 2, "unitPriceTaxIncluded": 5500 }]
        })),
    );
    assert_eq!(quote.status, 201);
    let quote_id = quote.body["id"].as_i64().unwrap();
    assert_eq!(quote.body["subtotalTaxIncluded"], json!(11000));

    let converted = dispatch(
        &mut conn,
        &ctx,
        "POST",
        &format!("/api/quotes/{quote_id}/convert"),
        None,
    );
    assert_eq!(converted.status, 200);
    let order_id = converted.body["order"]["id"].as_i64().unwrap();

    // Partial payment 1
    let pay1 = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({ "orderId": order_id, "paidOn": "2026-06-05", "amount": 5000, "method": "bank" })),
    );
    assert_eq!(pay1.status, 201);
    let ord_mid = dispatch(&mut conn, &ctx, "GET", &format!("/api/sales/{order_id}"), None);
    assert_eq!(ord_mid.body["paymentStatus"], json!("pending"));

    // Partial payment 2 -> auto-reconciles to paid
    let pay2 = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({ "orderId": order_id, "paidOn": "2026-06-10", "amount": 6000 })),
    );
    assert_eq!(pay2.status, 201);
    let ord_paid = dispatch(&mut conn, &ctx, "GET", &format!("/api/sales/{order_id}"), None);
    assert_eq!(ord_paid.body["paymentStatus"], json!("paid"));

    // Invoice view
    let inv_view = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/invoices/{order_id}/view"),
        None,
    );
    assert_eq!(inv_view.status, 200);
    assert_eq!(inv_view.body["qualified"], json!(true));
    assert_eq!(inv_view.body["totalTaxIncluded"], json!(11000));

    // 6. Recurring billing + catch-up generation + Subscription metrics
    let rb = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/recurring-billings",
        Some(json!({
            "customerId": cust_id,
            "productId": prod_id,
            "planName": "月額プロ",
            "amountTaxIncluded": 2980,
            "billingPeriod": "monthly",
            "startDate": "2026-04-01"
        })),
    );
    assert_eq!(rb.status, 201);

    let run = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/recurring-billings/run",
        Some(json!({ "asOf": "2026-06-15" })),
    );
    assert_eq!(run.status, 200);
    assert_eq!(run.body["generated"].as_array().unwrap().len(), 3);

    // Idempotent second run generates 0
    let run2 = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/recurring-billings/run",
        Some(json!({ "asOf": "2026-06-15" })),
    );
    assert_eq!(run2.body["generated"].as_array().unwrap().len(), 0);

    let metrics = dispatch(
        &mut conn,
        &ctx,
        "GET",
        "/api/metrics/subscriptions?month=2026-06",
        None,
    );
    assert_eq!(metrics.status, 200);
    assert_eq!(metrics.body["mrr"], json!(2980));
    assert_eq!(metrics.body["activeCount"], json!(1));

    // 7. Expenses + Tax report + Withholding + Legal draft + Documents publish + Content WF + Agenda + Audit CSV
    let exp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/expenses",
        Some(json!({
            "spentAt": "2026-06-12",
            "vendor": "Cloud Server",
            "category": "通信費",
            "amountTaxIncluded": 3300,
            "taxAmount": 300
        })),
    );
    assert_eq!(exp.status, 201);

    let tax = dispatch(&mut conn, &ctx, "GET", "/api/tax-report?year=2026", None);
    assert_eq!(tax.status, 200);
    assert_eq!(tax.body["expenseTotal"], json!(3300));

    let legal = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/legal/generate",
        Some(json!({ "docType": "tokushoho", "save": true })),
    );
    assert_eq!(legal.status, 201);
    let doc_id = legal.body["saved"]["id"].as_i64().unwrap();
    let pub_doc = dispatch(
        &mut conn,
        &ctx,
        "POST",
        &format!("/api/documents/{doc_id}/publish"),
        None,
    );
    assert_eq!(pub_doc.status, 200);
    assert_eq!(pub_doc.body["state"], json!("published"));

    let proj = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/content/projects",
        Some(json!({ "title": "Rust実践ガイド", "productId": prod_id })),
    );
    assert_eq!(proj.status, 201);
    let proj_id = proj.body["id"].as_i64().unwrap();
    let check = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/content/projects/{proj_id}/pre-release-check"),
        None,
    );
    assert_eq!(check.status, 200);
    assert_eq!(check.body["ready"], json!(false));

    let agenda = dispatch(&mut conn, &ctx, "GET", "/api/agenda?today=2026-06-20", None);
    assert_eq!(agenda.status, 200);
    assert!(agenda.body["alerts"].as_array().unwrap().len() >= 1); // backup empty alert

    let audit_csv = export_audit_csv(&conn, &AuditFilter::default()).unwrap();
    assert!(audit_csv.contains("entityType"));
}

#[test]
fn edge_cases_aging_free_text_quote_terminal_payment_and_traversal() {
    let dir = TempDir::new().unwrap();
    let ctx = temp_ctx(&dir);
    let mut conn = bootstrap(&ctx.db_file, true).unwrap();

    // Free-text quote cannot convert
    let q = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/quotes",
        Some(json!({
            "quoteNo": "Q-FREE-1",
            "issuedAt": "2026-06-01",
            "items": [{ "description": "コンサル", "quantity": 1, "unitPriceTaxIncluded": 50000 }]
        })),
    );
    assert_eq!(q.status, 201);
    let qid = q.body["id"].as_i64().unwrap();
    let conv = dispatch(
        &mut conn,
        &ctx,
        "POST",
        &format!("/api/quotes/{qid}/convert"),
        None,
    );
    assert_eq!(conv.status, 400);
    assert_eq!(conv.body["error"], json!("cannot_convert"));

    // Cancelled order rejects payment with 409
    let ord = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "ORD-CANCEL-1",
            "orderedAt": "2026-01-10",
            "channel": "direct",
            "subtotalTaxIncluded": 10000,
            "paymentStatus": "cancelled"
        })),
    );
    assert_eq!(ord.status, 201);
    let cancel_id = ord.body["id"].as_i64().unwrap();
    let pay = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/payments",
        Some(json!({ "orderId": cancel_id, "paidOn": "2026-01-15", "amount": 5000 })),
    );
    assert_eq!(pay.status, 409);
    assert_eq!(pay.body["error"], json!("terminal_order"));

    // AR aging classifies 0-30, 31-60, 61-90, 90+
    for (no, date, amt) in [
        ("AGE-1", "2026-06-10", 1000),
        ("AGE-2", "2026-05-01", 2000),
        ("AGE-3", "2026-04-01", 3000),
        ("AGE-4", "2026-01-01", 4000),
    ] {
        let r = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/sales",
            Some(json!({
                "orderNo": no,
                "orderedAt": date,
                "channel": "direct",
                "subtotalTaxIncluded": amt
            })),
        );
        assert_eq!(r.status, 201);
    }
    let aging = dispatch(&mut conn, &ctx, "GET", "/api/sales/aging?asOf=2026-06-20", None);
    assert_eq!(aging.status, 200);
    assert_eq!(aging.body["total"]["count"], json!(4));
    assert_eq!(aging.body["total"]["amount"], json!(10000));
    assert_eq!(aging.body["buckets"][0]["amount"], json!(1000));
    assert_eq!(aging.body["buckets"][1]["amount"], json!(2000));
    assert_eq!(aging.body["buckets"][2]["amount"], json!(3000));
    assert_eq!(aging.body["buckets"][3]["amount"], json!(4000));

    // Backup outDir path traversal is rejected
    let bad_bkp = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/backup",
        Some(json!({ "passphrase": "strong-passphrase", "outDir": "../../outside" })),
    );
    assert_eq!(bad_bkp.status, 400);
}

