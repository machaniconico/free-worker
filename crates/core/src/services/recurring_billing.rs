use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::sales::{create_order_in_tx, CreateOrderInput, Order, OrderItemInput};
use crate::util::dates::{add_months, parse_iso_date};
use crate::util::validate::{
    deserialize_patch, nullable_text, require_non_negative_int, require_positive_int, require_text,
};

const ENTITY_TYPE: &str = "recurring_billing";
const ALLOWED_STATUSES: &[&str] = &["active", "paused", "ended"];
const ALLOWED_PERIODS: &[&str] = &["monthly", "yearly"];
const MAX_CATCHUP_PER_BILLING: usize = 36;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecurringBilling {
    pub id: i64,
    pub customer_id: Option<i64>,
    pub product_id: i64,
    pub plan_name: String,
    pub amount_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub billing_period: String,
    pub start_date: String,
    pub next_billing_date: String,
    pub status: String,
    pub last_generated_order_id: Option<i64>,
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRecurringBillingInput {
    pub customer_id: Option<i64>,
    pub product_id: i64,
    pub plan_name: String,
    pub amount_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub billing_period: String,
    pub start_date: String,
    pub next_billing_date: Option<String>,
    pub status: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRecurringBillingInput {
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub customer_id: Option<Option<i64>>,
    pub product_id: Option<i64>,
    pub plan_name: Option<String>,
    pub amount_tax_included: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_amount: Option<Option<i64>>,
    pub billing_period: Option<String>,
    pub start_date: Option<String>,
    pub next_billing_date: Option<String>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedBillingOrder {
    pub billing_id: i64,
    pub order: Order,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BillingGenerationError {
    pub billing_id: i64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateDueBillingsResult {
    pub as_of: String,
    pub generated: Vec<GeneratedBillingOrder>,
    pub errors: Vec<BillingGenerationError>,
}

pub fn get_recurring_billing(conn: &Connection, id: i64) -> CoreResult<Option<RecurringBilling>> {
    conn.query_row(
        "SELECT id, customer_id, product_id, plan_name, amount_tax_included, tax_amount,
                billing_period, start_date, next_billing_date, status, last_generated_order_id, note, created_at
         FROM recurring_billings WHERE id = ?1",
        [id],
        map_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn list_recurring_billings(conn: &Connection) -> CoreResult<Vec<RecurringBilling>> {
    let mut stmt = conn.prepare(
        "SELECT id, customer_id, product_id, plan_name, amount_tax_included, tax_amount,
                billing_period, start_date, next_billing_date, status, last_generated_order_id, note, created_at
         FROM recurring_billings ORDER BY next_billing_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], map_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn create_recurring_billing(
    conn: &mut Connection,
    input: CreateRecurringBillingInput,
    actor: &str,
) -> CoreResult<RecurringBilling> {
    let product_id = require_positive_int(input.product_id, "productId")?;
    let plan_name = require_text(Some(&input.plan_name), "planName")?;
    let amount = require_non_negative_int(input.amount_tax_included, "amountTaxIncluded")?;
    let period = require_period(&input.billing_period, "billingPeriod")?;
    let start_date = require_iso_date(&input.start_date, "startDate")?;
    let next_billing_date = match nullable_text(input.next_billing_date.as_deref()) {
        Some(v) => require_iso_date(&v, "nextBillingDate")?,
        None => start_date.clone(),
    };
    let tax_amount = match input.tax_amount {
        Some(v) => Some(require_non_negative_int(v, "taxAmount")?),
        None => None,
    };
    let status = match nullable_text(input.status.as_deref()) {
        Some(v) => require_status(&v)?,
        None => "active".to_string(),
    };
    let note = nullable_text(input.note.as_deref());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO recurring_billings
          (customer_id, product_id, plan_name, amount_tax_included, tax_amount, billing_period,
           start_date, next_billing_date, status, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            input.customer_id,
            product_id,
            plan_name,
            amount,
            tax_amount,
            period,
            start_date,
            next_billing_date,
            status,
            note
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_recurring_billing(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("recurring billing not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        ENTITY_TYPE,
        Some(id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_recurring_billing(
    conn: &mut Connection,
    id: i64,
    input: UpdateRecurringBillingInput,
    actor: &str,
) -> CoreResult<RecurringBilling> {
    let before = get_recurring_billing(conn, id)?
        .ok_or_else(|| CoreError::not_found(format!("recurring billing not found: {id}")))?;
    let customer_id = match input.customer_id {
        Some(v) => v,
        None => before.customer_id,
    };
    let product_id = match input.product_id {
        Some(v) => require_positive_int(v, "productId")?,
        None => before.product_id,
    };
    let plan_name = match input.plan_name {
        Some(v) => require_text(Some(&v), "planName")?,
        None => before.plan_name.clone(),
    };
    let amount = match input.amount_tax_included {
        Some(v) => require_non_negative_int(v, "amountTaxIncluded")?,
        None => before.amount_tax_included,
    };
    let tax_amount = match input.tax_amount {
        Some(Some(v)) => Some(require_non_negative_int(v, "taxAmount")?),
        Some(None) => None,
        None => before.tax_amount,
    };
    let period = match input.billing_period {
        Some(v) => require_period(&v, "billingPeriod")?,
        None => before.billing_period.clone(),
    };
    let start_date = match input.start_date {
        Some(v) => require_iso_date(&v, "startDate")?,
        None => before.start_date.clone(),
    };
    let next_billing_date = match input.next_billing_date {
        Some(v) => require_iso_date(&v, "nextBillingDate")?,
        None => before.next_billing_date.clone(),
    };
    let status = match input.status {
        Some(v) => require_status(&v)?,
        None => before.status.clone(),
    };
    let note = match input.note {
        Some(v) => nullable_text(v.as_deref()),
        None => before.note.clone(),
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE recurring_billings SET
           customer_id = ?1, product_id = ?2, plan_name = ?3, amount_tax_included = ?4,
           tax_amount = ?5, billing_period = ?6, start_date = ?7, next_billing_date = ?8,
           status = ?9, note = ?10
         WHERE id = ?11",
        params![
            customer_id,
            product_id,
            plan_name,
            amount,
            tax_amount,
            period,
            start_date,
            next_billing_date,
            status,
            note,
            id
        ],
    )?;
    let after = get_recurring_billing(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("recurring billing not found: {id}")))?;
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

pub fn update_recurring_billing_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<RecurringBilling> {
    let valid = require_status(status)?;
    update_recurring_billing(
        conn,
        id,
        UpdateRecurringBillingInput {
            status: Some(valid),
            ..Default::default()
        },
        actor,
    )
}

pub fn delete_recurring_billing(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<()> {
    let before = get_recurring_billing(conn, id)?
        .ok_or_else(|| CoreError::not_found(format!("recurring billing not found: {id}")))?;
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
    tx.execute("DELETE FROM recurring_billings WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

pub fn generate_due_billings(
    conn: &mut Connection,
    as_of: &str,
    actor: &str,
) -> CoreResult<GenerateDueBillingsResult> {
    let as_of_date = require_iso_date(as_of, "asOf")?;
    let due_rows: Vec<RecurringBilling> = {
        let mut stmt = conn.prepare(
            "SELECT id, customer_id, product_id, plan_name, amount_tax_included, tax_amount,
                    billing_period, start_date, next_billing_date, status, last_generated_order_id, note, created_at
             FROM recurring_billings
             WHERE status = 'active' AND next_billing_date <= ?1
             ORDER BY next_billing_date ASC, id ASC",
        )?;
        let rows = stmt.query_map([&as_of_date], map_row)?;
        let mut v = Vec::new();
        for r in rows {
            v.push(r?);
        }
        v
    };

    let mut generated = Vec::new();
    let mut errors = Vec::new();

    for row in due_rows {
        let billing_id = row.id;
        match generate_for_billing(conn, &row, &as_of_date, actor) {
            Ok(items) => generated.extend(items),
            Err(err) => errors.push(BillingGenerationError {
                billing_id,
                message: err.to_string(),
            }),
        }
    }

    Ok(GenerateDueBillingsResult {
        as_of: as_of_date,
        generated,
        errors,
    })
}

fn generate_for_billing(
    conn: &mut Connection,
    row: &RecurringBilling,
    as_of_date: &str,
    actor: &str,
) -> CoreResult<Vec<GeneratedBillingOrder>> {
    let tx = conn.transaction()?;
    let billing_id = row.id;
    let mut generated = Vec::new();
    let mut billing_date = row.next_billing_date.clone();
    let mut count = 0usize;

    while billing_date.as_str() <= as_of_date && count < MAX_CATCHUP_PER_BILLING {
        let order_no = format!("RB-{billing_id}-{billing_date}");
        let existing_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM orders WHERE order_no = ?1",
                [&order_no],
                |r| r.get(0),
            )
            .optional()?;
        let months = if row.billing_period == "monthly" { 1 } else { 12 };
        let next_date = add_months(&billing_date, months)?;

        if let Some(existing_order_id) = existing_id {
            tx.execute(
                "UPDATE recurring_billings SET next_billing_date = ?1, last_generated_order_id = ?2 WHERE id = ?3",
                params![next_date, existing_order_id, billing_id],
            )?;
        } else {
            let order = create_order_in_tx(
                &tx,
                CreateOrderInput {
                    category: None,
                    expected_payment_method: None,
                    order_no,
                    customer_id: row.customer_id,
                    ordered_at: billing_date.clone(),
                    channel: "recurring".to_string(),
                    subtotal_tax_included: row.amount_tax_included,
                    tax_amount: row.tax_amount,
                    withholding_tax: None,
                    payment_status: None,
                    delivery_status: None,
                    refund_status: None,
                    items: Some(vec![OrderItemInput {
                        product_id: row.product_id,
                        quantity: Some(1),
                        unit_price_tax_included: Some(row.amount_tax_included),
                        tax_rate_bps: None,
                        from_quote: false,
                    }]),
                    invoice: None,
                },
                actor,
            )?;
            tx.execute(
                "UPDATE recurring_billings SET next_billing_date = ?1, last_generated_order_id = ?2 WHERE id = ?3",
                params![next_date, order.id, billing_id],
            )?;
            let audit_after = serde_json::json!({
                "order_id": order.id,
                "ordered_at": billing_date,
                "next_billing_date": next_date,
            });
            write_audit::<(), _>(
                &tx,
                actor,
                "generate",
                ENTITY_TYPE,
                Some(billing_id.to_string()),
                None,
                Some(&audit_after),
            )?;
            generated.push(GeneratedBillingOrder { billing_id, order });
        }

        billing_date = next_date;
        count += 1;
    }

    tx.commit()?;
    Ok(generated)
}

fn require_iso_date(value: &str, field: &str) -> CoreResult<String> {
    let text = require_text(Some(value), field)?;
    parse_iso_date(&text)?;
    Ok(text)
}

fn require_period(value: &str, field: &str) -> CoreResult<String> {
    let text = require_text(Some(value), field)?;
    if !ALLOWED_PERIODS.contains(&text.as_str()) {
        return Err(CoreError::validation(format!(
            "invalid {field}: {text}. Must be one of: {}",
            ALLOWED_PERIODS.join(", ")
        )));
    }
    Ok(text)
}

fn require_status(value: &str) -> CoreResult<String> {
    let trimmed = value.trim();
    if !ALLOWED_STATUSES.contains(&trimmed) {
        return Err(CoreError::validation(format!(
            "invalid status: {trimmed}. Must be one of: {}",
            ALLOWED_STATUSES.join(", ")
        )));
    }
    Ok(trimmed.to_string())
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RecurringBilling> {
    Ok(RecurringBilling {
        id: row.get(0)?,
        customer_id: row.get(1)?,
        product_id: row.get(2)?,
        plan_name: row.get(3)?,
        amount_tax_included: row.get(4)?,
        tax_amount: row.get(5)?,
        billing_period: row.get(6)?,
        start_date: row.get(7)?,
        next_billing_date: row.get(8)?,
        status: row.get(9)?,
        last_generated_order_id: row.get(10)?,
        note: row.get(11)?,
        created_at: row.get(12)?,
    })
}
