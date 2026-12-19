use chrono::Datelike;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::schema::{valid_year, IncomeTaxRules, RulesV1};
use crate::rules::{calendar, resolver};
use crate::services::apportionment::{backup_deleted_row, summarize, yen_total};
use crate::services::fixed_assets::{capitalized_expenses_in_year, depreciation_year_on};
use crate::services::profile::{get_profile, list_profiles, BusinessProfile};
use crate::util::dates::{today_iso, validate_exact_iso_date};
use crate::util::money::{apply_bps, div_round, floor_to_unit, RoundMode};
use crate::util::validate::{
    deserialize_patch, nullable_text, require_non_negative_int, require_positive_int, require_text,
};

const DEDUCTION: &str = "deduction_record";
const TRANSFER: &str = "tax_reserve_transfer";
const SNAPSHOT: &str = "tax_reserve_snapshot";

const DEDUCTION_TYPES: &[&str] = &[
    "pension",
    "health_ins",
    "shokibo_kyosai",
    "safety_kyosai",
    "ideco",
    "life_ins_general",
    "life_ins_care",
    "life_ins_pension",
    "quake_ins",
    "medical",
    "furusato",
    "spouse",
    "dependent",
    "disability",
    "widow_single_parent",
    "basic_override",
    "blue_override",
    "other",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deduction {
    pub payroll_worker_id: Option<i64>,
    pub id: i64,
    pub fiscal_year: i32,
    pub deduction_type: String,
    pub label: String,
    pub paid_amount: i64,
    pub deductible_amount: Option<i64>,
    pub paid_on: Option<String>,
    pub certificate_received_flag: bool,
    pub attachment_id: Option<i64>,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeductionInput {
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub payroll_worker_id: Option<Option<i64>>,
    pub fiscal_year: Option<i32>,
    pub deduction_type: Option<String>,
    pub label: Option<String>,
    pub paid_amount: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub deductible_amount: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub paid_on: Option<Option<String>>,
    pub certificate_received_flag: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub attachment_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

impl DeductionInput {
    fn validated(self, conn: &Connection, old: Option<&Deduction>) -> CoreResult<Deduction> {
        let fiscal_year = self
            .fiscal_year
            .or_else(|| old.map(|row| row.fiscal_year))
            .ok_or_else(|| CoreError::validation("fiscalYear を指定してください"))?;
        valid_year(fiscal_year)?;
        let deduction_type = self
            .deduction_type
            .or_else(|| old.map(|row| row.deduction_type.clone()))
            .ok_or_else(|| CoreError::validation("控除区分を指定してください"))?;
        if !DEDUCTION_TYPES.contains(&deduction_type.as_str()) {
            return Err(CoreError::validation("控除区分が無効です"));
        }
        let label = self
            .label
            .as_deref()
            .or_else(|| old.map(|row| row.label.as_str()));
        let label = require_text(label, "label")?;
        let paid_amount = self
            .paid_amount
            .or_else(|| old.map(|row| row.paid_amount))
            .ok_or_else(|| CoreError::validation("支払額を指定してください"))?;
        require_non_negative_int(paid_amount, "paidAmount")?;
        let deductible_amount = self
            .deductible_amount
            .unwrap_or_else(|| old.and_then(|row| row.deductible_amount));
        if let Some(amount) = deductible_amount {
            require_non_negative_int(amount, "deductibleAmount")?;
        }
        let paid_on = self
            .paid_on
            .map(|date| nullable_text(date.as_deref()))
            .unwrap_or_else(|| old.and_then(|row| row.paid_on.clone()));
        if let Some(day) = &paid_on {
            if validate_exact_iso_date(day)?.year() != fiscal_year {
                return Err(CoreError::validation(
                    "支払日は対象年分の日付にしてください",
                ));
            }
        }
        let attachment_id = self
            .attachment_id
            .unwrap_or_else(|| old.and_then(|row| row.attachment_id));
        if let Some(id) = attachment_id {
            require_positive_int(id, "attachmentId")?;
            super::attachments::require_filed(conn, Some(id))?;
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM attachments WHERE id = ?1)",
                [id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(CoreError::validation("選択した証憑が見つかりません"));
            }
        }
        let id = old.map_or(0, |row| row.id);
        if matches!(deduction_type.as_str(), "basic_override" | "blue_override") {
            let amount = deductible_amount
                .ok_or_else(|| CoreError::validation("上書きする控除額を入力してください"))?;
            if deduction_type == "blue_override" {
                let rules = resolver::typed_rules(conn, fiscal_year)?;
                if !rules.income_tax.blue_return_deductions.contains(&amount) {
                    return Err(CoreError::validation(
                        "青色申告特別控除額がルールパックの区分にありません",
                    ));
                }
            }
            let duplicate: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM deduction_records
                 WHERE fiscal_year = ?1 AND deduction_type = ?2 AND id <> ?3)",
                params![fiscal_year, deduction_type, id],
                |r| r.get(0),
            )?;
            if duplicate {
                return Err(CoreError::conflict(
                    "duplicate_deduction_override",
                    "この年分の同じ控除には上書きが登録されています",
                ));
            }
        }
        let payroll_worker_id = self
            .payroll_worker_id
            .unwrap_or_else(|| old.and_then(|row| row.payroll_worker_id));
        if let Some(worker) = payroll_worker_id {
            if !matches!(deduction_type.as_str(), "spouse" | "dependent") {
                return Err(CoreError::validation(
                    "控除の関連従業員は配偶者・扶養控除で指定してください",
                ));
            }
            if deductible_amount.unwrap_or(paid_amount) > 0 {
                super::sidejob_payroll::check_worker_deduction(conn, worker, fiscal_year)?;
            }
        }
        Ok(Deduction {
            payroll_worker_id,
            id,
            fiscal_year,
            deduction_type,
            label,
            paid_amount,
            deductible_amount,
            paid_on,
            certificate_received_flag: self
                .certificate_received_flag
                .or_else(|| old.map(|row| row.certificate_received_flag))
                .unwrap_or(false),
            attachment_id,
            note: self
                .note
                .map(|note| nullable_text(note.as_deref()))
                .unwrap_or_else(|| old.and_then(|row| row.note.clone())),
            created_at: String::new(),
            updated_at: String::new(),
        })
    }
}

fn map_deduction(r: &Row<'_>) -> rusqlite::Result<Deduction> {
    Ok(Deduction {
        payroll_worker_id: r.get(12)?,
        id: r.get(0)?,
        fiscal_year: r.get(1)?,
        deduction_type: r.get(2)?,
        label: r.get(3)?,
        paid_amount: r.get(4)?,
        deductible_amount: r.get(5)?,
        paid_on: r.get(6)?,
        certificate_received_flag: r.get(7)?,
        attachment_id: r.get(8)?,
        note: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

pub fn list_deductions(conn: &Connection, year: i32) -> CoreResult<Vec<Deduction>> {
    valid_year(year)?;
    let mut stmt = conn.prepare(
        "SELECT id, fiscal_year, deduction_type, label, paid_amount, deductible_amount,
                paid_on, certificate_received_flag, attachment_id, note, created_at, updated_at, payroll_worker_id
         FROM deduction_records WHERE fiscal_year = ?1 ORDER BY deduction_type, id",
    )?;
    let records = stmt
        .query_map([year], map_deduction)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

pub fn get_deduction(conn: &Connection, id: i64) -> CoreResult<Option<Deduction>> {
    Ok(conn
        .query_row(
            "SELECT id, fiscal_year, deduction_type, label, paid_amount, deductible_amount,
                paid_on, certificate_received_flag, attachment_id, note, created_at, updated_at, payroll_worker_id
         FROM deduction_records WHERE id = ?1",
            [id],
            map_deduction,
        )
        .optional()?)
}

pub fn create_deduction(
    conn: &mut Connection,
    input: DeductionInput,
    actor: &str,
) -> CoreResult<Deduction> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = input.validated(&tx, None)?;
    tx.execute(
        "INSERT INTO deduction_records (fiscal_year, deduction_type, label, paid_amount, deductible_amount,
            paid_on, certificate_received_flag, attachment_id, note, payroll_worker_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![row.fiscal_year, row.deduction_type, row.label, row.paid_amount,
            row.deductible_amount, row.paid_on, row.certificate_received_flag, row.attachment_id, row.note, row.payroll_worker_id],
    )?;
    let id = tx.last_insert_rowid();
    let saved = persisted(get_deduction(&tx, id)?)?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        DEDUCTION,
        Some(id.to_string()),
        None,
        Some(&saved),
    )?;
    tx.commit()?;
    Ok(saved)
}

pub fn update_deduction(
    conn: &mut Connection,
    id: i64,
    input: DeductionInput,
    actor: &str,
) -> CoreResult<Option<Deduction>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_deduction(&tx, id)? else {
        return Ok(None);
    };
    let row = input.validated(&tx, Some(&before))?;
    backup_deleted_row(&tx, actor, DEDUCTION, id, &before)?;
    tx.execute(
        "UPDATE deduction_records SET fiscal_year = ?1, deduction_type = ?2, label = ?3, paid_amount = ?4,
            deductible_amount = ?5, paid_on = ?6, certificate_received_flag = ?7,
            attachment_id = ?8, note = ?9, payroll_worker_id = ?10, updated_at = CURRENT_TIMESTAMP WHERE id = ?11",
        params![row.fiscal_year, row.deduction_type, row.label, row.paid_amount,
            row.deductible_amount, row.paid_on, row.certificate_received_flag, row.attachment_id, row.note, row.payroll_worker_id, id],
    )?;
    let after = persisted(get_deduction(&tx, id)?)?;
    write_audit(
        &tx,
        actor,
        "update",
        DEDUCTION,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_deduction(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    delete_record(
        conn,
        id,
        actor,
        DEDUCTION,
        get_deduction,
        "DELETE FROM deduction_records WHERE id = ?1",
    )
}

fn persisted<T>(row: Option<T>) -> CoreResult<T> {
    row.ok_or_else(|| CoreError::Internal("保存した税務データが見つかりません".into()))
}

fn delete_record<T: Serialize>(
    conn: &mut Connection,
    id: i64,
    actor: &str,
    entity: &str,
    get: fn(&Connection, i64) -> CoreResult<Option<T>>,
    sql: &str,
) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get(&tx, id)? else {
        return Ok(false);
    };
    backup_deleted_row(&tx, actor, entity, id, &before)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        entity,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute(sql, [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveTransfer {
    pub id: i64,
    pub fiscal_year: i32,
    pub transfer_date: String,
    pub amount: i64,
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferInput {
    pub fiscal_year: Option<i32>,
    pub transfer_date: Option<String>,
    pub amount: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

impl TransferInput {
    fn validated(
        self,
        before: Option<&ReserveTransfer>,
    ) -> CoreResult<(i32, String, i64, Option<String>)> {
        let year = self
            .fiscal_year
            .or_else(|| before.map(|row| row.fiscal_year))
            .ok_or_else(|| CoreError::validation("fiscalYear を指定してください"))?;
        valid_year(year)?;
        let transfer_date = self
            .transfer_date
            .or_else(|| before.map(|row| row.transfer_date.clone()))
            .ok_or_else(|| CoreError::validation("振替日を指定してください"))?;
        validate_exact_iso_date(&transfer_date)?;
        let amount = self
            .amount
            .or_else(|| before.map(|row| row.amount))
            .ok_or_else(|| CoreError::validation("振替額を指定してください"))?;
        require_positive_int(amount, "amount")?;
        let note = self
            .note
            .map(|value| nullable_text(value.as_deref()))
            .unwrap_or_else(|| before.and_then(|row| row.note.clone()));
        Ok((year, transfer_date, amount, note))
    }
}

fn map_transfer(row: &Row<'_>) -> rusqlite::Result<ReserveTransfer> {
    Ok(ReserveTransfer {
        id: row.get(0)?,
        fiscal_year: row.get(1)?,
        transfer_date: row.get(2)?,
        amount: row.get(3)?,
        note: row.get(4)?,
        created_at: row.get(5)?,
    })
}

pub fn list_transfers(conn: &Connection, year: i32) -> CoreResult<Vec<ReserveTransfer>> {
    valid_year(year)?;
    let mut stmt = conn.prepare(
        "SELECT id, fiscal_year, transfer_date, amount, note, created_at
         FROM tax_reserve_transfers WHERE fiscal_year = ?1 ORDER BY transfer_date DESC, id DESC",
    )?;
    let records = stmt
        .query_map([year], map_transfer)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

pub fn get_transfer(conn: &Connection, id: i64) -> CoreResult<Option<ReserveTransfer>> {
    Ok(conn.query_row(
        "SELECT id, fiscal_year, transfer_date, amount, note, created_at FROM tax_reserve_transfers WHERE id = ?1",
        [id], map_transfer,
    ).optional()?)
}

pub fn create_transfer(
    conn: &mut Connection,
    input: TransferInput,
    actor: &str,
) -> CoreResult<ReserveTransfer> {
    let (year, day, amount, note) = input.validated(None)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO tax_reserve_transfers (fiscal_year, transfer_date, amount, note) VALUES (?1, ?2, ?3, ?4)",
        params![year, day, amount, note],
    )?;
    let id = tx.last_insert_rowid();
    let saved = persisted(get_transfer(&tx, id)?)?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        TRANSFER,
        Some(id.to_string()),
        None,
        Some(&saved),
    )?;
    tx.commit()?;
    Ok(saved)
}

pub fn update_transfer(
    conn: &mut Connection,
    id: i64,
    input: TransferInput,
    actor: &str,
) -> CoreResult<Option<ReserveTransfer>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_transfer(&tx, id)? else {
        return Ok(None);
    };
    let (year, day, amount, note) = input.validated(Some(&before))?;
    tx.execute(
        "UPDATE tax_reserve_transfers SET fiscal_year = ?1, transfer_date = ?2, amount = ?3, note = ?4 WHERE id = ?5",
        params![year, day, amount, note, id],
    )?;
    let after = persisted(get_transfer(&tx, id)?)?;
    write_audit(
        &tx,
        actor,
        "update",
        TRANSFER,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_transfer(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    delete_record(
        conn,
        id,
        actor,
        TRANSFER,
        get_transfer,
        "DELETE FROM tax_reserve_transfers WHERE id = ?1",
    )
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KokuhoMode {
    #[default]
    Estimate,
    #[serde(alias = "manualAnnual")]
    ManualAnnual,
    #[serde(alias = "exemptOrOther")]
    ExemptOrOther,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveOptions {
    pub as_of: Option<String>,
    pub profile_id: Option<i64>,
    pub prior_assessment_basis: Option<i64>,
    pub prepayment_paid: Option<i64>,
    pub kokuho_mode: Option<KokuhoMode>,
    pub kokuho_manual_annual: Option<i64>,
    pub care_component: Option<bool>,
    pub consumption_tax_manual: Option<i64>,
    pub business_tax_rate_bps: Option<i64>,
    pub business_start_date: Option<String>,
    pub depreciation_total: Option<i64>,
    pub senjusha_salary: Option<i64>,
    pub withholding_credit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub salary_slip_social_insurance_overlap: Option<i64>,
}

impl ReserveOptions {
    pub fn from_query(query: &std::collections::HashMap<String, String>) -> CoreResult<Self> {
        fn parse<T: std::str::FromStr>(
            query: &std::collections::HashMap<String, String>,
            field: &str,
        ) -> CoreResult<Option<T>> {
            query
                .get(field)
                .map(|input| {
                    input
                        .parse::<T>()
                        .map_err(|_| CoreError::validation(format!("{field} の値が無効です")))
                })
                .transpose()
        }
        let kokuho_mode = match query.get("kokuhoMode").map(String::as_str) {
            None => None,
            Some("estimate") => Some(KokuhoMode::Estimate),
            Some("manual_annual" | "manualAnnual") => Some(KokuhoMode::ManualAnnual),
            Some("exempt_or_other" | "exemptOrOther") => Some(KokuhoMode::ExemptOrOther),
            _ => return Err(CoreError::validation("kokuhoMode が無効です")),
        };
        Ok(Self {
            as_of: query.get("asOf").cloned(),
            profile_id: parse(query, "profileId")?,
            prior_assessment_basis: parse(query, "priorAssessmentBasis")?,
            prepayment_paid: parse(query, "prepaymentPaid")?,
            kokuho_mode,
            kokuho_manual_annual: parse(query, "kokuhoManualAnnual")?,
            care_component: parse(query, "careComponent")?,
            consumption_tax_manual: parse(query, "consumptionTaxManual")?,
            business_tax_rate_bps: parse(query, "businessTaxRateBps")?,
            business_start_date: query.get("businessStartDate").cloned(),
            depreciation_total: parse(query, "depreciationTotal")?,
            senjusha_salary: parse(query, "senjushaSalary")?,
            withholding_credit: parse(query, "withholdingCredit")?,
            salary_slip_social_insurance_overlap: parse(query, "salarySlipSocialInsuranceOverlap")?,
        })
    }

    fn validate(&self) -> CoreResult<()> {
        for (value, field) in [
            (self.prior_assessment_basis, "priorAssessmentBasis"),
            (self.prepayment_paid, "prepaymentPaid"),
            (self.kokuho_manual_annual, "kokuhoManualAnnual"),
            (self.consumption_tax_manual, "consumptionTaxManual"),
            (self.business_tax_rate_bps, "businessTaxRateBps"),
            (self.depreciation_total, "depreciationTotal"),
            (self.senjusha_salary, "senjushaSalary"),
            (self.withholding_credit, "withholdingCredit"),
            (
                self.salary_slip_social_insurance_overlap,
                "salarySlipSocialInsuranceOverlap",
            ),
        ] {
            if let Some(value) = value {
                require_non_negative_int(value, field)?;
            }
        }
        if self.business_tax_rate_bps.is_some_and(|rate| rate > 1000) {
            return Err(CoreError::validation(
                "個人事業税率は0〜1000 bpsで指定してください",
            ));
        }
        if let Some(date) = &self.business_start_date {
            validate_exact_iso_date(date)?;
        }
        if matches!(self.kokuho_mode, Some(KokuhoMode::ManualAnnual))
            && self.kokuho_manual_annual.is_none()
        {
            return Err(CoreError::validation(
                "国保の手入力モードには年額が必要です",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepayment {
    pub required: Option<bool>,
    pub basis: Option<i64>,
    pub installment_amount: Option<i64>,
    pub due_dates: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExactFields {
    pub salary_gross: i64,
    pub salary_income: i64,
    pub salary_withheld: i64,
    pub combined_income: i64,
    pub salary_social_insurance_added: i64,
    pub payroll_paid_gross: i64,
    pub projected_revenue: i64,
    pub projected_expenses: i64,
    pub depreciation_total: i64,
    pub senjusha_salary: i64,
    pub profit_before_blue: i64,
    pub blue_deduction_applied: i64,
    pub business_income: i64,
    pub basic_deduction: i64,
    pub total_deductions: i64,
    pub taxable_income: i64,
    pub income_tax_before_surtax: i64,
    pub reconstruction_surtax: i64,
    pub defense_surtax: i64,
    pub income_tax_total: i64,
    pub withholding_credit: i64,
    pub prepayment_paid: i64,
    pub income_tax_assessment_before_prepayment: i64,
    /// Gross tax less recorded credits before statutory assessment rounding.
    pub income_tax_balance: i64,
    pub income_tax_payment_due: i64,
    pub income_tax_refund: i64,
    pub business_tax_base: i64,
    pub owner_deduction_applied: i64,
    pub business_tax: i64,
    pub prepayment: Prepayment,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimatedFields {
    pub resident_tax: i64,
    pub kokuho: i64,
    pub kokuho_mode: KokuhoMode,
    pub kokuho_example_municipality: String,
    pub consumption_tax: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveAmounts {
    pub outstanding_prepayment: Option<i64>,
    pub total_tax_reserve_needed: i64,
    pub transferred_total: i64,
    pub remaining_needed: i64,
    pub months_remaining: u32,
    pub monthly_reserve_target: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disclaimer {
    pub text: &'static str,
    pub source_ids: &'static [&'static str],
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveEstimate {
    pub fiscal_year: i32,
    pub rule_pack_id: String,
    pub rule_pack_locked: bool,
    pub as_of_date: String,
    pub inputs: ReserveOptions,
    pub exact_fields: ExactFields,
    pub estimated_fields: EstimatedFields,
    pub reserve: ReserveAmounts,
    pub warnings: Vec<String>,
    pub disclaimers: Vec<Disclaimer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_job_filing: Option<super::sidejob_payroll::FilingGuidance>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub optional_module_warnings: Vec<String>,
}

struct LedgerTotals {
    revenue: i64,
    withholding: i64,
    has_partial_refund: bool,
}

fn ledger_totals(conn: &Connection, year: i32, as_of: &str) -> CoreResult<LedgerTotals> {
    let mut stmt = conn.prepare(
        "SELECT o.id, o.subtotal_tax_included, o.payment_status, o.withholding_tax, p.id, p.withholding_applied, p.paid_on, substr(o.ordered_at, 1, 10), o.refund_status
         FROM orders o LEFT JOIN payment_records p ON p.order_id = o.id
         WHERE o.ordered_at >= ?1 AND o.ordered_at < ?2
           AND o.payment_status <> 'cancelled' AND o.refund_status <> 'refunded'
         ORDER BY o.id, p.id",
    )?;
    let from = format!("{year}-01");
    let until = format!("{}-01", year + 1);
    let mut rows = stmt.query(params![from, until])?;
    let (mut revenue, mut credit) = (0i128, 0i128);
    let mut previous_order = None;
    let mut has_partial_refund = false;
    while let Some(row) = rows.next()? {
        let order_id: i64 = row.get(0)?;
        let payment_id: Option<i64> = row.get(4)?;
        if previous_order != Some(order_id) {
            revenue += i128::from(row.get::<_, i64>(1)?);
            has_partial_refund |= row.get::<_, String>(8)? == "partial";
            if payment_id.is_none()
                && row.get::<_, String>(2)? == "paid"
                && row.get::<_, String>(7)?.as_str() <= as_of
            {
                credit += i128::from(row.get::<_, Option<i64>>(3)?.unwrap_or(0));
            }
            previous_order = Some(order_id);
        }
        if payment_id.is_some() && row.get::<_, String>(6)?.as_str() <= as_of {
            credit += i128::from(row.get::<_, i64>(5)?);
        }
    }
    Ok(LedgerTotals {
        revenue: yen_total(revenue)?,
        withholding: yen_total(credit)?,
        has_partial_refund,
    })
}

#[derive(Default)]
struct DeductionTotals {
    personal: i64,
    basic_override: Option<i64>,
    blue_override: Option<i64>,
}

fn deduction_totals(
    records: &[Deduction],
    rules: &IncomeTaxRules,
    warnings: &mut Vec<String>,
) -> CoreResult<DeductionTotals> {
    let mut totals = DeductionTotals::default();
    let mut personal = 0i128;
    let mut needs_amount = false;
    let mut safety_kyosai = false;
    for record in records {
        match record.deduction_type.as_str() {
            "basic_override" => totals.basic_override = record.deductible_amount,
            "blue_override" => {
                let eligible = record
                    .deductible_amount
                    .filter(|amount| rules.blue_return_deductions.contains(amount));
                if eligible.is_none() {
                    warnings.push("青色申告特別控除の上書き額は、適用中のルールの控除区分から選び直してください。".into());
                }
                totals.blue_override = eligible;
            }
            "safety_kyosai" => safety_kyosai = true,
            "pension" | "health_ins" | "shokibo_kyosai" | "ideco" => {
                personal += i128::from(record.deductible_amount.unwrap_or(record.paid_amount));
            }
            _ => {
                if let Some(deductible) = record.deductible_amount {
                    personal += i128::from(deductible);
                } else {
                    needs_amount = true;
                }
            }
        }
    }
    if needs_amount {
        warnings.push(
            "控除額が未入力の項目があります。試算に反映するには控除額を確認して入力してください。"
                .into(),
        );
    }
    if safety_kyosai {
        warnings.push("経営セーフティ共済は必要経費としての扱いを確認してください。所得控除の合計には加えていません。".into());
    }
    totals.personal = yen_total(personal)?;
    Ok(totals)
}

fn select_profile(conn: &Connection, id: Option<i64>) -> CoreResult<Option<BusinessProfile>> {
    if let Some(id) = id {
        require_positive_int(id, "profileId")?;
        return get_profile(conn, id)?
            .map(Some)
            .ok_or_else(|| CoreError::not_found("事業プロフィールが見つかりません"));
    }
    Ok(list_profiles(conn)?.into_iter().next())
}

fn owner_deduction(year: i32, started_on: Option<&str>, annual: i64) -> CoreResult<i64> {
    let Some(started) = started_on.map(validate_exact_iso_date).transpose()? else {
        return Ok(annual);
    };
    if started.year() > year {
        return Ok(0);
    }
    if started.year() < year {
        return Ok(annual);
    }
    let months = i128::from(13 - started.month());
    let thousands = div_round(i128::from(annual) * months, 12_000, RoundMode::Ceil);
    yen_total(i128::from(thousands) * 1000)
}

fn prepayment(rules: &RulesV1, year: i32, basis: Option<i64>) -> CoreResult<Prepayment> {
    let required = basis.map(|amount| amount >= 150_000);
    let mut result = Prepayment {
        required,
        basis,
        installment_amount: None,
        due_dates: Vec::new(),
    };
    let Some(amount) = basis.filter(|amount| *amount >= 150_000) else {
        return Ok(result);
    };
    result.installment_amount = Some(floor_to_unit(amount / 3, 100));
    let holidays = rules.calendar.holidays.iter().map(String::as_str).collect();
    for (key, month, day) in [
        ("estimated_income_tax_1", 7, 31),
        ("estimated_income_tax_2", 11, 30),
    ] {
        let default = crate::rules::schema::CalendarTemplate {
            key: key.into(),
            title: "予定納税".into(),
            year_offset: 0,
            month,
            day,
            shift_to_business_day: true,
            source_id: "S21".into(),
        };
        let template = rules
            .calendar
            .templates
            .iter()
            .find(|template| template.key == key)
            .unwrap_or(&default);
        result
            .due_dates
            .push(calendar::due_date(template, year, &holidays)?);
    }
    Ok(result)
}

fn resident_tax(
    business_income: i64,
    personal_deductions: i64,
    rules: &IncomeTaxRules,
) -> CoreResult<i64> {
    let base = (i128::from(business_income)
        - i128::from(rules.basic_deduction_resident)
        - i128::from(personal_deductions))
    .max(0);
    let taxable = floor_to_unit(yen_total(base)?, 1000);
    if taxable == 0 {
        return Ok(0);
    }
    let proportion = apply_bps(taxable, rules.resident_tax_rate_bps, RoundMode::Floor)?;
    yen_total(i128::from(floor_to_unit(proportion, 100)) + i128::from(rules.per_capita_yen))
}

fn kokuho_estimate(
    options: &ReserveOptions,
    business_income: i64,
    rules: &IncomeTaxRules,
) -> CoreResult<i64> {
    match options.kokuho_mode.unwrap_or_default() {
        KokuhoMode::ManualAnnual => options
            .kokuho_manual_annual
            .ok_or_else(|| CoreError::validation("国保の手入力モードには年額が必要です")),
        KokuhoMode::ExemptOrOther => Ok(0),
        KokuhoMode::Estimate => {
            let base = yen_total(
                (i128::from(business_income) - i128::from(rules.basic_deduction_resident)).max(0),
            )?;
            let mut total = 0i128;
            for component in &rules.kokuho_default_params {
                if component.key == "care" && !options.care_component.unwrap_or(false) {
                    continue;
                }
                let income = apply_bps(base, component.income_rate_bps, RoundMode::Floor)?;
                let amount = i128::from(income) + i128::from(component.per_person_yen);
                total += amount.min(i128::from(component.cap_yen));
            }
            yen_total(total)
        }
    }
}

fn transferred_as_of(conn: &Connection, year: i32, as_of: &str) -> CoreResult<i64> {
    let mut stmt = conn.prepare(
        "SELECT amount FROM tax_reserve_transfers WHERE fiscal_year = ?1 AND transfer_date <= ?2",
    )?;
    let mut rows = stmt.query(params![year, as_of])?;
    let mut total = 0i128;
    while let Some(row) = rows.next()? {
        total += i128::from(row.get::<_, i64>(0)?);
    }
    yen_total(total)
}

pub fn estimate(
    conn: &mut Connection,
    year: i32,
    options: ReserveOptions,
) -> CoreResult<ReserveEstimate> {
    let tx = conn.transaction()?;
    let result = estimate_in_tx(&tx, year, options)?;
    tx.commit()?;
    Ok(result)
}

pub(crate) fn estimate_in_tx(
    conn: &Connection,
    year: i32,
    options: ReserveOptions,
) -> CoreResult<ReserveEstimate> {
    estimate_in_tx_on(conn, year, options, None)
}

pub(super) fn estimate_in_tx_on(
    conn: &Connection, year: i32, options: ReserveOptions, asset_date: Option<&str>,
) -> CoreResult<ReserveEstimate> {
    valid_year(year)?;
    options.validate()?;
    let as_of_date = options.as_of.clone().unwrap_or_else(today_iso);
    let as_of = validate_exact_iso_date(&as_of_date)?;
    let range_begin = format!("{year}-01-01");
    let range_end = format!("{year}-12-31");
    let rule_date = as_of_date
        .as_str()
        .clamp(range_begin.as_str(), range_end.as_str());
    let resolved = resolver::resolve_rules_on(conn, year, rule_date)?;
    let rules: RulesV1 = serde_json::from_value(resolved.rules)?;
    let law = &rules.income_tax;
    let profile = select_profile(conn, options.profile_id)?;
    let profile = profile.as_ref();
    let mut warnings = Vec::new();
    if profile.is_none() {
        warnings.push("事業プロフィールが未登録です。青色申告特別控除を0円、個人事業税率を5%として試算します。".into());
    }
    if options.prior_assessment_basis.is_none() {
        warnings.push("予定納税は、通知書などで確認した基準額を入力すると判定します。".into());
    }
    if options.consumption_tax_manual.is_none()
        && profile.is_some_and(|profile| profile.tax.taxation_method != "exempt")
    {
        warnings.push("消費税の入力額がないため、積立必要額に消費税を含めていません。".into());
    }
    if matches!(
        options.kokuho_mode.unwrap_or_default(),
        KokuhoMode::Estimate
    ) {
        warnings.push("国保は単身の例示料率で計算します。自治体の軽減や世帯の条件には年額の手入力を使えます。".into());
    }

    let ledger = ledger_totals(conn, year, &as_of_date)?;
    if ledger.has_partial_refund {
        warnings.push(
            "部分返金の受注は、返金額の記録欄がないため返金前の金額で集計しています。".into(),
        );
    }
    let optional = super::sidejob_payroll::tax_addon(conn, profile, year, &as_of_date, law)?;
    let expenses = summarize(conn, year)?;
    let ordinary_expenses = yen_total(
        i128::from(expenses.deductible_total)
            - i128::from(capitalized_expenses_in_year(conn, year)?)
            - i128::from(optional.linked_payroll_expenses),
    )?;
    let records = list_deductions(conn, year)?;
    let deductions = deduction_totals(&records, law, &mut warnings)?;
    let recorded_social = records
        .iter()
        .filter(|row| matches!(row.deduction_type.as_str(), "pension" | "health_ins"))
        .map(|row| i128::from(row.deductible_amount.unwrap_or(row.paid_amount)))
        .sum::<i128>();
    let slip_social = i128::from(optional.salary_social_insurance);
    let maximum_overlap = slip_social.min(recorded_social);
    let overlap = if optional.qualifying_slips == 0 {
        0
    } else if let Some(input) = options.salary_slip_social_insurance_overlap {
        if i128::from(input) > maximum_overlap {
            return Err(CoreError::validation("社会保険料の重複額は、源泉徴収票・控除記録の両方に含まれる金額以内を指定してください"));
        }
        i128::from(input)
    } else {
        if maximum_overlap > 0 {
            warnings.push("源泉徴収票と年金・健康保険の控除記録は、少ない方の全額が重複する前提で試算しています。別に支払った保険料がある場合は、両方に含まれる額を追加項目で指定してください。".into());
        }
        maximum_overlap
    };
    let salary_social_added = yen_total(slip_social - overlap)?;
    let personal_deductions =
        yen_total(i128::from(deductions.personal) + i128::from(salary_social_added))?;
    warnings.extend(optional.warnings.iter().cloned());
    let depreciation_total = match options.depreciation_total {
        Some(amount) => amount,
        None => {
            let schedule = depreciation_year_on(conn, year, asset_date)?;
            warnings.extend(schedule.warnings);
            schedule.business_total
        }
    };
    if options.senjusha_salary.is_some() && optional.recorded_family_payments {
        return Err(CoreError::validation_coded(
            "senjusha_salary_double_count",
            "専従者の給与支払記録がある期間は、専従者給与の手入力を解除してください",
        ));
    }
    let senjusha_salary = options.senjusha_salary.unwrap_or(optional.family_salary);
    let profit_before_blue = yen_total(
        i128::from(ledger.revenue)
            - i128::from(ordinary_expenses)
            - i128::from(depreciation_total)
            - i128::from(senjusha_salary),
    )?;
    let blue_tier = match profile.filter(|profile| profile.blue_return_enabled) {
        Some(profile) => deductions
            .blue_override
            .unwrap_or(profile.tax.blue_deduction_tier),
        None => 0,
    };
    let blue_deduction_applied = if blue_tier == 0
        || law.blue_return_deductions.contains(&blue_tier)
    {
        profit_before_blue.max(0).min(blue_tier)
    } else {
        warnings.push("青色申告特別控除の区分が適用中のルールパックにありません。プロフィールを確認してください。".into());
        0
    };
    let business_income = profit_before_blue - blue_deduction_applied;
    let combined_income =
        yen_total(i128::from(business_income) + i128::from(optional.salary_income))?;
    // The 55/65万円 blue-return tiers require filing. The 20万円 test excludes those tiers.
    let filing_deduction = if year <= 2026 && law.blue_return_deductions.contains(&100_000) {
        blue_deduction_applied.min(100_000)
    } else if blue_tier <= 100_000 {
        blue_deduction_applied
    } else {
        0
    };
    let side_job_filing = super::sidejob_payroll::filing_guidance(
        &optional,
        profit_before_blue - filing_deduction,
        law.side_job_filing_threshold_yen,
    )?;
    let scheduled_basic = law
        .basic_deduction_national_schedule
        .iter()
        .find(|tier| {
            tier.max_income_yen
                .is_none_or(|cap| combined_income.max(0) <= cap)
        })
        .map_or(0, |tier| tier.deduction_yen);
    let basic_deduction = deductions.basic_override.unwrap_or(scheduled_basic);
    let total_deductions =
        yen_total(i128::from(personal_deductions) + i128::from(basic_deduction))?;
    let taxable_income = floor_to_unit(
        yen_total((i128::from(combined_income) - i128::from(total_deductions)).max(0))?,
        1000,
    );
    let bracket = law
        .income_tax_brackets
        .iter()
        .rev()
        .find(|bracket| taxable_income >= bracket.min_income_yen)
        .ok_or_else(|| CoreError::Internal("所得税の税率区分が見つかりません".into()))?;
    let gross_income_tax = apply_bps(taxable_income, bracket.rate_bps, RoundMode::Floor)?;
    let income_tax_before_surtax = (gross_income_tax - bracket.quick_deduction_yen).max(0);
    let reconstruction_surtax = if range_end <= law.reconstruction_surtax_effective_until {
        apply_bps(
            income_tax_before_surtax,
            law.reconstruction_surtax_bps,
            RoundMode::Floor,
        )?
    } else {
        0
    };
    let defense_surtax = apply_bps(
        income_tax_before_surtax,
        law.defense_surtax_bps,
        RoundMode::Floor,
    )?;
    let income_tax_total = yen_total(
        i128::from(income_tax_before_surtax)
            + i128::from(reconstruction_surtax)
            + i128::from(defense_surtax),
    )?;
    let withholding_credit = match options.withholding_credit {
        Some(total) => total,
        None => yen_total(i128::from(ledger.withholding) + i128::from(optional.salary_withheld))?,
    };
    let prepayment_paid = options.prepayment_paid.unwrap_or_default();
    let balance =
        i128::from(income_tax_total) - i128::from(withholding_credit) - i128::from(prepayment_paid);
    let before_advance = yen_total(i128::from(income_tax_total) - i128::from(withholding_credit))?;
    // On the return, positive assessed tax is rounded before subtracting advance tax.
    let assessment = if before_advance > 0 {
        floor_to_unit(before_advance, 100)
    } else {
        before_advance
    };
    let cash_balance = i128::from(assessment) - i128::from(prepayment_paid);
    let income_tax_payment_due = yen_total(cash_balance.max(0))?;
    let income_tax_refund = yen_total((-cash_balance).max(0))?;

    let business_tax_rate = options
        .business_tax_rate_bps
        .or_else(|| profile.map(|profile| profile.tax.business_tax_rate_bps))
        .unwrap_or(500);
    let start_date = options
        .business_start_date
        .as_deref()
        .or_else(|| profile.and_then(|profile| profile.business_start_date.as_deref()));
    let owner_deduction_applied =
        owner_deduction(year, start_date, law.business_tax_owner_deduction)?;
    let business_base =
        yen_total((i128::from(profit_before_blue) - i128::from(owner_deduction_applied)).max(0))?;
    let business_tax_base = floor_to_unit(business_base, 1000);
    let business_tax = floor_to_unit(
        apply_bps(business_tax_base, business_tax_rate, RoundMode::Floor)?,
        100,
    );

    let prepayment = prepayment(&rules, year, options.prior_assessment_basis)?;
    let outstanding_prepayment = prepayment
        .required
        .map(|_| (prepayment.installment_amount.unwrap_or_default() * 2 - prepayment_paid).max(0));
    if outstanding_prepayment.is_some_and(|outstanding| outstanding > income_tax_payment_due) {
        warnings.push("未納の予定納税の見込み額が、年分の所得税等の残額を上回るため、積立額に反映しています。".into());
    }

    let exact_fields = ExactFields {
        salary_gross: optional.salary_gross,
        salary_income: optional.salary_income,
        salary_withheld: optional.salary_withheld,
        combined_income,
        salary_social_insurance_added: salary_social_added,
        payroll_paid_gross: optional.payroll_paid_gross,
        projected_revenue: ledger.revenue,
        projected_expenses: ordinary_expenses,
        depreciation_total,
        senjusha_salary,
        profit_before_blue,
        blue_deduction_applied,
        business_income,
        basic_deduction,
        total_deductions,
        taxable_income,
        income_tax_before_surtax,
        reconstruction_surtax,
        defense_surtax,
        income_tax_total,
        withholding_credit,
        prepayment_paid,
        income_tax_assessment_before_prepayment: assessment,
        income_tax_balance: yen_total(balance)?,
        income_tax_payment_due,
        income_tax_refund,
        business_tax_base,
        owner_deduction_applied,
        business_tax,
        prepayment,
    };
    let estimated_fields = EstimatedFields {
        resident_tax: resident_tax(combined_income, personal_deductions, law)?,
        kokuho: kokuho_estimate(&options, combined_income, law)?,
        kokuho_mode: options.kokuho_mode.unwrap_or_default(),
        kokuho_example_municipality: law.kokuho_example_municipality.clone(),
        consumption_tax: options.consumption_tax_manual.unwrap_or_default(),
    };

    let total_tax_reserve_needed = yen_total(
        i128::from(income_tax_payment_due.max(outstanding_prepayment.unwrap_or_default()))
            + i128::from(business_tax)
            + i128::from(estimated_fields.resident_tax)
            + i128::from(estimated_fields.kokuho)
            + i128::from(estimated_fields.consumption_tax),
    )?;
    let transferred_total = transferred_as_of(conn, year, &as_of_date)?;
    let remaining_needed = (total_tax_reserve_needed - transferred_total).max(0);
    let months_remaining = match as_of.year().cmp(&year) {
        std::cmp::Ordering::Less => 12,
        std::cmp::Ordering::Equal => 13 - as_of.month(),
        std::cmp::Ordering::Greater => 1,
    };
    let monthly_units = div_round(
        i128::from(remaining_needed),
        i128::from(months_remaining) * 100,
        RoundMode::Ceil,
    );
    let reserve = ReserveAmounts {
        outstanding_prepayment,
        total_tax_reserve_needed,
        transferred_total,
        remaining_needed,
        months_remaining,
        monthly_reserve_target: yen_total(i128::from(monthly_units) * 100)?,
    };
    Ok(ReserveEstimate {
        fiscal_year: year, rule_pack_id: resolved.pack.pack_id,
        rule_pack_locked: resolved.snapshot_id.is_some(), as_of_date, inputs: options,
        exact_fields, estimated_fields, reserve, warnings, side_job_filing, optional_module_warnings: optional.warnings,
        disclaimers: vec![
            Disclaimer { text: "記録済みの事業収支と入力控除からの試算です。申告額や税額通知は公式資料と照合してください。", source_ids: &["S21", "S22"] },
            Disclaimer { text: "住民税と国民健康保険は概算です。実際の賦課は自治体・世帯・軽減の条件で変わります。", source_ids: &["S25"] },
            Disclaimer { text: "予定納税は入力した基準額で判定し、積立試算では実際の納付済み額を差し引きます。確定申告書には通知された予定納税額を記入します。", source_ids: &["S21"] },
        ],
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotInput {
    pub fiscal_year: i32,
    #[serde(flatten)]
    pub options: ReserveOptions,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveSnapshot {
    pub id: i64,
    pub fiscal_year: i32,
    pub as_of_date: String,
    pub rule_pack_id: Option<String>,
    pub projected_revenue: i64,
    pub projected_expenses: i64,
    pub projected_deductions: i64,
    pub est_income_tax: i64,
    pub est_resident_tax: i64,
    pub est_business_tax: i64,
    pub est_consumption_tax: i64,
    pub est_kokuho: i64,
    pub withholding_credit: i64,
    pub total_tax_reserve_needed: i64,
    pub monthly_reserve_target: i64,
    pub breakdown: serde_json::Value,
    pub created_at: String,
}

fn map_snapshot(r: &Row<'_>) -> rusqlite::Result<ReserveSnapshot> {
    let breakdown: String = r.get(15)?;
    let breakdown = serde_json::from_str(&breakdown).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(15, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(ReserveSnapshot {
        id: r.get(0)?,
        fiscal_year: r.get(1)?,
        as_of_date: r.get(2)?,
        rule_pack_id: r.get(3)?,
        projected_revenue: r.get(4)?,
        projected_expenses: r.get(5)?,
        projected_deductions: r.get(6)?,
        est_income_tax: r.get(7)?,
        est_resident_tax: r.get(8)?,
        est_business_tax: r.get(9)?,
        est_consumption_tax: r.get(10)?,
        est_kokuho: r.get(11)?,
        withholding_credit: r.get(12)?,
        total_tax_reserve_needed: r.get(13)?,
        monthly_reserve_target: r.get(14)?,
        breakdown,
        created_at: r.get(16)?,
    })
}

pub fn list_snapshots(conn: &Connection, year: i32) -> CoreResult<Vec<ReserveSnapshot>> {
    valid_year(year)?;
    let mut stmt = conn.prepare(
        "SELECT id, fiscal_year, as_of_date, rule_pack_id, projected_revenue, projected_expenses,
                projected_deductions, est_income_tax, est_resident_tax, est_business_tax,
                est_consumption_tax, est_kokuho, withholding_credit, total_tax_reserve_needed,
                monthly_reserve_target, breakdown_json, created_at
         FROM tax_reserve_snapshots WHERE fiscal_year = ?1 ORDER BY as_of_date DESC, id DESC",
    )?;
    let records = stmt
        .query_map([year], map_snapshot)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

pub fn get_snapshot(conn: &Connection, id: i64) -> CoreResult<Option<ReserveSnapshot>> {
    Ok(conn.query_row(
        "SELECT id, fiscal_year, as_of_date, rule_pack_id, projected_revenue, projected_expenses,
                projected_deductions, est_income_tax, est_resident_tax, est_business_tax,
                est_consumption_tax, est_kokuho, withholding_credit, total_tax_reserve_needed,
                monthly_reserve_target, breakdown_json, created_at
         FROM tax_reserve_snapshots WHERE id = ?1",
        [id], map_snapshot,
    ).optional()?)
}

fn save_snapshot(
    conn: &Connection,
    id: Option<i64>,
    input: SnapshotInput,
) -> CoreResult<ReserveSnapshot> {
    let estimate = estimate_in_tx(conn, input.fiscal_year, input.options)?;
    let exact = &estimate.exact_fields;
    let estimated = &estimate.estimated_fields;
    let reserve = &estimate.reserve;
    let breakdown = serde_json::to_string(&estimate)?;
    conn.execute(
        "INSERT INTO tax_reserve_snapshots
           (id, fiscal_year, as_of_date, rule_pack_id, projected_revenue, projected_expenses,
            projected_deductions, est_income_tax, est_resident_tax, est_business_tax, est_consumption_tax,
            est_kokuho, withholding_credit, total_tax_reserve_needed, monthly_reserve_target, breakdown_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
         ON CONFLICT(id) DO UPDATE SET
            fiscal_year = excluded.fiscal_year, as_of_date = excluded.as_of_date, rule_pack_id = excluded.rule_pack_id,
            projected_revenue = excluded.projected_revenue, projected_expenses = excluded.projected_expenses,
            projected_deductions = excluded.projected_deductions, est_income_tax = excluded.est_income_tax,
            est_resident_tax = excluded.est_resident_tax, est_business_tax = excluded.est_business_tax,
            est_consumption_tax = excluded.est_consumption_tax, est_kokuho = excluded.est_kokuho,
            withholding_credit = excluded.withholding_credit, total_tax_reserve_needed = excluded.total_tax_reserve_needed,
            monthly_reserve_target = excluded.monthly_reserve_target, breakdown_json = excluded.breakdown_json",
        params![id, estimate.fiscal_year, estimate.as_of_date, estimate.rule_pack_id, exact.projected_revenue,
            exact.projected_expenses, exact.total_deductions, exact.income_tax_total, estimated.resident_tax,
            exact.business_tax, estimated.consumption_tax, estimated.kokuho, exact.withholding_credit,
            reserve.total_tax_reserve_needed, reserve.monthly_reserve_target, breakdown],
    )?;
    persisted(get_snapshot(
        conn,
        id.unwrap_or_else(|| conn.last_insert_rowid()),
    )?)
}

pub fn create_snapshot(
    conn: &mut Connection,
    input: SnapshotInput,
    actor: &str,
) -> CoreResult<ReserveSnapshot> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = save_snapshot(&tx, None, input)?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        SNAPSHOT,
        Some(saved.id.to_string()),
        None,
        Some(&saved),
    )?;
    tx.commit()?;
    Ok(saved)
}

pub fn update_snapshot(
    conn: &mut Connection,
    id: i64,
    input: SnapshotInput,
    actor: &str,
) -> CoreResult<Option<ReserveSnapshot>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_snapshot(&tx, id)? else {
        return Ok(None);
    };
    backup_deleted_row(&tx, actor, SNAPSHOT, id, &before)?;
    let after = save_snapshot(&tx, Some(id), input)?;
    write_audit(
        &tx,
        actor,
        "update",
        SNAPSHOT,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_snapshot(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    delete_record(
        conn,
        id,
        actor,
        SNAPSHOT,
        get_snapshot,
        "DELETE FROM tax_reserve_snapshots WHERE id = ?1",
    )
}
