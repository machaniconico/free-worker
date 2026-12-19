//! Refund events store cumulative balances. Both documents and tax estimates
//! use the same chronological deltas, including unknown legacy boundaries.
use super::{
    apportionment::yen_total,
    invoice_view::{build_invoice_view, InvoiceView},
    period_guard,
    print_views::{self, DeliveryChannel, PrintKind, PrintOptions},
    profile::list_profiles,
    records,
    sales::get_order,
};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::{
        dates::today_iso,
        money::{tax_from_inclusive_percent, RoundMode},
    },
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

/// S3, S4 — 適格返還請求書の交付義務免除額（税込、未満）。
const CREDIT_NOTE_EXEMPT_BELOW_TAX_INCLUDED: i64 = 10_000;
const DISCLAIMER: &str =
    "記載要件・交付義務の最終判断はご自身(税理士等の専門家確認)で行ってください。";

#[derive(Serialize)]
struct Blocker {
    code: &'static str,
    message: &'static str,
}
impl Blocker {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
    fn error(&self) -> CoreError {
        if self.code.starts_with("credit_note_allocation_") || self.code == "invalid_issue_date" {
            CoreError::validation_coded(self.code, self.message)
        } else {
            CoreError::conflict(self.code, self.message)
        }
    }
}
pub(super) struct Refund {
    pub id: i64,
    pub date: String,
    before: Option<i64>,
    after: Option<i64>,
    issued: Option<Value>,
    snapshot: Option<String>,
}
impl Refund {
    pub fn amount(&self) -> Option<i64> {
        Some(self.after? - self.before?)
    }
    fn blockers(&self) -> Vec<Blocker> {
        let mut out = vec![];
        if self.after.is_none() {
            out.push(Blocker::new(
                "credit_note_legacy_refund",
                "金額が記録されていない旧形式の返金のため、返還請求書を発行できません。",
            ));
        } else if self.before.is_none() {
            out.push(Blocker::new(
                "credit_note_prior_refund_unknown",
                "直前の返金額が不明です。",
            ));
        } else if self.amount() <= Some(0) {
            out.push(Blocker::new(
                "credit_note_no_return_amount",
                "正の返還額がありません。",
            ));
        }
        out
    }
    fn check_duplicate(&self, blocks: &mut Vec<Blocker>) {
        if self.issued.is_some() {
            blocks.push(Blocker::new(
                "credit_note_already_issued",
                "この返金には発行済みの文書があります。",
            ));
        }
    }
    pub fn allocation(&self) -> Option<[i64; 2]> {
        let doc: Value = serde_json::from_str(self.snapshot.as_ref()?).ok()?;
        let amounts = saved_allocation(&doc)?;
        (amounts[0].checked_add(amounts[1])? == self.amount()?).then_some(amounts)
    }
}
fn saved_allocation(doc: &Value) -> Option<[i64; 2]> {
    let mut amounts = [0i64; 2];
    for row in doc["taxRateBreakdown"].as_array()? {
        let index = match row["taxRate"].as_i64()? {
            10 => 0,
            8 => 1,
            _ => return None,
        };
        let amount = row["returnAmountTaxIncluded"].as_i64()?;
        if amount <= 0 || amounts[index] != 0 {
            return None;
        }
        amounts[index] = amount;
    }
    Some(amounts)
}
pub(super) fn refunds(c: &Connection, order: i64) -> CoreResult<Vec<Refund>> {
    let mut stmt = c.prepare_cached(
        "SELECT e.id,e.effective_on,e.legacy,e.claim_reduction,e.cash_refund,
        d.id,d.doc_no,d.issued_on,CASE WHEN d.status='issued' THEN d.snapshot_json END
        FROM order_receivable_events e LEFT JOIN issued_documents d ON d.refund_event_id=e.id
        WHERE e.order_id=?1 AND e.kind='refund' ORDER BY e.effective_on,e.id",
    )?;
    let mut rows = stmt.query([order])?;
    let mut before = Some(0);
    let mut result = vec![];
    while let Some(row) = rows.next()? {
        let claim: Option<i64> = row.get(3)?;
        let cash: Option<i64> = row.get(4)?;
        let after = if row.get::<_, bool>(2)? || (claim.is_none() && cash.is_none()) {
            None
        } else {
            Some(yen_total(
                i128::from(claim.unwrap_or(0)) + i128::from(cash.unwrap_or(0)),
            )?)
        };
        let issued = if let Some(id) = row.get::<_, Option<i64>>(5)? {
            Some(
                json!({"documentId":id,"docNo":row.get::<_,String>(6)?,"issuedOn":row.get::<_,String>(7)?}),
            )
        } else {
            None
        };
        result.push(Refund {
            id: row.get(0)?,
            date: row.get(1)?,
            before,
            after,
            issued,
            snapshot: row.get(8)?,
        });
        before = after;
    }
    Ok(result)
}
fn list(c: &Connection, order: i64) -> CoreResult<Value> {
    let mut items = vec![];
    for event in refunds(c, order)? {
        let mut blocks = event.blockers();
        event.check_duplicate(&mut blocks);
        items.push(json!({"refundEventId":event.id,"effectiveOn":event.date,"returnAmountTaxIncluded":event.amount().filter(|&n|n>0),
        "canIssue":blocks.is_empty(),"blockers":blocks,"issued":event.issued}));
    }
    Ok(json!({"items":items}))
}

struct Original {
    id: i64,
    kind: String,
    no: String,
    date: String,
    order: Option<i64>,
    issued: bool,
    snapshot: String,
    event: Option<i64>,
}
impl Original {
    fn load(c: &Connection, id: i64) -> CoreResult<Self> {
        c.query_row(
            "SELECT doc_type, doc_no, issued_on, order_id, status='issued', snapshot_json, refund_event_id
             FROM issued_documents WHERE id=?1",
            [id],
            |r| Ok(Self {id,kind:r.get(0)?,no:r.get(1)?,date:r.get(2)?,order:r.get(3)?,issued:r.get(4)?,snapshot:r.get(5)?,event:r.get(6)?}),
        ).optional()?.ok_or_else(||CoreError::not_found("元文書が見つかりません。"))
    }
    fn reference(&self) -> Value {
        json!({"documentId":self.id,"docNo":self.no,"docType":self.kind,"issuedOn":self.date})
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreditInput {
    original_document_id: i64,
    refund_event_id: i64,
    issued_on: Option<String>,
    delivery_channel: Option<String>,
    allocation_standard: Option<i64>,
    allocation_reduced: Option<i64>,
    description: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CorrectionInput {
    original_document_id: i64,
    issued_on: Option<String>,
    delivery_channel: Option<String>,
    reason: Option<String>,
}

fn valid_text(s: &str) -> bool {
    s.chars().count() <= 200
        && !s.chars().any(char::is_control)
        && period_guard::reason(Some(s)).is_ok()
}

fn issue_date(
    options: &PrintOptions,
    min: &str,
    blocks: &mut Vec<Blocker>,
) -> CoreResult<(DeliveryChannel, String)> {
    let channel = DeliveryChannel::parse(options.delivery_channel.as_deref())?;
    let date = options.issued_on.clone().unwrap_or_else(today_iso);
    if options.resolve().is_err() || date.as_str() < min {
        blocks.push(Blocker::new(
            "invalid_issue_date",
            "発行日は対象日以降の有効な日付を指定してください。",
        ));
    } else if date > today_iso() {
        blocks.push(Blocker::new(
            "future_issue_date",
            "未来の日付では発行できません。",
        ));
    }
    Ok((channel, date))
}

pub(super) fn rate_limits(invoice: &InvoiceView) -> [i64; 2] {
    let mut limits = [0; 2];
    for rate in &invoice.tax_rate_breakdown {
        match rate.tax_rate {
            10 => limits[0] = rate.taxable_amount_tax_included,
            8 => limits[1] = rate.taxable_amount_tax_included,
            _ => {}
        }
    }
    limits
}

fn allocate(limits: [i64; 2], amount: i64, input: &CreditInput) -> Result<[i64; 2], Blocker> {
    let standard = input.allocation_standard;
    let reduced = input.allocation_reduced;
    if limits[0] > 0 && limits[1] > 0 && (standard.is_none() || reduced.is_none()) {
        return Err(Blocker::new(
            "credit_note_allocation_required",
            "税率ごとの返還額を入力してください。",
        ));
    }
    let amounts = if standard.is_none() && reduced.is_none() {
        if limits[0] > 0 {
            [amount, 0]
        } else {
            [0, amount]
        }
    } else {
        [standard.unwrap_or(0), reduced.unwrap_or(0)]
    };
    if amounts[0].checked_add(amounts[1]) != Some(amount)
        || amounts.iter().zip(limits).any(|(&v, max)| v < 0 || v > max)
    {
        return Err(Blocker::new(
            "credit_note_allocation_invalid",
            "税率別の返還額と受注額を確認してください。",
        ));
    }
    Ok(amounts)
}

struct Draft {
    view: Value,
    order: i64,
    original: Original,
    event: Option<i64>,
    buyer: String,
    amount: i64,
    tax: Option<i64>,
    date: String,
    channel: DeliveryChannel,
    touch: String,
    blocks: Vec<Blocker>,
}

fn credit(c: &Connection, input: CreditInput, correcting: bool) -> CoreResult<Draft> {
    let order: i64 = c
        .query_row(
            "SELECT order_id FROM order_receivable_events WHERE id=?1 AND kind='refund'",
            [input.refund_event_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| CoreError::not_found("返金が見つかりません。"))?;
    let event = refunds(c, order)?
        .into_iter()
        .find(|e| e.id == input.refund_event_id)
        .ok_or_else(|| CoreError::not_found("返金が見つかりません。"))?;
    let original = Original::load(c, input.original_document_id)?;
    let invoice = build_invoice_view(c, order)?
        .ok_or_else(|| CoreError::not_found("受注が見つかりません。"))?;
    let mut blocks = event.blockers();
    if !original.issued
        || !matches!(original.kind.as_str(), "receipt" | "delivery_note")
        || original.order != Some(order)
    {
        blocks.push(Blocker::new(
            "credit_note_original_invalid",
            "同じ受注の発行済み領収書または納品書を指定してください。",
        ));
    }
    if !correcting {
        event.check_duplicate(&mut blocks);
    }
    let amount = event.amount().filter(|&n| n > 0);
    let mut breakdown = vec![];
    let mut tax = 0;
    if let Some(n) = amount {
        match allocate(rate_limits(&invoice), n, &input) {
            Err(e) => blocks.push(e),
            Ok(amounts) => {
                for (rate, gross) in [10, 8].into_iter().zip(amounts) {
                    if gross == 0 {
                        continue;
                    }
                    let t = tax_from_inclusive_percent(gross, rate, RoundMode::Floor);
                    tax += t;
                    breakdown.push(json!({"taxRate":rate,"returnAmountTaxIncluded":gross,"taxAmount":t,"reducedRate":rate==8}));
                }
            }
        }
    }
    let description = input
        .description
        .as_deref()
        .unwrap_or("対価の返還(返金・値引き)");
    if !valid_text(description) {
        return Err(CoreError::validation(
            "内容は1〜200文字で入力してください。",
        ));
    }
    let (channel, date) = issue_date(
        &PrintOptions {
            issued_on: input.issued_on,
            delivery_channel: input.delivery_channel,
        },
        &event.date,
        &mut blocks,
    )?;
    let transaction = invoice
        .order
        .ordered_at
        .get(..10)
        .unwrap_or(&invoice.order.ordered_at);
    let profile = list_profiles(c)?.into_iter().next();
    let mut warnings = vec!["claim_reduction_assumed_return".to_string()];
    let buyer = invoice
        .buyer
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut check = print_views::invoice_check(
        profile.as_ref(),
        buyer,
        transaction,
        !invoice.items.is_empty()
            && invoice
                .items
                .iter()
                .all(|i| !i.product_title.trim().is_empty()),
        !breakdown.is_empty(),
        &mut warnings,
    );
    let qualified = check.qualified;
    if !qualified {
        check.registration_no = None;
    }
    let exempt = qualified && amount.is_some_and(|v| v < CREDIT_NOTE_EXEMPT_BELOW_TAX_INCLUDED);
    let view = json!({
        "docType":"credit_note","title":if qualified{"適格返還請求書"}else{"返金明細書"},
        "qualified":qualified,"qualifiedCheck":check,
        "issuanceObligation":if !qualified{"not_applicable"}else if exempt{"exempt"}else{"required"},
        "exemptionNote":exempt.then_some("税込1万円未満の返還のため、適格返還請求書の交付義務は免除されています(任意交付)。"),
        "nonQualifiedNote":(!qualified).then_some("適格請求書発行事業者の登録が確認できないため、適格返還請求書ではありません。"),
        "issuer":{"name":invoice.issuer.name,"invoiceRegistrationNumber":check.registration_no},
        "buyer":{"name":buyer},"order":invoice.order,"original":original.reference(),
        "refundEvent":{"id":event.id,"effectiveOn":event.date,"cumulativeBefore":event.before,"cumulativeAfter":event.after},
        "returnedOn":event.date,"originalTransactionDate":transaction,"description":description,
        "taxRateBreakdown":breakdown,"totalReturnTaxIncluded":amount,"totalTaxAmount":tax,
        "issuedOn":date,"deliveryChannel":channel,"docNo":null,"canIssue":blocks.is_empty(),"blockers":blocks,
        "warnings":warnings,"sources":["S3","S4"],"sourceCheckedOn":source_dates(c)?,"disclaimer":DISCLAIMER
    });
    Ok(Draft {
        view,
        order,
        original,
        event: Some(event.id),
        buyer: buyer.unwrap_or_default().into(),
        amount: amount.unwrap_or_default(),
        tax: Some(tax),
        date,
        channel,
        touch: event.date,
        blocks,
    })
}
fn source_dates(c: &Connection) -> CoreResult<Value> {
    let mut dates = json!({"S3":crate::seed::CHECKED_ON, "S4":crate::seed::CHECKED_ON});
    for row in records::rows(
        c,
        "SELECT id,checked_on FROM sources WHERE id IN ('S3','S4')",
        [],
    )? {
        if let Some(id) = row["id"].as_str() {
            dates[id] = row["checkedOn"].clone();
        }
    }
    Ok(dates)
}

fn corrections(before: &Value, after: &Value, credit: bool) -> Vec<Value> {
    let mut changes = vec![];
    let mut compare = |field: &str, old: &Value, new: &Value| {
        if old != new {
            changes.push(json!({"field":field,"before":old,"after":new}));
        }
    };
    for (name, print_path, credit_path) in [
        ("issuerName", "/issuerName", "/issuer/name"),
        (
            "issuerRegistrationNumber",
            "/qualifiedInvoice/registrationNo",
            "/issuer/invoiceRegistrationNumber",
        ),
        ("buyerName", "/buyerName", "/buyer/name"),
        (
            "transactionDate",
            "/transactionDate",
            "/originalTransactionDate",
        ),
        (
            "totalTaxIncluded",
            "/amountTaxIncluded",
            "/totalReturnTaxIncluded",
        ),
    ] {
        let path = if credit { credit_path } else { print_path };
        // Print snapshots retain the profile number even when it was not printed.
        let old = if !credit
            && name == "issuerRegistrationNumber"
            && before["qualifiedInvoice"]["qualified"] != true
        {
            &Value::Null
        } else {
            before.pointer(path).unwrap_or(&Value::Null)
        };
        compare(name, old, after.pointer(path).unwrap_or(&Value::Null));
    }
    let (key, gross) = if credit {
        ("taxRateBreakdown", "returnAmountTaxIncluded")
    } else {
        ("perRate", "taxableAmountTaxIncluded")
    };
    for rate in [10, 8] {
        let find = |doc: &Value| {
            doc[key]
                .as_array()
                .and_then(|a| a.iter().find(|v| v["taxRate"] == rate))
                .cloned()
                .unwrap_or_default()
        };
        let old = find(before);
        let new = find(after);
        for (field, k) in [
            ("taxableAmountTaxIncluded", gross),
            ("taxAmount", "taxAmount"),
        ] {
            compare(&format!("perRate[{rate}].{field}"), &old[k], &new[k]);
        }
    }
    changes
}

fn correction(c: &Connection, input: CorrectionInput) -> CoreResult<Draft> {
    let reason = input.reason.filter(|s| valid_text(s)).ok_or_else(|| {
        CoreError::validation_coded(
            "reason_required",
            "訂正理由を1〜200文字で入力してください。",
        )
    })?;
    let original = Original::load(c, input.original_document_id)?;
    if !original.issued
        || !matches!(
            original.kind.as_str(),
            "receipt" | "delivery_note" | "credit_note"
        )
    {
        return Err(records::conflict("corrected_invoice_original_invalid"));
    }
    let missing = || records::conflict("corrected_invoice_source_missing");
    let order = original.order.ok_or_else(missing)?;
    let before: Value = serde_json::from_str(&original.snapshot)?;
    let mut blocks = vec![];
    let (channel, date) = issue_date(
        &PrintOptions {
            issued_on: input.issued_on,
            delivery_channel: input.delivery_channel,
        },
        &original.date,
        &mut blocks,
    )?;
    if let Some(b) = blocks.first() {
        return Err(b.error());
    }
    let is_credit = original.kind == "credit_note";
    let (corrected, qualified, buyer, amount, tax) = if is_credit {
        let [standard, reduced] = saved_allocation(&before).ok_or_else(missing)?;
        let draft = credit(
            c,
            CreditInput {
                original_document_id: before["original"]["documentId"]
                    .as_i64()
                    .ok_or_else(missing)?,
                refund_event_id: original.event.ok_or_else(missing)?,
                issued_on: Some(date.clone()),
                delivery_channel: Some(channel.as_str().into()),
                allocation_standard: Some(standard),
                allocation_reduced: Some(reduced),
                description: before["description"].as_str().map(str::to_owned),
            },
            true,
        )?;
        if draft.order != order {
            return Err(missing());
        }
        blocks.extend(draft.blocks);
        let qualified = draft.view["qualified"] == true;
        (draft.view, qualified, draft.buyer, draft.amount, draft.tax)
    } else {
        let kind = if original.kind == "receipt" {
            PrintKind::Receipt
        } else {
            PrintKind::DeliveryNote
        };
        let mut doc = print_views::assemble_view(
            c,
            get_order(c, order)?.ok_or_else(missing)?,
            kind,
            channel,
            date.clone(),
        )?;
        doc.blockers.retain(|s| s != "order_refunded");
        doc.can_issue = doc.blockers.is_empty();
        doc.can_issue_receipt = doc.can_issue && kind == PrintKind::Receipt;
        if !doc.can_issue {
            blocks.push(Blocker::new(
                "print_document_not_issuable",
                "訂正後の書類の発行条件を確認してください。",
            ));
        }
        if !doc.qualified_invoice.qualified {
            doc.qualified_invoice.registration_no = None;
        }
        (
            serde_json::to_value(&doc)?,
            doc.qualified_invoice.qualified,
            doc.buyer_name.unwrap_or_default(),
            doc.amount_tax_included,
            doc.tax_amount,
        )
    };
    let changes = corrections(&before, &corrected, is_credit);
    if changes.is_empty() {
        return Err(records::conflict("corrected_invoice_no_change"));
    }
    let seq: i64 = c.query_row(
        "SELECT COUNT(*)+1 FROM issued_documents
         WHERE original_document_id=?1 AND doc_type='corrected_invoice'",
        [original.id],
        |r| r.get(0),
    )?;
    let view = json!({"docType":"corrected_invoice","title":if qualified{"修正インボイス(訂正)"}else{"訂正書"},
        "original":original.reference(),"reason":reason,"correctionSeq":seq,"corrections":changes,"corrected":corrected,
        "qualified":qualified,"issuedOn":date,"deliveryChannel":channel,"docNo":null,"canIssue":blocks.is_empty(),"blockers":blocks,
        "sources":["S3","S4"],"sourceCheckedOn":source_dates(c)?,"disclaimer":DISCLAIMER});
    Ok(Draft {
        view,
        order,
        touch: original.date.clone(),
        original,
        event: None,
        buyer,
        amount,
        tax,
        date,
        channel,
        blocks,
    })
}

fn issue(c: &Connection, actor: &str, doc: &mut Draft) -> CoreResult<()> {
    if let Some(b) = doc.blocks.first() {
        return Err(b.error());
    }
    period_guard::assert_writable(
        c,
        actor,
        period_guard::Touch {
            entity: "issued_documents",
            entity_id: None,
            dates: &[&doc.touch, &doc.date],
            years: &[],
        },
    )?;
    let (kind, prefix) = if doc.event.is_some() {
        ("credit_note", "CN")
    } else {
        ("corrected_invoice", "CI")
    };
    let number = print_views::next_number(c, kind, prefix, &doc.date)?;
    doc.view["docNo"] = json!(number);
    c.execute("INSERT INTO issued_documents(doc_type,doc_no,issued_on,counterparty_name,amount_tax_included,tax_amount,
        delivery_channel,order_id,original_document_id,original_doc_no,refund_event_id,snapshot_json,status)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'issued')",
        params![kind,number,doc.date,doc.buyer,doc.amount,doc.tax,doc.channel.as_str(),doc.order,doc.original.id,doc.original.no,doc.event,serde_json::to_string(&doc.view)?])?;
    records::audit(
        c,
        actor,
        "issued_documents",
        "issue_document",
        c.last_insert_rowid(),
        None,
        Some(&json!({
            "docType":kind,"docNo":number,"orderId":doc.order,"issuedOn":doc.date,"deliveryChannel":doc.channel,
            "amountTaxIncluded":doc.amount,"taxAmount":doc.tax,"originalDocumentId":doc.original.id,
            "originalDocNo":doc.original.no,"refundEventId":doc.event,"qualified":doc.view["qualified"]
        })),
    )
}

pub(crate) fn route(
    c: &mut Connection,
    method: &str,
    kind: &str,
    rest: &[&str],
    query: &HashMap<String, String>,
    mut body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let is_credit = kind == "credit-notes";
    match (method, rest) {
        ("GET", []) if is_credit => {
            return Ok(ApiResponse::ok(list(
                c,
                records::id(query.get("orderId").map_or("", String::as_str))?,
            )?))
        }
        ("GET", ["preview"]) => {
            body = json!(query);
            for key in [
                "originalDocumentId",
                "refundEventId",
                "allocationStandard",
                "allocationReduced",
            ] {
                if let Some(raw) = query.get(key) {
                    body[key] = json!(raw
                        .parse::<i64>()
                        .map_err(|_| CoreError::validation("整数を指定してください。"))?);
                }
            }
        }
        ("GET", [raw]) => {
            let doc = Original::load(c, records::id(raw)?)?;
            if doc.kind
                != if is_credit {
                    "credit_note"
                } else {
                    "corrected_invoice"
                }
            {
                return Err(CoreError::not_found("文書が見つかりません。"));
            }
            return Ok(ApiResponse::ok(serde_json::from_str::<Value>(
                &doc.snapshot,
            )?));
        }
        ("POST", []) if body.is_object() => {}
        ("POST", []) => return Err(records::invalid("invalid_payload")),
        _ => return Ok(ApiResponse::err(404, "not_found", None)),
    }
    let issuing = method == "POST";
    let tx = c.transaction_with_behavior(if issuing {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let mut doc = if is_credit {
        credit(&tx, records::input(body)?, false)?
    } else {
        if !body["reason"].is_string() {
            return Err(records::invalid("reason_required"));
        }
        correction(&tx, records::input(body)?)?
    };
    if issuing {
        issue(&tx, actor, &mut doc)?;
    }
    tx.commit()?;
    Ok(ApiResponse::json(if issuing { 201 } else { 200 }, doc.view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::invoice_tax_sim::compare;

    #[test]
    fn mixed_rate_refund_uses_issued_allocation_and_correction_preserves_it() -> CoreResult<()> {
        let mut c = crate::db::bootstrap_in_memory(true)?;
        c.execute_batch(
            "INSERT INTO customers(id,display_name) VALUES(1,'合成顧客');
             INSERT INTO products(id,sku,title,product_type,price_tax_included) VALUES(1,'MIX','合成商品','other',11000);
             INSERT INTO orders(id,order_no,customer_id,ordered_at,channel,subtotal_tax_included,tax_amount,refund_status)
             VALUES(1,'MIX',1,'2026-01-01','direct',21800,1800,'partial');
             INSERT INTO order_items(order_id,product_id,unit_price_tax_included,tax_rate_bps)
             VALUES(1,1,11000,1000),(1,1,10800,800);
             INSERT INTO issued_documents(id,doc_type,doc_no,order_id,issued_on,counterparty_name,amount_tax_included,snapshot_json)
             VALUES(1,'delivery_note','D-2026-000001',1,'2026-01-01','合成顧客',21800,'{}');
             INSERT INTO order_receivable_events(id,order_id,kind,effective_on,status,claim_reduction,cash_refund)
             VALUES(1,1,'refund','2026-01-02','partial',1100,1080);",
        )?;
        let sales = compare(&mut c, 2026, Default::default())?.sales;
        assert_eq!(
            (sales.returns_unallocated, sales.national_return_tax),
            (2180, 0)
        );
        let mut body = json!({"originalDocumentId":1,"refundEventId":1,"issuedOn":"2026-01-02"});
        let post = |db: &mut Connection, kind: &str, input| {
            route(db, "POST", kind, &[], &HashMap::new(), input, "tester")
        };
        let error = post(&mut c, "credit-notes", body.clone()).unwrap_err();
        assert!(
            matches!(error, CoreError::Validation{code,..} if code=="credit_note_allocation_required")
        );
        body["allocationStandard"] = json!(1100);
        body["allocationReduced"] = json!(1080);
        let issued = post(&mut c, "credit-notes", body)?.body;
        assert_eq!(issued["totalTaxAmount"], 180);
        let sales = compare(&mut c, 2026, Default::default())?.sales;
        assert_eq!(
            (
                sales.returns_standard,
                sales.returns_reduced,
                sales.national_return_tax
            ),
            (1100, 1080, 140)
        );
        c.execute(
            "UPDATE customers SET display_name=?1 WHERE id=1",
            ["合成顧客改"],
        )?;
        let corrected = post(
            &mut c,
            "corrected-invoices",
            json!({"originalDocumentId":2,"issuedOn":"2026-01-03","reason":"宛名変更"}),
        )?
        .body;
        assert_eq!(
            corrected["corrected"]["taxRateBreakdown"],
            issued["taxRateBreakdown"]
        );
        assert_eq!(corrected["corrections"][0]["field"], "buyerName");
        Ok(())
    }
}
