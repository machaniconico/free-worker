use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::sales::{create_order_in_tx, CreateOrderInput, Order, OrderItemInput};
use crate::util::validate::{
    deserialize_patch, nullable_text, require_non_negative_int, require_positive_int, require_text,
};

const ENTITY_TYPE: &str = "quote";
const ALLOWED_STATUSES: &[&str] = &[
    "draft",
    "sent",
    "accepted",
    "declined",
    "expired",
    "converted",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteItem {
    pub id: i64,
    pub quote_id: i64,
    pub product_id: Option<i64>,
    pub description: Option<String>,
    pub quantity: i64,
    pub unit_price_tax_included: i64,
    pub tax_rate_bps: Option<i64>,
    pub subtotal_tax_included: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quote {
    pub id: i64,
    pub quote_no: String,
    pub customer_id: Option<i64>,
    pub issued_at: String,
    pub valid_until: Option<String>,
    pub status: String,
    pub subtotal_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub note: Option<String>,
    pub converted_order_id: Option<i64>,
    pub created_at: String,
    pub items: Vec<QuoteItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuoteItemInput {
    pub product_id: Option<i64>,
    pub description: Option<String>,
    pub quantity: Option<i64>,
    pub unit_price_tax_included: Option<i64>,
    pub tax_rate_bps: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateQuoteInput {
    pub quote_no: String,
    pub customer_id: Option<i64>,
    pub issued_at: String,
    pub valid_until: Option<String>,
    pub status: Option<String>,
    pub tax_amount: Option<i64>,
    pub note: Option<String>,
    pub items: Option<Vec<QuoteItemInput>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateQuoteInput {
    pub quote_no: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub customer_id: Option<Option<i64>>,
    pub issued_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub valid_until: Option<Option<String>>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_amount: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
    pub items: Option<Vec<QuoteItemInput>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertQuoteResult {
    pub order_id: i64,
    pub quote: Quote,
    pub order: Order,
}

pub fn get_quote(conn: &Connection, id: i64) -> CoreResult<Option<Quote>> {
    let row = conn
        .query_row(
            "SELECT id, quote_no, customer_id, issued_at, valid_until, status,
                    subtotal_tax_included, tax_amount, note, converted_order_id, created_at
             FROM quotes WHERE id = ?1",
            [id],
            extract_row,
        )
        .optional()?;
    match row {
        Some(raw) => Ok(Some(hydrate(conn, raw)?)),
        None => Ok(None),
    }
}

pub fn list_quotes(conn: &Connection) -> CoreResult<Vec<Quote>> {
    let mut stmt = conn.prepare(
        "SELECT id, quote_no, customer_id, issued_at, valid_until, status,
                subtotal_tax_included, tax_amount, note, converted_order_id, created_at
         FROM quotes ORDER BY issued_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([], extract_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(hydrate(conn, r?)?);
    }
    Ok(out)
}

pub fn create_quote(
    conn: &mut Connection,
    input: CreateQuoteInput,
    actor: &str,
) -> CoreResult<Quote> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let quote = create_quote_in_tx(&tx, input, actor)?;
    tx.commit()?;
    Ok(quote)
}

pub(super) fn create_quote_in_tx(conn: &Connection, input: CreateQuoteInput, actor: &str) -> CoreResult<Quote> {
    let quote_no = require_text(Some(&input.quote_no), "quoteNo")?;
    let issued_at = require_text(Some(&input.issued_at), "issuedAt")?;
    let status = nullable_text(input.status.as_deref()).unwrap_or_else(|| "draft".to_string());
    let valid_until = nullable_text(input.valid_until.as_deref());
    let tax_amount = match input.tax_amount {
        Some(v) => Some(require_non_negative_int(v, "taxAmount")?),
        None => None,
    };
    let note = nullable_text(input.note.as_deref());
    let items = normalize_items(conn, input.items.unwrap_or_default())?;
    let subtotal = checked_subtotal(&items)?;

    conn.execute(
        "INSERT INTO quotes
          (quote_no, customer_id, issued_at, valid_until, status, subtotal_tax_included, tax_amount, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            quote_no,
            input.customer_id,
            issued_at,
            valid_until,
            status,
            subtotal,
            tax_amount,
            note
        ],
    )?;
    let quote_id = conn.last_insert_rowid();
    insert_items(conn, quote_id, &items)?;
    let created = get_quote(conn, quote_id)?
        .ok_or_else(|| CoreError::Internal(format!("quote not found: {quote_id}")))?;
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        ENTITY_TYPE,
        Some(quote_id.to_string()),
        None,
        Some(&created),
    )?;
    Ok(created)
}

pub fn update_quote(
    conn: &mut Connection,
    id: i64,
    input: UpdateQuoteInput,
    actor: &str,
) -> CoreResult<Quote> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let before = get_quote(&tx, id)?
        .ok_or_else(|| CoreError::not_found(format!("quote not found: {id}")))?;
    let quote_no = match input.quote_no {
        Some(v) => require_text(Some(&v), "quoteNo")?,
        None => before.quote_no.clone(),
    };
    let customer_id = match input.customer_id {
        Some(v) => v,
        None => before.customer_id,
    };
    let issued_at = match input.issued_at {
        Some(v) => require_text(Some(&v), "issuedAt")?,
        None => before.issued_at.clone(),
    };
    let valid_until = match input.valid_until {
        Some(v) => nullable_text(v.as_deref()),
        None => before.valid_until.clone(),
    };
    let status = match input.status {
        Some(v) => require_text(Some(&v), "status")?,
        None => before.status.clone(),
    };
    let tax_amount = match input.tax_amount {
        Some(Some(v)) => Some(require_non_negative_int(v, "taxAmount")?),
        Some(None) => None,
        None => before.tax_amount,
    };
    let note = match input.note {
        Some(v) => nullable_text(v.as_deref()),
        None => before.note.clone(),
    };
    let normalized_items = match input.items {
        Some(items) => Some(normalize_items(&tx, items)?),
        None => None,
    };
    let subtotal = match &normalized_items {
        Some(items) => checked_subtotal(items)?,
        None => before.subtotal_tax_included,
    };

    tx.execute(
        "UPDATE quotes SET
           quote_no = ?1, customer_id = ?2, issued_at = ?3, valid_until = ?4,
           status = ?5, subtotal_tax_included = ?6, tax_amount = ?7, note = ?8
         WHERE id = ?9",
        params![
            quote_no,
            customer_id,
            issued_at,
            valid_until,
            status,
            subtotal,
            tax_amount,
            note,
            id
        ],
    )?;
    if let Some(items) = normalized_items {
        tx.execute("DELETE FROM quote_items WHERE quote_id = ?1", [id])?;
        insert_items(&tx, id, &items)?;
    }
    let after = get_quote(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("quote not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        ENTITY_TYPE,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(after)
}

pub fn update_quote_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Quote> {
    let trimmed = status.trim();
    if !ALLOWED_STATUSES.contains(&trimmed) {
        return Err(CoreError::validation(format!(
            "invalid status: {trimmed}. Must be one of: {}",
            ALLOWED_STATUSES.join(", ")
        )));
    }
    update_quote(
        conn,
        id,
        UpdateQuoteInput {
            status: Some(trimmed.to_string()),
            ..Default::default()
        },
        actor,
    )
}

pub fn delete_quote(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<()> {
    let before = get_quote(conn, id)?
        .ok_or_else(|| CoreError::not_found(format!("quote not found: {id}")))?;
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ENTITY_TYPE,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM quotes WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

pub fn convert_quote_to_order(
    conn: &mut Connection,
    quote_id: i64,
    actor: &str,
) -> CoreResult<ConvertQuoteResult> {
    let tx = conn.transaction()?;
    let quote = get_quote(&tx, quote_id)?
        .ok_or_else(|| CoreError::not_found(format!("quote not found: {quote_id}")))?;
    if quote.status == "converted" {
        return Err(CoreError::validation_coded(
            "cannot_convert",
            "already converted",
        ));
    }
    let free_text_count = quote.items.iter().filter(|i| i.product_id.is_none()).count();
    if free_text_count > 0 {
        return Err(CoreError::validation_coded(
            "cannot_convert",
            format!(
                "cannot convert: {free_text_count} item(s) have no product_id. All items must reference a product to create an order."
            ),
        ));
    }

    let order_items: Vec<OrderItemInput> = quote
        .items
        .iter()
        .map(|i| OrderItemInput {
            product_id: i.product_id.unwrap(),
            quantity: Some(i.quantity),
            unit_price_tax_included: Some(i.unit_price_tax_included),
            tax_rate_bps: i.tax_rate_bps,
            from_quote: true,
        })
        .collect();

    let order = create_order_in_tx(
        &tx,
        CreateOrderInput {
            category: None,
            expected_payment_method: None,
            order_no: quote.quote_no.clone(),
            customer_id: quote.customer_id,
            ordered_at: quote.issued_at.clone(),
            channel: "quote".to_string(),
            subtotal_tax_included: quote.subtotal_tax_included,
            tax_amount: quote.tax_amount,
            withholding_tax: None,
            payment_status: None,
            delivery_status: None,
            refund_status: None,
            items: Some(order_items),
            invoice: None,
        },
        actor,
    )?;

    tx.execute(
        "UPDATE quotes SET status = 'converted', converted_order_id = ?1 WHERE id = ?2",
        params![order.id, quote_id],
    )?;
    let updated_quote = get_quote(&tx, quote_id)?
        .ok_or_else(|| CoreError::Internal(format!("quote not found: {quote_id}")))?;
    let audit_after = serde_json::json!({ "order_id": order.id });
    write_audit::<(), _>(
        &tx,
        actor,
        "convert",
        ENTITY_TYPE,
        Some(quote_id.to_string()),
        None,
        Some(&audit_after),
    )?;
    tx.commit()?;

    Ok(ConvertQuoteResult {
        order_id: order.id,
        quote: updated_quote,
        order,
    })
}

struct NormalizedQuoteItem {
    product_id: Option<i64>,
    description: Option<String>,
    quantity: i64,
    unit_price_tax_included: i64,
    tax_rate_bps: Option<i64>,
}

fn checked_subtotal(items: &[NormalizedQuoteItem]) -> CoreResult<i64> {
    items.iter().try_fold(0_i64, |total, item| {
        super::apportionment::yen_total(i128::from(total)
            + i128::from(item.quantity) * i128::from(item.unit_price_tax_included))
    })
}

fn normalize_items(conn: &Connection, items: Vec<QuoteItemInput>) -> CoreResult<Vec<NormalizedQuoteItem>> {
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let (unit_price_tax_included, tax_rate_bps) = super::products::item_values(
            conn, it.product_id, it.unit_price_tax_included, it.tax_rate_bps)?;
        out.push(NormalizedQuoteItem {
            product_id: it.product_id,
            description: nullable_text(it.description.as_deref()),
            quantity: require_positive_int(it.quantity.unwrap_or(1), "quantity")?,
            unit_price_tax_included,
            tax_rate_bps,
        });
    }
    Ok(out)
}

fn insert_items(conn: &Connection, quote_id: i64, items: &[NormalizedQuoteItem]) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "INSERT INTO quote_items (quote_id, product_id, description, quantity, unit_price_tax_included, tax_rate_bps)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for it in items {
        stmt.execute(params![
            quote_id,
            it.product_id,
            it.description,
            it.quantity,
            it.unit_price_tax_included,
            it.tax_rate_bps
        ])?;
    }
    Ok(())
}

struct RawQuoteRow {
    id: i64,
    quote_no: String,
    customer_id: Option<i64>,
    issued_at: String,
    valid_until: Option<String>,
    status: String,
    subtotal_tax_included: i64,
    tax_amount: Option<i64>,
    note: Option<String>,
    converted_order_id: Option<i64>,
    created_at: String,
}

fn extract_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawQuoteRow> {
    Ok(RawQuoteRow {
        id: row.get(0)?,
        quote_no: row.get(1)?,
        customer_id: row.get(2)?,
        issued_at: row.get(3)?,
        valid_until: row.get(4)?,
        status: row.get(5)?,
        subtotal_tax_included: row.get(6)?,
        tax_amount: row.get(7)?,
        note: row.get(8)?,
        converted_order_id: row.get(9)?,
        created_at: row.get(10)?,
    })
}

fn hydrate(conn: &Connection, raw: RawQuoteRow) -> CoreResult<Quote> {
    let mut stmt = conn.prepare(
        "SELECT id, quote_id, product_id, description, quantity, unit_price_tax_included, tax_rate_bps
         FROM quote_items WHERE quote_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([raw.id], |row| {
        let qty: i64 = row.get(4)?;
        let price: i64 = row.get(5)?;
        Ok(QuoteItem {
            id: row.get(0)?,
            quote_id: row.get(1)?,
            product_id: row.get(2)?,
            description: row.get(3)?,
            quantity: qty,
            unit_price_tax_included: price,
            tax_rate_bps: row.get(6)?,
            subtotal_tax_included: qty * price,
        })
    })?;
    let mut items = Vec::new();
    for r in rows {
        items.push(r?);
    }
    Ok(Quote {
        id: raw.id,
        quote_no: raw.quote_no,
        customer_id: raw.customer_id,
        issued_at: raw.issued_at,
        valid_until: raw.valid_until,
        status: raw.status,
        subtotal_tax_included: raw.subtotal_tax_included,
        tax_amount: raw.tax_amount,
        note: raw.note,
        converted_order_id: raw.converted_order_id,
        created_at: raw.created_at,
        items,
    })
}
