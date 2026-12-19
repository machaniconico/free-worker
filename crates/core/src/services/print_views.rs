use std::collections::BTreeMap;

use chrono::Datelike;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::resolver::resolve_rules_on;
use crate::rules::schema::RulesV1;
use crate::services::apportionment::yen_total;
use crate::services::invoice_view::{build_invoice_view, InvoiceTaxRateBreakdown, InvoiceViewItem};
use crate::services::payments::list_payments_by_order;
use crate::services::profile::{list_profiles, BusinessProfile};
use crate::services::sales::{get_order, Order};
use crate::util::dates::{today_iso, validate_exact_iso_date};
use crate::util::money::{tax_from_inclusive_percent, RoundMode, TAX_RATE_STANDARD_PERCENT};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrintKind {
    Receipt,
    DeliveryNote,
}

impl PrintKind {
    pub fn from_route(segment: &str) -> Option<Self> {
        match segment {
            "receipt" => Some(Self::Receipt),
            "delivery-note" => Some(Self::DeliveryNote),
            _ => None,
        }
    }

    fn record_kind(self) -> &'static str {
        match self {
            Self::Receipt => "receipt",
            Self::DeliveryNote => "delivery_note",
        }
    }

    fn number_prefix(self) -> &'static str {
        match self {
            Self::Receipt => "R",
            Self::DeliveryNote => "D",
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrintOptions {
    pub delivery_channel: Option<String>,
    pub issued_on: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryChannel {
    Electronic,
    Paper,
}

impl DeliveryChannel {
    pub(super) fn parse(channel: Option<&str>) -> CoreResult<Self> {
        match channel {
            None | Some("electronic") => Ok(Self::Electronic),
            Some("paper") => Ok(Self::Paper),
            _ => Err(CoreError::validation(
                "交付方法は電子または紙を選択してください。",
            )),
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Electronic => "electronic",
            Self::Paper => "paper",
        }
    }
}

impl PrintOptions {
    pub(super) fn resolve(&self) -> CoreResult<(DeliveryChannel, String)> {
        let channel = DeliveryChannel::parse(self.delivery_channel.as_deref())?;
        let date = self.issued_on.clone().unwrap_or_else(today_iso);
        let year = validate_exact_iso_date(&date)?.year();
        if !(2000..=2100).contains(&year) {
            return Err(CoreError::validation(
                "発行日は2000年から2100年まで指定できます。",
            ));
        }
        Ok((channel, date))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StampDuty {
    pub required: bool,
    pub checked: bool,
    pub amount: i64,
    pub basis_amount: i64,
    pub note: String,
    pub source_id: String,
    pub rule_pack_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualifiedInvoiceCheck {
    pub qualified: bool,
    pub missing: Vec<String>,
    pub registration_no: Option<String>,
    pub registration_effective_date: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaymentMethod {
    pub method: String,
    pub amount: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintPayment {
    pub reconciled: bool,
    pub received_total: i64,
    pub net: i64,
    pub fee: i64,
    pub withholding: i64,
    pub difference: i64,
    pub outstanding: i64,
    pub received_on: Option<String>,
    pub methods: Vec<PaymentMethod>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintView {
    pub doc_type: String,
    pub doc_no: Option<String>,
    pub order_id: i64,
    pub order_no: String,
    pub status: String,
    pub issued: bool,
    pub already_issued: bool,
    pub issued_on: String,
    pub delivery_channel: DeliveryChannel,
    pub transaction_date: String,
    pub issuer_name: Option<String>,
    pub buyer_name: Option<String>,
    pub taxpayer: String,
    pub receipt_amount: i64,
    pub amount_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub items: Vec<InvoiceViewItem>,
    pub per_rate: Vec<InvoiceTaxRateBreakdown>,
    pub qualified_invoice: QualifiedInvoiceCheck,
    pub stamp_duty: StampDuty,
    pub payment: PrintPayment,
    pub payment_method: Option<String>,
    pub payment_method_printed: bool,
    pub print_lines: Vec<String>,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
    pub can_issue: bool,
    pub can_issue_receipt: bool,
    pub issued_history: Option<IssuanceSummary>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuanceSummary {
    pub doc_no: String,
    pub issued_on: String,
    pub delivery_channel: DeliveryChannel,
}

fn nonempty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn known_credit_card(method: &str) -> bool {
    matches!(
        method.to_ascii_lowercase().as_str(),
        "card" | "credit_card" | "credit card" | "クレジットカード" | "クレジットカード利用"
    )
}

fn payment_summary(conn: &Connection, order: &Order, date: &str) -> CoreResult<PrintPayment> {
    let records = list_payments_by_order(conn, order.id)?;
    let mut methods = BTreeMap::<String, i128>::new();
    let (mut net, mut fee, mut withholding) = (0i128, 0i128, 0i128);
    let mut received_on: Option<String> = None;
    for record in records
        .into_iter()
        .filter(|record| record.paid_on.as_str() <= date)
    {
        net += i128::from(record.amount);
        fee += i128::from(record.fee_amount);
        withholding += i128::from(record.withholding_applied);
        let name = nonempty(record.method.as_deref()).unwrap_or_else(|| "unknown".into());
        let method = if known_credit_card(&name) {
            "credit_card".into()
        } else {
            name
        };
        let amount = i128::from(record.amount)
            + i128::from(record.fee_amount)
            + i128::from(record.withholding_applied);
        *methods.entry(method).or_default() += amount;
        received_on = Some(received_on.map_or_else(
            || record.paid_on.clone(),
            |day| day.max(record.paid_on.clone()),
        ));
    }
    let received_total = net + fee + withholding;
    let difference = received_total - i128::from(order.subtotal_tax_included);
    Ok(PrintPayment {
        reconciled: received_on.is_some() && received_total > 0 && difference == 0,
        received_total: yen_total(received_total)?,
        net: yen_total(net)?,
        fee: yen_total(fee)?,
        withholding: yen_total(withholding)?,
        difference: yen_total(difference)?,
        outstanding: yen_total((-difference).max(0))?,
        received_on,
        methods: methods
            .into_iter()
            .map(|(method, amount)| {
                Ok(PaymentMethod {
                    method,
                    amount: yen_total(amount)?,
                })
            })
            .collect::<CoreResult<Vec<_>>>()?,
    })
}

fn valid_registration(number: &str) -> bool {
    number.len() == 14
        && number.starts_with('T')
        && number.as_bytes()[1..].iter().all(u8::is_ascii_digit)
}

pub(super) fn invoice_check(
    profile: Option<&BusinessProfile>,
    buyer: Option<&str>,
    transaction: &str,
    items_complete: bool,
    per_rate_complete: bool,
    warnings: &mut Vec<String>,
) -> QualifiedInvoiceCheck {
    let registration_no = profile.and_then(|profile| {
        nonempty(profile.invoice_registration_number.as_deref())
            .filter(|number| valid_registration(number))
    });
    let registration_effective_date =
        profile.and_then(|profile| profile.tax.invoice_registered_on.clone());
    let issuer_defined = profile
        .and_then(|p| nonempty(Some(&p.trade_name)))
        .is_some();
    let date_known = validate_exact_iso_date(transaction).is_ok();
    let registered_at_sale = registration_effective_date.as_deref().is_some_and(|date| {
        date_known
            && date >= "2023-10-01"
            && validate_exact_iso_date(date).is_ok()
            && date <= transaction
    });
    if registration_effective_date
        .as_deref()
        .is_some_and(|date| date > transaction)
    {
        warnings.push("before_registration_effective_date".into());
    }
    let mut missing = Vec::new();
    if !issuer_defined {
        missing.push("issuer_name".into());
    }
    if registration_no.is_none() {
        missing.push("registration_number".into());
    }
    if !registered_at_sale {
        missing.push("registration_effective_date".into());
    }
    if profile.is_some_and(|profile| profile.tax.taxation_method == "exempt") {
        missing.push("taxable_issuer".into());
    }
    if !date_known {
        missing.push("transaction_date".into());
    }
    if !items_complete {
        missing.push("transaction_details".into());
        missing.push("reduced_rate_mark".into());
        warnings.push("incomplete_line_data".into());
    }
    if !per_rate_complete {
        missing.push("per_rate_totals".into());
        missing.push("per_rate_tax".into());
    }
    if buyer.is_none() {
        missing.push("recipient_name".into());
    }
    QualifiedInvoiceCheck {
        qualified: missing.is_empty(),
        missing,
        registration_no,
        registration_effective_date,
    }
}

fn stamp_duty(
    conn: &Connection,
    kind: PrintKind,
    channel: DeliveryChannel,
    date: &str,
    amount: i64,
    recorded_tax: Option<i64>,
    payment: &PrintPayment,
) -> CoreResult<StampDuty> {
    let mut result = StampDuty {
        required: false,
        checked: true,
        amount: 0,
        basis_amount: 0,
        note: String::new(),
        source_id: "S19".into(),
        rule_pack_id: None,
    };
    if kind == PrintKind::DeliveryNote {
        return Ok(result);
    }
    if channel == DeliveryChannel::Electronic {
        result.note = "電子交付するPDFは印紙税の課税文書に当たりません。".into();
        return Ok(result);
    }
    let card = payment
        .methods
        .iter()
        .find(|method| method.method == "credit_card");
    if card.is_some() && payment.methods.len() == 1 {
        result.note = "クレジットカード利用と記載する信用取引の領収書は印紙税の対象外です。".into();
        return Ok(result);
    }
    result.basis_amount = match card {
        Some(card) => amount - card.amount,
        None => amount - recorded_tax.unwrap_or(0),
    };
    let year = validate_exact_iso_date(date)?.year();
    let resolved = match resolve_rules_on(conn, year, date) {
        Ok(resolved) => resolved,
        Err(CoreError::NotFound(_)) => {
            result.checked = false;
            result.note = "発行日を対象とするルールパックがありません。紙交付前に印紙税額を確認してください。".into();
            return Ok(result);
        }
        Err(error) => return Err(error),
    };
    let rules: RulesV1 = serde_json::from_value(resolved.rules)?;
    result.amount = rules
        .stamp_duty
        .stamp_duty_receipt_tiers
        .iter()
        .filter(|tier| tier.min_amount_yen <= result.basis_amount)
        .max_by_key(|tier| tier.min_amount_yen)
        .map_or(0, |tier| tier.duty_yen);
    result.rule_pack_id = Some(resolved.pack.pack_id);
    result.required = result.amount > 0;
    result.note = if result.required {
        "紙で交付する場合は印紙税の確認が必要です。".into()
    } else {
        "この記載金額の紙の領収書は印紙税がかかりません。".into()
    };
    Ok(result)
}

pub(super) fn assemble_view(
    conn: &Connection,
    order: Order,
    kind: PrintKind,
    channel: DeliveryChannel,
    date: String,
) -> CoreResult<PrintView> {
    let transaction = order.ordered_at.get(..10).unwrap_or(&order.ordered_at);
    if validate_exact_iso_date(transaction).is_ok() && date.as_str() < transaction {
        return Err(CoreError::validation(
            "発行日は取引日以降を指定してください。",
        ));
    }
    let profile = list_profiles(conn)?.into_iter().next();
    let issuer_name = profile
        .as_ref()
        .and_then(|profile| nonempty(Some(&profile.trade_name)));
    // The existing invoice renderer uses i64 line totals. Validate legacy numeric data
    // before reusing it so an invalid line cannot panic or wrap inside that renderer.
    let mut line_gross = 0i128;
    for line in &order.items {
        if line.quantity <= 0 || line.unit_price_tax_included < 0 {
            return Err(CoreError::validation("明細の数量または金額が無効です。"));
        }
        let line_total =
            yen_total(i128::from(line.quantity) * i128::from(line.unit_price_tax_included))?;
        line_gross += i128::from(line_total);
    }
    yen_total(line_gross)?;
    let invoice = build_invoice_view(conn, order.id)?
        .ok_or_else(|| CoreError::not_found("受注が見つかりません。"))?;
    let buyer_name = nonempty(invoice.buyer.name.as_deref());
    let today = today_iso();
    let payment = payment_summary(conn, &order, date.as_str().min(today.as_str()))?;
    let is_receipt = kind == PrintKind::Receipt;
    let amount = if is_receipt {
        payment.received_total
    } else {
        order.subtotal_tax_included
    };
    let taxpayer = match &profile {
        Some(profile) if profile.tax.taxation_method == "exempt" => "exempt",
        Some(_) => "taxable",
        None => "unknown",
    };
    let items_complete = !invoice.items.is_empty()
        && invoice
            .items
            .iter()
            .all(|item| !item.product_title.trim().is_empty());
    let mut per_rate: Vec<_> = invoice
        .tax_rate_breakdown
        .into_iter()
        .filter(|rate| rate.taxable_amount_tax_included > 0)
        .collect();
    let lines_match = items_complete && invoice.total_tax_included == order.subtotal_tax_included;
    let sum_tax: i128 = per_rate
        .iter()
        .map(|rate| i128::from(rate.tax_amount))
        .sum();
    // Tax is deducted from the paper basis only when it will actually be stated on the receipt.
    // Imported subtotal-only records can state tax, subject to the statutory standard-rate maximum.
    let mut warnings = Vec::new();
    let tax_amount = order.tax_amount.filter(|&tax| {
        if taxpayer != "taxable" || (is_receipt && !payment.reconciled) {
            return false;
        }
        let consistent = tax >= 0
            && if lines_match {
                let rounded_max: i128 = per_rate
                    .iter()
                    .map(|rate| {
                        i128::from(tax_from_inclusive_percent(
                            rate.taxable_amount_tax_included,
                            rate.tax_rate,
                            RoundMode::Ceil,
                        ))
                    })
                    .sum();
                (sum_tax..=rounded_max).contains(&i128::from(tax))
            } else {
                tax <= tax_from_inclusive_percent(
                    amount.max(0),
                    TAX_RATE_STANDARD_PERCENT,
                    RoundMode::Ceil,
                )
            };
        if !consistent {
            warnings.push("inconsistent_tax_amount".into());
        }
        consistent
    });
    let per_rate_complete = lines_match
        && match (tax_amount, per_rate.as_mut_slice()) {
            (Some(tax), [rate]) => {
                rate.tax_amount = tax;
                true
            }
            (Some(tax), [_, _, ..]) => i128::from(tax) == sum_tax,
            _ => false,
        };
    let qualified_invoice = invoice_check(
        profile.as_ref(),
        buyer_name.as_deref(),
        transaction,
        items_complete,
        per_rate_complete,
        &mut warnings,
    );
    let mut blockers = Vec::new();
    if date > today {
        blockers.push("future_issue_date".into());
    }
    if order.payment_status == "cancelled" {
        blockers.push("order_cancelled".into());
    }
    if is_receipt {
        if order.refund_status != "none" {
            blockers.push("order_refunded".into());
        }
        if payment.received_on.is_none() {
            blockers.push("no_verified_payment".into());
        } else if !payment.reconciled {
            warnings.push("reconciliation_mismatch".into());
            if payment.outstanding > 0 {
                warnings.push("partial_payment".into());
            }
            blockers.push("payment_not_reconciled".into());
        }
        if payment
            .methods
            .iter()
            .any(|method| method.method == "unknown")
        {
            warnings.push("payment_method_unknown".into());
        }
        if payment.methods.len() > 1 {
            warnings.push("mixed_payment_methods".into());
        }
    }
    if validate_exact_iso_date(transaction).is_err() {
        blockers.push("transaction_date_missing".into());
    }
    if amount < 0 {
        blockers.push("invalid_amount".into());
    }
    let stamp_duty = stamp_duty(
        conn,
        kind,
        channel,
        &date,
        amount.max(0),
        tax_amount,
        &payment,
    )?;
    let payment_method = match &payment.methods[..] {
        [] => None,
        [method] if method.method == "unknown" => None,
        [method] => Some(method.method.clone()),
        _ => Some("mixed".into()),
    };
    let payment_method_printed = is_receipt && payment_method.is_some();
    let mut print_lines = Vec::new();
    if is_receipt && !stamp_duty.note.is_empty() {
        print_lines.push(stamp_duty.note.clone());
    }
    if is_receipt
        && payment
            .methods
            .iter()
            .any(|method| method.method == "credit_card")
    {
        print_lines.push("クレジットカード利用".into());
    }
    if per_rate_complete && per_rate.iter().any(|rate| rate.tax_rate == 8) {
        print_lines.push("※は軽減税率対象".into());
    }
    let can_issue = blockers.is_empty();
    Ok(PrintView {
        doc_type: kind.record_kind().into(),
        doc_no: None,
        order_id: order.id,
        order_no: order.order_no.clone(),
        status: "draft".into(),
        issued: false,
        already_issued: false,
        issued_on: date,
        delivery_channel: channel,
        transaction_date: transaction.into(),
        issuer_name,
        buyer_name,
        taxpayer: taxpayer.into(),
        receipt_amount: payment.received_total,
        amount_tax_included: amount,
        tax_amount,
        items: invoice.items,
        per_rate: if per_rate_complete {
            per_rate
        } else {
            Vec::new()
        },
        qualified_invoice,
        stamp_duty,
        payment,
        payment_method,
        payment_method_printed,
        print_lines,
        warnings,
        blockers,
        can_issue,
        can_issue_receipt: is_receipt && can_issue,
        issued_history: None,
    })
}

fn issued_view(conn: &Connection, kind: PrintKind, order_id: i64) -> CoreResult<Option<PrintView>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT snapshot_json FROM issued_documents
         WHERE order_id = ?1 AND doc_type = ?2 AND status = 'issued'",
            params![order_id, kind.record_kind()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.as_deref().map(serde_json::from_str).transpose()?)
}

pub fn preview(
    conn: &mut Connection,
    kind: PrintKind,
    order_id: i64,
    options: PrintOptions,
    show_issued: bool,
) -> CoreResult<PrintView> {
    let tx = conn.transaction()?;
    let issued = issued_view(&tx, kind, order_id)?;
    if show_issued {
        return issued.ok_or_else(|| CoreError::not_found("発行済みの書類がありません。"));
    }
    let (channel, date) = options.resolve()?;
    let order =
        get_order(&tx, order_id)?.ok_or_else(|| CoreError::not_found("受注が見つかりません。"))?;
    let mut view = assemble_view(&tx, order, kind, channel, date)?;
    view.issued_history = issued.and_then(|doc| {
        doc.doc_no.map(|doc_no| IssuanceSummary {
            doc_no,
            issued_on: doc.issued_on,
            delivery_channel: doc.delivery_channel,
        })
    });
    tx.commit()?;
    Ok(view)
}

pub(super) fn next_number(
    tx: &Connection,
    kind: &str,
    prefix: &str,
    date: &str,
) -> CoreResult<String> {
    let year = validate_exact_iso_date(date)?.year();
    let number: i64 = tx.query_row(
        "INSERT INTO document_sequences(doc_type, calendar_year, last_no) VALUES (?1, ?2, 1)
         ON CONFLICT(doc_type, calendar_year) DO UPDATE SET last_no = document_sequences.last_no + 1
         RETURNING last_no",
        params![kind, year],
        |row| row.get(0),
    )?;
    Ok(format!("{prefix}-{year}-{number:06}"))
}

pub fn issue(
    conn: &mut Connection,
    kind: PrintKind,
    order_id: i64,
    options: PrintOptions,
    actor: &str,
) -> CoreResult<(PrintView, bool)> {
    let (channel, date) = options.resolve()?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(mut doc) = issued_view(&tx, kind, order_id)? {
        doc.already_issued = true;
        tx.commit()?;
        return Ok((doc, false));
    }
    let order =
        get_order(&tx, order_id)?.ok_or_else(|| CoreError::not_found("受注が見つかりません。"))?;
    let invoice_id = order.invoice.as_ref().map(|invoice| invoice.id);
    let mut doc = assemble_view(&tx, order, kind, channel, date)?;
    if !doc.can_issue {
        return Err(CoreError::conflict(
            "print_document_not_issuable",
            format!("発行できない理由: {}", doc.blockers.join(", ")),
        ));
    }

    let doc_no = next_number(&tx, kind.record_kind(), kind.number_prefix(), &doc.issued_on)?;
    doc.doc_no = Some(doc_no.clone());
    doc.issued = true;
    doc.status = "issued".into();
    let snapshot = serde_json::to_string(&doc)?;
    tx.execute(
        "INSERT INTO issued_documents
         (doc_type, doc_no, issued_on, counterparty_name, amount_tax_included, tax_amount,
          delivery_channel, payment_method, stamp_duty_required, stamp_duty_checked, stamp_duty_amount,
          order_id, invoice_id, status, snapshot_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'issued', ?14)",
        params![
            kind.record_kind(), doc_no, doc.issued_on, doc.buyer_name.as_deref().unwrap_or(""),
            doc.amount_tax_included, doc.tax_amount, doc.delivery_channel.as_str(), doc.payment_method,
            doc.stamp_duty.required, doc.stamp_duty.checked, doc.stamp_duty.amount, order_id, invoice_id, snapshot,
        ],
    )?;
    let id = tx.last_insert_rowid();
    write_audit::<(), _>(
        &tx,
        actor,
        "issue_document",
        "issued_documents",
        Some(id.to_string()),
        None,
        Some(&json!({
            "docType": kind.record_kind(), "docNo": doc_no, "orderId": order_id,
            "issuedOn": doc.issued_on, "deliveryChannel": channel, "amountTaxIncluded": doc.amount_tax_included,
            "stampDutyChecked": doc.stamp_duty.checked, "stampDutyAmount": doc.stamp_duty.amount,
        })),
    )?;
    tx.commit()?;
    Ok((doc, true))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Article3Check {
    pub complete: bool,
    pub missing: Vec<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseOrderView {
    pub issuer_name: Option<String>,
    pub vendor_name: String,
    pub order_no: String,
    pub title: String,
    pub ordered_on: String,
    pub expected_delivery_on: Option<String>,
    pub delivery_place: Option<String>,
    pub inspection_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inspection_due_on: Option<String>,
    pub gross_amount: i64,
    pub tax_amount: Option<i64>,
    pub withholding_tax: i64,
    pub net_payable: i64,
    pub due_date: String,
    pub payment_method: Option<String>,
    pub status: String,
    pub article3: Article3Check,
    pub warnings: Vec<&'static str>,
}

pub fn preview_purchase_order(conn: &Connection, id: i64) -> CoreResult<PurchaseOrderView> {
    let order = super::subcontracts::get_order(conn, id)?
        .ok_or_else(|| CoreError::not_found("外注発注がありません"))?;
    let issuer_name = super::profile::list_profiles(conn)?
        .into_iter()
        .next()
        .and_then(|profile| nonempty(Some(&profile.trade_name)));
    let mut missing = Vec::new();
    if issuer_name.is_none() {
        missing.push("issuer_name");
    }
    if order.vendor_name.trim().is_empty() {
        missing.push("vendor_name");
    }
    if order.title.trim().is_empty() {
        missing.push("work_description");
    }
    if validate_exact_iso_date(&order.ordered_on).is_err() {
        missing.push("ordered_on");
    }
    if order
        .expected_delivery_on
        .as_deref()
        .is_none_or(|date| validate_exact_iso_date(date).is_err())
    {
        missing.push("expected_delivery_on");
    }
    if order
        .delivery_place
        .as_deref()
        .is_none_or(|place| place.trim().is_empty())
    {
        missing.push("delivery_place");
    }
    if order.inspection_required
        && order
            .inspection_due_on
            .as_deref()
            .is_none_or(|date| validate_exact_iso_date(date).is_err())
    {
        missing.push("inspection_due_on");
    }
    if order.gross_amount <= 0 {
        missing.push("gross_amount");
    }
    if validate_exact_iso_date(&order.due_date).is_err() {
        missing.push("due_date");
    }
    if order.payment_method.is_none() {
        missing.push("payment_method");
    }
    Ok(PurchaseOrderView {
        issuer_name,
        vendor_name: order.vendor_name,
        order_no: order.order_no,
        title: order.title,
        ordered_on: order.ordered_on,
        expected_delivery_on: order.expected_delivery_on,
        delivery_place: order.delivery_place,
        inspection_required: order.inspection_required,
        inspection_due_on: order
            .inspection_due_on
            .filter(|_| order.inspection_required),
        gross_amount: order.gross_amount,
        tax_amount: order.tax_amount,
        withholding_tax: order.withholding_tax,
        net_payable: order.net_payable,
        due_date: order.due_date,
        payment_method: order.payment_method,
        status: order.status,
        article3: Article3Check {
            complete: missing.is_empty(),
            missing,
        },
        warnings: order.warnings,
    })
}
