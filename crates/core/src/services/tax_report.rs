use std::collections::{BTreeMap, HashMap};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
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
        m.sales_tax_included += order.subtotal_tax_included;
        m.tax_amount += order_tax;
        m.withholding_tax += order.withholding_tax.unwrap_or(0);

        let ch = m
            .channels
            .entry(order.channel.clone())
            .or_insert_with(|| SalesChannelSummary {
                channel: order.channel.clone(),
                sales_tax_included: 0,
                tax_amount: 0,
                order_count: 0,
            });
        ch.sales_tax_included += order.subtotal_tax_included;
        ch.tax_amount += order_tax;
        ch.order_count += 1;

        for (tax_cat, sales_amt, tax_amt) in tax_category_entries(&order) {
            let tc = m
                .tax_categories
                .entry(tax_cat.clone())
                .or_insert_with(|| SalesTaxCategorySummary {
                    tax_category: tax_cat.clone(),
                    sales_tax_included: 0,
                    tax_amount: 0,
                    order_count: 0,
                });
            tc.sales_tax_included += sales_amt;
            tc.tax_amount += tax_amt;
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
            ct.sales_tax_included += sales_amt;
            ct.tax_amount += tax_amt;
            ct.order_count += 1;
        }
    }

    for exp in list_expenses(conn)? {
        let month = year_month(&exp.spent_at)?;
        if !month.starts_with(&prefix) {
            continue;
        }
        let m = months.entry(month).or_default();
        m.expense_tax_included += exp.amount_tax_included;
        let ec = m
            .expenses
            .entry(exp.category.clone())
            .or_insert_with(|| ExpenseCategorySummary {
                category: exp.category.clone(),
                amount_tax_included: 0,
                tax_amount: 0,
                expense_count: 0,
            });
        ec.amount_tax_included += exp.amount_tax_included;
        ec.tax_amount += exp.tax_amount.unwrap_or(0);
        ec.expense_count += 1;
    }

    let mut report_months = Vec::with_capacity(months.len());
    let mut totals = AnnualReportTotals::default();
    for (month, m) in months {
        let gross = m.sales_tax_included - m.expense_tax_included;
        totals.sales_tax_included += m.sales_tax_included;
        totals.tax_amount += m.tax_amount;
        totals.withholding_tax += m.withholding_tax;
        totals.expense_tax_included += m.expense_tax_included;
        totals.gross_profit += gross;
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
            r.insert("amountTaxIncluded".into(), e.amount_tax_included.to_string());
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
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(summary) {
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
