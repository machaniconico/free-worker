use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::services::expenses::summarize_expenses_by_month;
use crate::services::sales::monthly_summary;
use crate::util::dates::{month_end_date, validate_year_month};
use crate::util::money::yearly_to_monthly_round;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionMetrics {
    pub mrr: i64,
    pub active_count: usize,
    pub new_count: usize,
    pub ended_count: usize,
    pub churn_rate_percent: f64,
    pub monthly_sales: i64,
    pub monthly_expenses: i64,
    pub gross_profit: i64,
}

pub fn compute_subscription_metrics(conn: &Connection, month: &str) -> CoreResult<SubscriptionMetrics> {
    validate_year_month(month)?;
    let month_start = format!("{month}-01");
    let month_end = month_end_date(month)?;

    let mut stmt = conn.prepare(
        "SELECT amount_tax_included, billing_period, start_date, next_billing_date, status
         FROM recurring_billings
         WHERE start_date <= ?1",
    )?;
    let rows = stmt.query_map([&month_end], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;

    let mut mrr = 0i64;
    let mut active_count = 0usize;
    let mut new_count = 0usize;
    let mut ended_count = 0usize;
    let mut month_start_active_count = 0usize;

    for r in rows {
        let (amount, period, start_date, next_billing_date, status) = r?;
        let started_in_month = start_date.get(0..7) == Some(month);
        let ended_in_month = status == "ended" && next_billing_date.get(0..7) == Some(month);
        let active_for_mrr = status == "active" && start_date <= month_end;
        let active_at_month_start = start_date <= month_start
            && (status == "active" || (status == "ended" && next_billing_date >= month_start));

        if active_for_mrr {
            active_count += 1;
            mrr += if period == "yearly" {
                yearly_to_monthly_round(amount)
            } else {
                amount
            };
        }
        if started_in_month {
            new_count += 1;
        }
        if ended_in_month {
            ended_count += 1;
        }
        if active_at_month_start {
            month_start_active_count += 1;
        }
    }

    let sales = monthly_summary(conn, Some(month))?.into_iter().next();
    let expenses = summarize_expenses_by_month(conn, Some(month))?
        .into_iter()
        .next();
    let monthly_sales = sales
        .map(|s| s.sales_tax_included - s.cancelled_amount)
        .unwrap_or(0);
    let monthly_expenses = expenses.map(|e| e.amount_tax_included).unwrap_or(0);
    let churn_rate_percent = if month_start_active_count == 0 {
        0.0
    } else {
        (ended_count as f64 * 100.0) / (month_start_active_count as f64)
    };

    Ok(SubscriptionMetrics {
        mrr,
        active_count,
        new_count,
        ended_count,
        churn_rate_percent,
        monthly_sales,
        monthly_expenses,
        gross_profit: monthly_sales - monthly_expenses,
    })
}
