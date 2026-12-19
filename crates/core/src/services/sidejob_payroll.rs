use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::schema::{valid_year, CalendarTemplate, IncomeTaxRules, RulesV1};
use crate::services::{
    agenda::AgendaAlert,
    apportionment::{backup_deleted_row, yen_total},
    profile::BusinessProfile,
};
use crate::util::{
    dates::{
        add_months, due_status, format_iso_date, today_iso, validate_exact_iso_date, DueStatus,
    },
    money::{apply_bps, floor_to_unit, RoundMode},
    validate::{nullable_text, require_text},
};

const SLIPS: &str = "salary_withholding_slips";
const WORKERS: &str = "payroll_workers";
const PAYMENTS: &str = "payroll_payments";

#[derive(Clone, Copy, Default)]
pub struct Settings {
    pub side_job_enabled: bool,
    pub payroll_enabled: bool,
    pub blue_return_enabled: bool,
}

impl Settings {
    pub fn from_profile(profile: Option<&BusinessProfile>) -> Self {
        profile
            .map(|p| Self {
                side_job_enabled: p.tax.side_job_enabled,
                payroll_enabled: p.tax.payroll_enabled,
                blue_return_enabled: p.blue_return_enabled,
            })
            .unwrap_or_default()
    }
    fn check(self, side_job: bool) -> CoreResult<()> {
        if if side_job {
            self.side_job_enabled
        } else {
            self.payroll_enabled
        } {
            Ok(())
        } else {
            Err(CoreError::conflict(
                "optional_module_disabled",
                if side_job {
                    "事業プロフィールで副業を有効にしてください"
                } else {
                    "事業プロフィールで専従者・給与を有効にしてください"
                },
            ))
        }
    }
}

fn settings(conn: &Connection) -> CoreResult<Settings> {
    Ok(Settings::from_profile(
        super::profile::list_profiles(conn)?.first(),
    ))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record<T> {
    pub id: i64,
    #[serde(flatten)]
    pub data: T,
    pub created_at: String,
    pub updated_at: String,
}

fn patch_data<T: Serialize + DeserializeOwned>(
    old: Option<&Record<T>>,
    patch: Value,
) -> CoreResult<T> {
    let changes = patch
        .as_object()
        .ok_or_else(|| CoreError::validation("入力項目を確認してください"))?;
    let mut merged = old
        .map(|record| serde_json::to_value(&record.data))
        .transpose()?
        .unwrap_or_else(|| json!({}));
    for (key, value) in changes {
        merged[key] = value.clone();
    }
    serde_json::from_value(merged).map_err(|error| CoreError::validation(error.to_string()))
}

fn notice_text(value: Option<String>) -> CoreResult<Option<String>> {
    let value = nullable_text(value.as_deref());
    if value
        .as_deref()
        .is_some_and(super::subcontracts::contains_personal_number)
    {
        return Err(CoreError::validation("個人番号は入力できません"));
    }
    Ok(value)
}

fn label(value: &str, field: &str) -> CoreResult<String> {
    let value = require_text(Some(value), field)?;
    if super::subcontracts::contains_personal_number(&value) {
        return Err(CoreError::validation("個人番号は入力できません"));
    }
    Ok(value)
}

fn option_date(value: Option<String>) -> CoreResult<Option<String>> {
    let value = nullable_text(value.as_deref());
    if let Some(day) = &value {
        valid_year(validate_exact_iso_date(day)?.year())?;
    }
    Ok(value)
}

fn check_attachment(conn: &Connection, id: Option<i64>, existing: Option<i64>) -> CoreResult<()> {
    if id.is_some() && id != existing {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachments WHERE id=?1 AND deleted_at IS NULL)",
            [id],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(CoreError::validation("指定された証憑が見つかりません"));
        }
    }
    Ok(())
}

fn enabled_by_default() -> bool {
    true
}
fn monthly() -> String {
    "monthly".into()
}
fn kou() -> String {
    "kou".into()
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SalarySlip {
    pub fiscal_year: i32,
    pub employer_name: String,
    pub gross_salary: i64,
    #[serde(default = "enabled_by_default")]
    pub year_end_adjusted: bool,
    pub income_after_salary_deduction: Option<i64>,
    #[serde(default)]
    pub total_income_deductions: i64,
    #[serde(default)]
    pub withheld_income_tax: i64,
    #[serde(default)]
    pub social_insurance_paid: i64,
    #[serde(default)]
    pub resident_tax_self_collection_checked: bool,
    pub attachment_id: Option<i64>,
    pub note: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Worker {
    pub name: String,
    pub worker_type: String,
    #[serde(default = "kou")]
    pub withholding_column: String,
    #[serde(default)]
    pub dependents_count: i64,
    #[serde(default)]
    pub special_payment_delivery_enabled: bool,
    pub blue_family_notification_filed_on: Option<String>,
    #[serde(default)]
    pub blue_family_eligibility_confirmed: bool,
    pub hired_on: Option<String>,
    pub terminated_on: Option<String>,
    #[serde(default = "enabled_by_default")]
    pub is_active: bool,
    pub note: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Payment {
    pub worker_id: i64,
    pub fiscal_year: i32,
    pub pay_month: String,
    pub paid_on: String,
    pub gross_pay: i64,
    #[serde(default)]
    pub non_taxable_commute: i64,
    #[serde(default)]
    pub social_insurance_withheld: i64,
    #[serde(default)]
    pub income_tax_withheld: i64,
    #[serde(default)]
    pub resident_tax_withheld: i64,
    pub net_pay: Option<i64>,
    #[serde(default = "monthly")]
    pub withholding_remittance_period: String,
    pub withholding_remitted_on: Option<String>,
    #[serde(default)]
    pub year_end_adjustment_done: bool,
    pub expense_id: Option<i64>,
    pub note: Option<String>,
}

fn salary_rows(
    conn: &Connection,
    id: Option<i64>,
    year: Option<i32>,
) -> CoreResult<Vec<Record<SalarySlip>>> {
    let mut stmt=conn.prepare(
        "SELECT id,fiscal_year,employer_name,gross_salary,year_end_adjusted,income_after_salary_deduction,
                total_income_deductions,withheld_income_tax,social_insurance_paid,
                resident_tax_self_collection_checked,attachment_id,note,created_at,updated_at
           FROM salary_withholding_slips WHERE (?1 IS NULL OR id=?1) AND (?2 IS NULL OR fiscal_year=?2)
          ORDER BY fiscal_year DESC,id",
    )?;
    let rows = stmt.query_map(params![id, year], |r| {
        Ok(Record {
            id: r.get(0)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
            data: SalarySlip {
                fiscal_year: r.get(1)?,
                employer_name: r.get(2)?,
                gross_salary: r.get(3)?,
                year_end_adjusted: r.get(4)?,
                income_after_salary_deduction: r.get(5)?,
                total_income_deductions: r.get(6)?,
                withheld_income_tax: r.get(7)?,
                social_insurance_paid: r.get(8)?,
                resident_tax_self_collection_checked: r.get(9)?,
                attachment_id: r.get(10)?,
                note: r.get(11)?,
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn worker_rows(conn: &Connection, id: Option<i64>) -> CoreResult<Vec<Record<Worker>>> {
    let mut stmt=conn.prepare(
        "SELECT id,name,worker_type,withholding_column,dependents_count,special_payment_delivery_enabled,
                blue_family_notification_filed_on,blue_family_eligibility_confirmed,hired_on,terminated_on,is_active,
                note,created_at,updated_at
           FROM payroll_workers WHERE (?1 IS NULL OR id=?1) ORDER BY is_active DESC,name,id",
    )?;
    let rows = stmt.query_map([id], |r| {
        Ok(Record {
            id: r.get(0)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
            data: Worker {
                name: r.get(1)?,
                worker_type: r.get(2)?,
                withholding_column: r.get(3)?,
                dependents_count: r.get(4)?,
                special_payment_delivery_enabled: r.get(5)?,
                blue_family_notification_filed_on: r.get(6)?,
                blue_family_eligibility_confirmed: r.get(7)?,
                hired_on: r.get(8)?,
                terminated_on: r.get(9)?,
                is_active: r.get(10)?,
                note: r.get(11)?,
            },
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn read_payment(r: &Row<'_>) -> rusqlite::Result<Record<Payment>> {
    Ok(Record {
        id: r.get(0)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
        data: Payment {
            worker_id: r.get(1)?,
            fiscal_year: r.get(2)?,
            pay_month: r.get(3)?,
            paid_on: r.get(4)?,
            gross_pay: r.get(5)?,
            non_taxable_commute: r.get(6)?,
            social_insurance_withheld: r.get(7)?,
            income_tax_withheld: r.get(8)?,
            resident_tax_withheld: r.get(9)?,
            net_pay: r.get(10)?,
            withholding_remittance_period: r.get(11)?,
            withholding_remitted_on: r.get(12)?,
            year_end_adjustment_done: r.get(13)?,
            expense_id: r.get(14)?,
            note: r.get(17)?,
        },
    })
}

fn payment_rows(
    conn: &Connection,
    id: Option<i64>,
    year: Option<i32>,
) -> CoreResult<Vec<Record<Payment>>> {
    let mut stmt=conn.prepare(
        "SELECT id,worker_id,fiscal_year,pay_month,paid_on,gross_pay,non_taxable_commute,
                social_insurance_withheld,income_tax_withheld,resident_tax_withheld,net_pay,
                COALESCE(withholding_remittance_period,'monthly'),withholding_remitted_on,year_end_adjustment_done,
                expense_id,created_at,updated_at,note
           FROM payroll_payments WHERE (?1 IS NULL OR id=?1) AND (?2 IS NULL OR fiscal_year=?2)
          ORDER BY paid_on DESC,id",
    )?;
    let rows = stmt.query_map(params![id, year], read_payment)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn list_slips(conn: &Connection, year: Option<i32>) -> CoreResult<Vec<Record<SalarySlip>>> {
    if let Some(year) = year {
        valid_year(year)?;
    }
    if !settings(conn)?.side_job_enabled {
        return Ok(Vec::new());
    }
    salary_rows(conn, None, year)
}
pub fn get_slip(conn: &Connection, id: i64) -> CoreResult<Option<Record<SalarySlip>>> {
    if !settings(conn)?.side_job_enabled {
        return Ok(None);
    }
    Ok(salary_rows(conn, Some(id), None)?.pop())
}
pub fn list_workers(conn: &Connection) -> CoreResult<Vec<Record<Worker>>> {
    if !settings(conn)?.payroll_enabled {
        return Ok(Vec::new());
    }
    worker_rows(conn, None)
}
pub fn get_worker(conn: &Connection, id: i64) -> CoreResult<Option<Record<Worker>>> {
    if !settings(conn)?.payroll_enabled {
        return Ok(None);
    }
    Ok(worker_rows(conn, Some(id))?.pop())
}
pub fn list_payments(conn: &Connection, year: Option<i32>) -> CoreResult<Vec<Record<Payment>>> {
    if let Some(year) = year {
        valid_year(year)?;
    }
    if !settings(conn)?.payroll_enabled {
        return Ok(Vec::new());
    }
    payment_rows(conn, None, year)
}
pub fn get_payment(conn: &Connection, id: i64) -> CoreResult<Option<Record<Payment>>> {
    if !settings(conn)?.payroll_enabled {
        return Ok(None);
    }
    Ok(payment_rows(conn, Some(id), None)?.pop())
}

fn old_row<T>(found: Vec<Record<T>>, id: Option<i64>) -> CoreResult<Option<Record<T>>> {
    let value = found.into_iter().next();
    if id.is_some() && value.is_none() {
        return Err(CoreError::not_found("対象の記録がありません"));
    }
    Ok(value)
}

fn update_audit<T: Serialize>(
    conn: &Connection,
    actor: &str,
    entity: &str,
    old: &Record<T>,
    data: &T,
    updated_at: &str,
) -> CoreResult<()> {
    backup_deleted_row(conn, actor, entity, old.id, old)?;
    let after = Record {
        id: old.id,
        data,
        created_at: old.created_at.clone(),
        updated_at: updated_at.into(),
    };
    write_audit(
        conn,
        actor,
        "update",
        entity,
        Some(old.id.to_string()),
        Some(old),
        Some(&after),
    )
}

fn create_audit<T: Serialize>(
    conn: &Connection,
    actor: &str,
    entity: &str,
    record: &Record<T>,
) -> CoreResult<()> {
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        entity,
        Some(record.id.to_string()),
        None,
        Some(record),
    )
}

fn delete_audit<T: Serialize>(
    conn: &Connection,
    actor: &str,
    entity: &str,
    record: &Record<T>,
) -> CoreResult<()> {
    backup_deleted_row(conn, actor, entity, record.id, record)?;
    write_audit::<_, ()>(
        conn,
        actor,
        "delete",
        entity,
        Some(record.id.to_string()),
        Some(record),
        None,
    )
}

pub fn save_slip(
    conn: &mut Connection,
    id: Option<i64>,
    patch: Value,
    actor: &str,
) -> CoreResult<Record<SalarySlip>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(true)?;
    let old = match id {
        Some(id) => old_row(salary_rows(&tx, Some(id), None)?, Some(id))?,
        None => None,
    };
    let mut data: SalarySlip = patch_data(old.as_ref(), patch)?;
    valid_year(data.fiscal_year)?;
    data.employer_name = label(&data.employer_name, "勤務先名")?;
    data.note = notice_text(data.note)?;
    check_attachment(
        &tx,
        data.attachment_id,
        old.as_ref().and_then(|r| r.data.attachment_id),
    )?;
    if data.gross_salary < 0
        || data.total_income_deductions < 0
        || data.withheld_income_tax < 0
        || data.social_insurance_paid < 0
        || data
            .income_after_salary_deduction
            .is_some_and(|v| v < 0 || v > data.gross_salary)
        || i128::from(data.withheld_income_tax) + i128::from(data.social_insurance_paid)
            > i128::from(data.gross_salary)
    {
        return Err(CoreError::validation("源泉徴収票の金額を確認してください"));
    }
    let now: String = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    let data_params = params![
        data.fiscal_year,
        data.employer_name,
        data.gross_salary,
        data.year_end_adjusted,
        data.income_after_salary_deduction,
        data.total_income_deductions,
        data.withheld_income_tax,
        data.social_insurance_paid,
        data.resident_tax_self_collection_checked,
        data.attachment_id,
        data.note,
        now,
        id
    ];
    let saved = if let Some(old) = &old {
        update_audit(&tx, actor, SLIPS, old, &data, &now)?;
        tx.execute(
            "UPDATE salary_withholding_slips SET fiscal_year=?1,employer_name=?2,gross_salary=?3,year_end_adjusted=?4,
             income_after_salary_deduction=?5,total_income_deductions=?6,withheld_income_tax=?7,social_insurance_paid=?8,
             resident_tax_self_collection_checked=?9,attachment_id=?10,note=?11,updated_at=?12 WHERE id=?13",
            data_params,
        )?;
        old.id
    } else {
        tx.execute(
            "INSERT INTO salary_withholding_slips(fiscal_year,employer_name,gross_salary,year_end_adjusted,
             income_after_salary_deduction,total_income_deductions,withheld_income_tax,social_insurance_paid,
             resident_tax_self_collection_checked,attachment_id,note,updated_at,id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            data_params,
        )?;
        tx.last_insert_rowid()
    };
    let record = salary_rows(&tx, Some(saved), None)?
        .pop()
        .ok_or_else(|| CoreError::not_found("源泉徴収票がありません"))?;
    if old.is_none() {
        create_audit(&tx, actor, SLIPS, &record)?;
    }
    tx.commit()?;
    Ok(record)
}

pub fn delete_slip(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(true)?;
    let Some(record) = salary_rows(&tx, Some(id), None)?.pop() else {
        return Ok(false);
    };
    delete_audit(&tx, actor, SLIPS, &record)?;
    tx.execute("DELETE FROM salary_withholding_slips WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn save_worker(
    conn: &mut Connection,
    id: Option<i64>,
    patch: Value,
    actor: &str,
) -> CoreResult<Record<Worker>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(false)?;
    let old = match id {
        Some(id) => old_row(worker_rows(&tx, Some(id))?, Some(id))?,
        None => None,
    };
    let mut data: Worker = patch_data(old.as_ref(), patch)?;
    data.name = label(&data.name, "氏名")?;
    data.note = notice_text(data.note)?;
    data.hired_on = option_date(data.hired_on)?;
    data.terminated_on = option_date(data.terminated_on)?;
    data.blue_family_notification_filed_on = option_date(data.blue_family_notification_filed_on)?;
    if !matches!(
        data.worker_type.as_str(),
        "blue_family" | "employee" | "part_time"
    ) || !matches!(data.withholding_column.as_str(), "kou" | "otsu")
        || data.dependents_count < 0
        || data
            .terminated_on
            .as_ref()
            .zip(data.hired_on.as_ref())
            .is_some_and(|(end, start)| end < start)
    {
        return Err(CoreError::validation(
            "従業員区分・徴収欄と日付を確認してください",
        ));
    }
    if data.worker_type != "blue_family"
        && (data.blue_family_eligibility_confirmed
            || data.blue_family_notification_filed_on.is_some())
    {
        return Err(CoreError::validation(
            "専従者の届出情報は青色事業専従者に設定してください",
        ));
    }
    if let Some(old) = old
        .as_ref()
        .filter(|old| old.data.worker_type != data.worker_type)
    {
        let used: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM payroll_payments WHERE worker_id=?1)",
            [old.id],
            |r| r.get(0),
        )?;
        if used {
            return Err(CoreError::conflict(
                "worker_has_payments",
                "支払履歴のある従業員区分は変更できません",
            ));
        }
    }
    let now: String = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    let data_params = params![
        data.name,
        data.worker_type,
        data.withholding_column,
        data.dependents_count,
        data.special_payment_delivery_enabled,
        data.blue_family_notification_filed_on,
        data.blue_family_eligibility_confirmed,
        data.hired_on,
        data.terminated_on,
        data.is_active,
        data.note,
        now,
        id
    ];
    let saved = if let Some(old) = &old {
        update_audit(&tx, actor, WORKERS, old, &data, &now)?;
        tx.execute(
            "UPDATE payroll_workers SET name=?1,worker_type=?2,withholding_column=?3,dependents_count=?4,
             special_payment_delivery_enabled=?5,blue_family_notification_filed_on=?6,blue_family_eligibility_confirmed=?7,
             hired_on=?8,terminated_on=?9,is_active=?10,note=?11,updated_at=?12 WHERE id=?13",
             data_params,
        )?;
        old.id
    } else {
        tx.execute(
            "INSERT INTO payroll_workers(name,worker_type,withholding_column,dependents_count,special_payment_delivery_enabled,
             blue_family_notification_filed_on,blue_family_eligibility_confirmed,hired_on,terminated_on,is_active,note,updated_at,id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
             data_params,
        )?;
        tx.last_insert_rowid()
    };
    let record = worker_rows(&tx, Some(saved))?
        .pop()
        .ok_or_else(|| CoreError::not_found("従業員がありません"))?;
    if old.is_none() {
        create_audit(&tx, actor, WORKERS, &record)?;
    }
    tx.commit()?;
    Ok(record)
}

pub fn delete_worker(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(false)?;
    let Some(record) = worker_rows(&tx, Some(id))?.pop() else {
        return Ok(false);
    };
    let linked: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM payroll_payments WHERE worker_id=?1)
                OR EXISTS(SELECT 1 FROM deduction_records WHERE payroll_worker_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    if linked {
        return Err(CoreError::conflict(
            "worker_has_activity",
            "支払や控除を関連付けた従業員は無効にしてください",
        ));
    }
    delete_audit(&tx, actor, WORKERS, &record)?;
    tx.execute("DELETE FROM payroll_workers WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub(crate) fn check_worker_deduction(conn: &Connection, worker: i64, year: i32) -> CoreResult<()> {
    let row = worker_rows(conn, Some(worker))?
        .pop()
        .ok_or_else(|| CoreError::validation("関連する従業員がありません"))?;
    if row.data.worker_type != "blue_family" {
        return Ok(());
    }
    let has_salary:bool=conn.query_row(
       "SELECT EXISTS(SELECT 1 FROM payroll_payments WHERE worker_id=?1 AND fiscal_year=?2 AND gross_pay>0)",
       params![worker,year], |r|r.get(0),
    )?;
    if has_salary {
        Err(conflicting_deduction())
    } else {
        Ok(())
    }
}

pub(crate) fn payroll_expense_year_error() -> CoreError {
    CoreError::validation("給与支払と関連経費は同じ年分を指定してください")
}

fn conflicting_deduction() -> CoreError {
    CoreError::conflict(
        "blue_family_dependent_conflict",
        "同じ人の青色事業専従者給与と配偶者・扶養控除を併用できません",
    )
}

pub fn save_payment(
    conn: &mut Connection,
    id: Option<i64>,
    patch: Value,
    actor: &str,
) -> CoreResult<Record<Payment>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(false)?;
    let old = match id {
        Some(id) => old_row(payment_rows(&tx, Some(id), None)?, Some(id))?,
        None => None,
    };
    let supplied_net = patch.get("netPay").is_some();
    let mut data: Payment = patch_data(old.as_ref(), patch)?;
    // 紐づく経費(旧・新)の計上日も帳簿に効くため判定に含める。
    let linked = super::expenses::linked_expense_dates(
        &tx, old.as_ref().and_then(|r| r.data.expense_id), data.expense_id,
    )?;
    let mut touched = vec![
        old.as_ref().map(|r| r.data.paid_on.as_str()).unwrap_or_default(), data.paid_on.as_str(),
    ];
    touched.extend(linked.iter().map(String::as_str));
    super::period_guard::dates(&tx, actor, PAYMENTS, id, &touched)?;
    if !supplied_net {
        data.net_pay = None;
    }
    let worker = worker_rows(&tx, Some(data.worker_id))?
        .pop()
        .ok_or_else(|| CoreError::validation("従業員を選択してください"))?;
    if !worker.data.is_active
        && old
            .as_ref()
            .is_none_or(|row| row.data.worker_id != worker.id)
    {
        return Err(CoreError::validation("有効な従業員を選択してください"));
    }
    valid_year(data.fiscal_year)?;
    let day = validate_exact_iso_date(&data.paid_on)?;
    crate::util::dates::validate_year_month(&data.pay_month)?;
    data.withholding_remitted_on = option_date(data.withholding_remitted_on)?;
    data.note = notice_text(data.note)?;
    if day.year() != data.fiscal_year
        || worker
            .data
            .hired_on
            .as_ref()
            .is_some_and(|hired| hired > &data.paid_on)
        || data
            .withholding_remitted_on
            .as_ref()
            .is_some_and(|date| date < &data.paid_on || data.income_tax_withheld == 0)
    {
        return Err(CoreError::validation(
            "支払年・入社日・納付日の順序を確認してください",
        ));
    }
    if [
        data.gross_pay,
        data.non_taxable_commute,
        data.social_insurance_withheld,
        data.income_tax_withheld,
        data.resident_tax_withheld,
    ]
    .into_iter()
    .any(|n| n < 0)
        || data.non_taxable_commute > data.gross_pay
    {
        return Err(CoreError::validation(
            "給与・非課税通勤費・控除額を確認してください",
        ));
    }
    let net = i128::from(data.gross_pay)
        - i128::from(data.social_insurance_withheld)
        - i128::from(data.income_tax_withheld)
        - i128::from(data.resident_tax_withheld);
    if net < 0 || data.net_pay.is_some_and(|value| i128::from(value) != net) {
        return Err(CoreError::validation(
            "差引支給額は総支給額から各控除を引いた額です",
        ));
    }
    data.net_pay = Some(yen_total(net)?);
    let special = match data.withholding_remittance_period.as_str() {
        "monthly" => false,
        "special_h1" if day.month() <= 6 => true,
        "special_h2" if day.month() > 6 => true,
        _ => {
            return Err(CoreError::validation(
                "納期特例の期間と支払日を確認してください",
            ))
        }
    };
    let unchanged_approval = old.as_ref().is_some_and(|row| {
        row.data.worker_id == worker.id
            && row.data.withholding_remittance_period == data.withholding_remittance_period
            && row.data.paid_on == data.paid_on
    });
    if special && !worker.data.special_payment_delivery_enabled && !unchanged_approval {
        return Err(CoreError::validation(
            "承認済みの納期の特例を従業員の設定で確認してください",
        ));
    }
    if let Some(expense_id) = data.expense_id {
        let date: Option<String> = tx
            .query_row(
                "SELECT spent_at FROM expenses WHERE id=?1",
                [expense_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(date) = date else {
            return Err(CoreError::validation("関連経費が見つかりません"));
        };
        if !crate::util::dates::year_month(&date)?.starts_with(&format!("{:04}-", data.fiscal_year))
        {
            return Err(payroll_expense_year_error());
        }
    }
    if worker.data.worker_type == "blue_family" && data.gross_pay > 0 {
        let claimed:bool=tx.query_row(
           "SELECT EXISTS(SELECT 1 FROM deduction_records WHERE payroll_worker_id=?1 AND fiscal_year=?2
             AND deduction_type IN ('spouse','dependent') AND COALESCE(deductible_amount,paid_amount)>0)",
           params![worker.id,data.fiscal_year],|r|r.get(0),
        )?;
        if claimed {
            return Err(conflicting_deduction());
        }
    }
    let now: String = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    let values = params![
        data.worker_id,
        data.fiscal_year,
        data.pay_month,
        data.paid_on,
        data.gross_pay,
        data.non_taxable_commute,
        data.social_insurance_withheld,
        data.income_tax_withheld,
        data.resident_tax_withheld,
        data.net_pay,
        data.withholding_remittance_period,
        data.withholding_remitted_on,
        data.year_end_adjustment_done,
        data.expense_id,
        data.note,
        now,
        id
    ];
    let saved = if let Some(old) = &old {
        update_audit(&tx, actor, PAYMENTS, old, &data, &now)?;
        tx.execute(
            "UPDATE payroll_payments SET worker_id=?1,fiscal_year=?2,pay_month=?3,paid_on=?4,gross_pay=?5,
             non_taxable_commute=?6,social_insurance_withheld=?7,income_tax_withheld=?8,resident_tax_withheld=?9,
             net_pay=?10,withholding_remittance_period=?11,withholding_remitted_on=?12,year_end_adjustment_done=?13,
             expense_id=?14,note=?15,updated_at=?16 WHERE id=?17",values,
        )?;
        old.id
    } else {
        tx.execute(
            "INSERT INTO payroll_payments (worker_id,fiscal_year,pay_month,paid_on,gross_pay,non_taxable_commute,
             social_insurance_withheld,income_tax_withheld,resident_tax_withheld,net_pay,withholding_remittance_period,
             withholding_remitted_on,year_end_adjustment_done,expense_id,note,updated_at,id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",values,
        )?;
        tx.last_insert_rowid()
    };
    let record = payment_rows(&tx, Some(saved), None)?
        .pop()
        .ok_or_else(|| CoreError::not_found("給与支払記録がありません"))?;
    if old.is_none() {
        create_audit(&tx, actor, PAYMENTS, &record)?;
    }
    tx.commit()?;
    Ok(record)
}

pub fn delete_payment(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    settings(&tx)?.check(false)?;
    let Some(record) = payment_rows(&tx, Some(id), None)?.pop() else {
        return Ok(false);
    };
    let linked = super::expenses::linked_expense_dates(&tx, record.data.expense_id, None)?;
    let mut touched = vec![record.data.paid_on.as_str()];
    touched.extend(linked.iter().map(String::as_str));
    super::period_guard::dates(&tx, actor, PAYMENTS, Some(id), &touched)?;
    delete_audit(&tx, actor, PAYMENTS, &record)?;
    tx.execute("DELETE FROM payroll_payments WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Default)]
pub struct TaxAddon {
    pub salary_gross: i64,
    pub salary_income: i64,
    pub salary_withheld: i64,
    pub salary_social_insurance: i64,
    pub qualifying_slips: usize,
    pub year_end_adjusted_count: usize,
    pub unadjusted_salary_gross: i64,
    pub family_salary: i64,
    pub linked_payroll_expenses: i64,
    pub recorded_family_payments: bool,
    pub payroll_paid_gross: i64,
    pub warnings: Vec<String>,
}

fn salary_income(gross: i64, law: &IncomeTaxRules) -> CoreResult<i64> {
    if let Some(band) = law
        .salary_income_fixed_bands
        .iter()
        .find(|b| gross >= b.min_gross_yen && gross <= b.max_gross_yen)
    {
        return Ok(band.income_yen);
    }
    let band = law
        .salary_deduction_brackets
        .iter()
        .find(|b| b.max_gross_yen.is_none_or(|max| gross <= max))
        .ok_or_else(|| CoreError::Internal("給与所得控除の範囲が見つかりません".into()))?;
    let sized =
        if gross >= law.salary_income_rounding_from && gross < law.salary_income_rounding_until {
            floor_to_unit(gross, law.salary_income_rounding_unit)
        } else {
            gross
        };
    let income_before_offset =
        apply_bps(sized, 10_000 - band.deduction_rate_bps, RoundMode::Floor)?;
    yen_total((i128::from(income_before_offset) - i128::from(band.deduction_offset_yen)).max(0))
}

fn family_notice_due(
    conn: &Connection,
    worker: &Worker,
    year: i32,
    business_started: Option<&str>,
) -> CoreResult<String> {
    let jan16 = format!("{year:04}-01-16");
    let end = format!("{year:04}-12-31");
    let trigger = [worker.hired_on.as_deref(), business_started]
        .into_iter()
        .flatten()
        .filter(|date| *date >= jan16.as_str() && *date <= end.as_str())
        .max();
    let nominal = if let Some(start) = trigger {
        add_months(start, 2)?
    } else {
        format!("{year:04}-03-15")
    };
    let date = validate_exact_iso_date(&nominal)?;
    move_due(conn, date.year(), date.month(), date.day())
}

pub fn tax_addon(
    conn: &Connection,
    profile: Option<&BusinessProfile>,
    year: i32,
    as_of: &str,
    law: &IncomeTaxRules,
) -> CoreResult<TaxAddon> {
    let flags = Settings::from_profile(profile);
    let mut result = TaxAddon::default();
    if flags.side_job_enabled {
        let slips = salary_rows(conn, None, Some(year))?;
        let mut gross = 0i128;
        let mut withheld = 0i128;
        let mut social = 0i128;
        let mut other_gross = 0i128;
        for row in &slips {
            let slip = &row.data;
            gross += i128::from(slip.gross_salary);
            withheld += i128::from(slip.withheld_income_tax);
            social += i128::from(slip.social_insurance_paid);
            result.year_end_adjusted_count += usize::from(slip.year_end_adjusted);
            if !slip.year_end_adjusted {
                other_gross += i128::from(slip.gross_salary);
            }
        }
        result.qualifying_slips = slips.len();
        result.salary_gross = yen_total(gross)?;
        result.salary_withheld = yen_total(withheld)?;
        result.salary_social_insurance = yen_total(social)?;
        result.unadjusted_salary_gross = yen_total(other_gross)?;
        result.salary_income = salary_income(result.salary_gross, law)?;
        if let [only] = slips.as_slice() {
            if only
                .data
                .income_after_salary_deduction
                .is_some_and(|recorded| recorded != result.salary_income)
            {
                result.warnings.push("源泉徴収票の給与所得と年度ルールの計算結果が異なります。所得金額調整控除などを確認してください。".into());
            }
        }
        if slips.len() > 1 {
            result.warnings.push("給与は合算して給与所得控除を1回適用します。転職先の源泉徴収票に前職分が合算されている場合は重複入力に注意してください。".into());
        }
    }
    if !flags.payroll_enabled {
        return Ok(result);
    }
    let workers: BTreeMap<_, _> = worker_rows(conn, None)?
        .into_iter()
        .map(|worker| (worker.id, worker.data))
        .collect();
    let mut paid_gross = 0i128;
    let mut family_salary = 0i128;
    let mut linked = BTreeMap::<i64, i128>::new();
    let mut ineligible = BTreeSet::new();
    for payment in payment_rows(conn, None, Some(year))? {
        let payment = payment.data;
        if payment.paid_on.as_str() > as_of || payment.gross_pay <= 0 {
            continue;
        }
        paid_gross += i128::from(payment.gross_pay);
        let Some(worker) = workers
            .get(&payment.worker_id)
            .filter(|worker| worker.worker_type == "blue_family")
        else {
            continue;
        };
        result.recorded_family_payments = true;
        if let Some(expense) = payment.expense_id {
            *linked.entry(expense).or_default() += i128::from(payment.gross_pay);
        }
        let due = family_notice_due(
            conn,
            worker,
            year,
            profile.and_then(|p| p.business_start_date.as_deref()),
        )?;
        let filed = worker
            .blue_family_notification_filed_on
            .as_deref()
            .is_some_and(|day| day <= due.as_str() && day <= as_of);
        if !flags.blue_return_enabled || !worker.blue_family_eligibility_confirmed || !filed {
            ineligible.insert(worker.name.clone());
            continue;
        }
        let claimed:bool=conn.query_row(
           "SELECT EXISTS(SELECT 1 FROM deduction_records WHERE payroll_worker_id=?1 AND fiscal_year=?2
             AND deduction_type IN ('spouse','dependent') AND COALESCE(deductible_amount,paid_amount)>0)",
           params![payment.worker_id,year],|r|r.get(0)
        )?;
        if claimed {
            return Err(conflicting_deduction());
        }
        family_salary += i128::from(payment.gross_pay);
    }
    for name in ineligible {
        result.warnings.push(format!(
            "{name}の専従者給与は、青色申告・期限内届出・専従要件の確認が揃うと試算に反映します。"
        ));
    }
    let mut duplicate = 0i128;
    for (expense, paid) in linked {
        let row:Option<(i64,i64)>=conn.query_row(
           "SELECT amount_tax_included,business_use_ratio_bps FROM expenses WHERE id=?1 AND substr(spent_at,1,4)=?2",
           params![expense,format!("{year:04}")],|r|Ok((r.get(0)?,r.get(1)?))
        ).optional()?;
        let Some((gross, ratio)) = row else { continue };
        let mut costs =
            conn.prepare("SELECT cost_tax_included FROM fixed_assets WHERE expense_id=?1")?;
        let values = costs.query_map([expense], |r| r.get::<_, i64>(0))?;
        let mut capitalized = 0i128;
        for value in values {
            capitalized += i128::from(value?);
        }
        let ordinary = (i128::from(gross) - capitalized).max(0);
        duplicate += i128::from(apply_bps(
            yen_total(paid.min(ordinary))?,
            ratio,
            RoundMode::Floor,
        )?);
    }
    result.payroll_paid_gross = yen_total(paid_gross)?;
    result.family_salary = yen_total(family_salary)?;
    result.linked_payroll_expenses = yen_total(duplicate)?;
    Ok(result)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilingGuidance {
    pub status: &'static str,
    pub filing_threshold: i64,
    pub non_salary_income: i64,
    pub liable_sum: i64,
    pub resident_tax_warning: bool,
    pub notes: Vec<&'static str>,
}

pub fn filing_guidance(
    addon: &TaxAddon,
    non_salary: i64,
    threshold: i64,
) -> CoreResult<Option<FilingGuidance>> {
    if addon.qualifying_slips == 0 {
        return Ok(None);
    }
    let tested =
        yen_total(i128::from(non_salary.max(0)) + i128::from(addon.unadjusted_salary_gross))?;
    let eligible = addon.year_end_adjusted_count == 1 && addon.salary_gross <= 20_000_000;
    let waived = eligible && tested <= threshold;
    let status = if addon.salary_gross > 20_000_000 {
        "filing_likely_required"
    } else if !eligible {
        "review_required"
    } else if waived {
        "possible_exemption"
    } else {
        "filing_likely_required"
    };
    let mut notes=vec![
        "給与の合計が2,000万円以下で、すべての給与が源泉徴収の対象となり、主たる給与が年末調整済みの場合の目安です。",
        "給与・公的年金等以外の所得にかかる住民税は、確定申告書第二表の「自分で納付」を選べる場合があります。取扱いは自治体に確認してください。",
        "給与にかかる住民税は原則として特別徴収です。",
        "20万円の判定には、期限内の確定申告が要件の青色申告特別控除を含めません。",
        "この試算の給与以外の所得は事業所得です。他の所得や、複数の給与を受ける場合の150万円以下の例外など、申告要否は個別に確認してください。",
    ];
    if waived {
        notes.push("所得税の確定申告を省略する場合も、住民税の申告が必要です。");
    }
    if addon.qualifying_slips > 1 {
        notes.push("年末調整されなかった給与収入と給与等以外の所得の合計で判定します。");
    }
    Ok(Some(FilingGuidance {
        status,
        filing_threshold: threshold,
        non_salary_income: non_salary,
        liable_sum: tested,
        resident_tax_warning: waived,
        notes,
    }))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Remittance {
    pub fiscal_year: i32,
    pub due_date: String,
    pub period: String,
    pub amount: i64,
    pub payment_ids: Vec<i64>,
}

pub(super) fn move_due(conn: &Connection, year: i32, month: u32, day: u32) -> CoreResult<String> {
    let packs = crate::rules::loader::list_packs(conn, None)?;
    let target = format!("{year:04}-{month:02}-{day:02}");
    let active = packs
        .iter()
        .filter(|p| p.is_active && p.fiscal_year <= year)
        .max_by_key(|p| p.fiscal_year);
    let holidays = if let Some(pack) = active {
        let found = crate::rules::resolver::resolve_rules_on(conn, pack.fiscal_year, &target)?;
        serde_json::from_value::<RulesV1>(found.rules)?
            .calendar
            .holidays
    } else {
        Vec::new()
    };
    let dates = holidays.iter().map(String::as_str).collect();
    crate::rules::calendar::due_date(
        &CalendarTemplate {
            key: "payroll_withholding".into(),
            title: String::new(),
            year_offset: 0,
            month,
            day,
            shift_to_business_day: true,
            source_id: "S24".into(),
        },
        year,
        &dates,
    )
}

fn nominal_payment_due(date: NaiveDate, period: &str) -> (i32, u32, u32) {
    match period {
        "special_h1" => (date.year(), 7, 10),
        "special_h2" => (date.year() + 1, 1, 20),
        _ if date.month() == 12 => (date.year() + 1, 1, 10),
        _ => (date.year(), date.month() + 1, 10),
    }
}

pub fn remittances(
    conn: &Connection,
    year: Option<i32>,
    as_of: &str,
) -> CoreResult<Vec<Remittance>> {
    let mut groups = BTreeMap::<(String, String), Remittance>::new();
    let mut dates = BTreeMap::<(i32, u32, u32), String>::new();
    for record in payment_rows(conn, None, year)? {
        let payment = record.data;
        if payment.income_tax_withheld <= 0
            || payment.paid_on.as_str() > as_of
            || payment
                .withholding_remitted_on
                .as_deref()
                .is_some_and(|day| day <= as_of)
        {
            continue;
        }
        let period = payment.withholding_remittance_period;
        let day = validate_exact_iso_date(&payment.paid_on)?;
        let when = nominal_payment_due(day, &period);
        if let std::collections::btree_map::Entry::Vacant(entry) = dates.entry(when) {
            entry.insert(move_due(conn, when.0, when.1, when.2)?);
        }
        let due_date = dates[&when].clone();
        let group = groups
            .entry((due_date.clone(), period.clone()))
            .or_insert_with(|| Remittance {
                fiscal_year: day.year(),
                due_date,
                period,
                amount: 0,
                payment_ids: Vec::new(),
            });
        group.amount =
            yen_total(i128::from(group.amount) + i128::from(payment.income_tax_withheld))?;
        group.payment_ids.push(record.id);
    }
    Ok(groups.into_values().collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    year: i32,
    as_of: String,
    side_job_enabled: bool,
    payroll_enabled: bool,
    salary_gross: i64,
    salary_income: i64,
    salary_withheld: i64,
    eligible_family_salary: i64,
    payroll_paid_gross: i64,
    remittances: Vec<Remittance>,
    filing: Option<FilingGuidance>,
    warnings: Vec<String>,
}

pub fn summary(conn: &Connection, year: i32, as_of: Option<String>) -> CoreResult<Summary> {
    valid_year(year)?;
    let as_of = as_of.unwrap_or_else(today_iso);
    validate_exact_iso_date(&as_of)?;
    let profile = super::profile::list_profiles(conn)?.into_iter().next();
    let flags = Settings::from_profile(profile.as_ref());
    let mut summary = Summary {
        year,
        as_of: as_of.clone(),
        side_job_enabled: flags.side_job_enabled,
        payroll_enabled: flags.payroll_enabled,
        salary_gross: 0,
        salary_income: 0,
        salary_withheld: 0,
        eligible_family_salary: 0,
        payroll_paid_gross: 0,
        remittances: Vec::new(),
        filing: None,
        warnings: Vec::new(),
    };
    if !flags.side_job_enabled && !flags.payroll_enabled {
        return Ok(summary);
    }
    let options = super::tax_reserve::ReserveOptions {
        as_of: Some(as_of.clone()),
        ..Default::default()
    };
    let estimate = super::tax_reserve::estimate_in_tx(conn, year, options)?;
    summary.salary_gross = estimate.exact_fields.salary_gross;
    summary.salary_income = estimate.exact_fields.salary_income;
    summary.salary_withheld = estimate.exact_fields.salary_withheld;
    summary.eligible_family_salary = estimate.exact_fields.senjusha_salary;
    summary.payroll_paid_gross = estimate.exact_fields.payroll_paid_gross;
    summary.filing = estimate.side_job_filing;
    summary.warnings = estimate.optional_module_warnings;
    if flags.payroll_enabled {
        summary.remittances = remittances(conn, Some(year), &as_of)?;
    }
    Ok(summary)
}

pub fn agenda_alerts(
    conn: &Connection,
    today: &str,
    soon_days: i64,
) -> CoreResult<Vec<AgendaAlert>> {
    if !settings(conn)?.payroll_enabled {
        return Ok(Vec::new());
    }
    let day = validate_exact_iso_date(today.get(..10).unwrap_or_default())?;
    let year = day.year();
    let today = format_iso_date(day);
    let mut alerts = Vec::new();
    let severity = |due: &str| -> CoreResult<Option<&str>> {
        Ok(match due_status(Some(due), &today, soon_days)? {
            DueStatus::Overdue => Some("overdue"),
            DueStatus::DueSoon => Some("due_soon"),
            _ => None,
        })
    };
    for remittance in remittances(conn, None, &today)? {
        if let Some(severity) = severity(&remittance.due_date)? {
            alerts.push(AgendaAlert {
                kind: "payroll_withholding".into(),
                severity: severity.into(),
                title: "給与から預かった源泉所得税等の納付".into(),
                due_date: Some(remittance.due_date),
                reference: BTreeMap::from([
                    ("fiscalYear".into(), json!(remittance.fiscal_year)),
                    ("period".into(), json!(remittance.period)),
                    ("amount".into(), json!(remittance.amount)),
                    ("paymentIds".into(), json!(remittance.payment_ids)),
                ]),
            });
        }
    }
    let active_workers = worker_rows(conn, None)?;
    if day.month() >= 11 {
        let year_payments = payment_rows(conn, None, Some(year))?;
        for worker in active_workers.iter().filter(|r| {
            r.data.is_active
                && r.data.withholding_column == "kou"
                && r.data
                    .hired_on
                    .as_deref()
                    .is_none_or(|date| date <= today.as_str())
                && r.data
                    .terminated_on
                    .as_deref()
                    .is_none_or(|date| date > today.as_str())
        }) {
            let done = year_payments.iter().any(|row| {
                row.data.worker_id == worker.id
                    && row.data.year_end_adjustment_done
                    && row.data.paid_on <= today
            });
            if !done {
                alerts.push(AgendaAlert {
                    kind: "payroll_year_end".into(),
                    severity: "due_soon".into(),
                    title: format!("年末調整の対象・書類を確認・{}", worker.data.name),
                    due_date: Some(format!("{year:04}-12-31")),
                    reference: BTreeMap::from([
                        ("workerId".into(), json!(worker.id)),
                        ("fiscalYear".into(), json!(year)),
                    ]),
                });
            }
        }
    }
    for payment_year in [year - 1, year] {
        let deadline = move_due(conn, payment_year + 1, 1, 31)?;
        let early = day.month() >= 11 || day.month() <= 2;
        if !early || deadline.as_str() < format!("{year:04}-01-01").as_str() {
            continue;
        }
        let population: BTreeSet<_> = payment_rows(conn, None, Some(payment_year))?
            .into_iter()
            .filter(|row| row.data.gross_pay > 0 && row.data.paid_on <= today)
            .map(|row| row.data.worker_id)
            .collect();
        if !population.is_empty() {
            alerts.push(AgendaAlert {
                kind: "payroll_salary_report".into(),
                severity: severity(&deadline)?.unwrap_or("info").into(),
                title: format!("{payment_year}年分の給与支払報告書を確認"),
                due_date: Some(deadline),
                reference: BTreeMap::from([
                    ("fiscalYear".into(), json!(payment_year)),
                    ("workerCount".into(), json!(population.len())),
                ]),
            });
        }
    }
    Ok(alerts)
}
