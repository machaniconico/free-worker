// crates/core/tests/print_views_test.rs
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

// ---- compact fixture helpers ----

fn profile_general(conn: &mut rusqlite::Connection, ctx: &RouterContext) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegistrationNumber": "T1234567890123",
            "invoiceRegisteredOn": "2024-10-01"
        })),
    );
    assert_eq!(
        resp.status, 201,
        "profile(general) setup failed: {:?}",
        resp.body
    );
}

fn profile_exempt(conn: &mut rusqlite::Connection, ctx: &RouterContext) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/profile",
        Some(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "exempt"
        })),
    );
    assert_eq!(
        resp.status, 201,
        "profile(exempt) setup failed: {:?}",
        resp.body
    );
}

fn customer(conn: &mut rusqlite::Connection, ctx: &RouterContext, display_name: &str) -> i64 {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/customers",
        Some(json!({ "displayName": display_name })),
    );
    assert_eq!(resp.status, 201, "customer setup failed: {:?}", resp.body);
    resp.body["id"].as_i64().expect("customer id")
}

fn product(conn: &mut rusqlite::Connection, ctx: &RouterContext, sku: &str, price: i64) -> i64 {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/products",
        Some(json!({
            "sku": sku,
            "title": sku,
            "productType": "service",
            "priceTaxIncluded": price
        })),
    );
    assert_eq!(resp.status, 201, "product setup failed: {:?}", resp.body);
    resp.body["id"].as_i64().expect("product id")
}

/// unit_price * 1 == subtotal_tax_included。tax_amountは呼び出し側で別指定。
fn sale(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_no: &str,
    customer_id: i64,
    product_id: i64,
    subtotal_tax_included: i64,
    tax_amount: i64,
) -> i64 {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": order_no,
            "orderedAt": "2025-06-10",
            "channel": "direct",
            "subtotalTaxIncluded": subtotal_tax_included,
            "taxAmount": tax_amount,
            "customerId": customer_id,
            "items": [{
                "productId": product_id,
                "quantity": 1,
                "unitPriceTaxIncluded": subtotal_tax_included
            }]
        })),
    );
    assert_eq!(resp.status, 201, "sale setup failed: {:?}", resp.body);
    resp.body["id"].as_i64().expect("sale/order id")
}

/// legacy行は常にposted済みとして記録する(speculative receivedステータスは扱わない)。
fn pay(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_id: i64,
    paid_on: &str,
    amount: i64,
    method: &str,
    fee_amount: i64,
    withholding_applied: i64,
) {
    let resp = dispatch(
        conn,
        ctx,
        "POST",
        "/api/payments",
        Some(json!({
            "orderId": order_id,
            "paidOn": paid_on,
            "amount": amount,
            "method": method,
            "feeAmount": fee_amount,
            "withholdingApplied": withholding_applied
        })),
    );
    assert_eq!(resp.status, 201, "payment setup failed: {:?}", resp.body);
}

fn get_receipt(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_id: i64,
    channel: &str,
    issued_on: &str,
) -> free_worker_core::router::ApiResponse {
    dispatch(
        conn,
        ctx,
        "GET",
        &format!("/api/print/receipt/{order_id}?deliveryChannel={channel}&issuedOn={issued_on}"),
        None,
    )
}

fn get_delivery_note(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_id: i64,
    channel: &str,
    issued_on: &str,
) -> free_worker_core::router::ApiResponse {
    dispatch(
        conn,
        ctx,
        "GET",
        &format!(
            "/api/print/delivery-note/{order_id}?deliveryChannel={channel}&issuedOn={issued_on}"
        ),
        None,
    )
}

fn issue_receipt(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_id: i64,
    channel: &str,
    issued_on: &str,
) -> free_worker_core::router::ApiResponse {
    dispatch(
        conn,
        ctx,
        "POST",
        &format!("/api/print/receipt/{order_id}"),
        Some(json!({ "issuedOn": issued_on, "deliveryChannel": channel })),
    )
}

fn issue_delivery_note(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    order_id: i64,
    channel: &str,
    issued_on: &str,
) -> free_worker_core::router::ApiResponse {
    dispatch(
        conn,
        ctx,
        "POST",
        &format!("/api/print/delivery-note/{order_id}"),
        Some(json!({ "issuedOn": issued_on, "deliveryChannel": channel })),
    )
}

// =====================================================================
// GET: 純粋な参照 / 入力検証
// =====================================================================

#[test]
fn print_views_get_receipt_is_pure_and_unissued_by_default() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 52800);
    let order = sale(&mut conn, &ctx, "ORD-0001", cust, prod, 52800, 4800);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-15",
        52800,
        "bank_transfer",
        0,
        0,
    );

    let resp = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp.status, 200, "{:?}", resp.body);
    assert_eq!(resp.body["docNo"], Value::Null);
    assert_eq!(resp.body["issued"], json!(false));
    assert_eq!(resp.body["issuedOn"], json!("2025-07-01"));
    assert_eq!(resp.body["deliveryChannel"], json!("paper"));
    assert_eq!(resp.body["receiptAmount"], json!(52800));
    assert_eq!(resp.body["canIssueReceipt"], json!(true));

    // 参照のみで状態を変化させないこと(=副作用がないため再取得も同一)
    let resp2 = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp2.body, resp.body);
}

#[test]
fn print_views_get_rejects_malformed_issued_on_date() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 10000);
    let order = sale(&mut conn, &ctx, "ORD-0002", cust, prod, 10000, 0);

    let resp = get_receipt(&mut conn, &ctx, order, "paper", "2025-13-99");
    assert_eq!(resp.status, 400, "{:?}", resp.body);
}

#[test]
fn print_views_get_rejects_unknown_delivery_channel() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 10000);
    let order = sale(&mut conn, &ctx, "ORD-0003", cust, prod, 10000, 0);

    let resp = get_receipt(&mut conn, &ctx, order, "carrier_pigeon", "2025-07-01");
    assert_eq!(resp.status, 400, "{:?}", resp.body);
}

// =====================================================================
// 領収書: 支払状態による発行可否
// =====================================================================

#[test]
fn print_views_receipt_blocks_on_unpaid_order() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 30000);
    let order = sale(&mut conn, &ctx, "ORD-0010", cust, prod, 30000, 0);
    // 支払記録なし

    let resp = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp.status, 409, "{:?}", resp.body);

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["canIssueReceipt"], json!(false));
    assert!(view.body["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|b| b.as_str() == Some("no_verified_payment")));
}

#[test]
fn print_views_receipt_blocks_on_refunded_payment() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 30000);
    let order = sale(&mut conn, &ctx, "ORD-0011", cust, prod, 30000, 0);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        30000,
        "bank_transfer",
        0,
        0,
    );
    let refund = dispatch(
        &mut conn,
        &ctx,
        "PATCH",
        &format!("/api/sales/{order}/refund"),
        Some(json!({"status": "refunded"})),
    );
    assert_eq!(refund.status, 200, "{:?}", refund.body);

    let resp = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp.status, 409, "{:?}", resp.body);
}

#[test]
fn print_views_receipt_blocks_when_payment_amount_does_not_reconcile() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 30000);
    let order = sale(&mut conn, &ctx, "ORD-0012", cust, prod, 30000, 0);
    // 1円足りない: 29999のみ受領、手数料・源泉なし
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        29999,
        "bank_transfer",
        0,
        0,
    );

    let resp = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp.status, 409, "{:?}", resp.body);

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["payment"]["reconciled"], json!(false));
    assert_eq!(view.body["payment"]["difference"], json!(-1));
}

#[test]
fn print_views_delivery_note_can_issue_without_any_payment() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 30000);
    let order = sale(&mut conn, &ctx, "ORD-0013", cust, prod, 30000, 0);

    let view = get_delivery_note(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.status, 200, "{:?}", view.body);
    assert_eq!(view.body["issued"], json!(false));
    let resp = issue_delivery_note(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(resp.status, 201, "{:?}", resp.body);
    assert_eq!(resp.body["issued"], json!(true));
    assert!(resp.body["docNo"].as_str().unwrap().starts_with("D-2025-"));
}

// =====================================================================
// 発行・冪等性・連番
// =====================================================================

#[test]
fn print_views_issue_then_duplicate_post_returns_200_already_issued_immutable() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 30000);
    let order = sale(&mut conn, &ctx, "ORD-0020", cust, prod, 30000, 0);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        30000,
        "bank_transfer",
        0,
        0,
    );

    let first = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(first.status, 201, "{:?}", first.body);
    assert_eq!(first.body["issued"], json!(true));
    let doc_no = first.body["docNo"].as_str().unwrap().to_string();
    assert_eq!(doc_no, "R-2025-000001");

    // 2回目: 異なる issuedOn/deliveryChannel を送っても、確定済みの文書は不変
    let second = issue_receipt(&mut conn, &ctx, order, "electronic", "2025-09-09");
    assert_eq!(second.status, 200, "{:?}", second.body);
    assert_eq!(second.body["alreadyIssued"], json!(true));
    assert_eq!(second.body["docNo"], json!(doc_no));
    assert_eq!(second.body["issuedOn"], first.body["issuedOn"]);
    assert_eq!(
        second.body["deliveryChannel"],
        first.body["deliveryChannel"]
    );
}

#[test]
fn print_views_receipt_and_delivery_note_use_separate_numbering_sequences() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 10000);

    let order1 = sale(&mut conn, &ctx, "ORD-0030", cust, prod, 10000, 0);
    pay(
        &mut conn,
        &ctx,
        order1,
        "2025-06-20",
        10000,
        "bank_transfer",
        0,
        0,
    );
    let order2 = sale(&mut conn, &ctx, "ORD-0031", cust, prod, 10000, 0);
    pay(
        &mut conn,
        &ctx,
        order2,
        "2025-06-21",
        10000,
        "bank_transfer",
        0,
        0,
    );

    let d1 = issue_delivery_note(&mut conn, &ctx, order1, "paper", "2025-07-01");
    let r1 = issue_receipt(&mut conn, &ctx, order1, "paper", "2025-07-01");
    let d2 = issue_delivery_note(&mut conn, &ctx, order2, "paper", "2025-07-02");
    let r2 = issue_receipt(&mut conn, &ctx, order2, "paper", "2025-07-02");

    assert_eq!(d1.body["docNo"], json!("D-2025-000001"));
    assert_eq!(d2.body["docNo"], json!("D-2025-000002"));
    assert_eq!(r1.body["docNo"], json!("R-2025-000001"));
    assert_eq!(r2.body["docNo"], json!("R-2025-000002"));
}

#[test]
fn print_views_issued_document_immutable_after_sale_data_update() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 48000);
    let order = sale(&mut conn, &ctx, "ORD-0040", cust, prod, 52800, 4800);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        52800,
        "bank_transfer",
        0,
        0,
    );

    let issued = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(issued.status, 201, "{:?}", issued.body);
    let original_amount = issued.body["receiptAmount"].clone();

    // 発行後にsaleの金額を変更しても、確定済みの表示は変わらない
    let update = dispatch(
        &mut conn,
        &ctx,
        "PUT",
        &format!("/api/sales/{order}"),
        Some(json!({
            "orderNo": "ORD-0040",
            "orderedAt": "2025-06-10",
            "channel": "direct",
            "subtotalTaxIncluded": 100000,
            "taxAmount": 10000,
            "customerId": cust,
            "items": [{ "productId": prod, "quantity": 1, "unitPriceTaxIncluded": 100000 }]
        })),
    );
    assert!(
        update.status == 200 || update.status == 204,
        "{:?}",
        update.body
    );

    let refetched = dispatch(
        &mut conn,
        &ctx,
        "GET",
        &format!("/api/print/receipt/{order}?issued=true"),
        None,
    );
    assert_eq!(refetched.status, 200, "{:?}", refetched.body);
    assert_eq!(refetched.body["receiptAmount"], original_amount);
    assert_eq!(refetched.body["docNo"], issued.body["docNo"]);
}

#[test]
fn print_views_duplicate_post_is_idempotent_under_repeated_calls() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 10000);
    let order = sale(&mut conn, &ctx, "ORD-0050", cust, prod, 10000, 0);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        10000,
        "bank_transfer",
        0,
        0,
    );

    let first = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(first.status, 201);
    let doc_no = first.body["docNo"].clone();

    for _ in 0..5 {
        let r = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
        assert_eq!(r.status, 200, "{:?}", r.body);
        assert_eq!(r.body["docNo"], doc_no);
    }
}

// =====================================================================
// 印紙税(スタンプデューティ)
// =====================================================================

#[test]
fn print_views_stamp_duty_taxable_profile_uses_tax_excluded_basis_below_threshold() {
    // 課税事業者: 税抜48,000円(5万円未満)は非課税、基準額は税抜き
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 52800);
    let order = sale(&mut conn, &ctx, "ORD-0060", cust, prod, 52800, 4800);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        52800,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["stampDuty"]["basisAmount"], json!(48000));
    assert_eq!(view.body["stampDuty"]["required"], json!(false));
    assert_eq!(view.body["stampDuty"]["amount"], json!(0));
}

#[test]
fn print_views_stamp_duty_exempt_profile_uses_full_amount_basis_above_threshold() {
    // 免税事業者: 消費税を分離できないため基準額は税込52,800円(5万円以上→200円)
    let (_dir, ctx, mut conn) = setup!();
    profile_exempt(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 52800);
    let order = sale(&mut conn, &ctx, "ORD-0061", cust, prod, 52800, 4800);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        52800,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["stampDuty"]["basisAmount"], json!(52800));
    assert_eq!(view.body["stampDuty"]["required"], json!(true));
    assert_eq!(view.body["stampDuty"]["amount"], json!(200));
}

#[test]
fn print_views_stamp_duty_taxable_profile_high_amount_200_vs_exempt_400() {
    // taxable: 税抜990,000円(100万円以下)→200円
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 1089000);
    let order = sale(&mut conn, &ctx, "ORD-0062", cust, prod, 1089000, 99000);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        1089000,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["stampDuty"]["basisAmount"], json!(990000));
    assert_eq!(view.body["stampDuty"]["amount"], json!(200));

    // exempt: 税込1,089,000円(100万円超200万円以下)→400円
    let (_dir2, ctx2, mut conn2) = setup!();
    profile_exempt(&mut conn2, &ctx2);
    let cust2 = customer(&mut conn2, &ctx2, "山田太郎");
    let prod2 = product(&mut conn2, &ctx2, "SKU-1", 1089000);
    let order2 = sale(&mut conn2, &ctx2, "ORD-0063", cust2, prod2, 1089000, 99000);
    pay(
        &mut conn2,
        &ctx2,
        order2,
        "2025-06-20",
        1089000,
        "bank_transfer",
        0,
        0,
    );

    let view2 = get_receipt(&mut conn2, &ctx2, order2, "paper", "2025-07-01");
    assert_eq!(view2.body["stampDuty"]["basisAmount"], json!(1089000));
    assert_eq!(view2.body["stampDuty"]["amount"], json!(400));
}

#[test]
fn print_views_stamp_duty_never_required_for_electronic_delivery() {
    // 電子交付は金額に関わらず印紙税の対象外
    let (_dir, ctx, mut conn) = setup!();
    profile_exempt(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 1089000);
    let order = sale(&mut conn, &ctx, "ORD-0064", cust, prod, 1089000, 99000);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        1089000,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "electronic", "2025-07-01");
    assert_eq!(view.body["stampDuty"]["required"], json!(false));
    assert_eq!(view.body["stampDuty"]["amount"], json!(0));
    assert!(!view.body["stampDuty"]["note"].as_str().unwrap().is_empty());
}

#[test]
fn print_views_stamp_duty_exempt_for_card_payment_with_distinct_note() {
    // クレジットカード決済は金銭の受取に当たらないため課税文書とならない(電子交付とは別理由)
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 1089000);
    let order = sale(&mut conn, &ctx, "ORD-0065", cust, prod, 1089000, 99000);
    pay(&mut conn, &ctx, order, "2025-06-20", 1089000, "card", 0, 0);

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["stampDuty"]["required"], json!(false));
    assert_eq!(view.body["stampDuty"]["amount"], json!(0));
    let note = view.body["stampDuty"]["note"].as_str().unwrap();
    assert!(!note.is_empty());

    // 電子交付の非課税理由とはnoteの文言が異なること(混同しない)
    let electronic_view = get_receipt(&mut conn, &ctx, order, "electronic", "2025-07-01");
    let electronic_note_for_card_payment =
        electronic_view.body["stampDuty"]["note"].as_str().unwrap();
    // いずれも非課税だが、根拠(カード決済 vs 電子交付)が異なるnoteである想定
    assert_ne!(note, electronic_note_for_card_payment);
}

// =====================================================================
// 適格請求書(インボイス)判定
// =====================================================================

#[test]
fn print_views_qualified_invoice_true_when_registration_present() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 110000);
    let order = sale(&mut conn, &ctx, "ORD-0070", cust, prod, 110000, 10000);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        110000,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["qualifiedInvoice"]["qualified"], json!(true));
    assert_eq!(view.body["qualifiedInvoice"]["missing"], json!([]));
    assert_eq!(
        view.body["qualifiedInvoice"]["registrationNo"],
        json!("T1234567890123")
    );
    assert!(!view.body["items"].as_array().unwrap().is_empty());
}

#[test]
fn print_views_qualified_invoice_false_when_registration_absent() {
    // 登録番号未設定(=プロフィール未登録または免税)の場合は適格請求書とならない
    let (_dir, ctx, mut conn) = setup!();
    profile_exempt(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 110000);
    let order = sale(&mut conn, &ctx, "ORD-0071", cust, prod, 110000, 10000);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        110000,
        "bank_transfer",
        0,
        0,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["qualifiedInvoice"]["qualified"], json!(false));
    assert!(!view.body["qualifiedInvoice"]["missing"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(view.body["qualifiedInvoice"]["registrationNo"], Value::Null);
}

// =====================================================================
// 決済内訳(銀行振込・手数料・源泉徴収)
// =====================================================================

#[test]
fn print_views_payment_breakdown_bank_transfer_with_fee_and_withholding_reconciles() {
    // 受領99,350 + 手数料440 + 源泉10,210 = 110,000(一致)
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let cust = customer(&mut conn, &ctx, "山田太郎");
    let prod = product(&mut conn, &ctx, "SKU-1", 110000);
    let order = sale(&mut conn, &ctx, "ORD-0080", cust, prod, 110000, 10000);
    pay(
        &mut conn,
        &ctx,
        order,
        "2025-06-20",
        99350,
        "bank_transfer",
        440,
        10210,
    );

    let view = get_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(view.body["payment"]["net"], json!(99350));
    assert_eq!(view.body["payment"]["fee"], json!(440));
    assert_eq!(view.body["payment"]["withholding"], json!(10210));
    assert_eq!(view.body["payment"]["receivedTotal"], json!(110000));
    assert_eq!(view.body["payment"]["difference"], json!(0));
    assert_eq!(view.body["payment"]["reconciled"], json!(true));
    assert_eq!(view.body["canIssueReceipt"], json!(true));
    assert!(view.body["blockers"].as_array().unwrap().is_empty());

    let issued = issue_receipt(&mut conn, &ctx, order, "paper", "2025-07-01");
    assert_eq!(issued.status, 201, "{:?}", issued.body);
    assert_eq!(issued.body["receiptAmount"], json!(110000));
}

#[test]
fn print_views_invalid_recorded_tax_nulls_tax_and_stamps_on_gross() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let c = customer(&mut conn, &ctx, "A");
    let p = product(&mut conn, &ctx, "S1", 55000);
    // 正しい税額は 5,000。10,000 は不整合な記録値
    let o = sale(&mut conn, &ctx, "O-1", c, p, 55000, 10000);
    pay(
        &mut conn,
        &ctx,
        o,
        "2025-06-20",
        55000,
        "bank_transfer",
        0,
        0,
    );
    let r = get_receipt(&mut conn, &ctx, o, "paper", "2025-07-01");
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert!(r.body["taxAmount"].is_null());
    assert_eq!(r.body["stampDuty"]["basisAmount"], 55000);
    assert_eq!(r.body["stampDuty"]["amount"], 200);
}

#[test]
fn print_views_standard_rate_tax_ceiling_is_qualified() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let c = customer(&mut conn, &ctx, "B");
    let p = product(&mut conn, &ctx, "S2", 1000);
    // 1000 * 10 / 110 = 90.9… を切り上げて 91
    let o = sale(&mut conn, &ctx, "O-2", c, p, 1000, 91);
    pay(
        &mut conn,
        &ctx,
        o,
        "2025-06-20",
        1000,
        "bank_transfer",
        0,
        0,
    );
    let r = get_receipt(&mut conn, &ctx, o, "paper", "2025-07-01");
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["qualifiedInvoice"]["qualified"], true);
    assert_eq!(r.body["perRate"][0]["taxAmount"], 91);
}

#[test]
fn print_views_issue_rolls_back_when_audit_insert_fails() {
    let (_dir, ctx, mut conn) = setup!();
    profile_general(&mut conn, &ctx);
    let c = customer(&mut conn, &ctx, "C");
    let p = product(&mut conn, &ctx, "S3", 11000);
    let o = sale(&mut conn, &ctx, "O-3", c, p, 11000, 1000);
    pay(
        &mut conn,
        &ctx,
        o,
        "2025-06-20",
        11000,
        "bank_transfer",
        0,
        0,
    );

    // issue_document の監査ログ挿入だけを失敗させる
    conn.execute_batch(
        "CREATE TEMP TRIGGER block_issue BEFORE INSERT ON audit_logs
         WHEN NEW.action = 'issue_document'
         BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    let r = issue_receipt(&mut conn, &ctx, o, "paper", "2025-07-01");
    assert_ne!(r.status, 201, "{:?}", r.body);

    // 発行記録も採番も残っていないこと
    for (t, sql) in [
        ("issued_documents", "SELECT COUNT(*) FROM issued_documents"),
        (
            "document_sequences",
            "SELECT COUNT(*) FROM document_sequences",
        ),
    ] {
        let n: i64 = conn.query_row(sql, [], |x| x.get(0)).unwrap();
        assert_eq!(n, 0, "{t} not rolled back");
    }

    // トリガーを外せば初番で発行できること
    conn.execute_batch("DROP TRIGGER block_issue;").unwrap();
    let r = issue_receipt(&mut conn, &ctx, o, "paper", "2025-07-01");
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.body["docNo"], "R-2025-000001");
}

#[test]
fn print_views_concurrent_receipt_issue_single_winner() {
    let (_dir, ctx, mut conn) = setup!();

    profile_general(&mut conn, &ctx);
    let customer_id = customer(&mut conn, &ctx, "synthetic name");
    let product_id = product(&mut conn, &ctx, "SKU", 55_000);
    let order_id = sale(
        &mut conn,
        &ctx,
        "ORDER",
        customer_id,
        product_id,
        55_000,
        5_000,
    );
    pay(
        &mut conn,
        &ctx,
        order_id,
        "2025-06-10",
        55_000,
        "bank_transfer",
        0,
        0,
    );

    let data_dir = ctx.data_dir.clone();
    let db_file = ctx.db_file.clone();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

    let handles: Vec<std::thread::JoinHandle<u16>> = (0..2)
        .map(|_| {
            let data_dir = data_dir.clone();
            let db_file = db_file.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            let order_id = order_id;
            std::thread::spawn(move || {
                let mut local_conn = free_worker_core::db::open_db(&db_file).expect("open_db");
                let local_ctx = RouterContext { data_dir, db_file };
                barrier.wait();
                let resp =
                    issue_receipt(&mut local_conn, &local_ctx, order_id, "paper", "2025-07-01");
                resp.status
            })
        })
        .collect();

    let mut statuses: Vec<u16> = handles
        .into_iter()
        .map(|h| h.join().expect("thread"))
        .collect();
    statuses.sort();
    assert_eq!(statuses, vec![200, 201]);

    let doc_no: String = conn
        .query_row(
            "SELECT doc_no FROM issued_documents WHERE order_id = ?1 AND doc_type = 'receipt'",
            rusqlite::params![order_id],
            |row| row.get(0),
        )
        .expect("doc_no");
    assert_eq!(doc_no, "R-2025-000001");

    let doc_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM issued_documents WHERE order_id = ?1 AND doc_type = 'receipt'",
            rusqlite::params![order_id],
            |row| row.get(0),
        )
        .expect("doc_count");
    assert_eq!(doc_count, 1);

    let audit_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'issue_document' AND entity_type = 'issued_documents'",
            [],
            |row| row.get(0),
        )
        .expect("audit_count");
    assert_eq!(audit_count, 1);

    let last_no: i64 = conn
        .query_row(
            "SELECT last_no FROM document_sequences WHERE doc_type = 'receipt' AND calendar_year = 2025",
            [],
            |row| row.get(0),
        )
        .expect("last_no");
    assert_eq!(last_no, 1);
}

#[test]
fn print_views_receipt_future_issue_date_blocked() {
    let (_dir, ctx, mut conn) = setup!();

    profile_general(&mut conn, &ctx);
    let customer_id = customer(&mut conn, &ctx, "synthetic name");
    let product_id = product(&mut conn, &ctx, "SKU", 55_000);
    let order_id = sale(
        &mut conn,
        &ctx,
        "ORDER",
        customer_id,
        product_id,
        55_000,
        5_000,
    );
    pay(
        &mut conn,
        &ctx,
        order_id,
        "2099-06-20",
        55_000,
        "bank_transfer",
        0,
        0,
    );

    let preview = get_receipt(&mut conn, &ctx, order_id, "paper", "2099-07-01");
    assert_eq!(preview.status, 200);

    let can_issue = preview.body["canIssueReceipt"]
        .as_bool()
        .expect("canIssueReceipt");
    assert!(!can_issue);

    let received_total = preview.body["payment"]["receivedTotal"]
        .as_i64()
        .expect("receivedTotal");
    assert_eq!(received_total, 0);

    let blockers = preview.body["blockers"].as_array().expect("blockers");
    assert!(blockers
        .iter()
        .any(|b| b.as_str() == Some("future_issue_date")));

    let issue_resp = issue_receipt(&mut conn, &ctx, order_id, "paper", "2099-07-01");
    assert_eq!(issue_resp.status, 409);
}
