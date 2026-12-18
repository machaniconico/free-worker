use super::{apportionment::yen_total, cashflow, expenses, receivables, records::invalid, sales};
use crate::{
    error::CoreResult,
    util::dates::{add_months, validate_year_month},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub fn report(c: &mut Connection, q: &HashMap<String, String>, history: bool) -> CoreResult<Value> {
    let day = receivables::resolve_as_of(q.get("asOf").map(String::as_str))?.to_string();
    let to = if history {
        &day[..7]
    } else {
        q.get("to").map_or(&day[..7], String::as_str)
    };
    validate_year_month(to)?;
    let n = q
        .get("months")
        .map_or(Some(12), |s| s.parse::<i32>().ok())
        .filter(|n| (1..=36).contains(n))
        .ok_or_else(|| invalid("invalid_months"))?;
    let anchor = format!("{to}-01");
    let mut months = vec![];
    for offset in 1 - n..=0 {
        let date = add_months(&anchor, offset)?;
        let month = &date[..7];
        validate_year_month(month)?;
        months.push(month.to_owned());
    }
    let tx = c.transaction()?;
    let mut out = if history {
        book_records(&tx, &months, &day)?
    } else {
        trend(&tx, &months, &day)?
    };
    out["asOf"] = json!(day);
    out["from"] = json!(months[0]);
    out["to"] = json!(to);
    Ok(out)
}

#[derive(Default)]
struct Totals {
    sales: i128,
    refund: i128,
    expense: i128,
    orders: usize,
    expenses: usize,
}
impl Totals {
    fn values(&self) -> CoreResult<Value> {
        Ok(
            json!({"salesTaxIncluded":yen_total(self.sales)?,"refundAmount":yen_total(self.refund)?,
            "expenseTaxIncluded":yen_total(self.expense)?,"orderCount":self.orders,"expenseCount":self.expenses,
            "net":yen_total(self.sales-self.expense)?}),
        )
    }
}

fn trend(c: &Connection, months: &[String], day: &str) -> CoreResult<Value> {
    let mut total = Totals::default();
    let mut rows = vec![];
    for m in months {
        let mut t = Totals::default();
        if let Some(s) = sales::monthly_summary_at(c, Some(m), Some(day))?.pop() {
            t.sales = s.sales_tax_included.into();
            t.refund = s.refund_amount.into();
            t.orders = s.order_count;
        }
        if let Some(e) = expenses::summarize_expenses_by_month(c, Some(m))?.pop() {
            t.expense = e.amount_tax_included.into();
            t.expenses = e.expense_count;
        }
        let mut row = t.values()?;
        row["month"] = json!(m);
        rows.push(row);
        total.sales += t.sales;
        total.refund += t.refund;
        total.expense += t.expense;
        total.orders += t.orders;
        total.expenses += t.expenses;
    }
    Ok(json!({"months":rows,"totals":total.values()?}))
}

fn flows(inflow: i128, outflow: i128) -> CoreResult<Value> {
    Ok(
        json!({"inflow":yen_total(inflow)?,"outflow":yen_total(outflow)?,"net":yen_total(inflow-outflow)?}),
    )
}

fn book_records(c: &Connection, months: &[String], day: &str) -> CoreResult<Value> {
    let first = format!("{}-01", months[0]);
    let mut sums = BTreeMap::<String, (i128, i128)>::new();
    let mut stmt=c.prepare("SELECT paid_on,amount,0 FROM payment_records WHERE paid_on>=?1 AND paid_on<?2
        UNION ALL SELECT spent_at,0,amount_tax_included FROM expenses WHERE spent_at>=?1 AND spent_at<?2
        UNION ALL SELECT paid_on,0,net_payable FROM subcontractor_orders
          WHERE status='paid' AND expense_id IS NULL AND paid_on>=?1 AND paid_on<?2
        UNION ALL SELECT withholding_remitted_on,0,withholding_tax FROM subcontractor_orders
          WHERE expense_id IS NULL AND withholding_remitted_on>=?1 AND withholding_remitted_on<?2")?;
    let mut records = stmt.query(params![first, format!("{day}~")])?;
    while let Some(row) = records.next()? {
        if let Some(date) = receivables::legacy_ledger_day(&row.get::<_, String>(0)?) {
            let sum = sums.entry(date[..7].into()).or_default();
            sum.0 += i128::from(row.get::<_, i64>(1)?);
            sum.1 += i128::from(row.get::<_, i64>(2)?);
        }
    }
    for (date, amount) in receivables::cash_refund_changes(c, &first, day)? {
        if let Some(date) = receivables::legacy_ledger_day(&date) {
            sums.entry(date[..7].into()).or_default().1 += amount;
        }
    }
    let mut rows = vec![];
    let (mut inflow, mut outflow) = (0, 0);
    for m in months {
        let (i, o) = sums.remove(m).unwrap_or_default();
        inflow += i;
        outflow += o;
        let mut row = flows(i, o)?;
        row["month"] = json!(m);
        row["partial"] = json!(m == &day[..7]);
        rows.push(row);
    }
    Ok(
        json!({"basis":"book_records","safetyBufferAmount":cashflow::safety_buffer(c,day)?,
        "months":rows,"totals":flows(inflow,outflow)?,"warnings":["book_basis_estimate"]}),
    )
}
