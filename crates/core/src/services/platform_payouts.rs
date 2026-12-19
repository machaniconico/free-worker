//! A statement reserves its reference and content at stage time. The bank
//! reconciliation and all ledger entries are posted together on confirmation.
use super::{
    bank_reconciliation::{deposit, transaction},
    csv_import, expenses, payments, period_guard, receivables,
    records::*,
};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::{dates::validate_exact_iso_date, hash},
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Deserialize, Serialize, Default)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Fee {
    vendor: Option<String>,
    invoice_status: Option<String>,
    supplier_invoice_no: Option<String>,
    tax_rate_bps: Option<i64>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Line {
    kind: String,
    order_id: Option<i64>,
    order_no: Option<String>,
    external_ref: Option<String>,
    gross_amount: i64,
    #[serde(default)]
    withholding_amount: i64,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Batch {
    platform: String,
    statement_ref: String,
    period_start: String,
    period_end: String,
    gross_total: i64,
    fee_total: i64,
    refund_total: i64,
    withholding_total: i64,
    payout_amount: i64,
    fee: Option<Fee>,
    bank_transaction_id: Option<i64>,
    source_file_name: Option<String>,
    source_file_sha256: Option<String>,
    note: Option<String>,
    lines: Vec<Line>,
}

impl Batch {
    fn resolve(&mut self, c: &Connection) -> CoreResult<String> {
        if !csv_import::valid_source_key(&self.platform) {
            return Err(invalid("payout_platform_invalid"));
        }
        if validate_exact_iso_date(&self.period_start).is_err()
            || validate_exact_iso_date(&self.period_end).is_err()
            || self.period_start > self.period_end
        {
            return Err(invalid("payout_period_invalid"));
        }
        check_note(self.note.as_deref())?;
        if !(1..=500).contains(&self.lines.len()) {
            return Err(invalid("payout_line_invalid"));
        }
        let f = self.fee.get_or_insert_with(Fee::default);
        let status = f.invoice_status.as_deref();
        let valid_number = f.supplier_invoice_no.as_deref().is_some_and(|s| {
            s.len() == 14 && s.starts_with('T') && s.as_bytes()[1..].iter().all(u8::is_ascii_digit)
        });
        if (self.fee_total > 0 && status.is_none())
            || !matches!(
                status,
                None | Some("qualified" | "non_qualified" | "tax_exempt_or_out_of_scope")
            )
            || (status == Some("qualified") && !valid_number)
            || (status != Some("qualified") && f.supplier_invoice_no.is_some())
            || !matches!(f.tax_rate_bps, None | Some(0 | 800 | 1000))
        {
            return Err(invalid("payout_fee_invalid"));
        }
        let mut seen = HashSet::new();
        let mut normalized = vec![];
        for (i, l) in self.lines.iter_mut().enumerate() {
            if l.order_id.is_some() == l.order_no.is_some()
                || l.gross_amount < 1
                || !(0..l.gross_amount).contains(&l.withholding_amount)
                || !matches!(l.kind.as_str(), "sale" | "refund")
                || l.kind == "refund" && l.withholding_amount != 0
            {
                return Err(line_error(invalid("payout_line_invalid"), i + 1));
            }
            let oid: i64 = c
                .query_row(
                    "SELECT id FROM orders WHERE id=?1 OR order_no=?2",
                    params![l.order_id, l.order_no],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| line_error(conflict("payout_order_not_found"), i + 1))?;
            if !seen.insert((&l.kind, oid)) {
                return Err(line_error(conflict("payout_line_duplicate_order"), i + 1));
            }
            l.order_id = Some(oid);
            l.order_no = None;
            normalized.push((&l.kind, oid, l.gross_amount, l.withholding_amount));
        }
        normalized.sort_unstable();
        hash(&(
            &self.platform,
            &self.period_start,
            &self.period_end,
            self.gross_total,
            self.fee_total,
            self.refund_total,
            self.withholding_total,
            self.payout_amount,
            normalized,
        ))
    }

    fn check(&self, c: &Connection, id: i64) -> CoreResult<Check> {
        let mut failures = vec![];
        let diff = [
            self.fee_total,
            self.refund_total,
            self.withholding_total,
            self.payout_amount,
        ]
        .into_iter()
        .try_fold(i128::from(self.gross_total), |x, y| {
            x.checked_sub(i128::from(y))
        })
        .ok_or_else(|| invalid("payout_amount_out_of_range"))?;
        if diff != 0 {
            failures.push(json!({"code":"payout_identity_mismatch"}))
        }
        let limit = 999_999_999_999_999;
        if [
            self.gross_total,
            self.fee_total,
            self.refund_total,
            self.withholding_total,
            self.payout_amount,
        ]
        .iter()
        .any(|&v| v > limit)
            || self.lines.iter().any(|l| l.gross_amount > limit)
        {
            failures.push(json!({"code":"payout_amount_out_of_range"}))
        }
        // 500 i64 inputs fit exactly in i128.
        let (mut gross, mut refund, mut held) = (0i128, 0i128, 0i128);
        let mut sales = HashMap::new();
        for l in &self.lines {
            if l.kind == "sale" {
                gross += i128::from(l.gross_amount);
                held += i128::from(l.withholding_amount);
                sales.insert(
                    l.order_id,
                    i128::from(l.gross_amount) - i128::from(l.withholding_amount),
                );
            } else {
                refund += i128::from(l.gross_amount)
            }
        }
        for (actual, expected, code) in [
            (gross, self.gross_total, "payout_lines_gross_mismatch"),
            (refund, self.refund_total, "payout_lines_refund_mismatch"),
            (
                held,
                self.withholding_total,
                "payout_lines_withholding_mismatch",
            ),
        ] {
            if actual != i128::from(expected) {
                failures.push(json!({"code":code}))
            }
        }
        let bank = self
            .bank_transaction_id
            .map(|tid| transaction(c, tid))
            .transpose()?;
        let day = bank.as_ref().and_then(|t| t["bookedOn"].as_str());
        if let Some(t) = &bank {
            if let Err(e) = deposit(t) {
                failures.push(json!({"code":ApiResponse::from_error(e).body["error"]}))
            } else if t["matchStatus"] != "unmatched" {
                failures.push(json!({"code":"bank_transaction_in_use"}))
            }
            if t["amount"] != self.payout_amount {
                failures.push(json!({"code":"payout_bank_amount_mismatch"}))
            }
        } else {
            failures.push(json!({"code":"payout_bank_transaction_required"}))
        }
        let ids: Vec<_> = self.lines.iter().filter_map(|l| l.order_id).collect();
        let balances = |date| -> CoreResult<HashMap<_, _>> {
            Ok(receivables::for_ids(c, date, &ids)?
                .into_iter()
                .map(|r| (r.id, r))
                .collect())
        };
        let current = balances(chrono::NaiveDate::from_ymd_opt(9999, 12, 31).unwrap())?;
        let at_payment = match day {
            Some(d) if refund > 0 => balances(validate_exact_iso_date(d)?)?,
            _ => HashMap::new(),
        };
        let order_info = c
            .prepare_cached(
                "SELECT id, coalesce(withholding_tax,0),
                (SELECT MAX(effective_on) FROM order_receivable_events
                 WHERE order_id=orders.id AND kind='refund')
                FROM orders WHERE id IN (SELECT
                value FROM json_each(?1))",
            )?
            .query_map([serde_json::to_string(&ids)?], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    (r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?),
                ))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        let mut snapshot = vec![];
        for (i, l) in self.lines.iter().enumerate() {
            let oid = l.order_id.ok_or_else(|| invalid("payout_line_invalid"))?;
            let mut issue = |code: &str| failures.push(json!({"code":code,"lineNo":i+1}));
            let (Some(r), Some((tax, last_refund))) = (current.get(&oid), order_info.get(&oid))
            else {
                issue("payout_line_order_missing");
                continue;
            };
            if !r.included || day.is_some_and(|d| d < r.ordered_on.as_str()) {
                issue("payout_line_before_order_date")
            }
            if l.kind == "sale" && l.gross_amount > r.outstanding_amount {
                issue("payout_line_exceeds_outstanding")
            }
            if l.kind == "refund" {
                let available = at_payment.get(&oid).unwrap_or(r);
                let cash = i128::from(available.cash) - i128::from(available.cash_refund)
                    + sales.get(&Some(oid)).copied().unwrap_or_default();
                if i128::from(l.gross_amount) > cash
                    || i128::from(r.claim_reduction) + i128::from(l.gross_amount)
                        > i128::from(r.subtotal_tax_included)
                    || last_refund
                        .as_deref()
                        .zip(day)
                        .is_some_and(|(last, d)| last > d)
                {
                    issue("payout_line_refund_invalid")
                }
            }
            snapshot.push((
                &r.order_no,
                &r.ordered_on,
                r.subtotal_tax_included,
                r.outstanding_amount,
                &r.payment_status,
                &r.refund_status,
                tax,
            ));
        }
        let bank_tx = bank
            .as_ref()
            .map(|t| (&t["id"], &t["amount"], &t["bookedOn"]));
        let digest = hash(&("platform_payout", 1, id, self, snapshot, bank_tx))?;
        Ok(Check {
            diff,
            totals: json!({"gross":gross.to_string(),"refund":refund.to_string(),"withholding":held.to_string()}),
            digest,
            failures,
            day: day.map(str::to_string),
        })
    }
}

struct Check {
    diff: i128,
    totals: Value,
    digest: String,
    failures: Vec<Value>,
    day: Option<String>,
}

fn load(c: &Connection, id: i64) -> CoreResult<(Value, Batch)> {
    let mut v = one(
        c,
        "SELECT b.*, r.id AS reconciliation_id FROM platform_payout_batches b LEFT JOIN
        reconciliations r ON r.payout_batch_id=b.id WHERE b.id=?1",
        id,
    )?;
    v["platform"] = v["platformKey"].take();
    v["digest"] = v["stageDigest"].take();
    v["fee"] = json!({"vendor":v["feeVendor"],"invoiceStatus":v["feeInvoiceStatus"],"supplierInvoiceNo":v["feeSupplierInvoiceNo"],"taxRateBps":v["feeTaxRateBps"]});
    for k in [
        "platformKey",
        "stageDigest",
        "feeVendor",
        "feeInvoiceStatus",
        "feeSupplierInvoiceNo",
        "feeTaxRateBps",
    ] {
        v.as_object_mut().unwrap().remove(k);
    }
    let lines = rows(
        c,
        "SELECT l.line_no, l.kind, l.order_id, o.order_no, l.external_ref, l.gross_amount,
        l.withholding_amount, l.payment_id, l.receivable_event_id FROM platform_payout_lines
        l LEFT JOIN orders o ON o.id=l.order_id WHERE l.batch_id=?1 ORDER BY l.line_no",
        [id],
    )?;
    let mut req = json!({});
    for key in [
        "platform",
        "statementRef",
        "periodStart",
        "periodEnd",
        "grossTotal",
        "feeTotal",
        "refundTotal",
        "withholdingTotal",
        "payoutAmount",
        "fee",
        "bankTransactionId",
        "sourceFileName",
        "sourceFileSha256",
        "note",
    ] {
        req[key] = v[key].clone()
    }
    req["lines"] = Value::Array(
        lines
            .iter()
            .map(|l| {
                json!({
                    "kind":l["kind"], "orderId":l["orderId"], "externalRef":l["externalRef"],
                    "grossAmount":l["grossAmount"], "withholdingAmount":l["withholdingAmount"]
                })
            })
            .collect(),
    );
    v["lines"] = Value::Array(lines);
    Ok((v, input(req)?))
}

fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    let (out, b) = load(c, id)?;
    Ok(describe(out, b.check(c, id)?))
}

fn describe(mut out: Value, check: Check) -> Value {
    out["balanced"] = json!(check.diff == 0);
    out["identityDiff"] = json!(check.diff.to_string());
    out["lineTotals"] = check.totals;
    out["issues"] = if out["status"] == "staged" {
        json!(check
            .failures
            .iter()
            .map(|x| &x["code"])
            .collect::<Vec<_>>())
    } else {
        json!([])
    };
    out["sources"] = json!(["S3", "S4", "S17", "S20"]);
    out["disclaimer"] = json!(DISCLAIMER);
    out
}

fn require_staged(v: &Value) -> CoreResult<()> {
    if v["status"] != "staged" {
        return Err(conflict("payout_not_staged"));
    }
    Ok(())
}

fn stage(c: &Connection, key: Option<i64>, body: Value, actor: &str) -> CoreResult<Value> {
    let old = key.map(|i| load(c, i)).transpose()?;
    if let Some((v, _)) = &old {
        require_staged(v)?
    }
    let prior = old.as_ref().map(|(_, b)| json!(b));
    let mut b: Batch = merged_input(prior.as_ref(), body)?;
    let content = b.resolve(c)?;
    let duplicate = c
        .query_row(
            "SELECT id, platform_key=?1 AND statement_ref=?2 AS same_ref FROM
                platform_payout_batches WHERE id IS NOT ?4 AND status IN ('staged','confirmed') AND
                ((platform_key=?1 AND statement_ref=?2) OR content_sha256=?3) ORDER BY same_ref DESC
                LIMIT 1",
            params![b.platform, b.statement_ref, content, key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()?;
    if let Some((existing, same_ref)) = duplicate {
        return Err(CoreError::Details {
            status: 409,
            body: json!({"error":"payout_statement_duplicate","existingBatchId":existing,"reason":if same_ref{"statement_ref"}else{"content"}}),
        });
    }
    if let Some(tid) = b.bank_transaction_id {
        let t = transaction(c, tid)?;
        deposit(&t)?;
        let reserved = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM platform_payout_batches WHERE bank_transaction_id=?1 AND
            id IS NOT ?2 AND status IN ('staged','confirmed'))",
            params![tid, key],
            |r| r.get::<_, bool>(0),
        )?;
        if t["matchStatus"] != "unmatched" || reserved {
            return Err(conflict("bank_transaction_in_use"));
        }
    }
    let f = b.fee.as_ref().unwrap();
    c.execute(
        "INSERT INTO platform_payout_batches(id, platform_key, statement_ref, period_start,
            period_end, gross_total, fee_total, refund_total, withholding_total, payout_amount,
            fee_vendor, fee_invoice_status, fee_supplier_invoice_no, fee_tax_rate_bps,
            bank_transaction_id, content_sha256, source_file_sha256, source_file_name, note,
            stage_digest) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19, ?20) ON CONFLICT(id) DO UPDATE SET
            platform_key=excluded.platform_key, statement_ref=excluded.statement_ref,
            period_start=excluded.period_start, period_end=excluded.period_end,
            gross_total=excluded.gross_total, fee_total=excluded.fee_total,
            refund_total=excluded.refund_total, withholding_total=excluded.withholding_total,
            payout_amount=excluded.payout_amount, fee_vendor=excluded.fee_vendor,
            fee_invoice_status=excluded.fee_invoice_status,
            fee_supplier_invoice_no=excluded.fee_supplier_invoice_no,
            fee_tax_rate_bps=excluded.fee_tax_rate_bps,
            bank_transaction_id=excluded.bank_transaction_id,
            content_sha256=excluded.content_sha256,
            source_file_sha256=excluded.source_file_sha256,
            source_file_name=excluded.source_file_name, note=excluded.note,
            staged_at=CURRENT_TIMESTAMP",
        params![
            key,
            b.platform,
            b.statement_ref,
            b.period_start,
            b.period_end,
            b.gross_total,
            b.fee_total,
            b.refund_total,
            b.withholding_total,
            b.payout_amount,
            f.vendor,
            f.invoice_status,
            f.supplier_invoice_no,
            f.tax_rate_bps,
            b.bank_transaction_id,
            content,
            b.source_file_sha256,
            b.source_file_name,
            b.note,
            "0".repeat(64)
        ],
    )?;
    let id = key.unwrap_or_else(|| c.last_insert_rowid());
    let check = b.check(c, id)?;
    c.execute(
        "UPDATE platform_payout_batches SET stage_digest=?2 WHERE id=?1",
        params![id, check.digest],
    )?;
    if key.is_some() {
        for row in rows(
            c,
            "SELECT * FROM platform_payout_lines WHERE batch_id=?1",
            [id],
        )? {
            deleting(c, actor, "platform_payout_line", &row)?
        }
        c.execute("DELETE FROM platform_payout_lines WHERE batch_id=?1", [id])?;
    }
    for (i, l) in b.lines.iter().enumerate() {
        c.execute(
            "INSERT INTO platform_payout_lines(batch_id, line_no, kind, order_id, external_ref,
                gross_amount, withholding_amount) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                i + 1,
                l.kind,
                l.order_id,
                l.external_ref,
                l.gross_amount,
                l.withholding_amount
            ],
        )?;
    }
    let out = describe(load(c, id)?.0, check);
    audit(
        c,
        actor,
        "platform_payout",
        if key.is_some() { "update" } else { "stage" },
        id,
        old.as_ref().map(|(v, _)| v),
        Some(&out),
    )?;
    Ok(out)
}

// Keep the pre-payment flags and a fingerprint of the exact rows posted in
// the confirmation audit. A later void must never delete a replacement row.
fn posted_digest(c: &Connection, id: i64) -> CoreResult<String> {
    hash(&(
        rows(c, "SELECT * FROM platform_payout_batches WHERE id=?1", [id])?,
        rows(
            c,
            "SELECT * FROM reconciliations WHERE payout_batch_id=?1",
            [id],
        )?,
        rows(
            c,
            "SELECT * FROM platform_payout_lines WHERE batch_id=?1 ORDER BY line_no",
            [id],
        )?,
        rows(
            c,
            "SELECT p.* FROM payment_records p JOIN platform_payout_lines l ON p.id=l.payment_id
            WHERE l.batch_id=?1 ORDER BY l.line_no",
            [id],
        )?,
        rows(
            c,
            "SELECT e.* FROM order_receivable_events e JOIN platform_payout_lines l ON
            e.id=l.receivable_event_id WHERE l.batch_id=?1 ORDER BY l.line_no",
            [id],
        )?,
        rows(
            c,
            "SELECT e.* FROM expenses e JOIN platform_payout_batches b ON e.id=b.fee_expense_id
            WHERE b.id=?1",
            [id],
        )?,
    ))
}

fn confirm(c: &Connection, id: i64, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Request {
        confirm: Option<bool>,
        stage_digest: Option<String>,
    }
    let req: Request = input(body)?;
    let d = req
        .stage_digest
        .filter(|s| !s.trim().is_empty() && req.confirm == Some(true))
        .ok_or_else(|| invalid("payout_confirmation_required"))?;
    let (old, b) = load(c, id)?;
    require_staged(&old)?;
    let check = b.check(c, id)?;
    if old["digest"] != d
        || (check.digest != d
            && !check
                .failures
                .iter()
                .any(|x| x["code"] == "payout_line_order_missing"))
    {
        return Err(conflict("payout_stale"));
    }
    if !check.failures.is_empty() {
        return Err(CoreError::Details {
            status: 409,
            body: json!({"error":"payout_confirm_failed","failures":check.failures}),
        });
    }
    let day = check.day.unwrap();
    period_guard::dates(c, actor, "platform_payout", Some(id), &[&day])?;
    let prior = rows(
        c,
        "SELECT id, payment_status, refund_status FROM orders WHERE id IN (SELECT order_id
        FROM platform_payout_lines WHERE batch_id=?1) ORDER BY id",
        [id],
    )?;
    let mut payments = vec![];
    let mut events = vec![];
    for (i, l) in b.lines.iter().enumerate().filter(|(_, l)| l.kind == "sale") {
        let payment = payments::RecordPaymentInput {
            order_id: l.order_id.unwrap(),
            amount: l.gross_amount - l.withholding_amount,
            paid_on: day.clone(),
            method: Some("bank_transfer".into()),
            note: Some(format!(
                "精算 {} {} batch={id} line={}",
                b.platform,
                b.statement_ref,
                i + 1
            )),
        };
        let p = payments::record_payment_with_fees_in_tx(
            c,
            payments::RecordPaymentWithFeesInput {
                payment,
                fee_amount: 0,
                withholding_applied: l.withholding_amount,
            },
            actor,
        )?;
        c.execute(
            "UPDATE platform_payout_lines SET payment_id=?3 WHERE batch_id=?1 AND line_no=?2",
            params![id, i + 1, p.id],
        )?;
        payments.push(p.id);
    }
    for (i, l) in b
        .lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.kind == "refund")
    {
        let eid = receivables::payout_refund(c, l.order_id.unwrap(), &day, l.gross_amount, actor)?;
        c.execute(
            "UPDATE platform_payout_lines SET receivable_event_id=?3 WHERE batch_id=?1 AND
            line_no=?2",
            params![id, i + 1, eid],
        )?;
        events.push(eid);
    }
    let fee_id = if b.fee_total > 0 {
        let f = b.fee.unwrap_or_default();
        let (rate, tax_amount) = super::bank_withdrawals::expense_tax(
            b.fee_total,
            f.invoice_status.as_deref(),
            f.tax_rate_bps,
        );
        let expense = expenses::CreateExpenseInput {
            spent_at: day.clone(),
            vendor: f.vendor,
            category: "支払手数料".into(),
            amount_tax_included: b.fee_total,
            tax_amount: Some(tax_amount),
            payment_method: Some("bank_transfer".into()),
            purpose: Some(format!(
                "プラットフォーム手数料 {} {}",
                b.platform, b.statement_ref
            )),
            attachment_id: None,
        };
        let tax = expenses::ExpenseTaxPatch {
            invoice_status: f.invoice_status,
            supplier_invoice_no: Some(f.supplier_invoice_no),
            tax_rate_bps: Some(rate),
            business_use_ratio_bps: Some(10000),
        };
        Some(expenses::create_expense_in_tx(c, expense, tax, actor)?.id)
    } else {
        None
    };
    c.execute(
        "INSERT INTO reconciliations(source_kind, status, origin, bank_transaction_id,
        payout_batch_id, stage_digest, confirmed_at)
        VALUES('platform_payout','confirmed','manual', ?1, ?2, ?3, CURRENT_TIMESTAMP)",
        params![b.bank_transaction_id, id, d],
    )?;
    let rid = c.last_insert_rowid();
    c.execute(
        "UPDATE platform_payout_batches SET status='confirmed',
        confirmed_at=CURRENT_TIMESTAMP, paid_on=?2, fee_expense_id=?3 WHERE id=?1",
        params![id, day, fee_id],
    )?;
    audit(
        c,
        actor,
        "reconciliation",
        "confirm",
        rid,
        None,
        Some(&one(c, "SELECT * FROM reconciliations WHERE id=?1", rid)?),
    )?;
    let result = json!({"id":id,"status":"confirmed","paidOn":day,"reconciliationId":rid,"paymentIds":payments,"feeExpenseId":fee_id,"refundEventIds":events});
    let mut after = result.clone();
    after["priorOrders"] = json!(prior);
    after["postedDigest"] = json!(posted_digest(c, id)?);
    audit(
        c,
        actor,
        "platform_payout",
        "confirm",
        id,
        Some(&old),
        Some(&after),
    )?;
    Ok(result)
}

fn cancel(c: &Connection, id: i64, action: &str, body: Value, actor: &str) -> CoreResult<Value> {
    let (old, _) = load(c, id)?;
    if action == "discard" {
        require_staged(&old)?;
        c.execute(
            "UPDATE platform_payout_batches SET status='discarded',
            discarded_at=CURRENT_TIMESTAMP WHERE id=?1",
            [id],
        )?;
    } else {
        if old["status"] != "confirmed" {
            return Err(conflict("payout_not_confirmed"));
        }
        let reason = void_reason(body)?;
        let diverged = || conflict("payout_state_diverged");
        let day = old["paidOn"].as_str().ok_or_else(diverged)?;
        period_guard::dates(c, actor, "platform_payout", Some(id), &[day])?;
        let raw: String = c
            .query_row(
                "SELECT after_json FROM audit_logs WHERE entity_type='platform_payout' AND
                action='confirm' AND entity_id=?1 ORDER BY id DESC LIMIT 1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(diverged)?;
        let audit_data: Value = serde_json::from_str(&raw).map_err(|_| diverged())?;
        if audit_data["postedDigest"] != posted_digest(c, id)? {
            return Err(diverged());
        }
        let rid = old["reconciliationId"].as_i64().ok_or_else(diverged)?;
        let recon = one(c, "SELECT * FROM reconciliations WHERE id=?1", rid)?;
        c.execute(
            "UPDATE reconciliations SET status='voided', voided_at=CURRENT_TIMESTAMP,
            void_reason=?2 WHERE id=?1",
            params![rid, reason],
        )?;
        audit(
            c,
            actor,
            "reconciliation",
            "void",
            rid,
            Some(&recon),
            Some(&one(c, "SELECT * FROM reconciliations WHERE id=?1", rid)?),
        )?;
        let lines = old["lines"].as_array().unwrap();
        for pid in lines.iter().filter_map(|l| l["paymentId"].as_i64()) {
            if !payments::delete_payment_in_tx(c, pid, actor)? {
                return Err(diverged());
            }
        }
        for eid in lines.iter().filter_map(|l| l["receivableEventId"].as_i64()) {
            let event = one(c, "SELECT * FROM order_receivable_events WHERE id=?1", eid)?;
            // A subsequent snapshot still includes this refund, even on the same day.
            let latest: i64 = c.query_row(
                "SELECT id FROM order_receivable_events WHERE order_id=?1 AND kind='refund'
                 ORDER BY effective_on DESC, id DESC LIMIT 1",
                [event["orderId"].as_i64().ok_or_else(diverged)?],
                |r| r.get(0),
            )?;
            if latest != eid {
                return Err(diverged());
            }
            deleting(c, actor, "order_receivable_event", &event)?;
            c.execute("DELETE FROM order_receivable_events WHERE id=?1", [eid])?;
        }
        for before in audit_data["priorOrders"].as_array().ok_or_else(diverged)? {
            receivables::restore_payout_order(c, before, actor)?;
        }
        if let Some(e) = old["feeExpenseId"].as_i64() {
            c.execute(
                "UPDATE platform_payout_batches SET fee_expense_id=NULL WHERE id=?1",
                [id],
            )?;
            if !expenses::delete_expense_in_tx(c, e, actor)? {
                return Err(diverged());
            }
        }
        c.execute(
            "UPDATE platform_payout_lines SET payment_id=NULL, receivable_event_id=NULL WHERE
            batch_id=?1",
            [id],
        )?;
        c.execute(
            "UPDATE platform_payout_batches SET status='voided', voided_at=CURRENT_TIMESTAMP,
            void_reason=?2 WHERE id=?1",
            params![id, reason],
        )?;
    }
    let out = get(c, id)?;
    audit(
        c,
        actor,
        "platform_payout",
        action,
        id,
        Some(&old),
        Some(&out),
    )?;
    Ok(out)
}

pub(crate) fn route(
    conn: &mut Connection,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let tx = conn.transaction_with_behavior(if m == "GET" {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    let c = &tx;
    let out = match (m, path) {
        ("GET", []) => {
            let mut items = vec![];
            for v in rows(
                c,
                "SELECT id FROM platform_payout_batches WHERE (?1 IS NULL OR status=?1) AND (?2 IS
                NULL OR platform_key=?2) ORDER BY id DESC",
                params![q.get("status"), q.get("platform")],
            )? {
                items.push(get(c, v["id"].as_i64().unwrap())?)
            }
            ApiResponse::ok(json!({"items":items}))
        }
        ("GET", [s]) => ApiResponse::ok(get(c, id(s)?)?),
        ("POST", []) => ApiResponse::created(stage(c, None, body, actor)?),
        ("PUT", [s]) => ApiResponse::ok(stage(c, Some(id(s)?), body, actor)?),
        ("POST", [s, "confirm"]) => ApiResponse::ok(confirm(c, id(s)?, body, actor)?),
        ("POST", [s, a @ ("void" | "discard")]) => {
            ApiResponse::ok(cancel(c, id(s)?, a, body, actor)?)
        }
        _ => return Err(CoreError::not_found("platform_payout")),
    };
    tx.commit()?;
    Ok(out)
}
