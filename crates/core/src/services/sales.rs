use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::{
    apportionment::yen_total,
    receivables::{self, ReceivableScope},
};
use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::apportionment::backup_deleted_row;
use crate::services::payments::delete_order_payments_in_tx;
use crate::util::csv::{parse_csv, serialize_csv, CsvRow};
use crate::util::validate::{
    cell_to_int, cell_to_non_negative_int, cell_to_nullable_int, deserialize_patch, nullable_text,
    require_non_negative_int, require_positive_int, require_text,
};

const ORDER_ENTITY: &str = "order";
const CSV_COLUMNS: &[&str] = &[
    "orderNo",
    "customerId",
    "orderedAt",
    "channel",
    "subtotalTaxIncluded",
    "taxAmount",
    "paymentStatus",
    "deliveryStatus",
    "refundStatus",
    "itemsJson",
    "invoiceNo",
    "invoiceIssuedAt",
    "buyerName",
    "qualifiedInvoiceFlag",
    "taxRateSummary",
    "attachmentId",
    "withholdingTax",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderItem {
    pub id: i64,
    pub order_id: i64,
    pub product_id: i64,
    pub quantity: i64,
    pub unit_price_tax_included: i64,
    pub tax_rate_bps: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invoice {
    pub id: i64,
    pub invoice_no: String,
    pub order_id: Option<i64>,
    pub issued_at: String,
    pub buyer_name: Option<String>,
    pub qualified_invoice_flag: bool,
    pub tax_rate_summary: Option<String>,
    pub attachment_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpaid_amount: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub id: i64,
    pub order_no: String,
    pub customer_id: Option<i64>,
    pub ordered_at: String,
    pub channel: String,
    pub category: Option<String>,
    pub expected_payment_method: Option<String>,
    pub subtotal_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub withholding_tax: Option<i64>,
    pub payment_status: String,
    pub delivery_status: String,
    pub refund_status: String,
    pub items: Vec<OrderItem>,
    pub invoice: Option<Invoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrderItemInput {
    pub product_id: i64,
    pub quantity: Option<i64>,
    pub unit_price_tax_included: Option<i64>,
    pub tax_rate_bps: Option<i64>,
    #[serde(skip)]
    pub(crate) from_quote: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceInput {
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub attachment_id: Option<Option<i64>>,
    pub invoice_no: String,
    pub issued_at: String,
    pub buyer_name: Option<String>,
    pub qualified_invoice_flag: Option<bool>,
    pub tax_rate_summary: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOrderInput {
    pub order_no: String,
    pub customer_id: Option<i64>,
    pub ordered_at: String,
    pub channel: String,
    pub category: Option<String>,
    pub expected_payment_method: Option<String>,
    pub subtotal_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub withholding_tax: Option<i64>,
    pub payment_status: Option<String>,
    pub delivery_status: Option<String>,
    pub refund_status: Option<String>,
    pub items: Option<Vec<OrderItemInput>>,
    pub invoice: Option<InvoiceInput>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOrderInput {
    pub effective_on: Option<String>,
    #[serde(alias = "claimReductionAmount")]
    pub claim_reduction: Option<i64>,
    #[serde(alias = "cashRefundAmount")]
    pub cash_refund: Option<i64>,
    pub order_no: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub customer_id: Option<Option<i64>>,
    pub ordered_at: Option<String>,
    pub channel: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub category: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub expected_payment_method: Option<Option<String>>,
    pub subtotal_tax_included: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_amount: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub withholding_tax: Option<Option<i64>>,
    pub payment_status: Option<String>,
    pub delivery_status: Option<String>,
    pub refund_status: Option<String>,
    pub items: Option<Vec<OrderItemInput>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub invoice: Option<Option<InvoiceInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOrdersCsvResult {
    pub imported: usize,
    pub created: usize,
    pub updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthlySalesSummary {
    pub month: String,
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub uncollected_amount: i64,
    pub refund_amount: i64,
    pub unknown_refund_count: usize,
    pub cancelled_amount: i64,
    pub order_count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CsvOrderItem {
    product_id: i64,
    quantity: i64,
    unit_price_tax_included: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    tax_rate_bps: Option<i64>,
}

fn header(value: Option<String>, code: &str) -> CoreResult<Option<String>> {
    let text = nullable_text(value.as_deref());
    if text.as_ref().is_some_and(|s| s.chars().count() > 100 || s.contains('\0')) {
        return Err(super::records::invalid(code));
    }
    Ok(text)
}

pub fn create_order(
    conn: &mut Connection,
    input: CreateOrderInput,
    actor: &str,
) -> CoreResult<Order> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let created = create_with_receivables(&tx, input, actor)?;
    tx.commit()?;
    Ok(created)
}

pub(super) fn create_with_receivables(conn: &Connection, input: CreateOrderInput, actor: &str) -> CoreResult<Order> {
    let created = create_order_in_tx(conn, input, actor)?;
    receivables::initial_state(conn, &created, actor)?;
    Ok(created)
}

pub(crate) fn create_order_in_tx(
    conn: &Connection,
    input: CreateOrderInput,
    actor: &str,
) -> CoreResult<Order> {
    let order_no = require_text(Some(&input.order_no), "orderNo")?;
    let ordered_at = require_text(Some(&input.ordered_at), "orderedAt")?;
    super::period_guard::dates(conn, actor, ORDER_ENTITY, None, &[&ordered_at])?;
    let channel = require_text(Some(&input.channel), "channel")?;
    let subtotal = require_non_negative_int(input.subtotal_tax_included, "subtotalTaxIncluded")?;
    let tax_amount = match input.tax_amount {
        Some(v) => Some(require_non_negative_int(v, "taxAmount")?),
        None => None,
    };
    let withholding_tax = match input.withholding_tax {
        Some(v) => Some(require_non_negative_int(v, "withholdingTax")?),
        None => None,
    };
    let payment_status = require_text(
        Some(input.payment_status.as_deref().unwrap_or("pending")),
        "paymentStatus",
    )?;
    let delivery_status = require_text(
        Some(input.delivery_status.as_deref().unwrap_or("not_delivered")),
        "deliveryStatus",
    )?;
    let refund_status = require_text(
        Some(input.refund_status.as_deref().unwrap_or("none")),
        "refundStatus",
    )?;
    let items = normalize_items(conn, input.items.unwrap_or_default())?;
    let invoice = normalize_invoice(conn, input.invoice, None)?;

    conn.execute(
        "INSERT INTO orders
          (order_no, customer_id, ordered_at, channel, subtotal_tax_included, tax_amount,
           withholding_tax, payment_status, delivery_status, refund_status, category, expected_payment_method)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            order_no,
            input.customer_id,
            ordered_at,
            channel,
            subtotal,
            tax_amount,
            withholding_tax,
            payment_status,
            delivery_status,
            refund_status,
            header(input.category, "invalid_category")?,
            header(input.expected_payment_method, "invalid_expected_payment_method")?
        ],
    )?;
    let order_id = conn.last_insert_rowid();
    replace_items(conn, order_id, &items)?;
    replace_invoice(conn, order_id, invoice.as_ref())?;
    let created = get_order(conn, order_id)?
        .ok_or_else(|| CoreError::Internal(format!("order not found: {order_id}")))?;
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        ORDER_ENTITY,
        Some(order_id.to_string()),
        None,
        Some(&created),
    )?;
    Ok(created)
}

pub fn get_order(conn: &Connection, id: i64) -> CoreResult<Option<Order>> {
    let row = conn
        .query_row(
            "SELECT id, order_no, customer_id, ordered_at, channel, subtotal_tax_included,
                    tax_amount, withholding_tax, payment_status, delivery_status, refund_status, category, expected_payment_method
             FROM orders WHERE id = ?1",
            [id],
            extract_order_row,
        )
        .optional()?;
    match row {
        Some(raw) => Ok(Some(hydrate_order(conn, raw)?)),
        None => Ok(None),
    }
}

pub fn get_order_by_no(conn: &Connection, order_no: &str) -> CoreResult<Option<Order>> {
    let row = conn
        .query_row(
            "SELECT id, order_no, customer_id, ordered_at, channel, subtotal_tax_included,
                    tax_amount, withholding_tax, payment_status, delivery_status, refund_status, category, expected_payment_method
             FROM orders WHERE order_no = ?1",
            [order_no],
            extract_order_row,
        )
        .optional()?;
    match row {
        Some(raw) => Ok(Some(hydrate_order(conn, raw)?)),
        None => Ok(None),
    }
}

pub fn list_orders(conn: &Connection) -> CoreResult<Vec<Order>> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let mut balances: HashMap<_, _> = receivables::list(
        conn,
        receivables::resolve_as_of(None)?,
        ReceivableScope::All,
    )?
    .into_iter()
    .map(|r| (r.id, r))
    .collect();
    let mut stmt = conn.prepare(
        "SELECT id, order_no, customer_id, ordered_at, channel, subtotal_tax_included,
                tax_amount, withholding_tax, payment_status, delivery_status, refund_status, category, expected_payment_method
         FROM orders ORDER BY ordered_at ASC, id ASC",
    )?;
    let raw_rows = stmt.query_map([], extract_order_row)?;
    let mut out = Vec::new();
    for r in raw_rows {
        let mut order = hydrate_order(conn, r?)?;
        if let Some(r) = balances.remove(&order.id) {
            order.unpaid_amount = Some(r.outstanding_amount);
            order.warnings = r.warnings;
        } else {
            order.unpaid_amount = Some(0);
        }
        out.push(order);
    }
    Ok(out)
}

pub fn update_order(
    conn: &mut Connection,
    id: i64,
    input: UpdateOrderInput,
    actor: &str,
) -> CoreResult<Option<Order>> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let updated = update_order_in_tx(&tx, id, input, actor)?;
    tx.commit()?;
    Ok(updated)
}

fn update_order_in_tx(
    conn: &Connection,
    id: i64,
    input: UpdateOrderInput,
    actor: &str,
) -> CoreResult<Option<Order>> {
    let Some(before) = get_order(conn, id)? else {
        return Ok(None);
    };
    let has_event = input.payment_status.is_some() || input.refund_status.is_some()
        || input.claim_reduction.is_some() || input.cash_refund.is_some();
    // 導出状態が同じでもイベントが追加され得る。日付はガードと書込で共有する。
    let effective = has_event
        .then(|| receivables::resolve_as_of(input.effective_on.as_deref()).map(|d| d.to_string()))
        .transpose()?;
    let event_input = UpdateOrderInput {
        effective_on: effective.clone(),
        claim_reduction: input.claim_reduction,
        cash_refund: input.cash_refund,
        payment_status: input.payment_status.clone(),
        refund_status: input.refund_status.clone(),
        ..Default::default()
    };
    let mut touched: Vec<&str> = effective.as_deref().into_iter().collect();
    let order_no = match input.order_no {
        Some(v) => require_text(Some(&v), "orderNo")?,
        None => before.order_no.clone(),
    };
    let customer_id = match input.customer_id {
        Some(v) => v,
        None => before.customer_id,
    };
    let ordered_at = match input.ordered_at {
        Some(v) => require_text(Some(&v), "orderedAt")?,
        None => before.ordered_at.clone(),
    };
    let channel = match input.channel {
        Some(v) => require_text(Some(&v), "channel")?,
        None => before.channel.clone(),
    };
    let subtotal = match input.subtotal_tax_included {
        Some(v) => require_non_negative_int(v, "subtotalTaxIncluded")?,
        None => before.subtotal_tax_included,
    };
    let tax_amount = match input.tax_amount {
        Some(Some(v)) => Some(require_non_negative_int(v, "taxAmount")?),
        Some(None) => None,
        None => before.tax_amount,
    };
    let withholding_tax = match input.withholding_tax {
        Some(Some(v)) => Some(require_non_negative_int(v, "withholdingTax")?),
        Some(None) => None,
        None => before.withholding_tax,
    };
    let payment_status = match input.payment_status {
        Some(v) => require_text(Some(&v), "paymentStatus")?,
        None => before.payment_status.clone(),
    };
    let delivery_status = match input.delivery_status {
        Some(v) => require_text(Some(&v), "deliveryStatus")?,
        None => before.delivery_status.clone(),
    };
    let refund_status = match input.refund_status {
        Some(v) => require_text(Some(&v), "refundStatus")?,
        None => before.refund_status.clone(),
    };

    let category = header(input.category.unwrap_or_else(|| before.category.clone()), "invalid_category")?;
    let expected_payment_method = header(input.expected_payment_method.unwrap_or_else(|| before.expected_payment_method.clone()), "invalid_expected_payment_method")?;
    let items = input.items.map(|items| normalize_items(conn, items)).transpose()?;
    let invoice = input.invoice.map(|inv| normalize_invoice(conn, inv, before.invoice.as_ref().and_then(|i| i.attachment_id))).transpose()?;
    let items_changed = items.as_ref().is_some_and(|items| {
        items.iter().map(|i| (i.product_id, i.quantity, i.unit_price_tax_included, i.tax_rate_bps))
            .ne(before.items.iter().map(|i| (i.product_id, i.quantity, i.unit_price_tax_included, i.tax_rate_bps)))
    });
    let invoice_changed = invoice.as_ref().is_some_and(|inv| match (inv, &before.invoice) {
        (Some(a), Some(b)) => a.invoice_no != b.invoice_no || a.issued_at != b.issued_at
            || a.buyer_name != b.buyer_name || a.qualified_invoice_flag != b.qualified_invoice_flag
            || a.tax_rate_summary != b.tax_rate_summary || a.attachment_id != b.attachment_id,
        (None, None) => false,
        _ => true,
    });
    if category != before.category || expected_payment_method != before.expected_payment_method
        || order_no != before.order_no || customer_id != before.customer_id
        || ordered_at != before.ordered_at || channel != before.channel
        || subtotal != before.subtotal_tax_included || tax_amount != before.tax_amount
        || withholding_tax != before.withholding_tax || items_changed || invoice_changed
    {
        touched.extend([before.ordered_at.as_str(), ordered_at.as_str()]);
    } else if !has_event && delivery_status == before.delivery_status {
        // 実質変更なし(CSV 再取込の同値行など)はイベントも監査も書かずに素通りする。
        return Ok(Some(before));
    }
    // 状態イベントは適用日のみ、それ以外の列変更は旧・新受注日で、1 回にまとめて判定する。
    super::period_guard::dates(conn, actor, ORDER_ENTITY, Some(id), &touched)?;
    receivables::change(conn, id, &event_input, actor)?;

    conn.execute(
        "UPDATE orders SET
           order_no = ?1, customer_id = ?2, ordered_at = ?3, channel = ?4,
           subtotal_tax_included = ?5, tax_amount = ?6, withholding_tax = ?7,
           payment_status = ?8, delivery_status = ?9, refund_status = ?10, category = ?12, expected_payment_method = ?13
         WHERE id = ?11",
        params![
            order_no,
            customer_id,
            ordered_at,
            channel,
            subtotal,
            tax_amount,
            withholding_tax,
            payment_status,
            delivery_status,
            refund_status,
            id, category, expected_payment_method
        ],
    )?;

    if ordered_at != before.ordered_at {
        receivables::move_initial_events(conn, id, &before.ordered_at, &ordered_at, actor)?;
    }
    receivables::validate_history(conn, id)?;
    receivables::sync_status(conn, id, actor)?;
    if let Some(items) = items.filter(|_| items_changed) {
        replace_items(conn, id, &items)?;
    }
    if let Some(invoice) = invoice.filter(|_| invoice_changed) {
        replace_invoice(conn, id, invoice.as_ref())?;
    }

    let after = get_order(conn, id)?
        .ok_or_else(|| CoreError::Internal(format!("order not found: {id}")))?;
    write_audit(
        conn,
        actor,
        "update",
        ORDER_ENTITY,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    Ok(Some(after))
}

pub fn delete_order(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let deleted = delete_order_in_tx(&tx, id, actor)?;
    tx.commit()?;
    Ok(deleted)
}

pub(super) fn check_delete(tx: &Connection, actor: &str, before: &Order) -> CoreResult<()> {
    let id = before.id;
    if super::bank_reconciliation::linked(tx, Some(id), None)? {
        return Err(CoreError::conflict("order_has_reconciled_payment", "銀行消込から取り消してください"));
    }
    let mut days = tx.prepare("SELECT paid_on FROM payment_records WHERE order_id=?1
        UNION SELECT effective_on FROM order_receivable_events WHERE order_id=?1")?
        .query_map([id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    days.push(before.ordered_at.clone());
    super::period_guard::dates(tx, actor, ORDER_ENTITY, Some(id),
        &days.iter().map(String::as_str).collect::<Vec<_>>())?;
    Ok(())
}

pub(crate) fn delete_order_in_tx(tx: &Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_order(tx, id)? else {
        return Ok(false);
    };
    check_delete(tx, actor, &before)?;
    backup_deleted_row(tx, actor, ORDER_ENTITY, id, &before)?;
    write_audit::<_, ()>(
        tx,
        actor,
        "delete",
        ORDER_ENTITY,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM invoices WHERE order_id = ?1", [id])?;
    receivables::backup_events(tx, id, actor)?;
    super::ar_followups::backup_for_order(tx, id, actor)?;
    delete_order_payments_in_tx(tx, id, actor)?;
    tx.execute("DELETE FROM orders WHERE id = ?1", [id])?;
    Ok(true)
}

pub fn update_payment_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Option<Order>> {
    let s = require_text(Some(status), "paymentStatus")?;
    update_order(
        conn,
        id,
        UpdateOrderInput {
            payment_status: Some(s),
            ..Default::default()
        },
        actor,
    )
}

pub fn update_refund_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Option<Order>> {
    let s = require_text(Some(status), "refundStatus")?;
    update_order(
        conn,
        id,
        UpdateOrderInput {
            refund_status: Some(s),
            ..Default::default()
        },
        actor,
    )
}

pub fn update_delivery_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Option<Order>> {
    let s = require_text(Some(status), "deliveryStatus")?;
    update_order(
        conn,
        id,
        UpdateOrderInput {
            delivery_status: Some(s),
            ..Default::default()
        },
        actor,
    )
}

pub fn export_orders_csv(conn: &Connection) -> CoreResult<String> {
    let rows: Vec<CsvRow> = list_orders(conn)?
        .into_iter()
        .map(|order| {
            let mut m = HashMap::new();
            m.insert("orderNo".into(), order.order_no);
            m.insert(
                "customerId".into(),
                order.customer_id.map(|v| v.to_string()).unwrap_or_default(),
            );
            m.insert("orderedAt".into(), order.ordered_at);
            m.insert("channel".into(), order.channel);
            m.insert(
                "subtotalTaxIncluded".into(),
                order.subtotal_tax_included.to_string(),
            );
            m.insert(
                "taxAmount".into(),
                order.tax_amount.map(|v| v.to_string()).unwrap_or_default(),
            );
            m.insert("paymentStatus".into(), order.payment_status);
            m.insert("deliveryStatus".into(), order.delivery_status);
            m.insert("refundStatus".into(), order.refund_status);
            let csv_items: Vec<CsvOrderItem> = order
                .items
                .into_iter()
                .map(|it| CsvOrderItem {
                    product_id: it.product_id,
                    quantity: it.quantity,
                    unit_price_tax_included: it.unit_price_tax_included,
                    tax_rate_bps: it.tax_rate_bps,
                })
                .collect();
            m.insert(
                "itemsJson".into(),
                serde_json::to_string(&csv_items).unwrap_or_else(|_| "[]".into()),
            );
            if let Some(inv) = order.invoice {
                m.insert("invoiceNo".into(), inv.invoice_no);
                m.insert("invoiceIssuedAt".into(), inv.issued_at);
                m.insert("buyerName".into(), inv.buyer_name.unwrap_or_default());
                m.insert(
                    "qualifiedInvoiceFlag".into(),
                    if inv.qualified_invoice_flag { "1" } else { "0" }.into(),
                );
                m.insert(
                    "taxRateSummary".into(),
                    inv.tax_rate_summary.unwrap_or_default(),
                );
                m.insert(
                    "attachmentId".into(),
                    inv.attachment_id.map(|v| v.to_string()).unwrap_or_default(),
                );
            } else {
                m.insert("invoiceNo".into(), String::new());
                m.insert("invoiceIssuedAt".into(), String::new());
                m.insert("buyerName".into(), String::new());
                m.insert("qualifiedInvoiceFlag".into(), String::new());
                m.insert("taxRateSummary".into(), String::new());
                m.insert("attachmentId".into(), String::new());
            }
            m.insert(
                "withholdingTax".into(),
                order
                    .withholding_tax
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            );
            m
        })
        .collect();
    Ok(serialize_csv(&rows, Some(CSV_COLUMNS), false))
}

pub fn import_orders_csv(
    conn: &mut Connection,
    text: &str,
    actor: &str,
) -> CoreResult<ImportOrdersCsvResult> {
    let rows = parse_csv(text);
    let mut result = ImportOrdersCsvResult {
        imported: 0,
        created: 0,
        updated: 0,
    };
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for row in &rows {
        let input = order_input_from_csv(row)?;
        if let Some(existing) = get_order_by_no(&tx, &input.order_no)? {
            update_order_in_tx(
                &tx,
                existing.id,
                UpdateOrderInput {
                    order_no: Some(input.order_no),
                    customer_id: Some(input.customer_id),
                    ordered_at: Some(input.ordered_at),
                    channel: Some(input.channel),
                    subtotal_tax_included: Some(input.subtotal_tax_included),
                    tax_amount: Some(input.tax_amount),
                    withholding_tax: Some(input.withholding_tax),
                    // CSV は状態列を常に渡すため、既存と同値の状態はイベントを追記しない。
                    payment_status: input.payment_status.filter(|s| *s != existing.payment_status),
                    delivery_status: input.delivery_status.filter(|s| *s != existing.delivery_status),
                    refund_status: input.refund_status.filter(|s| *s != existing.refund_status),
                    items: input.items,
                    invoice: Some(input.invoice),
                    ..Default::default()
                },
                actor,
            )?;
            result.updated += 1;
        } else {
            create_order_in_tx(&tx, input, actor)?;
            result.created += 1;
        }
        result.imported += 1;
    }
    tx.commit()?;
    Ok(result)
}

pub fn monthly_summary(
    conn: &Connection,
    month: Option<&str>,
) -> CoreResult<Vec<MonthlySalesSummary>> {
    monthly_summary_at(conn, month, None)
}
pub fn monthly_summary_at(
    conn: &Connection,
    month: Option<&str>,
    as_of: Option<&str>,
) -> CoreResult<Vec<MonthlySalesSummary>> {
    let scope = month.map_or(ReceivableScope::All, |m| {
        ReceivableScope::OrderMonth(m.to_owned())
    });
    let mut map = BTreeMap::new();
    for r in receivables::list(conn, receivables::resolve_as_of(as_of)?, scope)? {
        if !r.included {
            continue;
        }
        let month = r.ordered_on[..7].to_owned();
        let e = map.entry(month.clone()).or_insert(MonthlySalesSummary {
            month,
            sales_tax_included: 0,
            tax_amount: 0,
            uncollected_amount: 0,
            refund_amount: 0,
            cancelled_amount: 0,
            order_count: 0,
            unknown_refund_count: 0,
        });
        let add = |a: i64, b: i64| yen_total(i128::from(a) + i128::from(b));
        e.sales_tax_included = add(e.sales_tax_included, r.subtotal_tax_included)?;
        e.tax_amount = add(e.tax_amount, r.tax_amount.unwrap_or(0))?;
        e.uncollected_amount = add(e.uncollected_amount, r.outstanding_amount)?;
        e.refund_amount = add(e.refund_amount, r.cash_refund)?;
        e.unknown_refund_count +=
            usize::from(r.warnings.iter().any(|w| w == "unknown_refund_amount"));
        if r.payment_status == "cancelled" {
            e.cancelled_amount = add(e.cancelled_amount, r.subtotal_tax_included)?
        }
        e.order_count += 1;
    }
    Ok(map.into_values().collect())
}

struct NormalizedItem {
    product_id: i64,
    quantity: i64,
    unit_price_tax_included: i64,
    tax_rate_bps: Option<i64>,
}

struct NormalizedInvoice {
    invoice_no: String,
    issued_at: String,
    buyer_name: Option<String>,
    qualified_invoice_flag: bool,
    tax_rate_summary: Option<String>,
    attachment_id: Option<i64>,
}

fn normalize_items(conn: &Connection, items: Vec<OrderItemInput>) -> CoreResult<Vec<NormalizedItem>> {
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let (unit_price_tax_included, tax_rate_bps) = super::products::item_values(
            conn, (!it.from_quote).then_some(it.product_id), it.unit_price_tax_included, it.tax_rate_bps)?;
        out.push(NormalizedItem {
            product_id: require_positive_int(it.product_id, "productId")?,
            quantity: require_positive_int(it.quantity.unwrap_or(1), "quantity")?,
            unit_price_tax_included,
            tax_rate_bps,
        });
    }
    Ok(out)
}

fn normalize_invoice(conn: &Connection, inv: Option<InvoiceInput>, previous: Option<i64>) -> CoreResult<Option<NormalizedInvoice>> {
    let Some(i) = inv else {
        return Ok(None);
    };
    let attachment_id = i.attachment_id.unwrap_or(previous);
    super::attachments::require_filed(conn, attachment_id)?;
    Ok(Some(NormalizedInvoice {
        invoice_no: require_text(Some(&i.invoice_no), "invoiceNo")?,
        issued_at: require_text(Some(&i.issued_at), "issuedAt")?,
        buyer_name: nullable_text(i.buyer_name.as_deref()),
        qualified_invoice_flag: i.qualified_invoice_flag.unwrap_or(false),
        tax_rate_summary: nullable_text(i.tax_rate_summary.as_deref()),
        attachment_id,
    }))
}

fn replace_items(conn: &Connection, order_id: i64, items: &[NormalizedItem]) -> CoreResult<()> {
    conn.execute("DELETE FROM order_items WHERE order_id = ?1", [order_id])?;
    let mut stmt = conn.prepare(
        "INSERT INTO order_items (order_id, product_id, quantity, unit_price_tax_included, tax_rate_bps)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for it in items {
        stmt.execute(params![
            order_id,
            it.product_id,
            it.quantity,
            it.unit_price_tax_included,
            it.tax_rate_bps
        ])?;
    }
    Ok(())
}

fn replace_invoice(
    conn: &Connection,
    order_id: i64,
    invoice: Option<&NormalizedInvoice>,
) -> CoreResult<()> {
    conn.execute("DELETE FROM invoices WHERE order_id = ?1", [order_id])?;
    if let Some(inv) = invoice {
        conn.execute(
            "INSERT INTO invoices
              (invoice_no, order_id, issued_at, buyer_name, qualified_invoice_flag, tax_rate_summary, attachment_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                inv.invoice_no,
                order_id,
                inv.issued_at,
                inv.buyer_name,
                if inv.qualified_invoice_flag { 1 } else { 0 },
                inv.tax_rate_summary,
                inv.attachment_id
            ],
        )?;
    }
    Ok(())
}

fn order_input_from_csv(row: &CsvRow) -> CoreResult<CreateOrderInput> {
    let tax_amount = match row
        .get("taxAmount")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(v) => Some(require_non_negative_int(
            cell_to_int(Some(v), "taxAmount")?,
            "taxAmount",
        )?),
        None => None,
    };
    let withholding_tax = match row
        .get("withholdingTax")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(v) => Some(require_non_negative_int(
            cell_to_int(Some(v), "withholdingTax")?,
            "withholdingTax",
        )?),
        None => None,
    };
    let items = parse_items_json(row.get("itemsJson").map(String::as_str))?;
    let invoice = match row
        .get("invoiceNo")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(inv_no) => Some(InvoiceInput {
            invoice_no: require_text(Some(inv_no), "invoiceNo")?,
            issued_at: require_text(
                row.get("invoiceIssuedAt").map(String::as_str),
                "invoiceIssuedAt",
            )?,
            buyer_name: nullable_text(row.get("buyerName").map(String::as_str)),
            qualified_invoice_flag: Some(matches!(
                row.get("qualifiedInvoiceFlag").map(String::as_str),
                Some("1") | Some("true")
            )),
            tax_rate_summary: nullable_text(row.get("taxRateSummary").map(String::as_str)),
            attachment_id: Some(cell_to_nullable_int(
                row.get("attachmentId").map(String::as_str),
                "attachmentId",
            )?),
        }),
        None => None,
    };

    Ok(CreateOrderInput {
        category: None,
        expected_payment_method: None,
        order_no: require_text(row.get("orderNo").map(String::as_str), "orderNo")?,
        customer_id: cell_to_nullable_int(row.get("customerId").map(String::as_str), "customerId")?,
        ordered_at: require_text(row.get("orderedAt").map(String::as_str), "orderedAt")?,
        channel: require_text(row.get("channel").map(String::as_str), "channel")?,
        subtotal_tax_included: cell_to_non_negative_int(
            row.get("subtotalTaxIncluded").map(String::as_str),
            "subtotalTaxIncluded",
        )?,
        tax_amount,
        withholding_tax,
        payment_status: Some(require_text(
            Some(
                row.get("paymentStatus")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("pending"),
            ),
            "paymentStatus",
        )?),
        delivery_status: Some(require_text(
            Some(
                row.get("deliveryStatus")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("not_delivered"),
            ),
            "deliveryStatus",
        )?),
        refund_status: Some(require_text(
            Some(
                row.get("refundStatus")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none"),
            ),
            "refundStatus",
        )?),
        items: Some(items),
        invoice,
    })
}

fn parse_items_json(value: Option<&str>) -> CoreResult<Vec<OrderItemInput>> {
    let Some(text) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let parsed: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| CoreError::validation("itemsJson must be valid JSON"))?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| CoreError::validation("itemsJson must be an array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let product_id = item
            .get("productId")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| CoreError::validation("productId is required"))?;
        let unit_price = item
            .get("unitPriceTaxIncluded")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| CoreError::validation("unitPriceTaxIncluded is required"))?;
        let quantity = item.get("quantity").and_then(|v| v.as_i64());
        out.push(OrderItemInput {
            product_id: require_positive_int(product_id, "productId")?,
            quantity: Some(require_positive_int(quantity.unwrap_or(1), "quantity")?),
            unit_price_tax_included: Some(require_non_negative_int(unit_price, "unitPriceTaxIncluded")?),
            tax_rate_bps: super::records::input(item["taxRateBps"].clone())?,
            from_quote: false,
        });
    }
    Ok(out)
}

struct RawOrderRow {
    category: Option<String>,
    expected_payment_method: Option<String>,
    id: i64,
    order_no: String,
    customer_id: Option<i64>,
    ordered_at: String,
    channel: String,
    subtotal_tax_included: i64,
    tax_amount: Option<i64>,
    withholding_tax: Option<i64>,
    payment_status: String,
    delivery_status: String,
    refund_status: String,
}

fn extract_order_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawOrderRow> {
    Ok(RawOrderRow {
        id: row.get(0)?,
        order_no: row.get(1)?,
        customer_id: row.get(2)?,
        ordered_at: row.get(3)?,
        channel: row.get(4)?,
        subtotal_tax_included: row.get(5)?,
        tax_amount: row.get(6)?,
        withholding_tax: row.get(7)?,
        payment_status: row.get(8)?,
        delivery_status: row.get(9)?,
        refund_status: row.get(10)?,
        category: row.get(11)?,
        expected_payment_method: row.get(12)?,
    })
}

fn hydrate_order(conn: &Connection, raw: RawOrderRow) -> CoreResult<Order> {
    let mut stmt = conn.prepare(
        "SELECT id, order_id, product_id, quantity, unit_price_tax_included, tax_rate_bps
         FROM order_items WHERE order_id = ?1 ORDER BY id ASC",
    )?;
    let item_rows = stmt.query_map([raw.id], |row| {
        Ok(OrderItem {
            id: row.get(0)?,
            order_id: row.get(1)?,
            product_id: row.get(2)?,
            quantity: row.get(3)?,
            unit_price_tax_included: row.get(4)?,
            tax_rate_bps: row.get(5)?,
        })
    })?;
    let mut items = Vec::new();
    for r in item_rows {
        items.push(r?);
    }

    let invoice = conn
        .query_row(
            "SELECT id, invoice_no, order_id, issued_at, buyer_name, qualified_invoice_flag, tax_rate_summary, attachment_id
             FROM invoices WHERE order_id = ?1 ORDER BY id ASC LIMIT 1",
            [raw.id],
            |row| {
                Ok(Invoice {
                    id: row.get(0)?,
                    invoice_no: row.get(1)?,
                    order_id: row.get(2)?,
                    issued_at: row.get(3)?,
                    buyer_name: row.get(4)?,
                    qualified_invoice_flag: row.get::<_, i64>(5)? == 1,
                    tax_rate_summary: row.get(6)?,
                    attachment_id: row.get(7)?,
                })
            },
        )
        .optional()?;

    Ok(Order {
        unpaid_amount: None,
        warnings: vec![],
        id: raw.id,
        order_no: raw.order_no,
        customer_id: raw.customer_id,
        ordered_at: raw.ordered_at,
        channel: raw.channel,
        subtotal_tax_included: raw.subtotal_tax_included,
        tax_amount: raw.tax_amount,
        withholding_tax: raw.withholding_tax,
        payment_status: raw.payment_status,
        delivery_status: raw.delivery_status,
        refund_status: raw.refund_status,
        category: raw.category,
        expected_payment_method: raw.expected_payment_method,
        items,
        invoice,
    })
}
