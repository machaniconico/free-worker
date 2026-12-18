use super::{
    cashflow::{get_account, ForecastEntry},
    records::*,
};
use crate::{
    error::CoreResult,
    util::dates::{add_months, month_end_date, validate_year_month},
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};

const ENTITY: &str = "cashflow_fixed_costs";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Cost {
    name: String,
    category: String,
    amount: i64,
    day_of_month: i64,
    start_month: String,
    end_month: Option<String>,
    cash_account_id: Option<i64>,
    #[serde(default = "active")]
    is_active: bool,
    note: Option<String>,
}
fn active() -> bool {
    true
}

fn as_cost(mut row: Value) -> Value {
    row["isActive"] = json!(row["isActive"] == 1);
    row
}
pub fn list(c: &Connection) -> CoreResult<Value> {
    let items: Vec<_> = rows(c, "SELECT * FROM cashflow_fixed_costs ORDER BY id", [])?
        .into_iter()
        .map(as_cost)
        .collect();
    Ok(json!({"items":items}))
}
pub fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    one(c, "SELECT * FROM cashflow_fixed_costs WHERE id=?1", id).map(as_cost)
}
pub fn save(c: &mut Connection, id: Option<i64>, body: Value, actor: &str) -> CoreResult<Value> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = id.map(|id| get(&tx, id)).transpose()?;
    let f: Cost = merged_input(old.as_ref(), body)?;
    if f.name.trim().is_empty() || f.name.chars().count() > 100 {
        return Err(invalid("invalid_name"));
    }
    if f.category.trim().is_empty() || f.category.chars().count() > 50 {
        return Err(invalid("invalid_category"));
    }
    if !(1..=999_999_999_999).contains(&f.amount) {
        return Err(invalid("invalid_amount"));
    }
    if !(1..=31).contains(&f.day_of_month) {
        return Err(invalid("invalid_day_of_month"));
    }
    validate_year_month(&f.start_month)?;
    if let Some(end) = &f.end_month {
        validate_year_month(end)?;
        if end < &f.start_month {
            return Err(invalid("invalid_month_range"));
        }
    }
    if let Some(account) = f.cash_account_id {
        if get_account(&tx, account)?.is_none() {
            return Err(invalid("invalid_cash_account"));
        }
    }
    check_note(f.note.as_deref())?;
    let data = params![
        f.name,
        f.category,
        f.amount,
        f.day_of_month,
        f.start_month,
        f.end_month,
        f.cash_account_id,
        f.is_active,
        f.note,
        id
    ];
    let (key, action) = if let Some(id) = id {
        tx.execute("UPDATE cashflow_fixed_costs SET name=?1,category=?2,amount=?3,day_of_month=?4,start_month=?5,end_month=?6,
        cash_account_id=?7,is_active=?8,note=?9,updated_at=CURRENT_TIMESTAMP WHERE id=?10",data)?;
        (id, "update")
    } else {
        tx.execute("INSERT INTO cashflow_fixed_costs(name,category,amount,day_of_month,start_month,end_month,cash_account_id,is_active,note,id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",data)?;
        (tx.last_insert_rowid(), "create")
    };
    let saved = get(&tx, key)?;
    audit(&tx, actor, ENTITY, action, key, old.as_ref(), Some(&saved))?;
    tx.commit()?;
    Ok(saved)
}
pub fn delete(c: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    deleting(&tx, actor, ENTITY, &get(&tx, id)?)?;
    tx.execute("DELETE FROM cashflow_fixed_costs WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub(super) fn entries(c: &Connection, start: &str, end: &str) -> CoreResult<Vec<ForecastEntry>> {
    let mut stmt = c.prepare(
        "SELECT id,name,amount,day_of_month,start_month,end_month FROM cashflow_fixed_costs
        WHERE is_active=1 AND start_month<=?1 AND (end_month IS NULL OR end_month>=?2) ORDER BY id",
    )?;
    let mut rows = stmt.query(params![&end[..7], &start[..7]])?;
    let mut entries = vec![];
    while let Some(r) = rows.next()? {
        let day: i64 = r.get(3)?;
        let mut month = r.get::<_, String>(4)?.max(start[..7].to_owned());
        let last = r
            .get::<_, Option<String>>(5)?
            .unwrap_or_else(|| end[..7].into());
        while month <= last && month.as_str() <= &end[..7] {
            let date = format!("{month}-{day:02}").min(month_end_date(&month)?);
            if date.as_str() >= end {
                break;
            }
            if date.as_str() >= start {
                entries.push(ForecastEntry {
                    expected_date: date,
                    direction: "outflow".into(),
                    source: "fixed_cost",
                    title: r.get(1)?,
                    amount: Some(r.get(2)?),
                    reference_id: r.get(0)?,
                });
            }
            month = add_months(&format!("{month}-01"), 1)?[..7].into();
        }
    }
    Ok(entries)
}
