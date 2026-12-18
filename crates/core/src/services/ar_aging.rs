use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::{
    apportionment::yen_total,
    receivables::{self, ReceivableScope},
};
use crate::error::CoreResult;
use crate::util::dates::diff_days;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgingBucket {
    pub label: String,
    pub count: usize,
    pub amount: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutstandingOrder {
    pub id: i64,
    pub order_no: String,
    pub ordered_at: String,
    pub customer_id: Option<i64>,
    pub customer_name: Option<String>,
    pub amount: i64,
    pub days_outstanding: i64,
    pub bucket: String,
    pub payment_status: String,
    pub followup_count: i64,
    pub last_contacted_on: Option<String>,
    pub next_follow_up_on: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArAgingTotal {
    pub count: usize,
    pub amount: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArAgingReport {
    pub as_of: String,
    pub buckets: Vec<AgingBucket>,
    pub total: ArAgingTotal,
    pub orders: Vec<OutstandingOrder>,
    pub warnings: Vec<String>,
}

const BUCKET_LABELS: &[&str] = &["0-30", "31-60", "61-90", "90+"];

fn assign_bucket(days: i64) -> &'static str {
    if days <= 30 {
        "0-30"
    } else if days <= 60 {
        "31-60"
    } else if days <= 90 {
        "61-90"
    } else {
        "90+"
    }
}

pub fn accounts_receivable_aging(
    conn: &Connection,
    as_of: Option<&str>,
) -> CoreResult<ArAgingReport> {
    let day = receivables::resolve_as_of(as_of)?;
    let as_of_date = day.to_string();
    let mut warnings = vec![];
    let mut buckets: Vec<AgingBucket> = BUCKET_LABELS
        .iter()
        .map(|l| AgingBucket {
            label: (*l).to_string(),
            count: 0,
            amount: 0,
        })
        .collect();

    let mut current = super::ar_followups::current(conn)?;
    let mut orders = vec![];
    let mut total_amount = 0i128;
    for r in receivables::list(conn, day, ReceivableScope::All)? {
        warnings.extend(r.warnings.iter().map(|w| format!("{}: {w}", r.order_no)));
        if r.outstanding_amount == 0 {
            continue;
        }
        let receivables::Receivable {
            id,
            order_no,
            ordered_on: ordered_at,
            customer_id,
            outstanding_amount: amount,
            payment_status,
            customer_name,
            ..
        } = r;
        let days = diff_days(&as_of_date, &ordered_at)?.max(0);
        let bucket = assign_bucket(days);
        let idx = BUCKET_LABELS.iter().position(|&l| l == bucket).unwrap();
        buckets[idx].count += 1;
        buckets[idx].amount = yen_total(i128::from(buckets[idx].amount) + i128::from(amount))?;
        total_amount += i128::from(amount);
        let contact = current.remove(&id).unwrap_or_default();
        orders.push(OutstandingOrder {
            followup_count: contact.count,
            last_contacted_on: contact.last,
            next_follow_up_on: contact.next,
            id,
            order_no,
            ordered_at,
            customer_id,
            customer_name,
            amount,
            days_outstanding: days,
            bucket: bucket.to_string(),
            payment_status,
        });
    }

    orders.sort_by(|a, b| {
        b.days_outstanding
            .cmp(&a.days_outstanding)
            .then_with(|| a.id.cmp(&b.id))
    });

    let total = ArAgingTotal {
        count: orders.len(),
        amount: yen_total(total_amount)?,
    };

    Ok(ArAgingReport {
        as_of: as_of_date,
        buckets,
        total,
        orders,
        warnings,
    })
}
