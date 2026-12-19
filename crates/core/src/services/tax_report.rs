use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::services::apportionment::yen_total;
use crate::services::expenses::list_expenses;
use crate::services::sales::{list_orders, Order};
use crate::util::csv::{serialize_csv, CsvRow};
use crate::util::dates::year_month;
use crate::util::money::{div_round, RoundMode};

const CSV_COLUMNS: &[&str] = &[
    "year",
    "month",
    "item",
    "channel",
    "taxCategory",
    "category",
    "amountTaxIncluded",
    "taxAmount",
    "count",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnualReportTotals {
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub withholding_tax: i64,
    pub expense_tax_included: i64,
    pub gross_profit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SalesChannelSummary {
    pub channel: String,
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub order_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SalesTaxCategorySummary {
    pub tax_category: String,
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub order_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SalesChannelTaxSummary {
    pub channel: String,
    pub tax_category: String,
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub order_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseCategorySummary {
    pub category: String,
    pub amount_tax_included: i64,
    pub tax_amount: i64,
    pub expense_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnualReportMonth {
    pub month: String,
    pub sales_tax_included: i64,
    pub tax_amount: i64,
    pub withholding_tax: i64,
    pub expense_tax_included: i64,
    pub gross_profit: i64,
    pub sales_by_channel: Vec<SalesChannelSummary>,
    pub sales_by_tax_category: Vec<SalesTaxCategorySummary>,
    pub sales_by_channel_and_tax_category: Vec<SalesChannelTaxSummary>,
    pub expenses_by_category: Vec<ExpenseCategorySummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnnualReport {
    pub year: Option<i32>,
    pub sales_total: i64,
    pub tax_amount_total: i64,
    pub withholding_total: i64,
    pub expense_total: i64,
    pub gross_profit: i64,
    pub totals: AnnualReportTotals,
    pub months: Vec<AnnualReportMonth>,
}

#[derive(Default)]
struct MutableMonth {
    sales_tax_included: i64,
    tax_amount: i64,
    withholding_tax: i64,
    expense_tax_included: i64,
    channels: BTreeMap<String, SalesChannelSummary>,
    tax_categories: BTreeMap<String, SalesTaxCategorySummary>,
    channel_tax: BTreeMap<(String, String), SalesChannelTaxSummary>,
    expenses: BTreeMap<String, ExpenseCategorySummary>,
}

pub fn annual_report(conn: &Connection, year: Option<i32>) -> CoreResult<AnnualReport> {
    let Some(y) = year.filter(|y| (1000..=9999).contains(y)) else {
        return Ok(empty_report(None));
    };
    let prefix = format!("{y}-");
    let mut months: BTreeMap<String, MutableMonth> = BTreeMap::new();

    for order in list_orders(conn)? {
        let month = year_month(&order.ordered_at)?;
        if !month.starts_with(&prefix) {
            continue;
        }
        let m = months.entry(month).or_default();
        let order_tax = order.tax_amount.unwrap_or(0);
        m.sales_tax_included =
            yen_total(i128::from(m.sales_tax_included) + i128::from(order.subtotal_tax_included))?;
        m.tax_amount = yen_total(i128::from(m.tax_amount) + i128::from(order_tax))?;
        m.withholding_tax = yen_total(
            i128::from(m.withholding_tax) + i128::from(order.withholding_tax.unwrap_or(0)),
        )?;

        let ch = m
            .channels
            .entry(order.channel.clone())
            .or_insert_with(|| SalesChannelSummary {
                channel: order.channel.clone(),
                sales_tax_included: 0,
                tax_amount: 0,
                order_count: 0,
            });
        ch.sales_tax_included =
            yen_total(i128::from(ch.sales_tax_included) + i128::from(order.subtotal_tax_included))?;
        ch.tax_amount = yen_total(i128::from(ch.tax_amount) + i128::from(order_tax))?;
        ch.order_count += 1;

        for (tax_cat, sales_amt, tax_amt) in tax_category_entries(&order) {
            let tc = m.tax_categories.entry(tax_cat.clone()).or_insert_with(|| {
                SalesTaxCategorySummary {
                    tax_category: tax_cat.clone(),
                    sales_tax_included: 0,
                    tax_amount: 0,
                    order_count: 0,
                }
            });
            tc.sales_tax_included =
                yen_total(i128::from(tc.sales_tax_included) + i128::from(sales_amt))?;
            tc.tax_amount = yen_total(i128::from(tc.tax_amount) + i128::from(tax_amt))?;
            tc.order_count += 1;

            let ct = m
                .channel_tax
                .entry((order.channel.clone(), tax_cat.clone()))
                .or_insert_with(|| SalesChannelTaxSummary {
                    channel: order.channel.clone(),
                    tax_category: tax_cat,
                    sales_tax_included: 0,
                    tax_amount: 0,
                    order_count: 0,
                });
            ct.sales_tax_included =
                yen_total(i128::from(ct.sales_tax_included) + i128::from(sales_amt))?;
            ct.tax_amount = yen_total(i128::from(ct.tax_amount) + i128::from(tax_amt))?;
            ct.order_count += 1;
        }
    }

    for exp in list_expenses(conn)? {
        let month = year_month(&exp.spent_at)?;
        if !month.starts_with(&prefix) {
            continue;
        }
        let m = months.entry(month).or_default();
        m.expense_tax_included =
            yen_total(i128::from(m.expense_tax_included) + i128::from(exp.amount_tax_included))?;
        let ec = m
            .expenses
            .entry(exp.category.clone())
            .or_insert_with(|| ExpenseCategorySummary {
                category: exp.category.clone(),
                amount_tax_included: 0,
                tax_amount: 0,
                expense_count: 0,
            });
        ec.amount_tax_included =
            yen_total(i128::from(ec.amount_tax_included) + i128::from(exp.amount_tax_included))?;
        ec.tax_amount =
            yen_total(i128::from(ec.tax_amount) + i128::from(exp.tax_amount.unwrap_or(0)))?;
        ec.expense_count += 1;
    }

    let mut report_months = Vec::with_capacity(months.len());
    let mut totals = AnnualReportTotals::default();
    for (month, m) in months {
        let gross =
            yen_total(i128::from(m.sales_tax_included) - i128::from(m.expense_tax_included))?;
        totals.sales_tax_included =
            yen_total(i128::from(totals.sales_tax_included) + i128::from(m.sales_tax_included))?;
        totals.tax_amount = yen_total(i128::from(totals.tax_amount) + i128::from(m.tax_amount))?;
        totals.withholding_tax =
            yen_total(i128::from(totals.withholding_tax) + i128::from(m.withholding_tax))?;
        totals.expense_tax_included = yen_total(
            i128::from(totals.expense_tax_included) + i128::from(m.expense_tax_included),
        )?;
        totals.gross_profit = yen_total(i128::from(totals.gross_profit) + i128::from(gross))?;
        report_months.push(AnnualReportMonth {
            month,
            sales_tax_included: m.sales_tax_included,
            tax_amount: m.tax_amount,
            withholding_tax: m.withholding_tax,
            expense_tax_included: m.expense_tax_included,
            gross_profit: gross,
            sales_by_channel: m.channels.into_values().collect(),
            sales_by_tax_category: m.tax_categories.into_values().collect(),
            sales_by_channel_and_tax_category: m.channel_tax.into_values().collect(),
            expenses_by_category: m.expenses.into_values().collect(),
        });
    }

    Ok(AnnualReport {
        year: Some(y),
        sales_total: totals.sales_tax_included,
        tax_amount_total: totals.tax_amount,
        withholding_total: totals.withholding_tax,
        expense_total: totals.expense_tax_included,
        gross_profit: totals.gross_profit,
        totals,
        months: report_months,
    })
}

pub fn export_annual_report_csv(conn: &Connection, year: Option<i32>) -> CoreResult<String> {
    let report = annual_report(conn, year)?;
    let year_str = report.year.map(|y| y.to_string()).unwrap_or_default();
    let mut rows: Vec<CsvRow> = Vec::new();
    for m in &report.months {
        for s in &m.sales_by_channel_and_tax_category {
            let mut r = HashMap::new();
            r.insert("year".into(), year_str.clone());
            r.insert("month".into(), m.month.clone());
            r.insert("item".into(), "sales".into());
            r.insert("channel".into(), s.channel.clone());
            r.insert("taxCategory".into(), s.tax_category.clone());
            r.insert("category".into(), String::new());
            r.insert("amountTaxIncluded".into(), s.sales_tax_included.to_string());
            r.insert("taxAmount".into(), s.tax_amount.to_string());
            r.insert("count".into(), s.order_count.to_string());
            rows.push(r);
        }
        for e in &m.expenses_by_category {
            let mut r = HashMap::new();
            r.insert("year".into(), year_str.clone());
            r.insert("month".into(), m.month.clone());
            r.insert("item".into(), "expense".into());
            r.insert("channel".into(), String::new());
            r.insert("taxCategory".into(), String::new());
            r.insert("category".into(), e.category.clone());
            r.insert(
                "amountTaxIncluded".into(),
                e.amount_tax_included.to_string(),
            );
            r.insert("taxAmount".into(), e.tax_amount.to_string());
            r.insert("count".into(), e.expense_count.to_string());
            rows.push(r);
        }
        let mut t = HashMap::new();
        t.insert("year".into(), year_str.clone());
        t.insert("month".into(), m.month.clone());
        t.insert("item".into(), "monthly_total".into());
        t.insert("channel".into(), String::new());
        t.insert("taxCategory".into(), String::new());
        t.insert("category".into(), String::new());
        t.insert(
            "amountTaxIncluded".into(),
            (m.sales_tax_included - m.expense_tax_included).to_string(),
        );
        t.insert("taxAmount".into(), m.tax_amount.to_string());
        t.insert("count".into(), String::new());
        rows.push(t);
    }
    Ok(serialize_csv(&rows, Some(CSV_COLUMNS), false))
}

fn empty_report(year: Option<i32>) -> AnnualReport {
    AnnualReport {
        year,
        sales_total: 0,
        tax_amount_total: 0,
        withholding_total: 0,
        expense_total: 0,
        gross_profit: 0,
        totals: AnnualReportTotals::default(),
        months: Vec::new(),
    }
}

fn tax_category_entries(order: &Order) -> Vec<(String, i64, i64)> {
    if let Some(ref inv) = order.invoice {
        if let Some(ref summary) = inv.tax_rate_summary {
            if let Ok(serde_json::Value::Object(map)) =
                serde_json::from_str::<serde_json::Value>(summary)
            {
                let mut entries: Vec<(String, i64)> = map
                    .into_iter()
                    .filter_map(|(k, v)| {
                        if k.trim().is_empty() {
                            return None;
                        }
                        v.as_i64().map(|n| (k, n))
                    })
                    .collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                if entries.len() == 1 {
                    let (cat, tax_amt) = entries.remove(0);
                    return vec![(cat, order.subtotal_tax_included, tax_amt)];
                } else if entries.len() > 1 {
                    let mut remaining = order.subtotal_tax_included;
                    let len = entries.len();
                    return entries
                        .into_iter()
                        .enumerate()
                        .map(|(idx, (cat, tax_amt))| {
                            let sales_amt = if idx == len - 1 {
                                remaining
                            } else {
                                let amt = match cat.parse::<i64>() {
                                    Ok(rate) if rate > 0 => div_round(
                                        (tax_amt as i128) * (100 + rate as i128),
                                        rate as i128,
                                        RoundMode::Round,
                                    ),
                                    _ => 0,
                                };
                                remaining -= amt;
                                amt
                            };
                            (cat, sales_amt, tax_amt)
                        })
                        .collect();
                }
            }
        }
    }
    let tax_amt = order.tax_amount.unwrap_or(0);
    let cat = if tax_amt > 0 { "taxable" } else { "tax_exempt" };
    vec![(cat.to_string(), order.subtotal_tax_included, tax_amt)]
}

pub fn years(conn: &Connection) -> CoreResult<Vec<i32>> {
    let mut stmt = conn.prepare(
        "SELECT y FROM (
        SELECT cast(substr(ordered_at,1,4) AS INTEGER) y FROM orders
        UNION SELECT cast(substr(spent_at,1,4) AS INTEGER) FROM expenses
        UNION SELECT cast(substr(acquisition_date,1,4) AS INTEGER) FROM fixed_assets
        UNION SELECT fiscal_year FROM deduction_records
        UNION SELECT fiscal_year FROM salary_withholding_slips
        UNION SELECT fiscal_year FROM payroll_payments
        UNION SELECT fiscal_year FROM tax_reserve_snapshots
        UNION SELECT fiscal_year FROM tax_rule_packs
    ) WHERE y BETWEEN 2000 AND 2100 ORDER BY y",
    )?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Year-end estimates, ledger amounts and source metadata must agree on one snapshot.
pub fn filing_sheet(conn: &mut Connection, year: i32) -> CoreResult<serde_json::Value> {
    crate::rules::schema::valid_year(year)?;
    let tx = conn.transaction()?;
    let result = filing_sheet_in_tx(&tx, year, None)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn filing_sheet_in_tx(
    tx: &Connection, year: i32, as_of: Option<&str>,
) -> CoreResult<serde_json::Value> {
    use super::{apportionment, invoice_tax_sim, tax_reserve};
    use serde_json::json;
    let report = annual_report(tx, Some(year))?;
    let split = apportionment::summarize(tx, year)?;
    let deductions = tax_reserve::list_deductions(tx, year)?;
    // Snapshots are cumulative. Only an explicitly entered value counts as a record.
    let paid = tax_reserve::list_snapshots(tx, year)?
        .into_iter()
        .find_map(|r| r.breakdown.pointer("/inputs/prepaymentPaid")?.as_i64());
    let options = tax_reserve::ReserveOptions {
        as_of: Some(format!("{year}-12-31")),
        prepayment_paid: paid,
        ..Default::default()
    };
    let estimate = match tax_reserve::estimate_in_tx_on(tx, year, options, as_of) {
        Ok(e) => Some(e),
        Err(crate::error::CoreError::NotFound(_)) => None,
        Err(err) => return Err(err),
    };
    let (comparison, provisional, defense) = if estimate.is_some() {
        let (comparison, tax) = invoice_tax_sim::annual_comparison(tx, year)?;
        (
            Some(comparison),
            tax.provisional,
            tax.rules.income_tax.defense_surtax_bps > 0,
        )
    } else {
        (None, Vec::new(), false)
    };
    let tax = "税額・源泉・予定納税";
    let reference = "参考・消費税方式比較";
    let income_pending = provisional.iter().any(|p| p.path.starts_with("incomeTax"));
    let consumption_pending = provisional
        .iter()
        .any(|p| p.path.starts_with("consumptionTax"));
    let fields = estimate.as_ref().map(|e| &e.exact_fields);
    let dates = {
        let mut stmt = tx.prepare(
            "SELECT id,checked_on FROM sources WHERE id IN ('S17','S18','S21','S22','S26','S27')",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()?
    };
    let mut rows = Vec::new();
    let mut add = |section: &str, label: &str, amount: Option<i64>, source: &str, status: &str| {
        let date = dates.get(source);
        let status = if amount.is_none()
            || date.is_none()
            || (status == "試算"
                && ((section == tax && income_pending)
                    || (section == reference && consumption_pending)))
        {
            "要確認"
        } else {
            status
        };
        rows.push(
            json!({"section":section,"label":label,"amount":amount.map(|v|v.to_string()),
            "sourceId":source,"checkedOn":date,"status":status}),
        );
    };
    let prep = "決算書・収支内訳書の下準備";
    add(
        prep,
        "帳簿上の経費（税込）",
        Some(report.expense_total),
        "S26",
        "転記候補",
    );
    add(
        prep,
        "家事分",
        Some(split.owner_draw_total),
        "S27",
        "転記候補",
    );
    add(
        prep,
        "按分後の事業利用分（資産計上分を含む）",
        Some(split.deductible_total),
        "S27",
        "転記候補",
    );
    add(
        prep,
        "通常経費（資産計上分・連携給与を除く）",
        fields.map(|e| e.projected_expenses),
        "S27",
        "試算",
    );
    add(
        prep,
        "減価償却費",
        fields.map(|e| e.depreciation_total),
        "S18",
        "試算",
    );
    add(
        prep,
        "専従者給与",
        fields.map(|e| e.senjusha_salary),
        "S26",
        "試算",
    );
    add(
        prep,
        "青色申告特別控除",
        fields.map(|e| e.blue_deduction_applied),
        "S22",
        "試算",
    );
    add(
        "収入",
        "帳簿上の売上（税込・返金調整前）",
        Some(report.sales_total),
        "S26",
        "要確認",
    );
    add(
        "収入",
        "事業収入（取消・全額返金を除く）",
        fields.map(|e| e.projected_revenue),
        "S26",
        "転記候補",
    );
    add(
        "収入",
        "給与収入",
        fields.map(|e| e.salary_gross),
        "S26",
        "試算",
    );
    add(
        "所得",
        "事業所得",
        fields.map(|e| e.business_income),
        "S26",
        "試算",
    );
    add(
        "所得",
        "給与所得",
        fields.map(|e| e.salary_income),
        "S26",
        "試算",
    );
    add(
        "所得",
        "所得合計",
        fields.map(|e| e.combined_income),
        "S26",
        "試算",
    );
    for d in deductions {
        add(
            "所得控除",
            &format!("{}（登録控除額）", d.label),
            d.deductible_amount,
            "S22",
            if d.certificate_received_flag {
                "転記候補"
            } else {
                "要確認"
            },
        );
    }
    add(
        "所得控除",
        "基礎控除",
        fields.map(|e| e.basic_deduction),
        "S22",
        "試算",
    );
    add(
        "所得控除",
        "所得控除合計",
        fields.map(|e| e.total_deductions),
        "S22",
        "試算",
    );
    for (label, value) in [
        ("課税所得", fields.map(|e| e.taxable_income)),
        ("所得税額", fields.map(|e| e.income_tax_before_surtax)),
        ("復興特別所得税", fields.map(|e| e.reconstruction_surtax)),
        ("防衛特別所得税", fields.map(|e| e.defense_surtax)),
        ("所得税等合計", fields.map(|e| e.income_tax_total)),
        ("源泉徴収税額", fields.map(|e| e.withholding_credit)),
        (
            "予定納税控除前の申告納税額",
            fields.map(|e| e.income_tax_assessment_before_prepayment),
        ),
    ] {
        if label == "防衛特別所得税" && !defense {
            continue;
        }
        add(tax, label, value, "S22", "試算")
    }
    add(tax, "予定納税額（通知書で確認）", None, "S21", "要確認");
    add(tax, "予定納税の納付記録（照合用）", paid, "S21", "要確認");
    add(
        tax,
        "納付見込み（納付記録ベース）",
        fields.map(|e| e.income_tax_payment_due),
        "S21",
        "試算",
    );
    add(
        tax,
        "還付見込み（納付記録ベース）",
        fields.map(|e| e.income_tax_refund),
        "S21",
        "試算",
    );
    let c = comparison.as_ref();
    add(
        reference,
        "一般課税",
        c.map(|v| v.general.amount.total_tax),
        "S17",
        "試算",
    );
    for (label, method) in [
        ("簡易課税", c.map(|v| &v.simplified)),
        ("2割特例", c.map(|v| &v.two_tenths)),
        ("3割特例", c.map(|v| &v.three_tenths)),
    ] {
        let amount = method
            .filter(|m| m.potentially_eligible)
            .and_then(|m| m.amount.as_ref())
            .map(|a| a.total_tax);
        add(
            reference,
            label,
            amount,
            "S17",
            if label == "簡易課税" {
                "試算"
            } else {
                "要確認"
            },
        );
    }
    let mut warnings = Vec::new();
    if let Some(e) = &estimate {
        warnings.extend(
            e.warnings
                .iter()
                .chain(&e.optional_module_warnings)
                .cloned(),
        );
    } else {
        warnings.push("対象年分のルールパックが未収録です。".to_owned())
    }
    if let Some(v) = c {
        warnings.extend(v.warnings.iter().map(|s| s.to_string()))
    }
    if paid.is_none() {
        warnings.push(
            "予定納税の納付記録がないため、納付・還付見込みには予定納税を反映していません。".into(),
        )
    }
    warnings.extend(provisional.iter().map(|p| p.warning()));
    Ok(
        json!({"year":year,"rulePackId":estimate.as_ref().map(|e|&e.rule_pack_id),
        "rulePackLocked":estimate.as_ref().map(|e|e.rule_pack_locked),"rows":rows,"warnings":warnings,"provisional":provisional}),
    )
}
