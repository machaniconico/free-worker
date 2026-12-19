use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

use crate::error::{CoreError, CoreResult};
use crate::rules::calendar::SIMPLIFIED_ELECTION_GUIDANCE;
use crate::rules::loader::{list_packs, load_pack_rules};
use crate::rules::resolver::{resolve_rules, resolve_rules_on, ProvisionalView};
use crate::rules::schema::{valid_year, ConsumptionSpecial, ConsumptionTaxRules, RulesV1};
use crate::services::apportionment::{raw_expense_tax, yen_total};
use crate::services::profile::{get_profile, list_profiles, BusinessProfile};
use crate::util::dates::validate_exact_iso_date;
use crate::util::money::{
    apply_bps, div_round, floor_to_unit, tax_from_inclusive_percent, RoundMode, BPS_DENOM,
};

const NATIONAL_SHARE_BPS: i64 = 7800;
const INVOICE_SYSTEM_START: &str = "2023-10-01";

#[derive(Debug, Default, Clone, Copy)]
pub struct InvoiceOptions {
    pub business_class: Option<u8>,
    pub profile_id: Option<i64>,
    pub base_period_taxable_sales: Option<i64>,
    pub became_taxable_via_invoice: Option<bool>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SalesAmounts {
    pub gross_standard: i64,
    pub gross_reduced: i64,
    pub gross_exempt: i64,
    pub taxable_base_standard: i64,
    pub taxable_base_reduced: i64,
    pub national_output_tax: i64,
    pub returns_standard: i64,
    pub returns_reduced: i64,
    pub returns_unallocated: i64,
    pub national_return_tax: i64,
    pub national_output_tax_after_returns: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralMethod {
    pub input_credit_national: i64,
    pub qualified_credit_national: i64,
    pub pre_invoice_credit_national: i64,
    pub transitional_credit_national: i64,
    #[serde(flatten)]
    pub amount: TaxAmount,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxAmount {
    pub unrounded_national_tax: i64,
    pub national_tax: i64,
    pub local_tax: i64,
    pub total_tax: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComparedMethod {
    pub potentially_eligible: bool,
    pub conditions: Vec<&'static str>,
    pub deemed_purchase_bps: Option<i64>,
    pub tax_burden_bps: Option<i64>,
    pub amount: Option<TaxAmount>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionCredit {
    pub rate_bps: i64,
    pub eligible_gross: i64,
    pub credited_national_tax: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceComparison {
    pub year: i32,
    pub rule_pack_id: String,
    pub rule_source: String,
    pub projected_rule_source: Option<String>,
    pub taxable_from: String,
    pub business_class: Option<u8>,
    pub base_period_taxable_sales: Option<i64>,
    pub supplier_cap_yen: Option<i64>,
    pub cap_undetermined: bool,
    pub gross_derivation_warning: bool,
    pub sales: SalesAmounts,
    pub general: GeneralMethod,
    pub simplified: ComparedMethod,
    pub two_tenths: ComparedMethod,
    pub three_tenths: ComparedMethod,
    pub transition_credits: Vec<TransitionCredit>,
    pub warnings: Vec<&'static str>,
    pub disclaimer: &'static str,
}

pub(super) struct TaxRules {
    pack_id: String,
    source: String,
    pub(super) rules: RulesV1,
    pub(super) provisional: Vec<ProvisionalView>,
}

fn resolve_consumption_rules(conn: &Connection, year: i32, annual: bool) -> CoreResult<TaxRules> {
    let resolved = if annual {
        resolve_rules_on(conn, year, &format!("{year}-12-31"))
    } else {
        resolve_rules(conn, year)
    };
    match resolved {
        Ok(resolved) => {
            let rules: RulesV1 = serde_json::from_value(resolved.rules)?;
            let source = if resolved.snapshot_id.is_some() {
                "locked".into()
            } else {
                resolved.pack.source_origin
            };
            Ok(TaxRules {
                pack_id: resolved.pack.pack_id,
                source,
                provisional: resolved.provisional,
                rules,
            })
        }
        Err(error @ CoreError::NotFound(_)) if annual || year >= 2023 => {
            let locked: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM fiscal_year_snapshots WHERE fiscal_year = ?1 AND locked = 1)",
                [year], |row| row.get(0),
            )?;
            if locked {
                return Err(error);
            }
            let latest = list_packs(conn, None)?
                .into_iter()
                .find(|meta| meta.source_origin == "bundled")
                .ok_or(error)?;
            let raw = load_pack_rules(conn, &latest)?;
            let rules: RulesV1 = serde_json::from_value(raw)?;
            Ok(TaxRules {
                pack_id: latest.pack_id,
                source: "projected".into(),
                provisional: Vec::new(),
                rules,
            })
        }
        Err(error) => Err(error),
    }
}

fn select_profile(conn: &Connection, id: Option<i64>) -> CoreResult<Option<BusinessProfile>> {
    if let Some(id) = id {
        if id <= 0 {
            return Err(CoreError::validation(
                "profileId は正の整数で指定してください",
            ));
        }
        return get_profile(conn, id)?
            .map(Some)
            .ok_or_else(|| CoreError::not_found("事業プロフィールが見つかりません"));
    }
    Ok(list_profiles(conn)?.into_iter().next())
}

#[derive(Default)]
struct Warnings {
    gross_derived: bool,
    partial_refund: bool,
    missing_date: bool,
    ambiguous_registration_month: bool,
    cap_undetermined: bool,
    inconsistent_purchase_tax: bool,
}

struct TaxPeriod {
    data_start: String,
    data_end: String,
    year_start: String,
    next_year: String,
    taxable_from: String,
    registration_cutoff: Option<String>,
}

impl TaxPeriod {
    fn resolve(
        data_year: i32,
        year: i32,
        registration: Option<&str>,
        became_taxable: Option<bool>,
    ) -> Self {
        let year_start = format!("{year}-01-01");
        let next_year = format!("{}-01-01", year + 1);
        let registration_cutoff =
            registration.filter(|day| became_taxable != Some(false) && *day < next_year.as_str());
        let taxable_from = registration_cutoff
            .filter(|day| *day >= year_start.as_str())
            .unwrap_or(&year_start)
            .to_owned();
        Self {
            data_start: format!("{data_year}-01"),
            data_end: format!("{}-01", data_year + 1),
            year_start,
            registration_cutoff: registration_cutoff.map(str::to_owned),
            next_year,
            taxable_from,
        }
    }

    fn redated(&self, date: &str) -> String {
        // Moving a leap day to the following year always lands in a common year.
        let suffix = if &date[4..] == "-02-29" {
            "-02-28"
        } else {
            &date[4..]
        };
        format!("{}{suffix}", &self.year_start[..4])
    }

    fn ledger_date(&self, value: &str, warnings: &mut Warnings) -> Option<String> {
        let legacy_month = value.len() == 7;
        let date = if legacy_month {
            format!("{value}-01")
        } else if let Some(prefix) = value.get(..10) {
            prefix.to_owned()
        } else {
            warnings.missing_date = true;
            return None;
        };
        if validate_exact_iso_date(&date).is_err() {
            warnings.missing_date = true;
            return None;
        }
        let date = if self.data_start[..4] == self.year_start[..4] {
            date
        } else {
            self.redated(&date)
        };
        if legacy_month && date < self.taxable_from && self.taxable_from.starts_with(&date[..7]) {
            warnings.ambiguous_registration_month = true;
        }
        (date >= self.taxable_from && date < self.next_year).then_some(date)
    }
}

#[derive(Default)]
struct GrossSales {
    standard: i128,
    reduced: i128,
    exempt: i128,
}

fn sales_amounts(
    conn: &Connection,
    period: &TaxPeriod,
    rules: &ConsumptionTaxRules,
    warnings: &mut Warnings,
) -> CoreResult<SalesAmounts> {
    let mut stmt = conn.prepare(
        "SELECT o.ordered_at, o.subtotal_tax_included, o.tax_amount, o.refund_status,
           (SELECT tax_rate_summary FROM invoices WHERE order_id = o.id ORDER BY id DESC LIMIT 1),
           o.id
         FROM orders o WHERE o.ordered_at >= ?1 AND o.ordered_at < ?2
           AND o.payment_status <> 'cancelled' AND o.refund_status <> 'refunded' ORDER BY o.id",
    )?;
    let mut rows = stmt.query(params![&period.data_start, &period.data_end])?;
    let mut gross = GrossSales::default();
    let mut pending_partial = BTreeSet::<i64>::new();
    while let Some(row) = rows.next()? {
        let dated: String = row.get(0)?;
        if period.ledger_date(&dated, warnings).is_none() {
            continue;
        }
        let subtotal: i64 = row.get(1)?;
        let tax: Option<i64> = row.get(2)?;
        let refund: String = row.get(3)?;
        let invoice_summary: Option<String> = row.get(4)?;
        if refund == "partial" {
            pending_partial.insert(row.get(5)?);
        }
        let split = split_sale(subtotal, tax, invoice_summary.as_deref(), rules, warnings);
        gross.standard += i128::from(split.0);
        gross.reduced += i128::from(split.1);
        gross.exempt += i128::from(split.2);
    }

    // Select orders by refund date, but keep earlier events in refunds() so
    // the first delta in this period uses the previous cumulative balance.
    let mut returns = [0i128; 3];
    let mut stmt = conn.prepare(
        "SELECT o.id, o.ordered_at, o.subtotal_tax_included, o.tax_amount,
           (SELECT tax_rate_summary FROM invoices WHERE order_id = o.id ORDER BY id DESC LIMIT 1)
         FROM orders o WHERE o.payment_status <> 'cancelled' AND o.refund_status <> 'refunded'
           AND o.ordered_at < ?2 AND o.id IN (
             SELECT order_id FROM order_receivable_events WHERE kind='refund'
               AND effective_on >= ?1 AND effective_on < ?2
           )",
    )?;
    let mut rows = stmt.query(params![&period.data_start, &period.data_end])?;
    while let Some(row) = rows.next()? {
        let order: i64 = row.get(0)?;
        let dated: String = row.get(1)?;
        if dated < period.data_start {
            if period
                .registration_cutoff
                .as_ref()
                .is_some_and(|day| dated < *day)
            {
                continue;
            }
        } else if period.ledger_date(&dated, warnings).is_none() {
            continue;
        }
        let summary: Option<String> = row.get(4)?;
        let rates = refund_rates(conn, order, row.get(2)?, row.get(3)?, summary.as_deref())?;
        let partial = pending_partial.contains(&order);
        for event in super::credit_notes::refunds(conn, order)? {
            if event.date < period.data_start
                || event.date >= period.data_end
                || period.ledger_date(&event.date, warnings).is_none()
            {
                continue;
            }
            let Some(amount) = event.amount() else {
                warnings.partial_refund |= partial;
                continue;
            };
            if amount <= 0 {
                continue;
            }
            pending_partial.remove(&order);
            let allocation = match rates {
                [true, false] => Some([amount, 0]),
                [false, true] => Some([0, amount]),
                [true, true] => event.allocation(),
                _ => None,
            };
            if let Some([standard, reduced]) = allocation {
                returns[0] += i128::from(standard);
                returns[1] += i128::from(reduced);
            } else {
                returns[2] += i128::from(amount);
            }
        }
    }
    warnings.partial_refund |= !pending_partial.is_empty();
    let standard = yen_total(gross.standard)?;
    let reduced = yen_total(gross.reduced)?;
    let exempt = yen_total(gross.exempt)?;
    let taxable_base_standard = taxable_sales_base(standard, rules.standard_rate_bps)?;
    let taxable_base_reduced = taxable_sales_base(reduced, rules.reduced_rate_bps)?;
    let national_output_tax = yen_total(
        i128::from(national_tax_for_base(
            taxable_base_standard,
            rules.standard_rate_bps,
        )) + i128::from(national_tax_for_base(
            taxable_base_reduced,
            rules.reduced_rate_bps,
        )),
    )?;
    let returns_standard = yen_total(returns[0])?;
    let returns_reduced = yen_total(returns[1])?;
    let national_return_tax =
        crate::util::money::national_return_tax(returns_standard, returns_reduced);
    Ok(SalesAmounts {
        returns_standard,
        returns_reduced,
        returns_unallocated: yen_total(returns[2])?,
        national_return_tax,
        national_output_tax_after_returns: national_output_tax - national_return_tax,
        gross_standard: standard,
        gross_reduced: reduced,
        gross_exempt: exempt,
        taxable_base_standard,
        taxable_base_reduced,
        national_output_tax,
    })
}

// A subtotal-only sale needs explicit evidence for a deduction. The fallback
// standard rate used to estimate gross sales is insufficient on its own.
fn refund_rates(
    conn: &Connection,
    order: i64,
    gross: i64,
    tax: Option<i64>,
    summary: Option<&str>,
) -> CoreResult<[bool; 2]> {
    if let Some(invoice) = super::invoice_view::build_invoice_view(conn, order)? {
        if !invoice.items.is_empty() {
            return Ok(super::credit_notes::rate_limits(&invoice).map(|limit| limit > 0));
        }
    }
    if let Some(amounts) = summary.and_then(invoice_tax_amounts) {
        return Ok([amounts.contains_key(&10), amounts.contains_key(&8)]);
    }
    let matches = [10, 8].map(|rate| {
        tax.is_some_and(|t| t > 0 && t == tax_from_inclusive_percent(gross, rate, RoundMode::Floor))
    });
    Ok(if matches == [true, true] {
        [false, false]
    } else {
        matches
    })
}

fn taxable_sales_base(gross: i64, rate_bps: i64) -> CoreResult<i64> {
    let base = i128::from(gross) * BPS_DENOM / (BPS_DENOM + i128::from(rate_bps));
    Ok(floor_to_unit(yen_total(base)?, 1000))
}

fn national_tax_for_base(base: i64, rate_bps: i64) -> i64 {
    div_round(
        i128::from(base) * i128::from(rate_bps) * i128::from(NATIONAL_SHARE_BPS),
        BPS_DENOM * BPS_DENOM,
        RoundMode::Floor,
    )
}

fn normalized_sale_rate(key: &str) -> Option<u8> {
    match key.trim() {
        "10" | "10%" | "standard" => Some(10),
        "8" | "8%" | "reduced" => Some(8),
        "0" | "0%" | "tax_exempt" | "non_taxable" => Some(0),
        _ => None,
    }
}

fn invoice_tax_amounts(summary: &str) -> Option<BTreeMap<u8, i64>> {
    let raw: BTreeMap<String, i64> = serde_json::from_str(summary).ok()?;
    let mut result = BTreeMap::new();
    for (key, amount) in raw {
        let rate = normalized_sale_rate(&key)?;
        if amount < 0 || result.insert(rate, amount).is_some() {
            return None;
        }
    }
    (!result.is_empty()).then_some(result)
}

fn gross_range_for_tax(tax: i64, rate_bps: i64) -> Option<(i128, i128)> {
    if rate_bps == 0 {
        return None;
    }
    let rate = i128::from(rate_bps);
    let gross_factor = BPS_DENOM + rate;
    let minimum = (i128::from(tax) * gross_factor + rate - 1) / rate;
    let maximum = ((i128::from(tax) + 1) * gross_factor - 1) / rate;
    Some((minimum, maximum))
}

fn split_sale(
    gross: i64,
    tax: Option<i64>,
    summary: Option<&str>,
    rules: &ConsumptionTaxRules,
    warnings: &mut Warnings,
) -> (i64, i64, i64) {
    let gross = gross.max(0);
    if let Some(amounts) = summary.and_then(invoice_tax_amounts) {
        if amounts.len() == 1 {
            return match amounts.first_key_value().map(|(rate, _)| *rate) {
                Some(8) => (0, gross, 0),
                Some(0) => (0, 0, gross),
                _ => (gross, 0, 0),
            };
        }
        warnings.gross_derived = true;
        let inferred = |rate: u8, bps: i64, maximum: i64| {
            let amount = amounts.get(&rate).copied().unwrap_or_default();
            if bps == 0 {
                return 0;
            }
            let numerator = i128::from(amount) * (BPS_DENOM + i128::from(bps));
            let (denom, limit) = (i128::from(bps), i128::from(maximum));
            let rounded = (numerator + denom / 2) / denom;
            rounded.min(limit) as i64
        };
        let mut reduced = inferred(8, rules.reduced_rate_bps, gross);
        if !amounts.contains_key(&0) {
            if let (Some(standard_range), Some(reduced_range)) = (
                amounts
                    .get(&10)
                    .and_then(|&tax| gross_range_for_tax(tax, rules.standard_rate_bps)),
                amounts
                    .get(&8)
                    .and_then(|&tax| gross_range_for_tax(tax, rules.reduced_rate_bps)),
            ) {
                let total = i128::from(gross);
                let minimum = (total - standard_range.1).max(reduced_range.0).max(0);
                let maximum = (total - standard_range.0).min(reduced_range.1).min(total);
                // Prefer a split compatible with both recorded taxes under normal floor rounding.
                if minimum <= maximum {
                    reduced = i128::from(reduced).clamp(minimum, maximum) as i64;
                }
            }
        }
        let remaining = gross - reduced;
        let standard = if amounts.contains_key(&0) {
            inferred(10, rules.standard_rate_bps, remaining)
        } else {
            remaining
        };
        return (standard, reduced, remaining - standard);
    }
    warnings.gross_derived |= gross > 0;
    let tax_at = |bps: i64| i128::from(gross) * i128::from(bps) / (BPS_DENOM + i128::from(bps));
    match tax {
        Some(0) => (0, 0, gross),
        Some(value)
            if i128::from(value) == tax_at(rules.reduced_rate_bps)
                && i128::from(value) != tax_at(rules.standard_rate_bps) =>
        {
            (0, gross, 0)
        }
        _ => (gross, 0, 0),
    }
}

#[derive(Default)]
struct Credits {
    qualified_business_tax: i128,
    pre_invoice_gross_by_tax_rate: BTreeMap<i64, i128>,
    transitional: i128,
    by_rate: BTreeMap<i64, (i128, i128)>,
}

struct PurchaseRow {
    id: i64,
    date: String,
    vendor: Option<String>,
    invoice_number: Option<String>,
    status: String,
    gross: i64,
    tax: Option<i64>,
    rate_bps: i64,
    business_use_bps: i64,
}

impl PurchaseRow {
    fn registration(&self) -> Option<&str> {
        self.invoice_number
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn supplier_name(&self) -> Option<String> {
        self.vendor
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
    }

    fn supplier_key(&self, registrations: &BTreeMap<String, Option<&str>>) -> Option<String> {
        if let Some(number) = self.registration() {
            return Some(format!("registration:{number}"));
        }
        let name = self.supplier_name()?;
        match registrations.get(&name) {
            Some(Some(number)) => Some(format!("registration:{number}")),
            // A shared name does not identify the supplier of a row without a number.
            Some(None) => None,
            None => Some(format!("name:{name}")),
        }
    }
}

fn supplier_cap(rules: &ConsumptionTaxRules, beginning: &str) -> Option<i64> {
    rules
        .transitional_supplier_annual_caps
        .iter()
        .filter(|cap| cap.period_starting_from.as_str() <= beginning)
        .max_by_key(|cap| cap.period_starting_from.as_str())
        .map(|cap| cap.cap_yen)
}

pub(crate) fn transition_rate(rules: &ConsumptionTaxRules, date: &str) -> i64 {
    rules
        .invoice_transitional_schedule
        .iter()
        .find(|rule| {
            rule.effective_from.as_str() <= date
                && rule
                    .effective_until
                    .as_deref()
                    .is_none_or(|end| date <= end)
        })
        .map_or(0, |rule| rule.rate_bps)
}

fn capped_gross(
    supplier: Option<String>,
    business_gross: i64,
    cap: Option<i64>,
    cumulative: &mut BTreeMap<String, i128>,
    warnings: &mut Warnings,
) -> i64 {
    let Some(cap) = cap else {
        return business_gross;
    };
    let Some(supplier) = supplier else {
        warnings.cap_undetermined = true;
        return business_gross;
    };
    let cap = i128::from(cap);
    let balance = cumulative.entry(supplier).or_default();
    let before = (*balance).clamp(0, cap);
    *balance += i128::from(business_gross);
    // A refund releases eligible purchase balance only after the portion above the cap.
    ((*balance).clamp(0, cap) - before) as i64
}

fn transitional_national_credit(gross: i128, tax_bps: i64, credit_bps: i64) -> i128 {
    // The NTA ledger method applies the national rate and transition rate before rounding to yen.
    let rate = i128::from(tax_bps);
    gross * rate * i128::from(NATIONAL_SHARE_BPS) * i128::from(credit_bps)
        / ((BPS_DENOM + rate) * BPS_DENOM * BPS_DENOM)
}

fn purchase_credits(
    conn: &Connection,
    period: &TaxPeriod,
    rules: &ConsumptionTaxRules,
    cap: Option<i64>,
    warnings: &mut Warnings,
) -> CoreResult<Credits> {
    let mut stmt = conn.prepare(
        "SELECT spent_at, vendor, supplier_invoice_no, invoice_status, amount_tax_included, tax_amount,
                tax_rate_bps, business_use_ratio_bps, id
         FROM expenses WHERE spent_at >= ?1 AND spent_at < ?2 ORDER BY spent_at, id",
    )?;
    let purchases = stmt.query_map(params![&period.data_start, &period.data_end], |row| {
        Ok(PurchaseRow {
            id: row.get(8)?,
            date: row.get(0)?,
            vendor: row.get(1)?,
            invoice_number: row.get(2)?,
            status: row.get(3)?,
            gross: row.get(4)?,
            tax: row.get(5)?,
            rate_bps: row.get(6)?,
            business_use_bps: row.get(7)?,
        })
    })?;
    let mut purchases = purchases.collect::<Result<Vec<_>, _>>()?;
    if period.data_start[..4] != period.year_start[..4] {
        // Match ORDER BY spent_at, id after redating, even when Feb 28/29 coalesce.
        purchases.sort_by_cached_key(|p| {
            let date = match p.date.get(..10) {
                Some(day) if validate_exact_iso_date(day).is_ok() => {
                    let mut date = period.redated(day);
                    date.push_str(&p.date[10..]);
                    date
                }
                None if p.date.len() == 7 && p.date.is_char_boundary(4) => period.redated(&p.date),
                _ => p.date.clone(),
            };
            (date, p.id)
        });
    }
    let mut registrations = BTreeMap::new();
    if cap.is_some() {
        for purchase in &purchases {
            if let (Some(name), Some(number)) = (purchase.supplier_name(), purchase.registration())
            {
                registrations
                    .entry(name)
                    .and_modify(|known| {
                        if *known != Some(number) {
                            *known = None;
                        }
                    })
                    .or_insert(Some(number));
            }
        }
    }
    let mut cumulative = BTreeMap::new();
    let mut credits = Credits::default();
    for purchase in &purchases {
        let Some(date) = period.ledger_date(&purchase.date, warnings) else {
            continue;
        };
        if purchase.status == "tax_exempt_or_out_of_scope" || purchase.rate_bps == 0 {
            continue;
        }
        if date.as_str() < INVOICE_SYSTEM_START {
            let business_gross =
                apply_bps(purchase.gross, purchase.business_use_bps, RoundMode::Floor)?;
            *credits
                .pre_invoice_gross_by_tax_rate
                .entry(purchase.rate_bps)
                .or_default() += i128::from(business_gross);
        } else if purchase.status == "qualified" {
            let raw_tax = if purchase.tax.is_none() && purchase.gross < 0 {
                tax_from_inclusive_percent(purchase.gross, purchase.rate_bps / 100, RoundMode::Ceil)
            } else {
                raw_expense_tax(
                    purchase.gross,
                    &purchase.status,
                    purchase.tax,
                    purchase.rate_bps,
                )
            };
            if raw_tax.unsigned_abs() > purchase.gross.unsigned_abs()
                || (raw_tax != 0 && raw_tax.signum() != purchase.gross.signum())
            {
                warnings.inconsistent_purchase_tax = true;
                continue;
            }
            let business_tax = apply_bps(raw_tax, purchase.business_use_bps, RoundMode::Floor)?;
            credits.qualified_business_tax += i128::from(business_tax);
        } else if purchase.status == "non_qualified" {
            let rate = transition_rate(rules, &date);
            let business_gross =
                apply_bps(purchase.gross, purchase.business_use_bps, RoundMode::Floor)?;
            let eligible_gross = if rate == 0 || business_gross == 0 {
                0
            } else {
                capped_gross(
                    purchase.supplier_key(&registrations),
                    business_gross,
                    cap,
                    &mut cumulative,
                    warnings,
                )
            };
            let credit =
                transitional_national_credit(i128::from(eligible_gross), purchase.rate_bps, rate);
            credits.transitional += credit;
            let row = credits.by_rate.entry(rate).or_default();
            row.0 += i128::from(eligible_gross);
            row.1 += credit;
        }
    }
    Ok(credits)
}

fn rounded_amount(unrounded_national_tax: i64) -> CoreResult<TaxAmount> {
    let (national_tax, local_tax) = if unrounded_national_tax < 0 {
        let magnitude = i128::from(unrounded_national_tax.unsigned_abs());
        // NTA administrative guideline 2(3) applies the national 1-yen minimum to local refunds.
        // https://www.nta.go.jp/law/jimu-unei/shozei/000703/01.htm
        let local = ((magnitude * 22) / 78).max(1);
        (unrounded_national_tax, yen_total(-local)?)
    } else {
        let national = floor_to_unit(unrounded_national_tax, 100);
        let local = div_round(i128::from(national) * 22, 78, RoundMode::Floor);
        (national, floor_to_unit(local, 100))
    };
    Ok(TaxAmount {
        unrounded_national_tax,
        national_tax,
        local_tax,
        total_tax: yen_total(i128::from(national_tax) + i128::from(local_tax))?,
    })
}

fn simplified(
    rules: &ConsumptionTaxRules,
    sale_tax: i64,
    business_class: Option<u8>,
    base_period_sales: Option<i64>,
) -> CoreResult<ComparedMethod> {
    let rate =
        business_class.map(|class| rules.simplified_deemed_purchase_bps[usize::from(class - 1)]);
    let potentially_eligible = business_class.is_some()
        && base_period_sales.is_some_and(|sales| sales <= rules.simplified_sales_limit);
    let mut conditions = Vec::new();
    if business_class.is_none() {
        conditions.push("簡易課税の事業区分を指定してください。");
    }
    match base_period_sales {
        None => conditions.push("基準期間の課税売上高が未設定です。"),
        Some(sales) if sales > rules.simplified_sales_limit => {
            conditions.push("基準期間の課税売上高がルールパックの上限を超えています。")
        }
        _ => {}
    }
    if potentially_eligible {
        conditions
            .push("簡易課税制度選択届出書は原則として適用年分の前年12月31日までに提出します。");
        conditions.push(SIMPLIFIED_ELECTION_GUIDANCE);
    }
    let amount = rate
        .map(|bps| amount_after_deemed_credit(sale_tax, bps))
        .transpose()?;
    Ok(ComparedMethod {
        potentially_eligible,
        conditions,
        deemed_purchase_bps: rate,
        tax_burden_bps: None,
        amount,
    })
}

fn amount_after_deemed_credit(sale_tax: i64, credit_bps: i64) -> CoreResult<TaxAmount> {
    let credit = apply_bps(sale_tax, credit_bps, RoundMode::Floor)?;
    rounded_amount(sale_tax - credit)
}

fn special_method(
    special: &ConsumptionSpecial,
    year: i32,
    period: &TaxPeriod,
    sale_tax: i64,
    profile: Option<&BusinessProfile>,
    basis: Option<i64>,
    became_taxable: Option<bool>,
) -> CoreResult<ComparedMethod> {
    let in_window = (special.sole_proprietor_first_fiscal_year
        ..=special.sole_proprietor_final_fiscal_year)
        .contains(&year)
        && special.effective_from < period.next_year
        && special.effective_until >= period.year_start;
    let registered = profile
        .and_then(|profile| profile.tax.invoice_registered_on.as_deref())
        .is_some_and(|date| date >= INVOICE_SYSTEM_START && date < period.next_year.as_str());
    let potentially_eligible = in_window
        && registered
        && became_taxable != Some(false)
        && basis.is_some_and(|sales| sales <= special.base_period_sales_limit);
    let mut conditions = Vec::new();
    if !in_window {
        conditions.push("この年分には特例を利用できません。");
    } else {
        if !registered {
            conditions.push("対象のインボイス登録日を確認してください。");
        }
        if became_taxable != Some(true) {
            conditions.push(if became_taxable == Some(false) {
                "登録前から課税事業者の場合、この特例は利用できません。"
            } else {
                "インボイス登録が理由で免税事業者から課税事業者になったことを確認してください。"
            });
        }
        match basis {
            None => conditions.push("基準期間の課税売上高が未設定です。"),
            Some(sales) if sales > special.base_period_sales_limit => {
                conditions.push("基準期間の課税売上高が特例の上限を超えています。")
            }
            _ => {}
        }
        if profile.is_some_and(|profile| profile.tax.was_taxable_in_base_period) {
            conditions.push(
                "基準期間の課税履歴があります。インボイス登録前の課税関係を確認してください。",
            );
        }
        if potentially_eligible {
            conditions.push(
                "特定期間の売上高、資産取得、課税期間の特例などの適用除外要件も確認してください。",
            );
        }
    }
    let amount = in_window
        .then(|| amount_after_deemed_credit(sale_tax, BPS_DENOM as i64 - special.tax_burden_bps))
        .transpose()?;
    Ok(ComparedMethod {
        potentially_eligible,
        conditions,
        deemed_purchase_bps: None,
        tax_burden_bps: Some(special.tax_burden_bps),
        amount,
    })
}

pub fn compare(
    conn: &mut Connection,
    year: i32,
    options: InvoiceOptions,
) -> CoreResult<InvoiceComparison> {
    valid_year(year)?;
    validate_options(&options)?;
    let tx = conn.transaction()?;
    let tax = resolve_consumption_rules(&tx, year, false)?;
    let result = compare_in_tx(&tx, year, year, options, &tax)?;
    tx.commit()?;
    Ok(result)
}

fn validate_options(options: &InvoiceOptions) -> CoreResult<()> {
    if options
        .business_class
        .is_some_and(|kind| !(1..=6).contains(&kind))
    {
        return Err(CoreError::validation(
            "businessClass は1〜6の整数で指定してください",
        ));
    }
    if options
        .base_period_taxable_sales
        .is_some_and(|amount| amount < 0)
    {
        return Err(CoreError::validation(
            "基準期間の課税売上高は0円以上で指定してください",
        ));
    }
    Ok(())
}

pub(super) fn annual_comparison(
    conn: &Connection,
    year: i32,
) -> CoreResult<(InvoiceComparison, TaxRules)> {
    let tax = resolve_consumption_rules(conn, year, true)?;
    let comparison = compare_in_tx(conn, year, year, InvoiceOptions::default(), &tax)?;
    Ok((comparison, tax))
}

fn compare_in_tx(
    conn: &Connection,
    data_year: i32,
    year: i32,
    options: InvoiceOptions,
    tax: &TaxRules,
) -> CoreResult<InvoiceComparison> {
    let rules = &tax.rules.consumption_tax;
    let profile = select_profile(conn, options.profile_id)?;
    let profile = profile.as_ref();
    let registration = profile.and_then(|profile| profile.tax.invoice_registered_on.as_deref());
    let period = TaxPeriod::resolve(
        data_year,
        year,
        registration,
        options.became_taxable_via_invoice,
    );
    let business_class = options.business_class.or_else(|| {
        profile
            .and_then(|profile| profile.tax.simplified_business_class)
            .and_then(|class| u8::try_from(class).ok())
            .filter(|class| (1..=6).contains(class))
    });
    let base_period_taxable_sales = options.base_period_taxable_sales.or_else(|| {
        // Earlier profiles defaulted this column to zero without recording whether it was entered.
        profile
            .map(|profile| profile.tax.base_period_taxable_sales)
            .filter(|&amount| amount > 0)
    });
    let mut flags = Warnings::default();
    let sales = sales_amounts(conn, &period, rules, &mut flags)?;
    let cap = supplier_cap(rules, &period.year_start);
    let credits = purchase_credits(conn, &period, rules, cap, &mut flags)?;
    let qualified_credit =
        credits.qualified_business_tax * i128::from(NATIONAL_SHARE_BPS) / BPS_DENOM;
    let pre_invoice_credit: i128 = credits
        .pre_invoice_gross_by_tax_rate
        .iter()
        .map(|(&rate, &gross)| transitional_national_credit(gross, rate, BPS_DENOM as i64))
        .sum();
    let input_credit = pre_invoice_credit + qualified_credit + credits.transitional;
    let general = GeneralMethod {
        input_credit_national: yen_total(input_credit)?,
        qualified_credit_national: yen_total(qualified_credit)?,
        pre_invoice_credit_national: yen_total(pre_invoice_credit)?,
        transitional_credit_national: yen_total(credits.transitional)?,
        amount: rounded_amount(yen_total(
            i128::from(sales.national_output_tax_after_returns) - input_credit,
        )?)?,
    };
    let simplified = simplified(
        rules,
        sales.national_output_tax_after_returns,
        business_class,
        base_period_taxable_sales,
    )?;
    let two_tenths = special_method(
        &rules.two_tenths_special,
        year,
        &period,
        sales.national_output_tax_after_returns,
        profile,
        base_period_taxable_sales,
        options.became_taxable_via_invoice,
    )?;
    let three_tenths = special_method(
        &rules.three_tenths_special,
        year,
        &period,
        sales.national_output_tax_after_returns,
        profile,
        base_period_taxable_sales,
        options.became_taxable_via_invoice,
    )?;
    let transition_credits = credits
        .by_rate
        .into_iter()
        .rev()
        .map(|(rate_bps, (gross, credit))| {
            Ok(TransitionCredit {
                rate_bps,
                eligible_gross: yen_total(gross)?,
                credited_national_tax: yen_total(credit)?,
            })
        })
        .collect::<CoreResult<Vec<_>>>()?;
    let projected = tax.source == "projected";
    let mut warnings = Vec::new();
    if projected {
        warnings.push(
            "対象年分のルールパックがないため、公開済みの消費税のスケジュールを使った投影です。",
        );
    }
    if (2027..=2029).contains(&year) {
        warnings.push("2027年4月〜2029年3月を対象とする飲食料品の臨時税率引下げ案と関連する簡易課税特例案は試算の対象外です。");
    }
    if base_period_taxable_sales.is_some() && options.base_period_taxable_sales.is_none() {
        warnings.push("基準期間の課税売上高にはプロフィールの登録額を使っています。この年分に対応する金額を確認してください。");
    }
    if period.taxable_from != period.year_start {
        warnings
            .push("インボイス登録で課税事業者になった前提で、登録日以降の取引を集計しています。");
    }
    if flags.ambiguous_registration_month {
        warnings.push("登録月で日付が未入力の取引は、登録日より前か後か判定できないため集計から外しています。");
    }
    if flags.missing_date {
        warnings.push("有効な取引日を確認できない記録は集計から外しています。");
    }
    if flags.gross_derived {
        warnings.push("税込売上の税率別内訳が一部未確定です。請求書の税額内訳や登録税額で推定し、税率を判定できない売上は標準税率で試算しています。");
    }
    if sales.returns_unallocated > 0 {
        warnings.push("refund_rate_unallocated");
    }
    if sales.national_output_tax_after_returns < 0 {
        warnings.push("returns_exceed_output_tax");
    }
    if flags.partial_refund {
        warnings.push("部分返金の受注は、返金額の記録欄がないため返金前の金額で集計しています。");
    }
    if flags.cap_undetermined {
        warnings.push("相手先名や登録番号が不明な仕入れがあり、相手先別上限を確定できません。該当する控除額は上限未適用の見込みです。");
    }
    if flags.inconsistent_purchase_tax {
        warnings.push("税込金額と税額の符号や金額が整合しない仕入れを控除計算から外しています。");
    }
    Ok(InvoiceComparison {
        year, rule_pack_id: tax.pack_id.clone(), rule_source: tax.source.clone(),
        projected_rule_source: projected.then(|| tax.pack_id.clone()), taxable_from: period.taxable_from,
        business_class, base_period_taxable_sales, supplier_cap_yen: cap,
        cap_undetermined: flags.cap_undetermined, gross_derivation_warning: flags.gross_derived,
        sales, general, simplified, two_tenths, three_tenths, transition_credits, warnings,
        disclaimer: "登録された取引とルールパックに基づく試算です。実際の申告では適用要件と帳簿・請求書を確認してください。",
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MethodEstimate {
    potentially_eligible: bool,
    total_tax: Option<i64>,
}

impl InvoiceComparison {
    fn estimates(&self) -> [MethodEstimate; 4] {
        let estimate = |m: &ComparedMethod| MethodEstimate {
            potentially_eligible: m.potentially_eligible,
            total_tax: m.amount.as_ref().map(|a| a.total_tax),
        };
        [
            MethodEstimate {
                potentially_eligible: true,
                total_tax: Some(self.general.amount.total_tax),
            },
            estimate(&self.simplified),
            estimate(&self.two_tenths),
            estimate(&self.three_tenths),
        ]
    }
}

pub(crate) fn year_transition(
    conn: &mut Connection,
    from_year: Option<i32>,
    options: InvoiceOptions,
    from_sales: Option<i64>,
) -> CoreResult<Value> {
    let tx = conn.transaction()?;
    let from = match from_year {
        Some(year) => year,
        None => list_packs(&tx, None)?
            .into_iter()
            .filter(|p| p.is_active)
            .map(|p| p.fiscal_year - 1)
            .max()
            .filter(|y| (2000..=2099).contains(y))
            .ok_or_else(|| CoreError::not_found("ルールパックが未収録です"))?,
    };
    let to = from + 1;
    let current_options = InvoiceOptions {
        base_period_taxable_sales: from_sales,
        ..options
    };
    validate_options(&options)?;
    validate_options(&current_options)?;
    let current = compare_in_tx(
        &tx,
        from,
        from,
        current_options,
        &resolve_consumption_rules(&tx, from, true)?,
    )?;
    let mut tax = resolve_consumption_rules(&tx, to, true)?;
    let projected = compare_in_tx(&tx, from, to, options, &tax)?;
    tx.commit()?;

    let mut methods = Vec::new();
    let mut lowest = None;
    for ((method, before), after) in ["general", "simplified", "two_tenths", "three_tenths"]
        .into_iter()
        .zip(current.estimates())
        .zip(projected.estimates())
    {
        let delta = after
            .total_tax
            .zip(before.total_tax)
            .map(|(a, b)| yen_total(i128::from(a) - i128::from(b)))
            .transpose()?;
        if let Some(amount) = after.total_tax.filter(|_| after.potentially_eligible) {
            if lowest.is_none_or(|(_, best)| amount < best) {
                lowest = Some((method, amount));
            }
        }
        methods.push(json!({"method":method,"from":before,"to":after,"deltaTotalTax":delta}));
    }
    let range = format!("{from}-01-01")..=format!("{to}-12-31");
    tax.rules.transitions.retain(|t| range.contains(&t.date));
    tax.rules.transitions.sort_by(|a, b| a.date.cmp(&b.date));
    let mut warnings = vec![format!(
        "{from}年の実績を{to}年の日付に読み替えた試算です。{to}年の実際の取引とは異なります。"
    )];
    warnings.extend(projected.warnings.iter().map(|w| w.to_string()));
    warnings.extend(tax.provisional.iter().map(ProvisionalView::warning));
    Ok(json!({
        "fromYear":from, "toYear":to, "current":current, "projected":projected,
        "methods":methods, "lowestEstimate":lowest.map(|(method,total)| json!({"method":method,"totalTax":total})),
        "simplifiedElection":{
            "appliesToYear":to, "principleDueDate":format!("{from}-12-31"),
            "principle":"簡易課税制度選択届出書は原則として適用年分の前年12月31日までに提出します。",
            "transitionalGuidance":SIMPLIFIED_ELECTION_GUIDANCE,
            "sourceId":"S17","basis":"guidance","requiresConfirmation":true
        },
        "transitions":tax.rules.transitions,"provisional":tax.provisional,
        "warnings":warnings,"disclaimer":projected.disclaimer
    }))
}
