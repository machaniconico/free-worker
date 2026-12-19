use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::receivables;
use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::apportionment::backup_deleted_row;
use crate::services::expenses::{
    create_expense_in_tx, delete_expense_in_tx, CreateExpenseInput, ExpenseTaxPatch,
};
use crate::util::dates::{validate_exact_iso_date, year_month};
use crate::util::validate::{
    nullable_text, require_non_negative_int, require_positive_int, require_text,
};

const PAYMENT_ENTITY: &str = "payment_record";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentRecord {
    pub id: i64,
    pub order_id: i64,
    pub paid_on: String,
    pub amount: i64,
    pub method: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub fee_amount: i64,
    pub withholding_applied: i64,
    pub fee_expense_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordPaymentInput {
    pub order_id: i64,
    pub paid_on: String,
    pub amount: i64,
    pub method: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordPaymentWithFeesInput {
    #[serde(flatten)]
    pub payment: RecordPaymentInput,
    #[serde(default)]
    pub fee_amount: i64,
    #[serde(default)]
    pub withholding_applied: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentSummary {
    pub order_id: i64,
    pub order_total: i64,
    pub paid_total: i64,
    pub settled_total: i64,
    pub fee_total: i64,
    pub withholding_total: i64,
    pub unpaid_amount: i64,
    pub overpaid_amount: i64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaymentOrderRow {
    id: i64,
    subtotal_tax_included: i64,
    payment_status: String,
    refund_status: String,
}

pub fn record_payment(
    conn: &mut Connection,
    input: RecordPaymentInput,
    actor: &str,
) -> CoreResult<PaymentRecord> {
    record_payment_with_fees(
        conn,
        RecordPaymentWithFeesInput {
            payment: input,
            fee_amount: 0,
            withholding_applied: 0,
        },
        actor,
    )
}

pub fn record_payment_with_fees(
    conn: &mut Connection,
    request: RecordPaymentWithFeesInput,
    actor: &str,
) -> CoreResult<PaymentRecord> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = record_payment_with_fees_in_tx(&tx, request, actor)?;
    tx.commit()?;
    Ok(created)
}

pub(crate) fn record_payment_with_fees_in_tx(
    tx: &Connection,
    request: RecordPaymentWithFeesInput,
    actor: &str,
) -> CoreResult<PaymentRecord> {
    let input = request.payment;
    let fee = require_non_negative_int(request.fee_amount, "feeAmount")?;
    let withholding = require_non_negative_int(request.withholding_applied, "withholdingApplied")?;
    let order_id = require_positive_int(input.order_id, "orderId")?;
    let paid_on = require_text(Some(&input.paid_on), "paidOn")?;
    let paid_day = validate_exact_iso_date(&paid_on).map_err(|_| {
        CoreError::validation_coded("invalid_paid_on", format!("invalid paidOn date: {paid_on}"))
    })?;
    let amount = require_positive_int(input.amount, "amount")?;
    let method = nullable_text(input.method.as_deref());
    let note = nullable_text(input.note.as_deref());

    super::period_guard::dates(tx, actor, PAYMENT_ENTITY, None, &[&paid_on])?;
    let order = get_payment_order(tx, order_id)?
        .ok_or_else(|| CoreError::not_found(format!("order not found: {order_id}")))?;
    if order.payment_status == "cancelled" {
        return Err(CoreError::conflict(
            "terminal_order",
            format!("cannot record payment for cancelled order: {}", order.id),
        ));
    }
    if order.refund_status == "refunded" {
        return Err(CoreError::conflict(
            "terminal_order",
            format!("cannot record payment for refunded order: {}", order.id),
        ));
    }

    let at_payment = receivables::for_order(tx, order_id, paid_day)?
        .ok_or_else(|| CoreError::not_found("order"))?;
    if at_payment.payment_status == "cancelled" || at_payment.refund_status == "refunded" {
        return Err(CoreError::conflict(
            "terminal_order",
            "入金日に取消・返金済みです",
        ));
    }
    receivables::baseline(tx, &receivables::current(tx, order_id)?, actor)?;
    let fee_expense_id = if fee > 0 {
        Some(
            create_expense_in_tx(
                tx,
                CreateExpenseInput {
                    spent_at: year_month(&paid_on)?,
                    vendor: None,
                    category: "支払手数料".into(),
                    amount_tax_included: fee,
                    tax_amount: None,
                    payment_method: method.clone(),
                    purpose: Some(format!("入金手数料（注文 {order_id}）")),
                    attachment_id: None,
                },
                ExpenseTaxPatch {
                    business_use_ratio_bps: Some(10_000),
                    ..ExpenseTaxPatch::default()
                },
                actor,
            )?
            .id,
        )
    } else {
        None
    };
    tx.execute(
        "INSERT INTO payment_records
           (order_id, paid_on, amount, method, note, fee_amount, withholding_applied, fee_expense_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![order_id, paid_on, amount, method, note, fee, withholding, fee_expense_id],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_payment(tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("payment not found: {id}")))?;
    refresh_order_payment_status(tx, &order, actor)?;
    write_audit::<(), _>(
        tx,
        actor,
        "create",
        PAYMENT_ENTITY,
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    Ok(created)
}

pub fn list_payments_by_order(conn: &Connection, order_id: i64) -> CoreResult<Vec<PaymentRecord>> {
    let order_id = require_positive_int(order_id, "orderId")?;
    if get_payment_order(conn, order_id)?.is_none() {
        return Err(CoreError::not_found(format!("order not found: {order_id}")));
    }
    let mut stmt = conn.prepare(
        "SELECT id, order_id, paid_on, amount, method, note, created_at,
                fee_amount, withholding_applied, fee_expense_id
         FROM payment_records WHERE order_id = ?1 ORDER BY paid_on ASC, id ASC",
    )?;
    let rows = stmt.query_map([order_id], map_payment)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn delete_payment(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let payment_id = require_positive_int(id, "id")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if super::bank_reconciliation::linked(&tx, None, Some(payment_id))? {
        return Err(CoreError::conflict("payment_reconciled", "銀行消込から取り消してください"));
    }
    let deleted = delete_payment_in_tx(&tx, payment_id, actor)?;
    tx.commit()?;
    Ok(deleted)
}

pub(crate) fn delete_payment_in_tx(tx: &Connection, payment_id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_payment(tx, payment_id)? else {
        return Ok(false);
    };
    super::period_guard::dates(tx, actor, PAYMENT_ENTITY, Some(payment_id), &[&before.paid_on])?;
    let order = get_payment_order(tx, before.order_id)?
        .ok_or_else(|| CoreError::not_found(format!("order not found: {}", before.order_id)))?;
    // A payout can refund the same sale. Its caller validates the complete
    // history and restores display flags after removing both sides.
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM platform_payout_lines l
        JOIN platform_payout_batches b ON b.id=l.batch_id
        JOIN reconciliations r ON r.payout_batch_id=b.id
        WHERE l.payment_id=?1 AND b.status='confirmed' AND r.status='voided')",
        [payment_id], |r|r.get::<_,bool>(0))? {
        delete_payment_row(tx, &before, actor)?;
        return Ok(true);
    }
    receivables::baseline(tx, &receivables::current(tx, before.order_id)?, actor)?;
    delete_payment_row(tx, &before, actor)?;
    receivables::validate_history(tx, before.order_id)?;
    refresh_order_payment_status(tx, &order, actor)?;
    Ok(true)
}

pub(crate) fn delete_order_payments_in_tx(
    conn: &Connection,
    order_id: i64,
    actor: &str,
) -> CoreResult<()> {
    for payment in list_payments_by_order(conn, order_id)? {
        delete_payment_row(conn, &payment, actor)?;
    }
    Ok(())
}

fn delete_payment_row(conn: &Connection, before: &PaymentRecord, actor: &str) -> CoreResult<()> {
    backup_deleted_row(conn, actor, PAYMENT_ENTITY, before.id, before)?;
    write_audit::<_, ()>(
        conn,
        actor,
        "delete",
        PAYMENT_ENTITY,
        Some(before.id.to_string()),
        Some(before),
        None,
    )?;
    conn.execute("DELETE FROM payment_records WHERE id = ?1", [before.id])?;
    if let Some(expense_id) = before.fee_expense_id {
        if !delete_expense_in_tx(conn, expense_id, actor)? {
            return Err(CoreError::Internal(
                "linked payment fee expense was not found".into(),
            ));
        }
    }
    Ok(())
}

pub fn payment_summary_for_order(conn: &Connection, order_id: i64) -> CoreResult<PaymentSummary> {
    payment_summary_at(conn, order_id, receivables::resolve_as_of(None)?)
}
pub fn payment_summary_at(
    conn: &Connection,
    order_id: i64,
    day: chrono::NaiveDate,
) -> CoreResult<PaymentSummary> {
    let r = receivables::for_order(conn, require_positive_int(order_id, "orderId")?, day)?
        .ok_or_else(|| CoreError::not_found(format!("order not found: {order_id}")))?;
    Ok(PaymentSummary {
        order_id,
        order_total: r.subtotal_tax_included,
        paid_total: r.cash,
        settled_total: r.settled_amount,
        fee_total: r.fees,
        withholding_total: r.withholding,
        unpaid_amount: r.outstanding_amount,
        overpaid_amount: r.overpaid_amount,
        warnings: r.warnings,
    })
}

fn refresh_order_payment_status(
    conn: &Connection,
    order: &PaymentOrderRow,
    actor: &str,
) -> CoreResult<()> {
    if order.payment_status == "cancelled" || order.refund_status == "refunded" {
        return Ok(());
    }
    let r = receivables::current(conn, order.id)?;
    if r.manual || !r.included {
        return Ok(());
    }
    if r.payment_status == "paid" && r.claim_reduction > 0 {
        receivables::baseline(conn, &r, actor)?;
    }
    let next_status = if r.outstanding_amount == 0 {
        "paid"
    } else if order.payment_status == "paid" {
        "pending"
    } else {
        order.payment_status.as_str()
    };
    if next_status == order.payment_status {
        return Ok(());
    }
    conn.execute(
        "UPDATE orders SET payment_status = ?1 WHERE id = ?2",
        params![next_status, order.id],
    )?;
    let mut after = order.clone();
    after.payment_status = next_status.to_owned();
    write_audit(
        conn,
        actor,
        "update",
        "order",
        Some(order.id.to_string()),
        Some(order),
        Some(&after),
    )
}

fn get_payment_order(conn: &Connection, order_id: i64) -> CoreResult<Option<PaymentOrderRow>> {
    conn.query_row(
        "SELECT id, subtotal_tax_included, payment_status, refund_status FROM orders WHERE id = ?1",
        [order_id],
        |r| {
            Ok(PaymentOrderRow {
                id: r.get(0)?,
                subtotal_tax_included: r.get(1)?,
                payment_status: r.get(2)?,
                refund_status: r.get(3)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn get_payment(conn: &Connection, id: i64) -> CoreResult<Option<PaymentRecord>> {
    conn.query_row(
        "SELECT id, order_id, paid_on, amount, method, note, created_at,
                fee_amount, withholding_applied, fee_expense_id
         FROM payment_records WHERE id = ?1",
        [id],
        map_payment,
    )
    .optional()
    .map_err(Into::into)
}

fn map_payment(row: &rusqlite::Row<'_>) -> rusqlite::Result<PaymentRecord> {
    Ok(PaymentRecord {
        id: row.get(0)?,
        order_id: row.get(1)?,
        paid_on: row.get(2)?,
        amount: row.get(3)?,
        method: row.get(4)?,
        note: row.get(5)?,
        created_at: row.get(6)?,
        fee_amount: row.get(7)?,
        withholding_applied: row.get(8)?,
        fee_expense_id: row.get(9)?,
    })
}
