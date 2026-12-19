use super::{bank_reconciliation::transaction, expenses, period_guard, records::*, subcontracts};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::hash,
};
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Line {
    kind: String,
    amount: i64,
    expense_id: Option<i64>,
    subcontract_order_id: Option<i64>,
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stage {
    bank_transaction_id: Option<i64>,
    note: Option<String>,
    lines: Vec<Line>,
}

fn withdrawal(c: &Connection, tid: i64, available: bool) -> CoreResult<Value> {
    let t = transaction(c, tid)?;
    if t["direction"] != "out" {
        return Err(invalid("not_withdrawal"));
    }
    if t["matchStatus"] == "excluded" {
        return Err(conflict("bank_transaction_excluded"));
    }
    if available && t["matchStatus"] != "unmatched" {
        return Err(conflict("bank_transaction_in_use"));
    }
    Ok(t)
}

fn target(c: &Connection, id: i64, day: &str, l: &Line) -> CoreResult<Value> {
    if l.amount < 1 {
        return Err(invalid("allocation_amount_invalid"));
    }
    check_note(l.note.as_deref())?;
    let kind = l.kind.as_str();
    if !matches!(
        kind,
        "expense" | "subcontract_payment" | "tax_remittance" | "transfer" | "owner_draw"
    ) {
        return Err(invalid("unsupported_allocation_kind"));
    }
    if (kind == "expense") != l.expense_id.is_some()
        || (kind == "subcontract_payment" && l.subcontract_order_id.is_none())
        || (l.subcontract_order_id.is_some()
            && !matches!(kind, "subcontract_payment" | "tax_remittance"))
    {
        return Err(invalid("allocation_target_invalid"));
    }
    let busy: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM withdrawal_allocations WHERE active=1 AND
            reconciliation_id<>?1 AND (expense_id=?2 OR (kind=?3 AND subcontract_order_id=?4)))",
        params![id, l.expense_id, kind, l.subcontract_order_id],
        |r| r.get(0),
    )?;
    if let Some(e) = l.expense_id {
        if busy {
            return Err(conflict("expense_already_allocated"));
        }
        let x =
            expenses::get_expense(c, e)?.ok_or_else(|| conflict("allocation_expense_not_found"))?;
        if c.query_row(
            "SELECT EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id=?1 UNION ALL
            SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=?1 AND status='confirmed'
            UNION ALL SELECT 1 FROM subcontractor_orders WHERE expense_id=?1)",
            [e],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(conflict("expense_not_allocatable"));
        }
        if x.amount_tax_included != l.amount {
            return Err(conflict("allocation_amount_mismatch"));
        }
        return Ok(json!([
            e,
            x.spent_at,
            x.amount_tax_included,
            x.payment_method
        ]));
    }
    if let Some(s) = l.subcontract_order_id {
        if busy {
            return Err(conflict("subcontract_already_allocated"));
        }
        let o = subcontracts::get_order(c, s)?
            .ok_or_else(|| conflict("allocation_subcontract_not_found"))?;
        let amount = if kind == "subcontract_payment" {
            match o.status.as_str() {
                "paid" if o.paid_on.as_deref() != Some(day) => {
                    return Err(conflict("subcontract_already_paid"))
                }
                "ordered" | "delivered" | "accepted" | "paid" => (),
                _ => return Err(conflict("subcontract_not_payable")),
            }
            if day < o.ordered_on.as_str() {
                return Err(conflict("subcontract_paid_before_ordered"));
            }
            o.net_payable
        } else {
            if o.status != "paid"
                || o.withholding_tax <= 0
                || o.withholding_remitted_on.is_some()
                || o.paid_on.as_deref().is_none_or(|d| d > day)
            {
                return Err(conflict("subcontract_withholding_not_remittable"));
            }
            o.withholding_tax
        };
        if amount != l.amount {
            return Err(conflict("allocation_amount_mismatch"));
        }
        return Ok(json!([
            s,
            o.updated_at,
            o.status,
            o.paid_on,
            o.gross_amount,
            o.withholding_tax,
            o.net_payable,
            o.payment_method,
            o.expense_id,
            o.withholding_remitted_on
        ]));
    }
    if kind == "tax_remittance" && l.note.as_deref().unwrap_or("").trim().is_empty() {
        return Err(invalid("allocation_note_required"));
    }
    Ok(Value::Null)
}

fn digest(c: &Connection, id: i64, t: &Value, lines: &[Line]) -> CoreResult<String> {
    if !(1..=100).contains(&lines.len()) {
        return Err(invalid("invalid_payload"));
    }
    let mut seen = HashSet::new();
    let mut total = 0i128;
    let mut snapshot = vec![];
    let mut entries = vec![];
    for (i, l) in lines.iter().enumerate() {
        let n = i + 1;
        snapshot
            .push(target(c, id, t["bookedOn"].as_str().unwrap(), l).map_err(|e| line_error(e, n))?);
        if let Some(key) = l.expense_id.or(l.subcontract_order_id) {
            if !seen.insert((&l.kind, key)) {
                return Err(line_error(conflict("allocation_duplicate_target"), n));
            }
        }
        total += i128::from(l.amount);
        if total > i128::from(t["amount"].as_i64().unwrap()) {
            return Err(line_error(conflict("allocation_exceeds_transaction"), n));
        }
        entries.push((
            n,
            &l.kind,
            l.amount,
            l.expense_id,
            l.subcontract_order_id,
            &l.note,
        ));
    }
    hash(&(
        "bank_withdrawal",
        1,
        id,
        &t["id"],
        &t["amount"],
        &t["bookedOn"],
        entries,
        snapshot,
    ))
}

fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    let mut out = one(
        c,
        "SELECT r.id, r.source_kind, r.bank_transaction_id, r.status, r.origin, r.note,
        r.stage_digest AS digest, r.void_reason, t.amount AS transaction_amount, t.booked_on
        FROM reconciliations r JOIN bank_transactions t ON t.id=r.bank_transaction_id WHERE
        r.id=?1",
        id,
    )?;
    if out["sourceKind"] != "bank_withdrawal" {
        return Err(conflict("reconciliation_kind_mismatch"));
    }
    let mut lines = rows(
        c,
        "SELECT line_no, kind, amount, expense_id, subcontract_order_id, note, applied FROM
        withdrawal_allocations WHERE reconciliation_id=?1 ORDER BY line_no",
        [id],
    )?;
    let mut total = 0i128;
    for l in &mut lines {
        total += i128::from(l["amount"].as_i64().unwrap());
        l["applied"] = json!(l["applied"] == 1);
    }
    let total = super::apportionment::yen_total(total)?;
    let diff = out["transactionAmount"].as_i64().unwrap() - total;
    out["allocatedAmount"] = json!(total);
    out["unallocatedAmount"] = json!(diff);
    out["balanced"] = json!(diff == 0);
    out["lines"] = json!(lines);
    out["warnings"] = json!([]);
    Ok(out)
}

fn staged(c: &Connection, id: i64) -> CoreResult<Value> {
    let r = get(c, id)?;
    if r["status"] != "staged" {
        return Err(conflict("reconciliation_not_staged"));
    }
    Ok(r)
}

fn change(
    c: &Connection,
    id: i64,
    old: Option<&Value>,
    actor: &str,
    action: &str,
) -> CoreResult<Value> {
    let out = get(c, id)?;
    audit(c, actor, "reconciliation", action, id, old, Some(&out))?;
    Ok(out)
}

fn stage(
    c: &Connection,
    key: Option<i64>,
    req: Stage,
    origin: &str,
    actor: &str,
) -> CoreResult<Value> {
    let old = key.map(|i| staged(c, i)).transpose()?;
    let tid = old
        .as_ref()
        .and_then(|r| r["bankTransactionId"].as_i64())
        .or(req.bank_transaction_id)
        .ok_or_else(|| invalid("invalid_payload"))?;
    if req.bank_transaction_id.is_some_and(|v| v != tid) {
        return Err(invalid("invalid_payload"));
    }
    check_note(req.note.as_deref())?;
    let t = withdrawal(c, tid, key.is_none())?;
    let id = if let Some(id) = key {
        id
    } else {
        c.execute(
            "INSERT INTO reconciliations(source_kind, bank_transaction_id, origin, stage_digest)
            VALUES('bank_withdrawal', ?1, ?2, ?3)",
            params![tid, origin, "0".repeat(64)],
        )?;
        c.last_insert_rowid()
    };
    let d = digest(c, id, &t, &req.lines)?;
    if key.is_some() {
        for l in rows(
            c,
            "SELECT * FROM withdrawal_allocations WHERE reconciliation_id=?1",
            [id],
        )? {
            deleting(c, actor, "withdrawal_allocation", &l)?
        }
        c.execute(
            "DELETE FROM withdrawal_allocations WHERE reconciliation_id=?1",
            [id],
        )?;
    }
    c.execute(
        "UPDATE reconciliations SET stage_digest=?2, note=?3, staged_at=CURRENT_TIMESTAMP
        WHERE id=?1",
        params![id, d, req.note],
    )?;
    for (i, l) in req.lines.iter().enumerate() {
        c.execute(
            "INSERT INTO withdrawal_allocations(reconciliation_id, line_no, kind, amount,
                expense_id, subcontract_order_id, note) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                i + 1,
                l.kind,
                l.amount,
                l.expense_id,
                l.subcontract_order_id,
                l.note
            ],
        )?;
    }
    change(
        c,
        id,
        old.as_ref(),
        actor,
        if key.is_some() { "update" } else { "stage" },
    )
}

fn confirm_item(c: &Connection, id: i64, d: &str, actor: &str) -> CoreResult<Value> {
    let old = staged(c, id)?;
    let stale = || conflict("reconciliation_stale");
    let t = withdrawal(c, old["bankTransactionId"].as_i64().unwrap(), false)?;
    let lines: Vec<Line> = input(Value::Array(rows(
        c,
        "SELECT kind, amount, expense_id, subcontract_order_id, note FROM
        withdrawal_allocations WHERE reconciliation_id=?1 ORDER BY line_no",
        [id],
    )?))?;
    if old["digest"] != d || digest(c, id, &t, &lines).map_err(|_| stale())? != d {
        return Err(stale());
    }
    if old["balanced"] != true {
        return Err(conflict("allocation_sum_mismatch"));
    }
    let day = t["bookedOn"].as_str().unwrap();
    period_guard::dates(c, actor, "withdrawal_reconciliation", Some(id), &[day])?;
    let mut applied = vec![];
    for (i, l) in lines.iter().enumerate() {
        let Some(s) = l.subcontract_order_id else {
            continue;
        };
        let o = subcontracts::get_order(c, s)?.ok_or_else(stale)?;
        let patch = if l.kind == "subcontract_payment" {
            if o.status == "paid" {
                continue;
            }
            json!({"status":"paid","paidOn":day,"paymentMethod":"bank_transfer"})
        } else {
            json!({"withholdingRemittedOn":day})
        };
        subcontracts::reconcile_order(c, s, patch, actor)?;
        c.execute(
            "UPDATE withdrawal_allocations SET applied=1, prev_status=?3, prev_paid_on=?4,
                prev_payment_method=?5 WHERE reconciliation_id=?1 AND line_no=?2",
            params![id, i + 1, o.status, o.paid_on, o.payment_method],
        )?;
        applied.push(i + 1);
    }
    c.execute(
        "UPDATE reconciliations SET status='confirmed', confirmed_at=CURRENT_TIMESTAMP WHERE
        id=?1",
        [id],
    )?;
    change(c, id, Some(&old), actor, "confirm")?;
    Ok(json!({"id":id,"status":"confirmed","appliedLines":applied}))
}

fn confirm(c: &Connection, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Item {
        id: i64,
        digest: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        confirm: Option<bool>,
        #[serde(default)]
        items: Vec<Item>,
    }
    let req: Request = input(body)?;
    if req.confirm != Some(true)
        || !(1..=200).contains(&req.items.len())
        || req
            .items
            .iter()
            .any(|i| i.digest.as_deref().unwrap_or("").trim().is_empty())
    {
        return Err(invalid("reconciliation_confirmation_required"));
    }
    let mut items = vec![];
    for i in req.items {
        match confirm_item(c, i.id, i.digest.as_deref().unwrap(), actor) {
            Ok(v) => items.push(v),
            Err(e @ CoreError::PeriodClosed { .. }) => return Err(e),
            Err(e) => {
                return Err(CoreError::Details {
                    status: 409,
                    body: json!({"error":"reconciliation_confirm_failed","failures":[{"id":i.id,"code":ApiResponse::from_error(e).body["error"]}]}),
                })
            }
        }
    }
    Ok(json!({"items":items}))
}

fn undo(c: &Connection, id: i64, day: &str, actor: &str) -> CoreResult<()> {
    let diverged = || conflict("subcontract_state_diverged");
    let applied = rows(
        c,
        "SELECT * FROM withdrawal_allocations WHERE reconciliation_id=?1 AND applied=1 ORDER
        BY line_no DESC",
        [id],
    )?;
    for l in applied {
        let s = l["subcontractOrderId"].as_i64().ok_or_else(diverged)?;
        let o = subcontracts::get_order(c, s)?.ok_or_else(diverged)?;
        let patch = if l["kind"] == "tax_remittance" {
            if o.withholding_remitted_on.as_deref() != Some(day) || l["amount"] != o.withholding_tax
            {
                return Err(diverged());
            }
            json!({"withholdingRemittedOn":null})
        } else {
            if o.withholding_remitted_on.is_some() {
                return Err(conflict("subcontract_withholding_remitted"));
            }
            let issued: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM issued_documents WHERE subcontractor_order_id=?1 AND
                status='issued')",
                [s],
                |r| r.get(0),
            )?;
            if o.shiharai_chosho_issued || issued {
                return Err(conflict("subcontract_has_issued_document"));
            }
            if matches!(
                o.expense_link_origin.as_deref(),
                Some("proposal_created" | "proposal_linked")
            ) {
                return Err(conflict("subcontract_expense_linked"));
            }
            if o.status != "paid"
                || o.paid_on.as_deref() != Some(day)
                || o.payment_method.as_deref() != Some("bank_transfer")
                || l["amount"] != o.net_payable
            {
                return Err(diverged());
            }
            json!({"status":l["prevStatus"],"paidOn":l["prevPaidOn"],"paymentMethod":l["prevPaymentMethod"]})
        };
        subcontracts::reconcile_order(c, s, patch, actor)?;
    }
    Ok(())
}

fn cancel(c: &Connection, id: i64, action: &str, body: Value, actor: &str) -> CoreResult<Value> {
    let old = if action == "discard" {
        staged(c, id)?
    } else {
        get(c, id)?
    };
    if action == "discard" {
        c.execute(
            "UPDATE reconciliations SET status='discarded', discarded_at=CURRENT_TIMESTAMP WHERE
            id=?1",
            [id],
        )?;
    } else {
        let reason = void_reason(body)?;
        if old["status"] != "confirmed" {
            return Err(conflict("reconciliation_not_confirmed"));
        }
        let day = old["bookedOn"].as_str().unwrap();
        period_guard::dates(c, actor, "withdrawal_reconciliation", Some(id), &[day])?;
        undo(c, id, day, actor)?;
        c.execute(
            "UPDATE reconciliations SET status='voided', voided_at=CURRENT_TIMESTAMP,
            void_reason=?2 WHERE id=?1",
            params![id, reason],
        )?;
    }
    c.execute(
        "UPDATE withdrawal_allocations SET active=0 WHERE reconciliation_id=?1",
        [id],
    )?;
    change(c, id, Some(&old), actor, action)
}

fn expense_candidates(c: &Connection, t: &Value, exact: bool) -> CoreResult<Vec<Value>> {
    let mut list = rows(
        c,
        "SELECT e.id, e.spent_at, e.vendor, e.category, e.amount_tax_included,
                e.payment_method, e.purpose, e.amount_tax_included=?1 AS exact_amount
         FROM expenses e
         WHERE e.amount_tax_included BETWEEN 1 AND ?1 AND (?3=0 OR e.amount_tax_included=?1)
           AND substr(e.spent_at,1,7) BETWEEN
               substr(date(?2,'start of month','-2 months'),1,7) AND substr(?2,1,7)
           AND NOT EXISTS(SELECT 1 FROM withdrawal_allocations WHERE expense_id=e.id AND active=1)
           AND NOT EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id=e.id)
           AND NOT EXISTS(SELECT 1 FROM platform_payout_batches
                          WHERE fee_expense_id=e.id AND status='confirmed')
           AND NOT EXISTS(SELECT 1 FROM subcontractor_orders WHERE expense_id=e.id)
         ORDER BY exact_amount DESC, e.spent_at DESC, e.id
         LIMIT CASE WHEN ?3 THEN -1 ELSE 50 END",
        params![t["amount"].as_i64(), t["bookedOn"].as_str(), exact],
    )?;
    for e in &mut list {
        e["exactAmount"] = json!(e["exactAmount"] == 1)
    }
    Ok(list)
}

fn candidates(c: &Connection, tid: i64) -> CoreResult<Value> {
    let t = withdrawal(c, tid, false)?;
    let args = params![t["amount"].as_i64(), t["bookedOn"].as_str()];
    let orders = rows(
        c,
        "SELECT id, order_no, title, net_payable, status FROM subcontractor_orders o WHERE
        net_payable BETWEEN 1 AND ?1 AND ordered_on<=?2 AND (status IN
        ('ordered','delivered','accepted') OR (status='paid' AND paid_on=?2)) AND NOT
        EXISTS(SELECT 1 FROM withdrawal_allocations WHERE active=1 AND
        kind='subcontract_payment' AND subcontract_order_id=o.id) ORDER BY id",
        args,
    )?;
    let taxes = rows(
        c,
        "SELECT id, order_no, title, withholding_tax, paid_on FROM subcontractor_orders o
        WHERE status='paid' AND withholding_tax BETWEEN 1 AND ?1 AND withholding_remitted_on
        IS NULL AND paid_on<=?2 AND NOT EXISTS(SELECT 1 FROM withdrawal_allocations WHERE
        active=1 AND kind='tax_remittance' AND subcontract_order_id=o.id) ORDER BY id",
        args,
    )?;
    Ok(
        json!({"expenses":expense_candidates(c,&t,false)?,"subcontractOrders":orders,"withholdingRemittances":taxes,"suggestion":t["suggestion"],"sources":["S3","S4","S17","S20"],"disclaimer":DISCLAIMER}),
    )
}

pub(super) fn expense_tax(amount: i64, status: Option<&str>, rate: Option<i64>) -> (i64, i64) {
    let status = status.unwrap_or("non_qualified");
    let rate = if status == "tax_exempt_or_out_of_scope" {
        0
    } else {
        rate.unwrap_or(1000)
    };
    (
        rate,
        super::apportionment::raw_expense_tax(amount, status, None, rate),
    )
}

fn preview(c: &Connection, tid: i64) -> CoreResult<Value> {
    let t = withdrawal(c, tid, true)?;
    let r = &t["suggestion"];
    let vendor = r["vendorId"]
        .as_i64()
        .map(|v| {
            one(
                c,
                "SELECT id, name, invoice_reg_no, is_active, updated_at FROM vendors WHERE id=?1",
                v,
            )
        })
        .transpose()?
        .unwrap_or_default();
    let rule = r["ruleId"]
        .as_i64()
        .map(|i| {
            one(
                c,
                "SELECT id,updated_at FROM classification_rules WHERE id=?1",
                i,
            )
        })
        .transpose()?;
    let inv = &vendor["invoiceRegNo"];
    let status = r["invoiceStatus"].as_str().unwrap_or(if inv.is_null() {
        "non_qualified"
    } else {
        "qualified"
    });
    let (rate, tax) = expense_tax(
        t["amount"].as_i64().unwrap(),
        Some(status),
        r["taxRateBps"].as_i64(),
    );
    let list = expense_candidates(c, &t, true)?;
    let ids: Vec<_> = list.iter().map(|e| &e["id"]).collect();
    let digest = hash(&(&t, rule, &vendor, ids))?;
    Ok(
        json!({"bankTransactionId":tid,"previewDigest":digest,"ruleId":r["ruleId"],"duplicateCandidates":list,
            "draft":{"spentAt":t["bookedOn"],"amountTaxIncluded":t["amount"],"paymentMethod":"bank_transfer","purpose":t["description"],
                "vendor":vendor["name"],"category":r["expenseCategory"],"invoiceStatus":status,"supplierInvoiceNo":inv,"taxRateBps":rate,"taxAmount":tax},
            "sources":["S3","S4","S17"],"disclaimer":DISCLAIMER}),
    )
}

fn suggested(
    c: &Connection,
    tid: i64,
    kind: &str,
    amount: i64,
    expense_id: Option<i64>,
    note: Option<String>,
    actor: &str,
) -> CoreResult<Value> {
    stage(
        c,
        None,
        Stage {
            bank_transaction_id: Some(tid),
            note: None,
            lines: vec![Line {
                kind: kind.into(),
                amount,
                expense_id,
                subcontract_order_id: None,
                note,
            }],
        },
        "suggested",
        actor,
    )
}

fn approve(c: &Connection, tid: i64, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Request {
        confirm: Option<bool>,
        preview_digest: Option<String>,
        resolution: Option<String>,
        expense_id: Option<i64>,
        acknowledge_duplicates: Option<bool>,
        overrides: Option<serde_json::Map<String, Value>>,
    }
    let req: Request = input(body)?;
    if req.confirm != Some(true) {
        return Err(invalid("withdrawal_proposal_confirmation_required"));
    }
    let p = preview(c, tid)?;
    if p["previewDigest"].as_str() != req.preview_digest.as_deref() {
        return Err(conflict("preview_stale"));
    }
    let list = p["duplicateCandidates"].as_array().unwrap();
    let mut draft = p["draft"].clone();
    let amount = draft["amountTaxIncluded"].as_i64().unwrap();
    let overrides = req.overrides.unwrap_or_default();
    if overrides.keys().any(|k| {
        !matches!(
            k.as_str(),
            "vendor"
                | "category"
                | "purpose"
                | "invoiceStatus"
                | "supplierInvoiceNo"
                | "taxRateBps"
        )
    }) {
        return Err(invalid("invalid_payload"));
    }
    let (eid, created) = match req.resolution.as_deref() {
        Some("link_existing") => {
            let eid = req
                .expense_id
                .filter(|i| list.iter().any(|x| x["id"] == *i))
                .ok_or_else(|| conflict("withdrawal_proposal_candidate_invalid"))?;
            (eid, false)
        }
        Some("create") => {
            if !list.is_empty() && req.acknowledge_duplicates != Some(true) {
                return Err(conflict("duplicate_candidates_unacknowledged"));
            }
            draft.as_object_mut().unwrap().extend(overrides);
            if draft["category"].as_str().unwrap_or("").trim().is_empty() {
                return Err(invalid("withdrawal_proposal_category_required"));
            }
            let mut request: expenses::CreateExpenseWithTaxInput = input(draft)?;
            let rate = request.tax.tax_rate_bps.unwrap_or(1000);
            if !matches!(rate, 0 | 800 | 1000) {
                return Err(invalid("invalid_payload"));
            }
            let (rate, tax) =
                expense_tax(amount, request.tax.invoice_status.as_deref(), Some(rate));
            request.tax.tax_rate_bps = Some(rate);
            request.expense.tax_amount = Some(tax);
            (
                expenses::create_expense_in_tx(c, request.expense, request.tax, actor)?.id,
                true,
            )
        }
        _ => return Err(invalid("invalid_payload")),
    };
    let reconciliation = suggested(c, tid, "expense", amount, Some(eid), None, actor)?;
    Ok(json!({"expenseId":eid,"created":created,"reconciliation":reconciliation}))
}

fn suggest(c: &Connection, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Request {
        transaction_ids: Vec<i64>,
    }
    let req: Request = input(body)?;
    if req.transaction_ids.len() > 200 {
        return Err(invalid("invalid_payload"));
    }
    let mut staged = vec![];
    let mut skipped = vec![];
    for tid in req.transaction_ids {
        let t = transaction(c, tid)?;
        let r = &t["suggestion"];
        let code = if t["direction"] != "out" {
            "not_withdrawal"
        } else if t["matchStatus"] == "excluded" {
            "excluded"
        } else if t["matchStatus"] != "unmatched" {
            "already_active"
        } else {
            let amount = t["amount"].as_i64().unwrap();
            let (out, basis) = if let Some(kind) = r["withdrawalKind"].as_str() {
                let name = c.query_row(
                    "SELECT name FROM classification_rules WHERE id=?1",
                    [r["ruleId"].as_i64()],
                    |r| r.get(0),
                )?;
                (
                    suggested(c, tid, kind, amount, None, Some(name), actor)?,
                    "rule_withdrawal_kind",
                )
            } else {
                let list = expense_candidates(c, &t, true)?;
                if list.len() != 1 {
                    skipped.push(json!({"transactionId":tid,"code":if list.is_empty(){"no_candidate"}else{"ambiguous_top"}}));
                    continue;
                }
                (
                    suggested(
                        c,
                        tid,
                        "expense",
                        amount,
                        list[0]["id"].as_i64(),
                        None,
                        actor,
                    )?,
                    "unique_exact_expense",
                )
            };
            staged.push(json!({"transactionId":tid,"reconciliationId":out["id"],"digest":out["digest"],"basis":basis}));
            continue;
        };
        skipped.push(json!({"transactionId":tid,"code":code}));
    }
    Ok(json!({"staged":staged,"skipped":skipped}))
}

pub(super) fn route(
    c: &Connection,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    Ok(match (m, path) {
        ("GET", ["withdrawals", s, "candidates"]) => ApiResponse::ok(candidates(c, id(s)?)?),
        ("GET", ["withdrawals", s, "expense-proposal"]) => ApiResponse::ok(preview(c, id(s)?)?),
        ("POST", ["withdrawals", s, "expense-proposal", "confirm"]) => {
            ApiResponse::created(approve(c, id(s)?, body, actor)?)
        }
        ("POST", ["withdrawals", "stage-suggested"]) => ApiResponse::ok(suggest(c, body, actor)?),
        ("GET", ["withdrawal-reconciliations"]) => {
            let mut items = vec![];
            for r in rows(
                c,
                "SELECT id FROM reconciliations WHERE source_kind='bank_withdrawal' AND (?1 IS NULL
                OR status=?1) ORDER BY id DESC",
                [q.get("status")],
            )? {
                items.push(get(c, r["id"].as_i64().unwrap())?)
            }
            ApiResponse::ok(json!({"items":items}))
        }
        ("GET", ["withdrawal-reconciliations", s]) => ApiResponse::ok(get(c, id(s)?)?),
        ("POST", ["withdrawal-reconciliations"]) => {
            ApiResponse::created(stage(c, None, input(body)?, "manual", actor)?)
        }
        ("PUT", ["withdrawal-reconciliations", s]) => {
            ApiResponse::ok(stage(c, Some(id(s)?), input(body)?, "manual", actor)?)
        }
        ("POST", ["withdrawal-reconciliations", "confirm"]) => {
            ApiResponse::ok(confirm(c, body, actor)?)
        }
        ("POST", ["withdrawal-reconciliations", s, a @ ("void" | "discard")]) => {
            ApiResponse::ok(cancel(c, id(s)?, a, body, actor)?)
        }
        _ => return Err(CoreError::not_found("withdrawal")),
    })
}
