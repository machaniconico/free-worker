use super::receivables::{self, legacy_ledger_day, ReceivableScope};
use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::schema::valid_year;
use crate::services::agenda::AgendaAlert;
use crate::services::apportionment::{backup_deleted_row, yen_total};
use crate::util::dates::{
    add_months, format_iso_date, today_iso, validate_exact_iso_date, validate_year_month,
};
use crate::util::validate::{deserialize_patch, nullable_text, require_text};

const ACCOUNT: &str = "cash_accounts";
const SCHEDULE: &str = "cashflow_schedules";
const UNPAID_SUBCONTRACT: &str = "subcontract";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashAccount {
    pub id: i64,
    pub name: String,
    pub account_type: String,
    pub opening_balance: i64,
    pub balance_as_of: String,
    pub safety_buffer_amount: i64,
    pub is_active: bool,
    pub note: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountPatch {
    pub name: Option<String>,
    pub account_type: Option<String>,
    pub opening_balance: Option<i64>,
    pub balance_as_of: Option<String>,
    pub safety_buffer_amount: Option<i64>,
    pub is_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

impl AccountPatch {
    fn resolve(self, old: Option<&CashAccount>) -> CoreResult<CashAccount> {
        let name = require_text(
            self.name.as_deref().or(old.map(|a| a.name.as_str())),
            "口座名",
        )?;
        let account_type = self
            .account_type
            .or_else(|| old.map(|a| a.account_type.clone()))
            .unwrap_or_else(|| "bank".into());
        if !matches!(
            account_type.as_str(),
            "bank" | "cash" | "credit_card" | "e_money" | "other"
        ) {
            return Err(CoreError::validation("口座の種類を選んでください。"));
        }
        let balance_as_of = self
            .balance_as_of
            .or_else(|| old.map(|a| a.balance_as_of.clone()))
            .unwrap_or_else(today_iso);
        parse_date(&balance_as_of)?;
        let safety_buffer_amount = self
            .safety_buffer_amount
            .or_else(|| old.map(|a| a.safety_buffer_amount))
            .unwrap_or_default();
        if safety_buffer_amount < 0 {
            return Err(CoreError::validation(
                "安全残高は0円以上で入力してください。",
            ));
        }
        Ok(CashAccount {
            id: old.map_or(0, |a| a.id),
            name,
            account_type,
            balance_as_of,
            safety_buffer_amount,
            opening_balance: self
                .opening_balance
                .or_else(|| old.map(|a| a.opening_balance))
                .unwrap_or_default(),
            is_active: self
                .is_active
                .or_else(|| old.map(|a| a.is_active))
                .unwrap_or(true),
            note: nullable_text(
                self.note
                    .unwrap_or_else(|| old.and_then(|a| a.note.clone()))
                    .as_deref(),
            ),
        })
    }
}

fn map_account(row: &Row<'_>) -> rusqlite::Result<CashAccount> {
    Ok(CashAccount {
        id: row.get(0)?,
        name: row.get(1)?,
        account_type: row.get(2)?,
        opening_balance: row.get(3)?,
        balance_as_of: row.get(4)?,
        safety_buffer_amount: row.get(5)?,
        is_active: row.get(6)?,
        note: row.get(7)?,
    })
}

pub fn list_accounts(conn: &Connection) -> CoreResult<Vec<CashAccount>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, account_type, opening_balance, balance_as_of, safety_buffer_amount, is_active, note
         FROM cash_accounts ORDER BY is_active DESC, name, id",
    )?;
    let rows = stmt.query_map([], map_account)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get_account(conn: &Connection, id: i64) -> CoreResult<Option<CashAccount>> {
    Ok(conn.query_row(
        "SELECT id, name, account_type, opening_balance, balance_as_of, safety_buffer_amount, is_active, note
         FROM cash_accounts WHERE id = ?1", [id], map_account,
    ).optional()?)
}

pub fn create_account(
    conn: &mut Connection,
    input: AccountPatch,
    actor: &str,
) -> CoreResult<CashAccount> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut account = input.resolve(None)?;
    tx.execute(
        "INSERT INTO cash_accounts(name, account_type, opening_balance, balance_as_of, safety_buffer_amount, is_active, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![account.name, account.account_type, account.opening_balance, account.balance_as_of,
            account.safety_buffer_amount, account.is_active, account.note],
    )?;
    account.id = tx.last_insert_rowid();
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        ACCOUNT,
        Some(account.id.to_string()),
        None,
        Some(&account),
    )?;
    tx.commit()?;
    Ok(account)
}

pub fn update_account(
    conn: &mut Connection,
    id: i64,
    input: AccountPatch,
    actor: &str,
) -> CoreResult<Option<CashAccount>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_account(&tx, id)? else {
        return Ok(None);
    };
    let account = input.resolve(Some(&old))?;
    backup_deleted_row(&tx, actor, ACCOUNT, id, &old)?;
    tx.execute(
        "UPDATE cash_accounts SET name = ?1, account_type = ?2, opening_balance = ?3, balance_as_of = ?4,
         safety_buffer_amount = ?5, is_active = ?6, note = ?7, updated_at = CURRENT_TIMESTAMP WHERE id = ?8",
        params![account.name, account.account_type, account.opening_balance, account.balance_as_of,
            account.safety_buffer_amount, account.is_active, account.note, id],
    )?;
    write_audit(
        &tx,
        actor,
        "update",
        ACCOUNT,
        Some(id.to_string()),
        Some(&old),
        Some(&account),
    )?;
    tx.commit()?;
    Ok(Some(account))
}

pub fn delete_account(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_account(&tx, id)? else {
        return Ok(false);
    };
    let linked: Vec<_> = list_schedules(&tx)?
        .into_iter()
        .filter(|plan| plan.cash_account_id == Some(id))
        .collect();
    backup_deleted_row(&tx, actor, ACCOUNT, id, &old)?;
    for schedule in &linked {
        backup_deleted_row(&tx, actor, SCHEDULE, schedule.id, schedule)?;
    }
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ACCOUNT,
        Some(id.to_string()),
        Some(&old),
        None,
    )?;
    tx.execute("DELETE FROM cash_accounts WHERE id = ?1", [id])?;
    for before in linked {
        let mut after = before.clone();
        after.cash_account_id = None;
        write_audit(
            &tx,
            actor,
            "detach_cash_account",
            SCHEDULE,
            Some(before.id.to_string()),
            Some(&before),
            Some(&after),
        )?;
    }
    tx.commit()?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashflowSchedule {
    pub id: i64,
    pub cash_account_id: Option<i64>,
    pub direction: String,
    pub category: String,
    pub title: String,
    pub expected_date: String,
    pub amount: i64,
    pub recurrence: String,
    pub status: String,
    pub linked_order_id: Option<i64>,
    pub linked_expense_id: Option<i64>,
    pub linked_obligation_id: Option<i64>,
    pub note: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SchedulePatch {
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub cash_account_id: Option<Option<i64>>,
    pub direction: Option<String>,
    pub category: Option<String>,
    pub title: Option<String>,
    pub expected_date: Option<String>,
    pub amount: Option<i64>,
    pub recurrence: Option<String>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub linked_order_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub linked_expense_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub linked_obligation_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

impl SchedulePatch {
    fn resolve(
        self,
        conn: &Connection,
        old: Option<&CashflowSchedule>,
    ) -> CoreResult<CashflowSchedule> {
        let direction = self
            .direction
            .or_else(|| old.map(|plan| plan.direction.clone()))
            .ok_or_else(|| CoreError::validation("入金・出金の区分を選んでください。"))?;
        if !matches!(direction.as_str(), "inflow" | "outflow") {
            return Err(CoreError::validation("入金・出金の区分が無効です。"));
        }
        let recurrence = self
            .recurrence
            .or_else(|| old.map(|plan| plan.recurrence.clone()))
            .unwrap_or_else(|| "once".into());
        if !matches!(
            recurrence.as_str(),
            "once" | "monthly" | "quarterly" | "yearly"
        ) {
            return Err(CoreError::validation("繰り返しの指定が無効です。"));
        }
        let status = self
            .status
            .or_else(|| old.map(|plan| plan.status.clone()))
            .unwrap_or_else(|| "planned".into());
        if !matches!(status.as_str(), "planned" | "settled" | "cancelled") {
            return Err(CoreError::validation("予定の状態が無効です。"));
        }
        let expected_date = require_text(
            self.expected_date
                .as_deref()
                .or(old.map(|plan| plan.expected_date.as_str())),
            "予定日",
        )?;
        parse_date(&expected_date)?;
        let amount = self
            .amount
            .or_else(|| old.map(|plan| plan.amount))
            .unwrap_or_default();
        if amount <= 0 {
            return Err(CoreError::validation(
                "予定金額は1円以上で入力してください。",
            ));
        }
        let plan = CashflowSchedule {
            id: old.map_or(0, |plan| plan.id),
            cash_account_id: self
                .cash_account_id
                .unwrap_or_else(|| old.and_then(|plan| plan.cash_account_id)),
            direction,
            category: require_text(
                self.category
                    .as_deref()
                    .or(old.map(|plan| plan.category.as_str())),
                "区分",
            )?,
            title: require_text(
                self.title
                    .as_deref()
                    .or(old.map(|plan| plan.title.as_str())),
                "予定名",
            )?,
            expected_date,
            amount,
            recurrence,
            status,
            linked_order_id: self
                .linked_order_id
                .unwrap_or_else(|| old.and_then(|plan| plan.linked_order_id)),
            linked_expense_id: self
                .linked_expense_id
                .unwrap_or_else(|| old.and_then(|plan| plan.linked_expense_id)),
            linked_obligation_id: self
                .linked_obligation_id
                .unwrap_or_else(|| old.and_then(|plan| plan.linked_obligation_id)),
            note: nullable_text(
                self.note
                    .unwrap_or_else(|| old.and_then(|plan| plan.note.clone()))
                    .as_deref(),
            ),
        };
        validate_links(conn, &plan)?;
        Ok(plan)
    }
}

fn validate_links(conn: &Connection, plan: &CashflowSchedule) -> CoreResult<()> {
    for (id, query, label) in [
        (
            plan.cash_account_id,
            "SELECT EXISTS(SELECT 1 FROM cash_accounts WHERE id = ?1)",
            "口座",
        ),
        (
            plan.linked_order_id,
            "SELECT EXISTS(SELECT 1 FROM orders WHERE id = ?1)",
            "受注",
        ),
        (
            plan.linked_expense_id,
            "SELECT EXISTS(SELECT 1 FROM expenses WHERE id = ?1)",
            "経費",
        ),
        (
            plan.linked_obligation_id,
            "SELECT EXISTS(SELECT 1 FROM obligations WHERE id = ?1)",
            "法令期限",
        ),
    ] {
        if let Some(id) = id {
            let exists: bool = conn.query_row(query, [id], |row| row.get(0))?;
            if !exists {
                return Err(CoreError::validation(format!(
                    "紐付ける{label}が見つかりません。"
                )));
            }
        }
    }
    if (plan.linked_order_id.is_some() && plan.direction != "inflow")
        || ((plan.linked_expense_id.is_some() || plan.linked_obligation_id.is_some())
            && plan.direction != "outflow")
    {
        return Err(CoreError::validation(
            "受注は入金、経費・法令期限は出金に紐付けてください。",
        ));
    }
    Ok(())
}

fn map_schedule(row: &Row<'_>) -> rusqlite::Result<CashflowSchedule> {
    Ok(CashflowSchedule {
        id: row.get(0)?,
        cash_account_id: row.get(1)?,
        direction: row.get(2)?,
        category: row.get(3)?,
        title: row.get(4)?,
        expected_date: row.get(5)?,
        amount: row.get(6)?,
        recurrence: row.get(7)?,
        status: row.get(8)?,
        linked_order_id: row.get(9)?,
        linked_expense_id: row.get(10)?,
        linked_obligation_id: row.get(11)?,
        note: row.get(12)?,
    })
}

pub fn list_schedules(conn: &Connection) -> CoreResult<Vec<CashflowSchedule>> {
    let mut stmt = conn.prepare(
        "SELECT id, cash_account_id, direction, category, title, expected_date, amount, recurrence, status,
                linked_order_id, linked_expense_id, linked_obligation_id, note
         FROM cashflow_schedules ORDER BY expected_date, id",
    )?;
    let rows = stmt.query_map([], map_schedule)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get_schedule(conn: &Connection, id: i64) -> CoreResult<Option<CashflowSchedule>> {
    Ok(conn.query_row(
        "SELECT id, cash_account_id, direction, category, title, expected_date, amount, recurrence, status,
                linked_order_id, linked_expense_id, linked_obligation_id, note
         FROM cashflow_schedules WHERE id = ?1", [id], map_schedule,
    ).optional()?)
}

pub fn create_schedule(
    conn: &mut Connection,
    input: SchedulePatch,
    actor: &str,
) -> CoreResult<CashflowSchedule> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut plan = input.resolve(&tx, None)?;
    tx.execute(
        "INSERT INTO cashflow_schedules
         (cash_account_id, direction, category, title, expected_date, amount, recurrence, status,
          linked_order_id, linked_expense_id, linked_obligation_id, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            plan.cash_account_id,
            plan.direction,
            plan.category,
            plan.title,
            plan.expected_date,
            plan.amount,
            plan.recurrence,
            plan.status,
            plan.linked_order_id,
            plan.linked_expense_id,
            plan.linked_obligation_id,
            plan.note
        ],
    )?;
    plan.id = tx.last_insert_rowid();
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        SCHEDULE,
        Some(plan.id.to_string()),
        None,
        Some(&plan),
    )?;
    tx.commit()?;
    Ok(plan)
}

pub fn update_schedule(
    conn: &mut Connection,
    id: i64,
    input: SchedulePatch,
    actor: &str,
) -> CoreResult<Option<CashflowSchedule>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_schedule(&tx, id)? else {
        return Ok(None);
    };
    let plan = input.resolve(&tx, Some(&old))?;
    backup_deleted_row(&tx, actor, SCHEDULE, id, &old)?;
    tx.execute(
        "UPDATE cashflow_schedules SET cash_account_id = ?1, direction = ?2, category = ?3, title = ?4,
          expected_date = ?5, amount = ?6, recurrence = ?7, status = ?8, linked_order_id = ?9,
          linked_expense_id = ?10, linked_obligation_id = ?11, note = ?12 WHERE id = ?13",
        params![plan.cash_account_id, plan.direction, plan.category, plan.title, plan.expected_date,
            plan.amount, plan.recurrence, plan.status, plan.linked_order_id, plan.linked_expense_id,
            plan.linked_obligation_id, plan.note, id],
    )?;
    write_audit(
        &tx,
        actor,
        "update",
        SCHEDULE,
        Some(id.to_string()),
        Some(&old),
        Some(&plan),
    )?;
    tx.commit()?;
    Ok(Some(plan))
}

pub fn delete_schedule(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_schedule(&tx, id)? else {
        return Ok(false);
    };
    backup_deleted_row(&tx, actor, SCHEDULE, id, &old)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        SCHEDULE,
        Some(id.to_string()),
        Some(&old),
        None,
    )?;
    tx.execute("DELETE FROM cashflow_schedules WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastEntry {
    pub expected_date: String,
    pub direction: String,
    pub source: &'static str,
    pub title: String,
    pub amount: Option<i64>,
    pub reference_id: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashflowMonth {
    pub month: String,
    pub opening_balance: Option<i64>,
    pub inflow: Option<i64>,
    pub outflow: Option<i64>,
    pub closing_balance: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashShortage {
    pub date: String,
    pub balance: i64,
    pub safety_buffer_amount: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashflowSummary {
    pub as_of: String,
    pub from: String,
    pub account_count: usize,
    pub cash_on_hand: i64,
    pub safety_buffer_amount: i64,
    pub tax_reserve_needed: Option<i64>,
    pub tax_reserve_fiscal_year: Option<i32>,
    pub unpaid_subcontract: i64,
    pub usable_cash: i64,
    pub runway_x10: Option<i64>,
    pub months: Vec<CashflowMonth>,
    pub entries: Vec<ForecastEntry>,
    pub cash_shortage: Option<CashShortage>,
    pub warnings: Vec<&'static str>,
}

fn parse_date(input: &str) -> CoreResult<NaiveDate> {
    let day = validate_exact_iso_date(input)?;
    valid_year(day.year())?;
    Ok(day)
}

struct Liquidity {
    account_ids: BTreeSet<i64>,
    balance: i64,
    safety_buffer: i64,
    omitted_future_balances: bool,
}

fn liquidity(conn: &Connection, as_of: &str) -> CoreResult<Liquidity> {
    let mut account_ids = BTreeSet::new();
    let (mut balance, mut safety_buffer) = (0i128, 0i128);
    let mut omitted_future_balances = false;
    for account in list_accounts(conn)? {
        if !account.is_active || account.account_type == "credit_card" {
            continue;
        }
        if account.balance_as_of.as_str() > as_of {
            omitted_future_balances = true;
            continue;
        }
        account_ids.insert(account.id);
        balance += i128::from(account.opening_balance);
        safety_buffer += i128::from(account.safety_buffer_amount);
    }
    Ok(Liquidity {
        account_ids,
        balance: yen_total(balance)?,
        safety_buffer: yen_total(safety_buffer)?,
        omitted_future_balances,
    })
}

fn recurrence_step(cycle: &str) -> Option<i32> {
    match cycle {
        "monthly" => Some(1),
        "quarterly" => Some(3),
        "yearly" => Some(12),
        _ => None,
    }
}

fn recurrence_days(anchor: &str, step: i32, first: &str, end: &str) -> CoreResult<Vec<String>> {
    let base = validate_exact_iso_date(anchor)?;
    let minimum = validate_exact_iso_date(first)?;
    let before = (minimum.year() - base.year()) * 12 + minimum.month() as i32 - base.month() as i32;
    let mut offset = (before.max(0) / step) * step;
    let mut dates = Vec::new();
    loop {
        let day = add_months(anchor, offset)?;
        if day.as_str() >= end {
            break;
        }
        if day.as_str() >= first {
            dates.push(day);
        }
        offset += step;
    }
    Ok(dates)
}

fn manual_entries(
    schedules: &[CashflowSchedule],
    receivable_ids: &BTreeSet<i64>,
    known_obligations: &BTreeSet<i64>,
    liquidity: &Liquidity,
    as_of: &str,
    end: &str,
) -> CoreResult<Vec<ForecastEntry>> {
    let mut entries = Vec::new();
    for plan in schedules {
        if plan.status != "planned"
            || plan
                .cash_account_id
                .is_some_and(|id| !liquidity.account_ids.contains(&id))
            || plan
                .linked_order_id
                .is_some_and(|id| !receivable_ids.contains(&id))
            || plan
                .linked_obligation_id
                .is_some_and(|id| !known_obligations.contains(&id))
        {
            continue;
        }
        let days = if let Some(step) = recurrence_step(&plan.recurrence) {
            recurrence_days(&plan.expected_date, step, as_of, end)?
        } else {
            let day = plan.expected_date.as_str().max(as_of);
            if day >= end {
                continue;
            }
            vec![day.to_owned()]
        };
        entries.extend(days.into_iter().map(|expected_date| ForecastEntry {
            expected_date,
            direction: plan.direction.clone(),
            source: "manual",
            title: plan.title.clone(),
            amount: Some(plan.amount),
            reference_id: plan.id,
        }));
    }
    Ok(entries)
}

fn generated_recurring_entries(
    conn: &Connection,
    as_of: &str,
    end: &str,
) -> CoreResult<Vec<ForecastEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, plan_name, amount_tax_included, next_billing_date, billing_period
         FROM recurring_billings WHERE status = 'active' AND next_billing_date < ?1",
    )?;
    let mut rows = stmt.query([end])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let (id, name, amount, anchor, cycle): (i64, String, i64, String, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        let Some(step) = recurrence_step(&cycle) else {
            continue;
        };
        if amount <= 0 || validate_exact_iso_date(&anchor).is_err() {
            continue;
        }
        let days = if anchor.as_str() < as_of {
            let mut days = recurrence_days(&anchor, step, as_of, end)?;
            if days.first().is_none_or(|first| first != as_of) {
                days.insert(0, as_of.to_owned());
            }
            days
        } else {
            recurrence_days(&anchor, step, as_of, end)?
        };
        entries.extend(days.into_iter().map(|expected_date| ForecastEntry {
            expected_date,
            direction: "inflow".into(),
            source: "recurring_billing",
            title: name.clone(),
            amount: Some(amount),
            reference_id: id,
        }));
    }
    Ok(entries)
}

fn subcontract_entries(
    conn: &Connection,
    as_of: &str,
    end: &str,
) -> CoreResult<(Vec<ForecastEntry>, i64)> {
    let mut stmt = conn.prepare(
        "SELECT id, title, COALESCE(paid_on,due_date), net_payable FROM subcontractor_orders
         WHERE status IN ('ordered','delivered','accepted') OR (status='paid' AND paid_on>?1)",
    )?;
    let mut rows = stmt.query([as_of])?;
    let mut unpaid = 0i128;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let (id, title, due, amount): (i64, String, String, i64) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        if amount <= 0 {
            continue;
        }
        unpaid += i128::from(amount);
        let day = legacy_ledger_day(&due).unwrap_or_else(|| as_of.to_owned());
        let date = day.as_str().max(as_of);
        if date < end {
            entries.push(ForecastEntry {
                expected_date: date.into(),
                direction: "outflow".into(),
                source: UNPAID_SUBCONTRACT,
                title,
                amount: Some(amount),
                reference_id: id,
            });
        }
    }
    for tax in super::subcontracts::outstanding_withholding(conn, as_of, true)? {
        let day = tax.due_date.as_str().max(as_of);
        if day < end {
            entries.push(ForecastEntry {
                expected_date: day.into(),
                direction: "outflow".into(),
                source: "subcontract_withholding",
                title: format!("外注源泉の納付・{}", tax.title),
                amount: Some(tax.amount),
                reference_id: tax.order_id,
            });
        }
    }
    Ok((entries, yen_total(unpaid)?))
}

struct SavedTax {
    reserve: i64,
    consumption: i64,
    breakdown: Value,
}

fn tax_snapshots(conn: &Connection, as_of: &str) -> CoreResult<BTreeMap<i32, SavedTax>> {
    let mut stmt = conn.prepare(
        "SELECT fiscal_year, total_tax_reserve_needed, est_consumption_tax, breakdown_json
         FROM tax_reserve_snapshots WHERE as_of_date <= ?1
         ORDER BY fiscal_year, as_of_date DESC, id DESC",
    )?;
    let mut rows = stmt.query([as_of])?;
    let mut snapshots = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let year: i32 = row.get(0)?;
        if let std::collections::btree_map::Entry::Vacant(entry) = snapshots.entry(year) {
            let raw: String = row.get(3)?;
            entry.insert(SavedTax {
                reserve: row.get(1)?,
                consumption: row.get(2)?,
                breakdown: serde_json::from_str(&raw)?,
            });
        }
    }
    Ok(snapshots)
}

fn tax_amount(rule: &str, snapshot: &SavedTax) -> Option<i64> {
    let read = |pointer| {
        snapshot
            .breakdown
            .pointer(pointer)
            .and_then(Value::as_i64)
            .filter(|&value| value >= 0)
    };
    match rule {
        "income_tax_return" => read("/exactFields/incomeTaxPaymentDue"),
        "estimated_income_tax_1" | "estimated_income_tax_2" => {
            match snapshot
                .breakdown
                .pointer("/exactFields/prepayment/required")
                .and_then(Value::as_bool)
            {
                Some(true) => {
                    let installment = read("/exactFields/prepayment/installmentAmount")?;
                    let paid = read("/exactFields/prepaymentPaid").unwrap_or_default();
                    // Apply recorded advances to the earliest installment first.
                    let paid_for_slot = if rule == "estimated_income_tax_1" {
                        paid
                    } else {
                        paid.saturating_sub(installment).max(0)
                    };
                    Some(installment.saturating_sub(paid_for_slot).max(0))
                }
                Some(false) => Some(0),
                None => None,
            }
        }
        "consumption_tax_return" => read("/inputs/consumptionTaxManual")
            .or_else(|| (snapshot.consumption > 0).then_some(snapshot.consumption)),
        _ => None,
    }
}

struct Obligation {
    id: i64,
    title: String,
    due: Option<String>,
    rule: Option<String>,
    year: Option<i32>,
}

fn open_obligations(conn: &Connection) -> CoreResult<Vec<Obligation>> {
    let mut stmt =
        conn.prepare("SELECT id, title, due_date, rule_key, fiscal_year,status FROM obligations")?;
    let mut rows = stmt.query([])?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        if super::obligations::is_closed(&row.get::<_, String>(5)?) {
            continue;
        }
        out.push(Obligation {
            id: row.get(0)?,
            title: row.get(1)?,
            due: row.get(2)?,
            rule: row.get(3)?,
            year: row.get(4)?,
        });
    }
    Ok(out)
}

fn is_income_advance(rule: &str) -> bool {
    matches!(rule, "estimated_income_tax_1" | "estimated_income_tax_2")
}

fn tax_entries(
    obligations: &[Obligation],
    linked_ids: &BTreeSet<i64>,
    snapshots: &BTreeMap<i32, SavedTax>,
    schedules: &[CashflowSchedule],
    manual: &[ForecastEntry],
    as_of: &str,
    end: &str,
) -> Vec<ForecastEntry> {
    let advance_years: BTreeMap<_, _> = obligations
        .iter()
        .filter_map(|obligation| {
            is_income_advance(obligation.rule.as_deref()?)
                .then_some((obligation.id, obligation.year?))
        })
        .collect();
    let manual_advance_years: BTreeMap<_, _> = schedules
        .iter()
        .filter_map(|schedule| {
            Some((
                schedule.id,
                *advance_years.get(&schedule.linked_obligation_id?)?,
            ))
        })
        .collect();
    let mut advances = BTreeMap::<i32, Vec<(&str, i64)>>::new();
    for entry in manual {
        if let (Some(&year), Some(amount)) =
            (manual_advance_years.get(&entry.reference_id), entry.amount)
        {
            advances
                .entry(year)
                .or_default()
                .push((&entry.expected_date, amount));
        }
    }

    let mut projected = Vec::new();
    for obligation in obligations {
        let Some(rule) = obligation.rule.as_deref() else {
            continue;
        };
        if linked_ids.contains(&obligation.id)
            || !(is_income_advance(rule)
                || matches!(rule, "income_tax_return" | "consumption_tax_return"))
        {
            continue;
        }
        let Some(day) = obligation.due.as_deref().and_then(legacy_ledger_day) else {
            continue;
        };
        let date = day.as_str().max(as_of);
        if date >= end {
            continue;
        }
        let amount = obligation
            .year
            .and_then(|year| snapshots.get(&year))
            .and_then(|tax| tax_amount(rule, tax));
        if amount == Some(0) {
            continue;
        }
        projected.push((
            obligation,
            ForecastEntry {
                expected_date: date.into(),
                direction: "outflow".into(),
                source: "tax_calendar",
                title: obligation.title.clone(),
                amount,
                reference_id: obligation.id,
            },
        ));
    }
    for (obligation, entry) in &projected {
        if let (Some(&year), Some(amount)) = (advance_years.get(&obligation.id), entry.amount) {
            advances
                .entry(year)
                .or_default()
                .push((&entry.expected_date, amount));
        }
    }

    projected
        .iter()
        .filter_map(|(obligation, entry)| {
            let mut entry = entry.clone();
            if obligation.rule.as_deref() == Some("income_tax_return") {
                if let (Some(due), Some(advances)) = (
                    entry.amount,
                    obligation.year.and_then(|year| advances.get(&year)),
                ) {
                    let preceding: i128 = advances
                        .iter()
                        .filter(|(date, _)| *date <= entry.expected_date.as_str())
                        .map(|(_, amount)| i128::from(*amount))
                        .sum();
                    entry.amount = Some(due - (preceding.min(i128::from(due)) as i64));
                }
            }
            (entry.amount != Some(0)).then_some(entry)
        })
        .collect()
}

struct Forecast {
    entries: Vec<ForecastEntry>,
    tax_reserve_needed: Option<i64>,
    tax_reserve_fiscal_year: Option<i32>,
    unpaid_subcontract: i64,
    partial_refund: bool,
    invalid_dates: bool,
    pending_order_date_estimated: bool,
}

fn forecast(
    conn: &Connection,
    liquidity: &Liquidity,
    as_of: NaiveDate,
    end: NaiveDate,
) -> CoreResult<Forecast> {
    let start = format_iso_date(as_of);
    let end = format_iso_date(end);
    let schedules = list_schedules(conn)?;
    let mut orders = receivables::list(conn, as_of, ReceivableScope::All)?;
    let partial_refund = orders
        .iter()
        .any(|r| r.warnings.iter().any(|w| w == "unknown_refund_amount"));
    let invalid_dates = orders.iter().any(|r| {
        r.warnings
            .iter()
            .any(|w| matches!(w.as_str(), "invalid_order_date" | "invalid_payment_date"))
    });
    orders.retain(|r| r.outstanding_amount > 0);
    let obligations = open_obligations(conn)?;
    let mut receivable_ids: BTreeSet<_> = orders.iter().map(|order| order.id).collect();
    // A scheduled receipt for a future sale is still an explicit forecast.
    if schedules.iter().any(|p| p.linked_order_id.is_some()) {
        let mut future = conn.prepare("SELECT id,ordered_at FROM orders WHERE ordered_at > ?1")?;
        let mut rows = future.query([&start])?;
        while let Some(row) = rows.next()? {
            if legacy_ledger_day(&row.get::<_, String>(1)?).is_some_and(|d| d > start) {
                receivable_ids.insert(row.get(0)?);
            }
        }
    }
    let obligation_ids = obligations.iter().map(|obligation| obligation.id).collect();
    let mut entries = manual_entries(
        &schedules,
        &receivable_ids,
        &obligation_ids,
        liquidity,
        &start,
        &end,
    )?;
    entries.extend(super::fixed_costs::entries(conn, &start, &end)?);
    let overriding_schedules = schedules.iter().filter(|plan| {
        plan.status == "planned"
            && plan
                .cash_account_id
                .is_none_or(|id| liquidity.account_ids.contains(&id))
    });
    let overrides_order: BTreeSet<_> = overriding_schedules
        .clone()
        .filter_map(|p| p.linked_order_id)
        .collect();
    let overrides_tax: BTreeSet<_> = overriding_schedules
        .filter_map(|p| p.linked_obligation_id)
        .collect();
    let mut estimated_order_date = false;
    for order in orders {
        let day = order.ordered_on.as_str().max(start.as_str());
        if overrides_order.contains(&order.id) || day >= end.as_str() {
            continue;
        }
        entries.push(ForecastEntry {
            expected_date: day.into(),
            direction: "inflow".into(),
            source: "receivable",
            title: format!("受注 {}", order.order_no),
            amount: Some(order.outstanding_amount),
            reference_id: order.id,
        });
        estimated_order_date = true;
    }
    entries.extend(generated_recurring_entries(conn, &start, &end)?);
    let (vendor_entries, unpaid_subcontract) = subcontract_entries(conn, &start, &end)?;
    entries.extend(vendor_entries);
    let snapshots = tax_snapshots(conn, &start)?;
    let current_year = as_of.year();
    let previous_year = current_year - 1;
    let reserve = snapshots
        .get(&current_year)
        .map(|snapshot| (current_year, snapshot))
        .or_else(|| {
            let snapshot = snapshots.get(&previous_year)?;
            obligations
                .iter()
                .any(|obligation| {
                    obligation.year == Some(previous_year)
                        && obligation.rule.as_deref().is_some_and(|rule| {
                            matches!(
                                rule,
                                "income_tax_return"
                                    | "consumption_tax_return"
                                    | "estimated_income_tax_1"
                                    | "estimated_income_tax_2"
                            ) && tax_amount(rule, snapshot) != Some(0)
                        })
                })
                .then_some((previous_year, snapshot))
        });
    let statutory = tax_entries(
        &obligations,
        &overrides_tax,
        &snapshots,
        &schedules,
        &entries,
        &start,
        &end,
    );
    entries.extend(statutory);
    entries.sort_by(|a, b| {
        a.expected_date
            .cmp(&b.expected_date)
            .then(a.source.cmp(b.source))
            .then(a.reference_id.cmp(&b.reference_id))
    });
    Ok(Forecast {
        entries,
        tax_reserve_needed: reserve.map(|(_, snapshot)| snapshot.reserve),
        tax_reserve_fiscal_year: reserve.map(|(year, _)| year),
        unpaid_subcontract,
        partial_refund,
        invalid_dates,
        pending_order_date_estimated: estimated_order_date,
    })
}

#[derive(Default)]
struct Movements {
    incoming: i128,
    outgoing: i128,
}

impl Movements {
    fn add(&mut self, entry: &ForecastEntry) {
        let amount = i128::from(entry.amount.unwrap_or(0));
        if entry.direction == "inflow" {
            self.incoming += amount;
        } else {
            self.outgoing += amount;
        }
    }

    fn net(&self) -> i128 {
        self.incoming - self.outgoing
    }
}

fn aggregate_by_month(entries: &[ForecastEntry]) -> BTreeMap<&str, Movements> {
    let mut movements = BTreeMap::<&str, Movements>::new();
    for entry in entries {
        movements
            .entry(&entry.expected_date[..7])
            .or_default()
            .add(entry);
    }
    movements
}

fn find_cash_shortage(
    entries: &[ForecastEntry],
    liquidity: &Liquidity,
    today: NaiveDate,
) -> CoreResult<Option<CashShortage>> {
    let today_str = format_iso_date(today);
    let last = format_iso_date(today + chrono::Duration::days(60));
    let buffer = i128::from(liquidity.safety_buffer);
    let shortage = |date: String, balance| -> CoreResult<CashShortage> {
        Ok(CashShortage {
            date,
            balance: yen_total(balance)?,
            safety_buffer_amount: liquidity.safety_buffer,
        })
    };
    let mut balance = i128::from(liquidity.balance);
    if balance < buffer {
        return shortage(today_str, balance).map(Some);
    }
    let mut totals = BTreeMap::<&str, Movements>::new();
    for entry in entries {
        if entry.expected_date.as_str() <= last.as_str() {
            totals.entry(&entry.expected_date).or_default().add(entry);
        }
    }
    for (day, movement) in totals {
        balance += movement.net();
        if balance < buffer {
            return shortage(day.to_owned(), balance).map(Some);
        }
    }
    Ok(None)
}

pub fn summary(
    conn: &Connection,
    from_month: Option<&str>,
    months: i32,
    as_of: Option<&str>,
) -> CoreResult<CashflowSummary> {
    summary_with_cash(conn, from_month, months, as_of, None)
}

pub(crate) fn summary_with_cash(
    conn: &Connection,
    from_month: Option<&str>,
    months: i32,
    as_of: Option<&str>,
    cash_on_hand: Option<i64>,
) -> CoreResult<CashflowSummary> {
    if !(1..=120).contains(&months) {
        return Err(CoreError::validation(
            "表示期間は1〜120か月で指定してください。",
        ));
    }
    let as_of = as_of.map(str::to_owned).unwrap_or_else(today_iso);
    let today = receivables::resolve_as_of(Some(&as_of))?;
    valid_year(today.year())?;
    let as_of_month = &as_of[..7];
    let from = from_month.unwrap_or(as_of_month).to_owned();
    validate_year_month(&from)?;
    let first = format!("{from}-01");
    parse_date(&first)?;
    let last = add_months(&first, months)?;
    let horizon = validate_exact_iso_date(&last)?.max(today + chrono::Duration::days(61));
    let mut liquidity = liquidity(conn, &as_of)?;
    // An explicit snapshot can supply a starting balance when there are no usable accounts.
    if liquidity.account_ids.is_empty() {
        if let Some(cash) = cash_on_hand {
            liquidity.balance = cash;
        }
    }
    let forecast = forecast(conn, &liquidity, today, horizon)?;
    let future = aggregate_by_month(&forecast.entries);
    let has_balance = cash_on_hand.is_some() || !liquidity.account_ids.is_empty();
    let zero = Movements::default();
    let mut balance = i128::from(liquidity.balance);
    for movement in future.range(..from.as_str()).map(|(_, movement)| movement) {
        balance += movement.net();
    }
    let mut months_out = Vec::new();
    let (mut burn, mut projected_months) = (0i128, 0i128);
    for offset in 0..months {
        let month = add_months(&first, offset)?[..7].to_owned();
        if month.as_str() < as_of_month {
            months_out.push(CashflowMonth {
                month,
                opening_balance: None,
                inflow: None,
                outflow: None,
                closing_balance: None,
            });
            continue;
        }
        let movements = future.get(month.as_str()).unwrap_or(&zero);
        let opening_balance = has_balance.then(|| yen_total(balance)).transpose()?;
        balance += movements.net();
        let closing_balance = has_balance.then(|| yen_total(balance)).transpose()?;
        burn -= movements.net();
        projected_months += 1;
        months_out.push(CashflowMonth {
            month,
            opening_balance,
            inflow: Some(yen_total(movements.incoming)?),
            outflow: Some(yen_total(movements.outgoing)?),
            closing_balance,
        });
    }
    let runway = if has_balance && burn > 0 {
        Some(yen_total(
            i128::from(liquidity.balance.max(0)) * 10 * projected_months / burn,
        )?)
    } else {
        None
    };
    let mut warnings =
        vec!["登録した残高から予定を反映した予測です。基準月より前の残高は表示しません。"];
    if !has_balance {
        warnings.push("基準日までに登録した有効な現預金口座がありません。");
    }
    if liquidity.omitted_future_balances {
        warnings.push("基準日より後の口座残高は集計に含めていません。");
    }
    if forecast.tax_reserve_needed.is_none() {
        warnings.push("基準年分の納税積立の保存結果がないため、可処分キャッシュは納税積立を差し引く前の参考額です。");
    }
    if forecast
        .tax_reserve_fiscal_year
        .is_some_and(|year| year < today.year())
    {
        warnings.push(
            "基準年分の納税積立が未保存のため、支払期限が残る前年分の保存結果を使用しています。",
        );
    }
    if forecast.pending_order_date_estimated {
        warnings.push("手入力の予定がない未収受注は、基準日を入金予定日として仮置きしています。");
    }
    if forecast.invalid_dates {
        warnings.push("日付の不正な受注・入金を集計から除外しました。");
    }
    if forecast.partial_refund {
        warnings.push("返金額が未記録の注文があります。一部返金は返金前の金額で試算しています。");
    }
    if forecast.entries.iter().any(|entry| entry.amount.is_none()) {
        warnings.push("金額が未確定の納税期限は一覧に表示し、残高計算には含めていません。住民税や国保の金額と期限は通知書から出金予定に登録してください。");
    }
    let cash_shortage = if has_balance {
        find_cash_shortage(&forecast.entries, &liquidity, today)?
    } else {
        None
    };
    Ok(CashflowSummary {
        as_of,
        from,
        account_count: liquidity.account_ids.len(),
        cash_on_hand: liquidity.balance,
        safety_buffer_amount: liquidity.safety_buffer,
        tax_reserve_needed: forecast.tax_reserve_needed,
        tax_reserve_fiscal_year: forecast.tax_reserve_fiscal_year,
        unpaid_subcontract: forecast.unpaid_subcontract,
        usable_cash: yen_total(
            i128::from(liquidity.balance)
                - i128::from(forecast.tax_reserve_needed.unwrap_or(0))
                - i128::from(forecast.unpaid_subcontract),
        )?,
        runway_x10: runway,
        months: months_out,
        cash_shortage,
        warnings,
        entries: forecast
            .entries
            .into_iter()
            .filter(|entry| entry.expected_date >= first && entry.expected_date < last)
            .collect(),
    })
}

pub fn shortage_alert(conn: &Connection, day: &str) -> CoreResult<Option<AgendaAlert>> {
    let Some(day) = legacy_ledger_day(day) else {
        return Ok(None);
    };
    let today = parse_date(&day)?;
    let liquidity = liquidity(conn, &day)?;
    if liquidity.account_ids.is_empty() {
        return Ok(None);
    }
    let forecast = forecast(conn, &liquidity, today, today + chrono::Duration::days(61))?;
    let Some(shortage) = find_cash_shortage(&forecast.entries, &liquidity, today)? else {
        return Ok(None);
    };
    let reference = BTreeMap::from([
        ("balance".into(), json!(shortage.balance)),
        (
            "safetyBufferAmount".into(),
            json!(shortage.safety_buffer_amount),
        ),
    ]);
    Ok(Some(AgendaAlert {
        kind: "cash_shortage".into(),
        severity: if shortage.date == day {
            "overdue"
        } else {
            "due_soon"
        }
        .into(),
        title: format!(
            "予測残高が安全残高を下回ります（{}円 / 安全残高{}円）",
            shortage.balance, shortage.safety_buffer_amount
        ),
        due_date: Some(shortage.date),
        reference,
    }))
}

pub(super) fn safety_buffer(c: &Connection, as_of: &str) -> CoreResult<i64> {
    Ok(liquidity(c, as_of)?.safety_buffer)
}
