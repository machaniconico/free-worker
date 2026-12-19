//! Current ledger, evaluated at the end of a local calendar day.
use super::apportionment::{backup_deleted_row, yen_total};
use crate::{
    audit::write_audit,
    error::{CoreError, CoreResult},
    util::dates::{validate_exact_iso_date, validate_year_month},
};
use chrono::{Local, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::BTreeMap;

pub type YearMonth = String;
pub enum ReceivableScope {
    All,
    OrderMonth(YearMonth),
}

pub fn resolve_as_of(input: Option<&str>) -> CoreResult<NaiveDate> {
    match input {
        None => Ok(Local::now().date_naive()),
        Some(s) => validate_exact_iso_date(s)
            .map_err(|_| CoreError::validation_coded("invalid_asof", "基準日が不正です")),
    }
}
pub(crate) fn legacy_ledger_day(input: &str) -> Option<String> {
    let head = input.get(..10)?;
    validate_exact_iso_date(head).ok().map(|_| head.to_owned())
}

#[derive(Debug, Default)]
pub struct Receivable {
    pub id: i64,
    pub order_no: String,
    pub ordered_on: String,
    pub customer_id: Option<i64>,
    pub customer_name: Option<String>,
    pub subtotal_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub cash: i64,
    pub fees: i64,
    pub withholding: i64,
    pub claim_reduction: i64,
    pub cash_refund: i64,
    pub settled_amount: i64,
    pub outstanding_amount: i64,
    pub overpaid_amount: i64,
    pub payment_status: String,
    pub refund_status: String,
    pub manual: bool,
    pub included: bool,
    pub warnings: Vec<String>,
}
#[derive(Default)]
struct Ledger {
    order: Receivable,
    cash: i128,
    fees: i128,
    tax: i128,
    all_settled: i128,
    payment: Option<Event>,
    refund: Option<Event>,
}
#[derive(Serialize, PartialEq)]
struct Event {
    status: String,
    reduction: Option<i64>,
    refund: Option<i64>,
    legacy: bool,
}
impl Event {
    fn cash(&self) -> i64 {
        self.refund.unwrap_or_default()
    }
    fn state(status: &str) -> Self {
        Self {
            status: status.into(),
            reduction: None,
            refund: None,
            legacy: false,
        }
    }
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            status: row.get("status")?,
            reduction: row.get("claim_reduction")?,
            refund: row.get("cash_refund")?,
            legacy: row.get("legacy")?,
        })
    }
}
impl Ledger {
    fn finish(self) -> CoreResult<Receivable> {
        let mut r = self.order;
        if !r.included {
            return Ok(r);
        }
        let total = i128::from(r.subtotal_tax_included);
        if let Some(e) = self.payment {
            r.payment_status = e.status;
            if e.legacy && r.payment_status != "pending" {
                r.warnings.push("unknown_payment_date".into())
            }
        } else if r.payment_status == "paid" && self.all_settled >= total {
            r.payment_status = "pending".into();
        } else if matches!(r.payment_status.as_str(), "paid" | "cancelled") {
            r.warnings.push("unknown_payment_date".into())
        }
        r.manual = r.payment_status == "paid";
        let mut unknown = true;
        if let Some(e) = self.refund {
            r.cash_refund = e.cash();
            r.refund_status = e.status;
            r.claim_reduction = e.reduction.unwrap_or_default();
            unknown = e.refund.is_none();
            if e.legacy && r.refund_status == "refunded" {
                r.warnings.push("unknown_refund_date".into())
            }
        } else if r.refund_status == "refunded" {
            r.warnings.push("unknown_refund_date".into())
        }
        if unknown && matches!(r.refund_status.as_str(), "partial" | "refunded") {
            r.warnings.push("unknown_refund_amount".into())
        }
        r.cash = yen_total(self.cash)?;
        r.fees = yen_total(self.fees)?;
        r.withholding = yen_total(self.tax)?;
        let settled = self.cash + self.fees + self.tax - i128::from(r.cash_refund);
        r.settled_amount = yen_total(settled)?;
        if !r.manual && r.payment_status != "cancelled" && r.refund_status != "refunded" {
            let delta = total - i128::from(r.claim_reduction) - settled;
            r.outstanding_amount = yen_total(delta.max(0))?;
            r.overpaid_amount = yen_total((-delta).max(0))?;
            if delta <= 0 {
                r.payment_status = "paid".into()
            }
        }
        Ok(r)
    }
}

/// None means the order does not exist. An excluded order returns included=false
/// and a reason, distinct from a settled order with zero balance.
pub fn for_order(
    conn: &Connection,
    order_id: i64,
    as_of: NaiveDate,
) -> CoreResult<Option<Receivable>> {
    Ok(load(conn, as_of, ReceivableScope::All, Some(order_id), None)?.pop())
}
pub fn list(
    conn: &Connection,
    as_of: NaiveDate,
    scope: ReceivableScope,
) -> CoreResult<Vec<Receivable>> {
    load(conn, as_of, scope, None, None)
}
pub(super) fn for_ids(
    conn: &Connection,
    as_of: NaiveDate,
    ids: &[i64],
) -> CoreResult<Vec<Receivable>> {
    load(
        conn,
        as_of,
        ReceivableScope::All,
        None,
        Some(serde_json::to_string(ids)?),
    )
}

fn load(
    conn: &Connection,
    as_of: NaiveDate,
    scope: ReceivableScope,
    id: Option<i64>,
    ids: Option<String>,
) -> CoreResult<Vec<Receivable>> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let cutoff = as_of.to_string();
    let (lo, hi) = match scope {
        ReceivableScope::All => (String::new(), "\u{10ffff}".to_owned()),
        ReceivableScope::OrderMonth(m) => {
            validate_year_month(&m)?;
            (m.clone(), format!("{m}~"))
        }
    };
    let mut ledgers = BTreeMap::new();
    let mut stmt = conn.prepare(
        "WITH selected AS (
             SELECT * FROM orders WHERE ordered_at >= ?1 AND ordered_at < ?2 AND ?3 IS NULL AND ?4 IS NULL
             UNION ALL SELECT * FROM orders WHERE id = ?3
             UNION ALL SELECT * FROM orders WHERE id IN (SELECT value FROM json_each(?4))
         )
         SELECT o.id, o.order_no, o.ordered_at, o.customer_id, c.display_name,
                o.subtotal_tax_included, o.tax_amount, o.payment_status, o.refund_status
         FROM selected o LEFT JOIN customers c ON c.id = o.customer_id",
    )?;
    let mut rows = stmt.query(params![lo, hi, id, ids])?;
    while let Some(row) = rows.next()? {
        let day = legacy_ledger_day(&row.get::<_, String>(2)?);
        let included = day.as_ref().is_some_and(|d| d <= &cutoff);
        if ids.is_none() && id.is_none() && !included && day.is_some() {
            continue;
        }
        let mut order = Receivable {
            id: row.get(0)?,
            order_no: row.get(1)?,
            ordered_on: day.unwrap_or_default(),
            included,
            customer_id: row.get(3)?,
            customer_name: row.get(4)?,
            subtotal_tax_included: row.get(5)?,
            tax_amount: row.get(6)?,
            payment_status: row.get(7)?,
            refund_status: row.get(8)?,
            ..Default::default()
        };
        if !included {
            order.warnings.push(
                if order.ordered_on.is_empty() {
                    "invalid_order_date"
                } else {
                    "future_order"
                }
                .into(),
            )
        }
        ledgers.insert(
            order.id,
            Ledger {
                order,
                ..Default::default()
            },
        );
    }
    // Bind the selected keys once per query. Separate scans avoid payment × event fanout.
    let keys = serde_json::to_string(&ledgers.keys().collect::<Vec<_>>())?;
    let mut stmt = conn.prepare(
        "SELECT order_id, paid_on, amount, fee_amount, withholding_applied
         FROM payment_records WHERE order_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([&keys])?;
    while let Some(row) = rows.next()? {
        let l = ledgers.get_mut(&row.get::<_, i64>(0)?).unwrap();
        let Some(day) = legacy_ledger_day(&row.get::<_, String>(1)?) else {
            l.order.warnings.push("invalid_payment_date".into());
            continue;
        };
        let amount = |i: usize| row.get::<_, i64>(i).map(i128::from);
        let (cash, fee, tax) = (amount(2)?, amount(3)?, amount(4)?);
        l.all_settled += cash + fee + tax;
        if day <= cutoff {
            l.cash += cash;
            l.fees += fee;
            l.tax += tax
        }
    }
    // Even future events distinguish dated state from legacy undated order flags.
    let mut stmt = conn.prepare(
        "SELECT *, effective_on < ?2 AS active FROM order_receivable_events
         WHERE order_id IN (SELECT value FROM json_each(?1))
         ORDER BY order_id, kind, effective_on, id",
    )?;
    let mut rows = stmt.query(params![keys, format!("{cutoff}~")])?;
    while let Some(row) = rows.next()? {
        let l = ledgers.get_mut(&row.get::<_, i64>("order_id")?).unwrap();
        let slot = if row.get::<_, String>("kind")? == "payment" {
            l.payment.get_or_insert_with(|| Event::state("pending"))
        } else {
            l.refund.get_or_insert_with(|| Event::state("none"))
        };
        if row.get("active")? {
            *slot = Event::read(row)?;
        }
    }
    ledgers.into_values().map(Ledger::finish).collect()
}

pub(super) fn current(conn: &Connection, id: i64) -> CoreResult<Receivable> {
    for_order(conn, id, NaiveDate::from_ymd_opt(9999, 12, 31).unwrap())?
        .ok_or_else(|| CoreError::not_found(format!("order not found: {id}")))
}

pub(super) fn payout_refund(
    c: &Connection,
    id: i64,
    day: &str,
    amount: i64,
    actor: &str,
) -> CoreResult<i64> {
    let r = current(c, id)?;
    // Refund events replace both balances. The payout check rejects backdated inserts.
    let invalid = || super::records::conflict("payout_line_refund_invalid");
    let reduction = r.claim_reduction.checked_add(amount).ok_or_else(invalid)?;
    let cash = r.cash_refund.checked_add(amount).ok_or_else(invalid)?;
    let mut event = Event::state(if r.subtotal_tax_included == reduction {
        "refunded"
    } else {
        "partial"
    });
    event.reduction = Some(reduction);
    event.refund = Some(cash);
    let event_id = append(c, id, "refund", day, event, actor)?
        .ok_or_else(|| super::records::conflict("payout_state_diverged"))?;
    validate_history(c, id)?;
    let flags = "SELECT id,payment_status,refund_status FROM orders WHERE id=?1";
    let before = super::records::one(c, flags, id)?;
    sync_status(c, id, actor)?;
    let after = super::records::one(c, flags, id)?;
    super::records::audit(c, actor, "order", "update", id, Some(&before), Some(&after))?;
    Ok(event_id)
}

pub(super) fn restore_payout_order(
    c: &Connection,
    before: &serde_json::Value,
    actor: &str,
) -> CoreResult<()> {
    let id = before["id"]
        .as_i64()
        .ok_or_else(|| super::records::conflict("payout_state_diverged"))?;
    validate_history(c, id).map_err(|_| super::records::conflict("payout_state_diverged"))?;
    let old = super::records::one(
        c,
        "SELECT id,payment_status,refund_status FROM orders WHERE id=?1",
        id,
    )?;
    c.execute(
        "UPDATE orders SET payment_status=?2,refund_status=?3 WHERE id=?1",
        params![
            id,
            before["paymentStatus"].as_str(),
            before["refundStatus"].as_str()
        ],
    )?;
    sync_status(c, id, actor)?;
    let after = super::records::one(
        c,
        "SELECT id,payment_status,refund_status FROM orders WHERE id=?1",
        id,
    )?;
    super::records::audit(c, actor, "order", "update", id, Some(&old), Some(&after))
}

fn append(
    conn: &Connection,
    id: i64,
    kind: &str,
    date: &str,
    e: Event,
    actor: &str,
) -> CoreResult<Option<i64>> {
    let previous = conn
        .query_row(
            "SELECT * FROM order_receivable_events
         WHERE order_id = ?1 AND kind = ?2 AND effective_on < ?3
         ORDER BY effective_on DESC, id DESC LIMIT 1",
            params![id, kind, format!("{date}~")],
            Event::read,
        )
        .optional()?;
    if previous.as_ref() == Some(&e) {
        return Ok(None);
    }
    conn.execute(
        "INSERT INTO order_receivable_events
         (order_id, kind, effective_on, status, claim_reduction, cash_refund, legacy)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, kind, date, e.status, e.reduction, e.refund, e.legacy],
    )?;
    let event_id = conn.last_insert_rowid();
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        "order_receivable_event",
        Some(event_id.to_string()),
        None,
        Some(&(id, kind, date, e)),
    )?;
    Ok(Some(event_id))
}

// baseline と sync_status は内部正規化のためガード対象外。period_guard::assert_writable の判定は呼出元で行う。
// Preserve undated state before an edit can change the legacy paid inference.
pub(super) fn baseline(conn: &Connection, r: &Receivable, actor: &str) -> CoreResult<()> {
    let id = r.id;
    if !r.included {
        return Ok(());
    }
    for (kind, needed, status) in [
        (
            "payment",
            matches!(r.payment_status.as_str(), "paid" | "cancelled"),
            r.payment_status.as_str(),
        ),
        (
            "refund",
            r.refund_status != "none",
            r.refund_status.as_str(),
        ),
    ] {
        if !needed {
            continue;
        }
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM order_receivable_events WHERE order_id=?1 AND kind=?2)",
            params![id, kind],
            |row| row.get(0),
        )?;
        if !exists {
            let state = if kind == "payment" && status == "paid" && !r.manual {
                "pending"
            } else {
                status
            };
            let event = Event {
                legacy: true,
                ..Event::state(state)
            };
            append(conn, id, kind, &r.ordered_on, event, actor)?;
        }
    }
    Ok(())
}
// Initial flags describe the sale as entered. Later changes default to the local day.
pub(super) fn initial_state(
    conn: &Connection,
    order: &super::sales::Order,
    actor: &str,
) -> CoreResult<()> {
    let Some(date) = legacy_ledger_day(&order.ordered_at) else {
        return Ok(());
    };
    if matches!(order.payment_status.as_str(), "cancelled" | "paid") {
        append(
            conn,
            order.id,
            "payment",
            &date,
            Event::state(&order.payment_status),
            actor,
        )?;
    }
    if order.refund_status != "none" {
        append(
            conn,
            order.id,
            "refund",
            &date,
            Event::state(&order.refund_status),
            actor,
        )?;
    }
    Ok(())
}

pub(super) fn change(
    conn: &Connection,
    id: i64,
    input: &super::sales::UpdateOrderInput,
    actor: &str,
) -> CoreResult<()> {
    let r = current(conn, id)?;
    baseline(conn, &r, actor)?;
    let day = resolve_as_of(input.effective_on.as_deref())?;
    let date = day.to_string();
    let amounts = input.claim_reduction.is_some() || input.cash_refund.is_some();
    if (input.payment_status.is_some() || input.refund_status.is_some() || amounts)
        && (!r.included || date < r.ordered_on)
    {
        return Err(CoreError::validation(
            "適用日は受注日以降を指定してください",
        ));
    }
    if let Some(status) = &input.payment_status {
        append(
            conn,
            id,
            "payment",
            &date,
            Event::state(status.trim()),
            actor,
        )?;
    }
    if input.refund_status.is_some() || amounts {
        let at_date = for_order(conn, id, day)?.ok_or_else(|| CoreError::not_found("order"))?;
        let status = input
            .refund_status
            .as_deref()
            .unwrap_or(&at_date.refund_status)
            .trim();
        let mut event = Event::state(status);
        if amounts {
            if input.claim_reduction.unwrap_or(0) < 0 || input.cash_refund.unwrap_or(0) < 0 {
                return Err(CoreError::validation("返金額は0以上です"));
            }
            event.reduction = Some(input.claim_reduction.unwrap_or(if status == "none" {
                0
            } else {
                at_date.claim_reduction
            }));
            event.refund = Some(input.cash_refund.unwrap_or(if status == "none" {
                0
            } else {
                at_date.cash_refund
            }));
            if !matches!(status, "partial" | "refunded" | "none")
                || (status == "none" && (event.reduction != Some(0) || event.refund != Some(0)))
            {
                return Err(CoreError::validation("返金状態が不正です"));
            }
        } else if status == at_date.refund_status {
            return Ok(());
        }
        append(conn, id, "refund", &date, event, actor)?;
    }
    Ok(())
}
// Keep the denormalized display flags in chronological order after backdated edits.
pub(super) fn sync_status(conn: &Connection, id: i64, actor: &str) -> CoreResult<()> {
    let r = current(conn, id)?;
    if !r.included {
        return Ok(());
    }
    // A discount can settle an invoice without gross receipts reaching its original total.
    // A matching cash refund cancels the reduction and needs no synthetic payment event.
    if r.payment_status == "paid" && !r.manual && r.claim_reduction > r.cash_refund {
        baseline(conn, &r, actor)?;
    }
    conn.execute(
        "UPDATE orders SET payment_status=?1,refund_status=?2 WHERE id=?3
                  AND (payment_status<>?1 OR refund_status<>?2)",
        params![r.payment_status, r.refund_status, id],
    )?;
    Ok(())
}

pub(super) fn move_initial_events(
    conn: &Connection,
    id: i64,
    before: &str,
    after: &str,
    actor: &str,
) -> CoreResult<()> {
    let (Some(old), Some(new)) = (legacy_ledger_day(before), legacy_ledger_day(after)) else {
        return Ok(());
    };
    // 前へ動かす場合も初期イベントを追随させる(据え置くと後で受注日を戻せなくなる)。
    if new == old {
        return Ok(());
    }
    // Receipts exist independently of state events, including on partially paid orders.
    let mut payments = conn.prepare("SELECT paid_on FROM payment_records WHERE order_id=?1")?;
    let mut rows = payments.query([id])?;
    while let Some(row) = rows.next()? {
        if legacy_ledger_day(&row.get::<_, String>(0)?).is_some_and(|day| day < new) {
            return Err(CoreError::validation(
                "受注日は入金日以前を指定してください",
            ));
        }
    }

    // Initial flags and explicit same-day changes share the same event format.
    // Only the first event per kind can originate from the order's creation snapshot.
    let mut stmt = conn.prepare(
        "WITH creation AS (
            SELECT after_json FROM audit_logs
            WHERE entity_type='order' AND entity_id=?1 AND action='create'
            ORDER BY id DESC LIMIT 1
        )
        SELECT * FROM order_receivable_events
        WHERE order_id=?2 AND effective_on=?3 AND claim_reduction IS NULL AND cash_refund IS NULL
          AND id IN (SELECT MIN(id) FROM order_receivable_events WHERE order_id=?2 GROUP BY kind)
          AND (legacy=1 OR EXISTS (
              SELECT 1 FROM creation WHERE json_valid(after_json) AND (
                  (kind='payment' AND status IN ('paid','cancelled')
                      AND status=json_extract(after_json,'$.paymentStatus'))
                  OR (kind='refund' AND status<>'none'
                      AND status=json_extract(after_json,'$.refundStatus'))
              )
          ))",
    )?;
    let events = stmt
        .query_map(params![id.to_string(), id, old], |row| {
            Ok((
                row.get::<_, i64>("id")?,
                row.get::<_, String>("kind")?,
                Event::read(row)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, kind, event) in events {
        write_audit(
            conn,
            actor,
            "update",
            "order_receivable_event",
            Some(key.to_string()),
            Some(&(id, &kind, &old, &event)),
            Some(&(id, &kind, &new, &event)),
        )?;
        conn.execute(
            "UPDATE order_receivable_events SET effective_on=?1 WHERE id=?2",
            params![new, key],
        )?;
    }
    Ok(())
}

pub(super) fn validate_history(conn: &Connection, id: i64) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT e.effective_on,e.claim_reduction,e.cash_refund,o.ordered_at,o.subtotal_tax_included
        FROM order_receivable_events e JOIN orders o ON o.id=e.order_id
        WHERE e.order_id=?1 ORDER BY e.effective_on",
    )?;
    let mut rows = stmt.query([id])?;
    let mut payments = conn
        .prepare("SELECT paid_on,amount FROM payment_records WHERE order_id=?1 ORDER BY paid_on")?;
    let mut receipts = payments.query([id])?;
    let mut next = receipts.next()?;
    let mut available = 0i128;
    while let Some(row) = rows.next()? {
        let d: String = row.get(0)?;
        let reduction = row.get::<_, Option<i64>>(1)?.unwrap_or_default();
        let cash = row.get::<_, Option<i64>>(2)?.unwrap_or_default();
        while let Some(p) = next {
            if let Some(day) = legacy_ledger_day(&p.get::<_, String>(0)?) {
                if day > d {
                    break;
                }
                available += i128::from(p.get::<_, i64>(1)?);
            }
            next = receipts.next()?;
        }
        if legacy_ledger_day(&row.get::<_, String>(3)?).is_none_or(|day| day > d)
            || reduction > row.get::<_, i64>(4)?
            || i128::from(cash) > available
        {
            return Err(CoreError::validation("適用日または返金額が範囲外です"));
        }
    }
    Ok(())
}
pub(super) fn backup_events(conn: &Connection, id: i64, actor: &str) -> CoreResult<()> {
    let mut stmt = conn.prepare("SELECT * FROM order_receivable_events WHERE order_id=?1")?;
    let mut rows = stmt.query([id])?;
    while let Some(row) = rows.next()? {
        let key: i64 = row.get("id")?;
        let before = (
            id,
            row.get::<_, String>("kind")?,
            row.get::<_, String>("effective_on")?,
            Event::read(row)?,
        );
        backup_deleted_row(conn, actor, "order_receivable_event", key, &before)?;
        write_audit::<_, ()>(
            conn,
            actor,
            "delete",
            "order_receivable_event",
            Some(key.to_string()),
            Some(&before),
            None,
        )?;
    }
    Ok(())
}

// Refund events replace the cumulative balance. Attribute only its change to each day.
pub(super) fn cash_refund_changes(
    c: &Connection,
    from: &str,
    to: &str,
) -> CoreResult<Vec<(String, i128)>> {
    let mut stmt = c.prepare(
        "SELECT order_id,effective_on,status,claim_reduction,cash_refund,legacy
        FROM order_receivable_events WHERE kind='refund' AND effective_on<?1
        ORDER BY order_id,effective_on,id",
    )?;
    let mut rows = stmt.query([format!("{to}~")])?;
    let mut changes = Vec::new();
    let mut previous = None;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let day: String = row.get(1)?;
        let amount = Event::read(row)?.cash();
        let old = previous
            .filter(|(order, _)| *order == id)
            .map_or(0, |(_, n)| n);
        if day.as_str() >= from && old != amount {
            changes.push((day, i128::from(amount) - i128::from(old)));
        }
        previous = Some((id, amount));
    }
    Ok(changes)
}
