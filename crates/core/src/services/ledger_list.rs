//! Cursor pages and filtered totals use the same SQLite snapshot.
use super::{
    apportionment::yen_total,
    receivables,
    search::{self, sales_match, Query},
};
use crate::{
    error::{CoreError, CoreResult},
    util::dates::{add_months, validate_year_month},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::NaiveDate;
use rusqlite::{params, types::Value as Sql, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Serialize, Deserialize)]
struct Cursor {
    version: u8,
    kind: String,
    conditions: String,
    as_of: String,
    key: Value,
    id: i64,
}
fn invalid() -> CoreError {
    CoreError::validation_coded("invalid_cursor", "カーソルが無効です")
}
impl Cursor {
    fn encode(&self) -> CoreResult<String> {
        let mut data = serde_json::to_vec(self)?;
        data.extend_from_slice(&Sha256::digest(&data));
        Ok(URL_SAFE_NO_PAD.encode(data))
    }
    fn decode(s: &str) -> CoreResult<Self> {
        let data = URL_SAFE_NO_PAD.decode(s).map_err(|_| invalid())?;
        let (body, sum) = data.split_at(data.len().checked_sub(32).ok_or_else(invalid)?);
        if Sha256::digest(body)[..] != *sum {
            return Err(invalid());
        }
        serde_json::from_slice(body).map_err(|_| invalid())
    }
}

#[derive(Default)]
struct Totals {
    count: usize,
    amount: i128,
    tax: i128,
    withholding: i128,
}
impl Totals {
    fn add(&mut self, r: &Entry) {
        self.count += 1;
        self.amount += i128::from(r.amount);
        self.tax += i128::from(r.tax.unwrap_or_default());
        self.withholding += i128::from(r.withholding.unwrap_or_default());
    }
    fn value(&self) -> CoreResult<Value> {
        Ok(
            json!({"count":self.count,"amountTaxIncluded":yen_total(self.amount)?.to_string(),
            "taxAmount":yen_total(self.tax)?.to_string(),"withholdingTax":yen_total(self.withholding)?.to_string()}),
        )
    }
}
struct Entry {
    id: i64,
    amount: i64,
    tax: Option<i64>,
    withholding: Option<i64>,
    day: String,
}

// All branches are static SQL. Keep the tuple predicate indexable on later pages.
macro_rules! sales_sql {
    ($index:literal) => {concat!("SELECT o.id,o.subtotal_tax_included,o.tax_amount,o.withholding_tax,o.ordered_at
        FROM orders o ",$index," LEFT JOIN customers c ON c.id=o.customer_id
        WHERE (?1='' OR ",sales_match!(),") AND o.ordered_at>=?2 AND o.ordered_at<?3
        AND (?4 IN ('all','unpaid') OR (?4='paid' AND o.payment_status='paid' AND o.refund_status<>'refunded')
          OR (?4='refunded' AND (o.payment_status='cancelled' OR o.refund_status='refunded'))) AND ?5 IS NULL")}
}
macro_rules! expense_sql {
    ($index:literal) => {
        concat!(
            "SELECT o.id,o.amount_tax_included,o.tax_amount,NULL,o.spent_at FROM expenses o ",
            $index,
            "
        WHERE (?1='' OR instr(normalize(o.vendor),?1) OR instr(normalize(o.category),?1))
        AND o.spent_at>=?2 AND o.spent_at<?3 AND (?4='all' OR o.attachment_id IS NULL)
        AND (?5 IS NULL OR o.category=?5)"
        )
    };
}
macro_rules! page {
    ($sql:expr,$col:literal,$asc:expr,$first:expr) => {
        match ($asc, $first) {
            (true, true) => concat!($sql, " ORDER BY ", $col, ",o.id LIMIT ?8"),
            (false, true) => concat!($sql, " ORDER BY ", $col, " DESC,o.id DESC LIMIT ?8"),
            (true, false) => concat!(
                $sql,
                " AND (",
                $col,
                ",o.id)>(?6,?7) ORDER BY ",
                $col,
                ",o.id LIMIT ?8"
            ),
            (false, false) => concat!(
                $sql,
                " AND (",
                $col,
                ",o.id)<(?6,?7) ORDER BY ",
                $col,
                " DESC,o.id DESC LIMIT ?8"
            ),
        }
    };
}
fn choice<'a>(q: &'a Query, name: &str, allowed: &[&'a str]) -> CoreResult<&'a str> {
    let raw = q.get(name).map_or(allowed[0], String::as_str);
    if allowed.contains(&raw) {
        Ok(raw)
    } else {
        Err(CoreError::validation(format!("{name} が不正です")))
    }
}
fn balances(
    conn: &Connection,
    date: NaiveDate,
    ids: &[i64],
) -> CoreResult<HashMap<i64, receivables::Receivable>> {
    Ok(receivables::for_ids(conn, date, ids)?
        .into_iter()
        .map(|r| (r.id, r))
        .collect())
}

pub fn list(conn: &mut Connection, kind: &str, q: &Query) -> CoreResult<Value> {
    let sales = kind == "sales";
    let needle = search::keyword(conn, q)?;
    let limit = search::limit(q, "limit", 50, 200)?;
    let amount = choice(q, "sort", &["date", "amount"])? == "amount";
    let asc = choice(q, "dir", &["desc", "asc"])? == "asc";
    let (lo, hi) = if choice(q, "scope", &["all", "month"])? == "month" {
        let m = q
            .get("month")
            .ok_or_else(|| CoreError::validation("month が必要です"))?;
        validate_year_month(m)?;
        let start = format!("{m}-01");
        let end = if m == "9999-12" {
            "\u{10ffff}".into()
        } else {
            add_months(&start, 1)?
        };
        (start, end)
    } else {
        (String::new(), "\u{10ffff}".into())
    };
    let (status, category) = if sales {
        (
            choice(q, "status", &["all", "unpaid", "paid", "refunded"])?,
            None,
        )
    } else {
        (
            choice(q, "att", &["all", "missing"])?,
            q.get("category").filter(|s| !s.is_empty()),
        )
    };
    let conditions = hex::encode(Sha256::digest(serde_json::to_vec(&(
        &needle, limit, amount, asc, &lo, &hi, status, category,
    ))?));
    let first = !q.contains_key("cursor");
    let mut cursor = Cursor {
        version: 1,
        kind: kind.into(),
        conditions,
        as_of: receivables::resolve_as_of(None)?.to_string(),
        key: Value::Null,
        id: 0,
    };
    let mut key = Sql::Null;
    if let Some(s) = q.get("cursor") {
        let c = Cursor::decode(s)?;
        if c.version != 1 || c.kind != kind || c.conditions != cursor.conditions {
            return Err(invalid());
        }
        key = if amount {
            Sql::Integer(c.key.as_i64().ok_or_else(invalid)?)
        } else {
            Sql::Text(c.key.as_str().ok_or_else(invalid)?.into())
        };
        cursor = c;
    }
    let date = receivables::resolve_as_of(Some(&cursor.as_of)).map_err(|_| invalid())?;
    let tx = conn.transaction()?;
    let mut filtered = Totals::default();
    let unpaid = status == "unpaid";
    if first && !unpaid {
        let mut stmt = tx.prepare(if sales {
            sales_sql!("")
        } else {
            expense_sql!("")
        })?;
        let mut rows = stmt.query(params![needle, lo, hi, status, category])?;
        while let Some(row) = rows.next()? {
            filtered.add(&Entry {
                id: row.get(0)?,
                amount: row.get(1)?,
                tax: row.get(2)?,
                withholding: row.get(3)?,
                day: String::new(),
            });
        }
    }
    let sql = match (sales, amount) {
        (true, true) => page!(
            sales_sql!("INDEXED BY idx_orders_amount_id"),
            "o.subtotal_tax_included",
            asc,
            first
        ),
        (true, false) => page!(sales_sql!(""), "o.ordered_at", asc, first),
        (false, true) => page!(
            expense_sql!("INDEXED BY idx_expenses_amount_id"),
            "o.amount_tax_included",
            asc,
            first
        ),
        (false, false) => page!(expense_sql!(""), "o.spent_at", asc, first),
    };
    let mut entries = vec![];
    {
        let mut stmt = tx.prepare(sql)?;
        // Unpaid is derived from dated payments/events. Stream sorted candidates
        // in batches, stopping once the page is full unless we still need totals.
        let count = if unpaid { -1 } else { (limit + 1) as i64 };
        let mut rows = stmt.query(params![
            needle, lo, hi, status, category, key, cursor.id, count
        ])?;
        loop {
            let mut batch = Vec::new();
            while batch.len() < 1024 {
                let Some(row) = rows.next()? else { break };
                batch.push(Entry {
                    id: row.get(0)?,
                    amount: row.get(1)?,
                    tax: row.get(2)?,
                    withholding: row.get(3)?,
                    day: row.get(4)?,
                });
            }
            if batch.is_empty() {
                break;
            }
            if !unpaid {
                entries = batch;
                break;
            }
            let keys = batch.iter().map(|r| r.id).collect::<Vec<_>>();
            let ledger = balances(&tx, date, &keys)?;
            for r in batch {
                if ledger[&r.id].outstanding_amount <= 0 {
                    continue;
                }
                if first {
                    filtered.add(&r)
                }
                if entries.len() <= limit {
                    entries.push(r)
                }
            }
            if !first && entries.len() > limit {
                break;
            }
        }
    }
    let next = if entries.len() > limit {
        entries.pop();
        let last = entries.last().unwrap();
        cursor.key = if amount {
            json!(last.amount)
        } else {
            json!(last.day)
        };
        cursor.id = last.id;
        Some(cursor.encode()?)
    } else {
        None
    };
    let ids = entries.iter().map(|r| r.id).collect::<Vec<_>>();
    let mut details = HashMap::new();
    if sales {
        let ledger = balances(&tx, date, &ids)?;
        let mut stmt=tx.prepare("SELECT o.id,o.order_no,o.payment_status,o.refund_status,c.display_name,
            (SELECT group_concat(p.title,'、') FROM order_items i JOIN products p ON p.id=i.product_id WHERE i.order_id=o.id)
            FROM orders o LEFT JOIN customers c ON c.id=o.customer_id WHERE o.id IN (SELECT value FROM json_each(?1))")?;
        let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let r = &ledger[&id];
            details.insert(id,json!({"orderNo":row.get::<_,String>(1)?,"paymentStatus":row.get::<_,String>(2)?,
                "refundStatus":row.get::<_,String>(3)?,"customerName":row.get::<_,Option<String>>(4)?,
                "productTitle":row.get::<_,Option<String>>(5)?,"unpaidAmount":r.outstanding_amount.to_string(),"warnings":r.warnings}));
        }
    } else {
        let mut stmt=tx.prepare("SELECT id,vendor,category,invoice_status,business_use_ratio_bps,attachment_id IS NOT NULL
            FROM expenses WHERE id IN (SELECT value FROM json_each(?1))")?;
        let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
        while let Some(row) = rows.next()? {
            details.insert(row.get(0)?,json!({"vendor":row.get::<_,Option<String>>(1)?,"category":row.get::<_,String>(2)?,
                "invoiceStatus":row.get::<_,String>(3)?,"businessUseRatioBps":row.get::<_,i64>(4)?,"hasAttachment":row.get::<_,bool>(5)?}));
        }
    }
    let mut page = Totals::default();
    let mut items = vec![];
    for r in entries {
        page.add(&r);
        let mut item = details.remove(&r.id).unwrap();
        item["id"] = json!(r.id);
        item[if sales { "orderedAt" } else { "spentAt" }] = json!(r.day);
        item["amountTaxIncluded"] = json!(r.amount.to_string());
        item["taxAmount"] = json!(r.tax.map(|n| n.to_string()));
        if sales {
            item["withholdingTax"] = json!(r.withholding.map(|n| n.to_string()))
        }
        items.push(item);
    }
    tx.commit()?;
    Ok(
        json!({"items":items,"nextCursor":next,"pageTotals":page.value()?,"filteredTotals":first.then(||filtered.value()).transpose()?}),
    )
}
