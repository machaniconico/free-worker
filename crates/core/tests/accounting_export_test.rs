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

fn seed_fixtures(conn: &mut rusqlite::Connection, ctx: &RouterContext) {
    let (s, body) = post(
        conn,
        ctx,
        "/api/sales",
        json!({
            "orderNo": "ORD-2026-0001",
            "orderedAt": "2026-05-01",
            "channel": "direct",
            "subtotalTaxIncluded": 110000,
            "taxAmount": 10000,
            "withholdingTax": 10210
        }),
    );
    assert_eq!(s, 201);
    let order_id = body["id"].as_i64().unwrap();

    let (s, _) = post(
        conn,
        ctx,
        "/api/payments",
        json!({
            "orderId": order_id,
            "paidOn": "2026-05-20",
            "amount": 99350,
            "feeAmount": 440,
            "withholdingApplied": 10210,
            "method": "bank_transfer"
        }),
    );
    assert_eq!(s, 201);

    let (s, _) = post(
        conn,
        ctx,
        "/api/expenses",
        json!({
            "spentAt": "2026-05-15",
            "category": "通信費",
            "amountTaxIncluded": 8800,
            "businessUseRatioBps": 6000,
            "paymentMethod": "bank_transfer"
        }),
    );
    assert_eq!(s, 201);
}

fn preview(conn: &mut rusqlite::Connection, ctx: &RouterContext, year: i32, format: &str) -> Value {
    let (status, body) = get(
        conn,
        ctx,
        &format!("/api/accounting-export?year={year}&format={format}"),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["year"], year);
    assert_eq!(body["format"], format);
    assert_eq!(body["filename"], format!("journal_{format}_{year}.csv"));
    body
}

fn download(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    year: i32,
    format: &str,
) -> String {
    let response = dispatch(
        conn,
        ctx,
        "GET",
        &format!("/api/accounting-export?year={year}&format={format}&download=true"),
        None,
    );
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.content_type, "text/csv; charset=utf-8");
    let csv = response.body.as_str().unwrap().to_owned();
    assert!(csv.starts_with('\u{feff}'));
    assert!(!csv[3..].starts_with('\u{feff}'));
    csv
}

fn lines<'a>(journal: &'a Value, side: &str) -> Vec<(&'a str, i64)> {
    journal[side]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| {
            (
                line["accountName"].as_str().unwrap(),
                line["amount"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn accounting_export_balances_each_source_and_deduplicates_the_linked_fee() {
    let (_dir, ctx, mut conn) = setup!();
    seed_fixtures(&mut conn, &ctx);
    let body = preview(&mut conn, &ctx, 2026, "standard_journal");
    assert_eq!(body["totals"], json!({"debit": 228800, "credit": 228800}));
    let journals = body["journals"].as_array().unwrap();
    assert_eq!(journals.len(), 3);
    let expected = [
        (
            "sale",
            "2026-05-01",
            vec![("売掛金", 110000)],
            vec![("売上高", 110000)],
        ),
        (
            "expense",
            "2026-05-15",
            vec![("通信費", 5280), ("事業主貸", 3520)],
            vec![("普通預金", 8800)],
        ),
        (
            "payment",
            "2026-05-20",
            vec![
                ("普通預金", 99350),
                ("支払手数料", 440),
                ("事業主貸", 10210),
            ],
            vec![("売掛金", 110000)],
        ),
    ];
    for (index, (journal, (source, date, debit, credit))) in
        journals.iter().zip(expected).enumerate()
    {
        assert_eq!(journal["source"], source);
        assert_eq!(journal["date"], date);
        assert_eq!(journal["number"], index + 1);
        assert_eq!(lines(journal, "debit"), debit);
        assert_eq!(lines(journal, "credit"), credit);
    }
    assert_eq!(journals[0]["credit"][0]["taxCategory"], "課税売上10%");
    assert_eq!(journals[0]["credit"][0]["taxAmount"], 10000);
    assert_eq!(journals[1]["debit"][0]["taxAmount"], 480);
}

#[test]
fn accounting_export_vendor_and_standard_formats_match_golden_rows() {
    let (_dir, ctx, mut conn) = setup!();
    seed_fixtures(&mut conn, &ctx);
    let expected = [
        ("freee", 17, Some("[表題行],日付,伝票番号,決算整理仕訳,借方勘定科目,借方補助科目,借方取引先,借方税区分,借方金額,借方税額,貸方勘定科目,貸方補助科目,貸方取引先,貸方税区分,貸方金額,貸方税額,摘要"),
         "[明細行],2026/05/01,1,,売掛金,,,対象外,110000,0,売上高,,,課税売上10%,110000,10000,売上 ORD-2026-0001"),
        ("mf_cloud", 19, Some("取引No,取引日,借方勘定科目,借方補助科目,借方部門,借方取引先,借方税区分,借方インボイス,借方金額(円),借方税額,貸方勘定科目,貸方補助科目,貸方部門,貸方取引先,貸方税区分,貸方インボイス,貸方金額(円),貸方税額,摘要"),
         "1,2026/05/01,売掛金,,,,対象外,,110000,,売上高,,,,課売 10%,,110000,,売上 ORD-2026-0001"),
        ("yayoi", 25, None,
         "2000,1,,2026/05/01,売掛金,,,対象外,110000,0,売上高,,,課税売上内10%,110000,10000,売上 ORD-2026-0001,,,0,,,0,0,no"),
        ("standard_journal", 12, Some("日付,伝票番号,行番号,借方科目,借方金額,貸方科目,貸方金額,税区分,摘要,出典種別,出典ID,警告"),
         "2026/05/01,1,1,売掛金,110000,売上高,110000,対象外 / 課税売上10%,売上 ORD-2026-0001,sale,1,"),
    ];
    for (format, column_count, header, first_detail) in expected {
        let csv = download(&mut conn, &ctx, 2026, format);
        assert_eq!(csv, download(&mut conn, &ctx, 2026, format));
        let records: Vec<_> = csv.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(records.len(), 6 + usize::from(header.is_some()), "{format}");
        assert!(
            records
                .iter()
                .all(|record| record.split(',').count() == column_count),
            "{format}"
        );
        if let Some(header) = header {
            assert_eq!(records[0], header);
        }
        assert_eq!(
            records[usize::from(header.is_some())],
            first_detail,
            "{format}"
        );
        if format == "yayoi" {
            let flags: Vec<_> = records
                .iter()
                .map(|row| row.split(',').next().unwrap())
                .collect();
            assert_eq!(flags, ["2000", "2110", "2101", "2110", "2100", "2101"]);
            for row in [records[2], records[4], records[5]] {
                let fields: Vec<_> = row.split(',').collect();
                assert_eq!(&fields[10..16], ["", "", "", "対象外", "0", "0"]);
            }
        }
        if format == "freee" {
            let parsed = free_worker_core::util::csv::parse_csv_raw(&csv);
            assert!(parsed[1..].iter().all(|row| row[0] == "[明細行]"));
            assert!(parsed[6][10..16].iter().all(String::is_empty));
        }
    }
}

#[test]
fn accounting_export_resolves_transitional_invoice_status_by_transaction_date() {
    let (_dir, ctx, mut conn) = setup!();
    for date in ["2024-01-01", "2026-09-30", "2026-10-01", "2031-10-01"] {
        let (status, body) = post(
            &mut conn,
            &ctx,
            "/api/expenses",
            json!({
                "spentAt": date, "category": "消耗品費", "amountTaxIncluded": 1100,
                "taxAmount": 100, "invoiceStatus": "non_qualified", "taxRateBps": 1000
            }),
        );
        assert_eq!(status, 201, "{date}: {body}");
    }
    for (year, labels) in [
        (2024, vec!["80％控除"]),
        (2026, vec!["80％控除", "70％控除"]),
        (2031, vec!["控除なし"]),
    ] {
        let body = preview(&mut conn, &ctx, year, "mf_cloud");
        let fields: Vec<_> = body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[7].as_str().unwrap())
            .collect();
        assert_eq!(fields, labels, "{year}");
    }
    for (year, labels) in [
        (2024, vec!["課対仕入内10%区分80%"]),
        (2026, vec!["課対仕入内10%区分80%", "課対仕入内10%区分70%"]),
        (2031, vec!["課対仕入内10%区分控不"]),
    ] {
        let body = preview(&mut conn, &ctx, year, "yayoi");
        let fields: Vec<_> = body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[7].as_str().unwrap())
            .collect();
        assert_eq!(fields, labels, "{year}");
    }

    for (year, labels) in [
        (2024, vec![("課対仕入（控80）10%", "100")]),
        (
            2026,
            vec![
                ("課対仕入（控80）10%", "100"),
                ("課対仕入（控70）10%", "100"),
            ],
        ),
        (2031, vec![("対象外", "0")]),
    ] {
        let body = preview(&mut conn, &ctx, year, "freee");
        let fields: Vec<_> = body["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (row[7].as_str().unwrap(), row[9].as_str().unwrap()))
            .collect();
        assert_eq!(fields, labels, "{year}");
    }
}

#[test]
fn accounting_export_uses_current_reduced_rate_codes() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, sale) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({
            "orderNo": "REDUCED", "orderedAt": "2026-06-30", "channel": "direct",
            "subtotalTaxIncluded": 10800, "taxAmount": 800
        }),
    );
    assert_eq!(status, 201, "{sale}");
    let (status, expense) = post(
        &mut conn,
        &ctx,
        "/api/expenses",
        json!({
            "spentAt": "2026-06-30", "category": "消耗品費", "amountTaxIncluded": 10800,
            "taxAmount": 800, "taxRateBps": 800, "invoiceStatus": "qualified"
        }),
    );
    assert_eq!(status, 201, "{expense}");
    for (format, sales_tax, purchase_tax) in [
        ("mf_cloud", "課売 (軽)8%", "課仕 (軽)8%"),
        ("yayoi", "課税売上内軽減8%", "課対仕入内軽減8%適格"),
        ("freee", "課税売上8%（軽）", "課対仕入8%（軽）"),
    ] {
        let body = preview(&mut conn, &ctx, 2026, format);
        let (sales_column, purchase_column) = if format == "mf_cloud" {
            (14, 6)
        } else {
            (13, 7)
        };
        assert_eq!(body["rows"][0][sales_column], sales_tax, "{format}");
        assert_eq!(body["rows"][1][purchase_column], purchase_tax, "{format}");
    }
}

#[test]
fn accounting_export_preserves_rounded_and_single_rate_sales_tax() {
    let (_dir, ctx, mut conn) = setup!();
    conn.execute_batch(
        "
        INSERT INTO products(id, sku, title, product_type, price_tax_included)
            VALUES (901, 'TAX-FIXTURE', '合成商品', 'other', 1100);
    ",
    )
    .unwrap();
    for (order_no, gross, tax, items) in [
        ("ROUND-UP", 109, 10, json!([])),
        (
            "SINGLE-RATE",
            109,
            9,
            json!([{
                "productId": 901, "quantity": 1, "unitPriceTaxIncluded": 109
            }]),
        ),
    ] {
        let (status, body) = post(
            &mut conn,
            &ctx,
            "/api/sales",
            json!({
                "orderNo": order_no, "orderedAt": "2026-03-01", "channel": "direct",
                "subtotalTaxIncluded": gross, "taxAmount": tax, "items": items
            }),
        );
        assert_eq!(status, 201, "{body}");
    }
    let (status, sale) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({
            "orderNo": "ZERO-TAX", "orderedAt": "2026-03-02", "channel": "direct",
            "subtotalTaxIncluded": 1100, "taxAmount": 0,
            "items": [{"productId": 901, "quantity": 1, "unitPriceTaxIncluded": 1100}]
        }),
    );
    assert_eq!(status, 201, "{sale}");
    let body = preview(&mut conn, &ctx, 2026, "freee");
    let rows = body["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][13], "課税売上10%");
    assert_eq!(rows[0][15], "10");
    assert_eq!(rows[1][13], "課税売上10%");
    assert_eq!(rows[1][15], "9");
    assert_eq!(rows[2][13], "対象外");
    assert_eq!(rows[2][15], "0");
}

#[test]
fn accounting_export_matches_fixed_asset_service_in_first_and_final_years() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, asset) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        json!({
            "assetCode": "FIXTURE-ASSET", "name": "設備", "category": "equipment", "assetKind": "tangible",
            "acquisitionDate": "2026-04-01", "inServiceDate": "2026-04-01", "method": "straight_line",
            "costTaxIncluded": 300000, "usefulLifeYears": 4, "businessUseRatioBps": 10000
        }),
    );
    assert_eq!(status, 201, "{asset}");
    for (year, amount, closing) in [(2026, 56250, 243750), (2030, 18749, 1)] {
        let (status, annual) = get(
            &mut conn,
            &ctx,
            &format!("/api/fixed-assets/depreciation?year={year}"),
        );
        assert_eq!(status, 200, "{annual}");
        assert_eq!(annual["rows"][0]["deductibleDepreciation"], amount);
        assert_eq!(annual["rows"][0]["closingBookValue"], closing, "{annual}");
        let body = preview(&mut conn, &ctx, year, "standard_journal");
        let journal = &body["journals"][0];
        assert_eq!(journal["source"], "depreciation");
        assert_eq!(journal["sourceId"], asset["id"]);
        assert_eq!(journal["date"], format!("{year}-12-31"));
        assert_eq!(lines(journal, "debit"), [("減価償却費", amount)]);
        assert_eq!(lines(journal, "credit"), [("固定資産", amount)]);
    }
}

#[test]
fn accounting_export_posts_paid_subcontracts_once_and_ignores_unpaid_orders() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, expense) = post(
        &mut conn,
        &ctx,
        "/api/expenses",
        json!({
            "spentAt": "2026-06-30", "category": "外注費", "amountTaxIncluded": 55000,
            "taxAmount": 5000, "taxRateBps": 1000, "invoiceStatus": "non_qualified"
        }),
    );
    assert_eq!(status, 201, "{expense}");
    let (status, vendor) = post(
        &mut conn,
        &ctx,
        "/api/vendors",
        json!({
            "name": "合成外注先", "withholdingRequired": true
        }),
    );
    assert_eq!(status, 201, "{vendor}");
    for (order_no, state) in [("PAID", "paid"), ("OPEN", "ordered")] {
        let mut input = json!({
            "orderNo": order_no, "vendorId": vendor["id"], "title": "設計",
            "orderedOn": "2026-06-01", "dueDate": "2026-06-30",
            "grossAmount": 55000, "withholdingTax": 5105, "status": state
        });
        if state == "paid" {
            input["paidOn"] = json!("2026-06-30");
            input["expenseId"] = expense["id"].clone();
        }
        let (status, body) = post(&mut conn, &ctx, "/api/subcontract-orders", input);
        assert_eq!(status, 201, "{body}");
    }
    let body = preview(&mut conn, &ctx, 2026, "standard_journal");
    assert_eq!(body["journals"].as_array().unwrap().len(), 1);
    let journal = &body["journals"][0];
    assert_eq!(journal["source"], "subcontract");
    assert_eq!(journal["date"], "2026-06-30");
    assert_eq!(lines(journal, "debit"), [("外注工賃", 55000)]);
    assert_eq!(
        lines(journal, "credit"),
        [("普通預金", 49895), ("預り金", 5105)]
    );
    let mf = preview(&mut conn, &ctx, 2026, "mf_cloud");
    assert_eq!(mf["rows"][0][6], "課仕 10%");
    assert_eq!(mf["rows"][0][7], "80％控除");
}

#[test]
fn accounting_export_reverses_signed_legacy_rows_and_preserves_refunded_original() {
    let (_dir, ctx, mut conn) = setup!();
    seed_fixtures(&mut conn, &ctx);
    conn.execute_batch(
        "
        UPDATE orders SET refund_status='refunded' WHERE order_no='ORD-2026-0001';
        INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,tax_amount)
            VALUES ('CREDIT-NOTE','2026-05-20','direct',-11000,-1000);
        INSERT INTO expenses(spent_at,category,amount_tax_included,tax_amount)
            VALUES ('2026-05-20','消耗品費',-3300,-300);
    ",
    )
    .unwrap();
    let (status, expense) = post(
        &mut conn,
        &ctx,
        "/api/expenses",
        json!({
            "spentAt": "2026-12-31", "category": "通信費", "amountTaxIncluded": 1001,
            "businessUseRatioBps": 3300
        }),
    );
    assert_eq!(status, 201, "{expense}");
    let (status, expense) = post(
        &mut conn,
        &ctx,
        "/api/expenses",
        json!({
            "spentAt": "2027-01-01", "category": "通信費", "amountTaxIncluded": 1001
        }),
    );
    assert_eq!(status, 201, "{expense}");
    let body = preview(&mut conn, &ctx, 2026, "standard_journal");
    let journals = body["journals"].as_array().unwrap();
    assert_eq!(journals.len(), 6);
    assert_eq!(lines(&journals[0], "credit"), [("売上高", 110000)]);
    assert_eq!(journals[2]["source"], "sale");
    assert_eq!(journals[3]["source"], "payment");
    assert_eq!(journals[4]["source"], "expense");
    assert_eq!(lines(&journals[2], "debit"), [("売上高", 11000)]);
    assert_eq!(lines(&journals[2], "credit"), [("売掛金", 11000)]);
    assert_eq!(lines(&journals[4], "debit"), [("普通預金", 3300)]);
    assert_eq!(lines(&journals[4], "credit"), [("消耗品費", 3300)]);
    assert_eq!(journals[5]["date"], "2026-12-31");
    assert_eq!(
        lines(&journals[5], "debit"),
        [("通信費", 330), ("事業主貸", 671)]
    );
    assert!(body["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["code"] == "refund_without_amount"
            && row["sourceId"] == journals[0]["sourceId"]));
}

#[test]
fn accounting_export_mapping_is_year_scoped_and_update_audits_preimage() {
    let (_dir, ctx, mut conn) = setup!();
    seed_fixtures(&mut conn, &ctx);
    let (status, order) = post(
        &mut conn,
        &ctx,
        "/api/sales",
        json!({
            "orderNo": "LEGACY", "orderedAt": "2025-06-01", "channel": "direct",
            "subtotalTaxIncluded": 11000, "taxAmount": 1000
        }),
    );
    assert_eq!(status, 201, "{order}");
    let (status, mappings) = get(&mut conn, &ctx, "/api/accounting-mappings?year=2026");
    assert_eq!(status, 200, "{mappings}");
    assert!(mappings
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["sourceCategory"] == "expense:通信費"));
    for name in ["業務売上", "営業収益"] {
        let (status, mapping) = put(
            &mut conn,
            &ctx,
            "/api/accounting-mappings/revenue?year=2026",
            json!({"accountName": name, "defaultTaxCategory": "auto"}),
        );
        assert_eq!(status, 200, "{mapping}");
    }
    for (year, name) in [(2025, "売上高"), (2026, "営業収益")] {
        let body = preview(&mut conn, &ctx, year, "standard_journal");
        assert_eq!(body["journals"][0]["credit"][0]["accountName"], name);
    }
    let (before, after): (String, String) = conn
        .query_row(
            "SELECT before_json,after_json FROM audit_logs WHERE entity_type=?1 AND action=?2",
            ["accounting_account_mappings", "update"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&before).unwrap()["accountName"],
        "業務売上"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&after).unwrap()["accountName"],
        "営業収益"
    );
    let (status, _) = put(
        &mut conn,
        &ctx,
        "/api/accounting-mappings/unknown?year=2026",
        json!({"accountName": "営業収益"}),
    );
    assert_eq!(status, 404);
    let (status, _) = put(
        &mut conn,
        &ctx,
        "/api/accounting-mappings/revenue?year=2026",
        json!({"accountName": "  "}),
    );
    assert_eq!(status, 400);
}

#[test]
fn accounting_export_escapes_csv_text_and_guards_formula_prefixes() {
    let (_dir, ctx, mut conn) = setup!();
    let input = ["=2+2", "+1", "-1", "@name", "行, \"引用\"\r\n次行"];
    for memo in input {
        let (status, expense) = post(
            &mut conn,
            &ctx,
            "/api/expenses",
            json!({
                "spentAt": "2026-05-01", "category": "消耗品費", "amountTaxIncluded": 1100,
                "purpose": memo
            }),
        );
        assert_eq!(status, 201, "{expense}");
    }
    let csv = download(&mut conn, &ctx, 2026, "freee");
    for memo in &input[..4] {
        assert!(csv.contains(&format!(",'{memo}")), "{memo}");
    }
    assert!(csv.contains("\"行, \"\"引用\"\"\r\n次行\""));
    let parsed = free_worker_core::util::csv::parse_csv_raw(&csv);
    let memos: Vec<_> = parsed.iter().skip(1).map(|row| row[16].as_str()).collect();
    assert_eq!(memos, input);
}

#[test]
fn accounting_export_rejects_unknown_formats_and_bad_years() {
    let (_dir, ctx, mut conn) = setup!();
    for query in [
        "year=2026&format=unknown_fmt",
        "year=abcd",
        "year=02026",
        "year=2101",
        "format=standard_journal",
    ] {
        let (status, _) = get(&mut conn, &ctx, &format!("/api/accounting-export?{query}"));
        assert_eq!(status, 400, "{query}");
    }
}

#[test]
fn accounting_export_uses_vendor_exempt_codes_for_the_selected_year() {
    let (_dir, ctx, mut conn) = setup!();
    for year in [2025, 2026] {
        let date = format!("{year}-07-01");
        let (status, sale) = post(
            &mut conn,
            &ctx,
            "/api/sales",
            json!({
                "orderNo": format!("EXEMPT-{year}"), "orderedAt": date, "channel": "direct",
                "subtotalTaxIncluded": 1100, "taxAmount": 100
            }),
        );
        assert_eq!(status, 201, "{sale}");
        let (status, expense) = post(
            &mut conn,
            &ctx,
            "/api/expenses",
            json!({
                "spentAt": date, "category": "地代家賃", "amountTaxIncluded": 1100,
                "taxAmount": 100, "taxRateBps": 1000, "invoiceStatus": "qualified"
            }),
        );
        assert_eq!(status, 201, "{expense}");
    }

    for (category, account) in [("revenue", "売上高"), ("expense:地代家賃", "地代家賃")]
    {
        let category: String = url::form_urlencoded::byte_serialize(category.as_bytes()).collect();
        let (status, mapping) = put(
            &mut conn,
            &ctx,
            &format!("/api/accounting-mappings/{category}?year=2026"),
            json!({"accountName": account, "defaultTaxCategory": "exempt"}),
        );
        assert_eq!(status, 200, "{mapping}");
    }

    for (format, sales_code, purchase_code, sales_column, purchase_column) in [
        ("freee", "非課売上", "非課仕入", 13, 7),
        ("mf_cloud", "非売", "非仕", 14, 6),
        ("yayoi", "非課売上", "非課仕入", 13, 7),
    ] {
        let csv = download(&mut conn, &ctx, 2026, format);
        let records = free_worker_core::util::csv::parse_csv_raw(&csv);
        let details = &records[usize::from(format != "yayoi")..];
        assert_eq!(details.len(), 2, "{format}");
        assert_eq!(details[0][sales_column], sales_code, "{format}");
        assert_eq!(details[1][purchase_column], purchase_code, "{format}");
        if format == "mf_cloud" {
            assert!(
                details[1][7].is_empty(),
                "非課税仕入にインボイス区分が残っています"
            );
        } else {
            assert_eq!(details[0][15], "0", "{format}");
            assert_eq!(details[1][9], "0", "{format}");
        }
    }

    let previous = preview(&mut conn, &ctx, 2025, "freee");
    assert_eq!(previous["rows"][0][13], "課税売上10%");
    assert_eq!(previous["rows"][1][7], "課対仕入10%");
    assert_eq!(previous["rows"][0][15], "100");
    assert_eq!(previous["rows"][1][9], "100");
}
