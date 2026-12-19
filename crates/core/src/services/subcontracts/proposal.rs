use super::*;
use crate::rules::canonical::canonical_sha256;
use crate::services::{
    expenses, period_guard,
    records::{conflict, input, invalid},
};
use serde_json::Value;

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    expense_id: i64,
    spent_at: String,
    vendor: Option<String>,
    amount_tax_included: i64,
    matched_amount: &'static str,
    day_diff: i64,
    vendor_match: bool,
    source: &'static str,
    import_batch_id: Option<i64>,
}

fn candidates(c: &Connection, o: &Subcontract, paid: &str) -> CoreResult<Vec<Candidate>> {
    let name = normalize(&o.vendor_name);
    let mut stmt = c.prepare(
        "SELECT e.id,e.spent_at,e.vendor,e.amount_tax_included,
        (SELECT MAX(batch_id) FROM import_row_links WHERE expense_id=e.id AND row_status='imported')
        FROM expenses e WHERE e.amount_tax_included IN (?1,?2)
        AND e.spent_at >= date(?3,'-3 days') AND e.spent_at < date(?3,'+4 days')
        AND NOT EXISTS (SELECT 1 FROM withdrawal_allocations WHERE expense_id=e.id AND active=1)
        AND NOT EXISTS (SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=e.id AND status='confirmed')
        AND NOT EXISTS (SELECT 1 FROM subcontractor_orders WHERE expense_id=e.id)",
    )?;
    let mut rows = stmt.query(params![o.gross_amount, o.net_payable, paid])?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let spent_at: String = r.get(1)?;
        let Some(day) = crate::services::receivables::legacy_ledger_day(&spent_at) else {
            continue;
        };
        let vendor: Option<String> = r.get(2)?;
        let other = normalize(vendor.as_deref().unwrap_or_default());
        let amount = r.get(3)?;
        let batch: Option<i64> = r.get(4)?;
        out.push(Candidate {
            expense_id: r.get(0)?,
            spent_at,
            vendor,
            amount_tax_included: amount,
            matched_amount: if amount == o.gross_amount {
                "gross"
            } else {
                "net"
            },
            day_diff: diff_days(&day, paid)?,
            vendor_match: !name.is_empty()
                && !other.is_empty()
                && (name.contains(&other) || other.contains(&name)),
            source: if batch.is_some() {
                "csv_import"
            } else {
                "manual"
            },
            import_batch_id: batch,
        });
    }
    out.sort_by_key(|x| (!x.vendor_match, x.day_diff.abs(), x.expense_id));
    out.truncate(20);
    Ok(out)
}

struct Proposal {
    order: Subcontract,
    paid: String,
    candidates: Vec<Candidate>,
    digest: String,
    draft: Value,
}

fn preview_digest(
    o: &Subcontract,
    paid: &str,
    list: &[Candidate],
    removed: Option<i64>,
) -> CoreResult<String> {
    let mut ids: Vec<_> = list.iter().map(|x| x.expense_id).chain(removed).collect();
    ids.sort_unstable();
    canonical_sha256(&json!([
        o.id,
        o.updated_at,
        paid,
        o.gross_amount,
        o.net_payable,
        o.tax_amount,
        o.vendor_id,
        ids
    ]))
}

fn build(c: &Connection, id: i64) -> CoreResult<Proposal> {
    let o = get_order(c, id)?.ok_or_else(|| CoreError::not_found("外注発注がありません"))?;
    let paid = o
        .paid_on
        .as_deref()
        .filter(|_| o.status == "paid")
        .ok_or_else(|| conflict("subcontract_not_paid"))?;
    if o.expense_id.is_some() {
        return Err(conflict("expense_already_linked"));
    }
    let invoice =
        get_vendor(c, o.vendor_id)?.and_then(|v| nullable_text(v.invoice_reg_no.as_deref()));
    let list = candidates(c, &o, paid)?;
    let digest = preview_digest(&o, paid, &list, None)?;
    let draft = json!({
        "spentAt": paid, "vendor": o.vendor_name, "category": "外注費",
        "amountTaxIncluded": o.gross_amount, "taxAmount": o.tax_amount,
        "paymentMethod": o.payment_method, "purpose": format!("{} {}",o.order_no,o.title),
        "invoiceStatus": if invoice.is_some() {"qualified"} else {"non_qualified"},
        "supplierInvoiceNo": invoice, "taxRateBps": 1000
    });
    Ok(Proposal {
        paid: paid.to_owned(),
        order: o,
        candidates: list,
        digest,
        draft,
    })
}

pub(crate) fn preview(c: &mut Connection, id: i64) -> CoreResult<Value> {
    let tx = c.transaction()?;
    let p = build(&tx, id)?;
    Ok(json!({
        "orderId":id, "orderNo":p.order.order_no, "withholdingTax":p.order.withholding_tax,
        "netPayable":p.order.net_payable, "previewDigest":p.digest,
        "duplicateCandidates":p.candidates, "warnings":[], "draft":p.draft
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Overrides {
    category: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    purpose: Option<Option<String>>,
    invoice_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    supplier_invoice_no: Option<Option<String>>,
    tax_rate_bps: Option<i64>,
}

#[derive(Deserialize)]
#[serde(
    tag = "resolution",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Resolution {
    Create {
        confirm: Option<bool>,
        preview_digest: String,
        acknowledge_duplicates: Option<bool>,
        overrides: Option<Overrides>,
    },
    LinkExisting {
        confirm: Option<bool>,
        preview_digest: String,
        expense_id: i64,
    },
}

pub(crate) fn confirm(
    c: &mut Connection,
    id: i64,
    body: Value,
    actor: &str,
) -> CoreResult<(Value, bool)> {
    let req: Resolution = input(body)?;
    let (confirm, digest) = match &req {
        Resolution::Create {
            confirm,
            preview_digest,
            ..
        }
        | Resolution::LinkExisting {
            confirm,
            preview_digest,
            ..
        } => (*confirm, preview_digest),
    };
    if confirm != Some(true) {
        return Err(invalid("confirmation_required"));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Proposal {
        order: o,
        paid,
        candidates: list,
        digest: current,
        draft,
    } = build(&tx, id)?;
    if current != *digest {
        // An allocation can remove the selected expense from a previously valid preview.
        if let Resolution::LinkExisting { expense_id, .. } = &req {
            if preview_digest(&o, &paid, &list, Some(*expense_id))? == *digest {
                ensure_expense_unlinked(&tx, *expense_id)?;
            }
        }
        return Err(conflict("preview_stale"));
    }
    let mut warnings = vec![];
    let created = matches!(req, Resolution::Create { .. });
    let (expense, origin) = match req {
        Resolution::Create {
            acknowledge_duplicates,
            overrides,
            ..
        } => {
            if !list.is_empty() && acknowledge_duplicates != Some(true) {
                return Err(conflict("duplicate_candidates_unacknowledged"));
            }
            period_guard::dates(&tx, actor, ORDERS, Some(id), &[&paid])?;
            let mut draft: expenses::CreateExpenseWithTaxInput = input(draft)?;
            if let Some(p) = overrides {
                if let Some(cat) = p.category {
                    draft.expense.category = cat
                }
                if let Some(purpose) = p.purpose {
                    draft.expense.purpose = purpose
                }
                draft.tax.invoice_status = p.invoice_status.or(draft.tax.invoice_status);
                draft.tax.supplier_invoice_no =
                    p.supplier_invoice_no.or(draft.tax.supplier_invoice_no);
                draft.tax.tax_rate_bps = p.tax_rate_bps.or(draft.tax.tax_rate_bps);
            }
            (
                expenses::create_expense_in_tx(&tx, draft.expense, draft.tax, actor)?,
                "proposal_created",
            )
        }
        Resolution::LinkExisting { expense_id, .. } => {
            ensure_expense_unlinked(&tx, expense_id)?;
            if !list.iter().any(|x| x.expense_id == expense_id) {
                return Err(invalid("expense_not_candidate"));
            }
            let e = expenses::get_expense(&tx, expense_id)?
                .ok_or_else(|| invalid("expense_not_candidate"))?;
            let mut linked = o.clone();
            linked.expense_id = Some(expense_id);
            guard_order(&tx, actor, Some(id), Some(&o), Some(&linked))?;
            if e.amount_tax_included != o.gross_amount {
                warnings.push("linked_amount_is_net")
            }
            (e, "proposal_linked")
        }
    };
    tx.execute("UPDATE subcontractor_orders SET expense_id=?1,expense_link_origin=?2,updated_at=CURRENT_TIMESTAMP WHERE id=?3",params![expense.id,origin,id])?;
    let after = get_order(&tx, id)?.ok_or_else(|| CoreError::not_found("外注発注がありません"))?;
    write_audit(
        &tx,
        actor,
        "link_expense",
        ORDERS,
        Some(id.to_string()),
        Some(&o),
        Some(&after),
    )?;
    tx.commit()?;
    Ok((
        json!({"order":after,"expense":expense,"origin":origin,"warnings":warnings}),
        created,
    ))
}
