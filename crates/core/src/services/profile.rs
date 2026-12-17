use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::apportionment::backup_deleted_row;
use crate::util::dates::{parse_iso_date, validate_exact_iso_date};
use crate::util::validate::{deserialize_patch, nullable_text, require_text};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessProfile {
    pub id: i64,
    pub trade_name: String,
    pub legal_name_public_policy: String,
    pub business_start_date: Option<String>,
    pub tax_office: Option<String>,
    pub blue_return_enabled: bool,
    pub invoice_registration_number: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, flatten)]
    pub tax: ProfileTaxSettings,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProfileInput {
    pub trade_name: String,
    pub legal_name_public_policy: Option<String>,
    pub business_start_date: Option<String>,
    pub tax_office: Option<String>,
    pub blue_return_enabled: Option<bool>,
    pub invoice_registration_number: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProfileInput {
    pub trade_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub legal_name_public_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub business_start_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_office: Option<Option<String>>,
    pub blue_return_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub invoice_registration_number: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileTaxSettings {
    pub taxation_method: String,
    pub invoice_registered_on: Option<String>,
    pub was_taxable_in_base_period: bool,
    pub base_period_taxable_sales: i64,
    pub simplified_business_class: Option<i64>,
    pub business_tax_rate_bps: i64,
    pub blue_deduction_tier: i64,
    pub side_job_enabled: bool,
    pub payroll_enabled: bool,
}

impl Default for ProfileTaxSettings {
    fn default() -> Self {
        Self {
            taxation_method: "exempt".into(),
            invoice_registered_on: None,
            was_taxable_in_base_period: false,
            base_period_taxable_sales: 0,
            simplified_business_class: None,
            business_tax_rate_bps: 500,
            blue_deduction_tier: 650_000,
            side_job_enabled: false,
            payroll_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileTaxPatch {
    pub taxation_method: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub invoice_registered_on: Option<Option<String>>,
    pub was_taxable_in_base_period: Option<bool>,
    pub base_period_taxable_sales: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub simplified_business_class: Option<Option<i64>>,
    pub business_tax_rate_bps: Option<i64>,
    pub blue_deduction_tier: Option<i64>,
    pub side_job_enabled: Option<bool>,
    pub payroll_enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateProfileWithTaxInput {
    #[serde(flatten)]
    pub profile: CreateProfileInput,
    #[serde(flatten)]
    pub tax: ProfileTaxPatch,
}

#[derive(Debug, Deserialize)]
pub struct UpdateProfileWithTaxInput {
    #[serde(flatten)]
    pub profile: UpdateProfileInput,
    #[serde(flatten)]
    pub tax: ProfileTaxPatch,
}

impl ProfileTaxSettings {
    fn patched(self, patch: ProfileTaxPatch) -> CoreResult<Self> {
        let updated = Self {
            taxation_method: patch.taxation_method.unwrap_or(self.taxation_method),
            invoice_registered_on: patch
                .invoice_registered_on
                .map(|date| nullable_text(date.as_deref()))
                .unwrap_or(self.invoice_registered_on),
            was_taxable_in_base_period: patch
                .was_taxable_in_base_period
                .unwrap_or(self.was_taxable_in_base_period),
            base_period_taxable_sales: patch
                .base_period_taxable_sales
                .unwrap_or(self.base_period_taxable_sales),
            simplified_business_class: patch
                .simplified_business_class
                .unwrap_or(self.simplified_business_class),
            business_tax_rate_bps: patch
                .business_tax_rate_bps
                .unwrap_or(self.business_tax_rate_bps),
            blue_deduction_tier: patch
                .blue_deduction_tier
                .unwrap_or(self.blue_deduction_tier),
            side_job_enabled: patch.side_job_enabled.unwrap_or(self.side_job_enabled),
            payroll_enabled: patch.payroll_enabled.unwrap_or(self.payroll_enabled),
        };
        if !matches!(
            updated.taxation_method.as_str(),
            "general" | "simplified" | "two_tenths" | "three_tenths" | "exempt"
        ) {
            return Err(CoreError::validation("消費税の課税方式が無効です"));
        }
        if let Some(date) = &updated.invoice_registered_on {
            validate_exact_iso_date(date)?;
        }
        if updated.base_period_taxable_sales < 0 {
            return Err(CoreError::validation(
                "基準期間の課税売上高は0円以上で入力してください",
            ));
        }
        if updated
            .simplified_business_class
            .is_some_and(|class| !(1..=6).contains(&class))
            || (updated.taxation_method == "simplified"
                && updated.simplified_business_class.is_none())
        {
            return Err(CoreError::validation(
                "簡易課税の事業区分は1〜6で指定してください",
            ));
        }
        if !(0..=1000).contains(&updated.business_tax_rate_bps) {
            return Err(CoreError::validation(
                "個人事業税率は0〜1000 bpsで指定してください",
            ));
        }
        if !matches!(updated.blue_deduction_tier, 0 | 100_000 | 550_000 | 650_000) {
            return Err(CoreError::validation("青色申告特別控除の区分が無効です"));
        }
        Ok(updated)
    }
}

/// 監査ログ用スナップショット: invoiceRegistrationNumber を SHA-256 に置換。
fn sanitize_for_audit(profile: &BusinessProfile) -> BusinessProfile {
    let mut copy = profile.clone();
    copy.invoice_registration_number = profile.invoice_registration_number.as_ref().map(|v| {
        let mut h = Sha256::new();
        h.update(v.as_bytes());
        hex::encode(h.finalize())
    });
    copy
}

fn normalize_start_date(value: Option<&str>) -> CoreResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => {
            parse_iso_date(s)?;
            Ok(Some(s.to_string()))
        }
    }
}

pub fn list_profiles(conn: &Connection) -> CoreResult<Vec<BusinessProfile>> {
    let mut stmt = conn.prepare(
        "SELECT id, trade_name, legal_name_public_policy, business_start_date, tax_office,
                blue_return_enabled, invoice_registration_number, created_at, updated_at,
                taxation_method, invoice_registered_on, was_taxable_in_base_period,
                base_period_taxable_sales, simplified_business_class, business_tax_rate_bps,
                blue_deduction_tier, side_job_enabled, payroll_enabled
         FROM business_profiles ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], map_profile)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_profile(conn: &Connection, id: i64) -> CoreResult<Option<BusinessProfile>> {
    conn.query_row(
        "SELECT id, trade_name, legal_name_public_policy, business_start_date, tax_office,
                blue_return_enabled, invoice_registration_number, created_at, updated_at,
                taxation_method, invoice_registered_on, was_taxable_in_base_period,
                base_period_taxable_sales, simplified_business_class, business_tax_rate_bps,
                blue_deduction_tier, side_job_enabled, payroll_enabled
         FROM business_profiles WHERE id = ?1",
        [id],
        map_profile,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_profile(
    conn: &mut Connection,
    input: CreateProfileInput,
) -> CoreResult<BusinessProfile> {
    create_profile_with_tax(
        conn,
        CreateProfileWithTaxInput {
            profile: input,
            tax: ProfileTaxPatch::default(),
        },
    )
}

pub fn create_profile_with_tax(
    conn: &mut Connection,
    request: CreateProfileWithTaxInput,
) -> CoreResult<BusinessProfile> {
    let input = request.profile;
    let tax = ProfileTaxSettings::default().patched(request.tax)?;
    let trade_name = require_text(Some(&input.trade_name), "tradeName")?;
    let policy = nullable_text(input.legal_name_public_policy.as_deref())
        .unwrap_or_else(|| "未設定".to_string());
    let start_date = normalize_start_date(input.business_start_date.as_deref())?;
    let tax_office = nullable_text(input.tax_office.as_deref());
    let blue_return = if input.blue_return_enabled.unwrap_or(false) {
        1
    } else {
        0
    };
    let invoice_no = nullable_text(input.invoice_registration_number.as_deref());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO business_profiles (
           trade_name, legal_name_public_policy, business_start_date, tax_office,
           blue_return_enabled, invoice_registration_number, taxation_method, invoice_registered_on,
           was_taxable_in_base_period, base_period_taxable_sales, simplified_business_class,
           business_tax_rate_bps, blue_deduction_tier, side_job_enabled, payroll_enabled
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            trade_name,
            policy,
            start_date,
            tax_office,
            blue_return,
            invoice_no,
            tax.taxation_method,
            tax.invoice_registered_on,
            tax.was_taxable_in_base_period,
            tax.base_period_taxable_sales,
            tax.simplified_business_class,
            tax.business_tax_rate_bps,
            tax.blue_deduction_tier,
            tax.side_job_enabled,
            tax.payroll_enabled
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_profile(&tx, id)?
        .ok_or_else(|| CoreError::Internal("created profile was not found".into()))?;
    let sanitized = sanitize_for_audit(&created);
    write_audit::<(), _>(
        &tx,
        "local_user",
        "create",
        "business_profile",
        Some(created.id.to_string()),
        None,
        Some(&sanitized),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_profile(
    conn: &mut Connection,
    id: i64,
    input: UpdateProfileInput,
) -> CoreResult<Option<BusinessProfile>> {
    update_profile_with_tax(
        conn,
        id,
        UpdateProfileWithTaxInput {
            profile: input,
            tax: ProfileTaxPatch::default(),
        },
    )
}

pub fn update_profile_with_tax(
    conn: &mut Connection,
    id: i64,
    request: UpdateProfileWithTaxInput,
) -> CoreResult<Option<BusinessProfile>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_profile(&tx, id)? else {
        return Ok(None);
    };
    let input = request.profile;
    let tax = before.tax.clone().patched(request.tax)?;
    let trade_name = match input.trade_name {
        Some(v) => require_text(Some(&v), "tradeName")?,
        None => before.trade_name.clone(),
    };
    let policy = match input.legal_name_public_policy {
        Some(v) => nullable_text(v.as_deref()).unwrap_or_else(|| "未設定".to_string()),
        None => before.legal_name_public_policy.clone(),
    };
    let start_date = match input.business_start_date {
        Some(v) => normalize_start_date(v.as_deref())?,
        None => before.business_start_date.clone(),
    };
    let tax_office = match input.tax_office {
        Some(v) => nullable_text(v.as_deref()),
        None => before.tax_office.clone(),
    };
    let blue_return = input
        .blue_return_enabled
        .unwrap_or(before.blue_return_enabled);
    let invoice_no = match input.invoice_registration_number {
        Some(v) => nullable_text(v.as_deref()),
        None => before.invoice_registration_number.clone(),
    };

    tx.execute(
        "UPDATE business_profiles
         SET trade_name = ?1,
             legal_name_public_policy = ?2,
             business_start_date = ?3,
             tax_office = ?4,
             blue_return_enabled = ?5,
             invoice_registration_number = ?6,
             taxation_method = ?7,
             invoice_registered_on = ?8,
             was_taxable_in_base_period = ?9,
             base_period_taxable_sales = ?10,
             simplified_business_class = ?11,
             business_tax_rate_bps = ?12,
             blue_deduction_tier = ?13,
             side_job_enabled = ?14,
             payroll_enabled = ?15,
             updated_at = CURRENT_TIMESTAMP
         WHERE id = ?16",
        params![
            trade_name,
            policy,
            start_date,
            tax_office,
            if blue_return { 1 } else { 0 },
            invoice_no,
            tax.taxation_method,
            tax.invoice_registered_on,
            tax.was_taxable_in_base_period,
            tax.base_period_taxable_sales,
            tax.simplified_business_class,
            tax.business_tax_rate_bps,
            tax.blue_deduction_tier,
            tax.side_job_enabled,
            tax.payroll_enabled,
            id
        ],
    )?;
    let after = get_profile(&tx, id)?
        .ok_or_else(|| CoreError::Internal("updated profile was not found".into()))?;
    write_audit(
        &tx,
        "local_user",
        "update",
        "business_profile",
        Some(id.to_string()),
        Some(&sanitize_for_audit(&before)),
        Some(&sanitize_for_audit(&after)),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_profile(conn: &mut Connection, id: i64) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_profile(&tx, id)? else {
        return Ok(false);
    };
    backup_deleted_row(&tx, "local_user", "business_profile", id, &before)?;
    write_audit::<_, ()>(
        &tx,
        "local_user",
        "delete",
        "business_profile",
        Some(id.to_string()),
        Some(&sanitize_for_audit(&before)),
        None,
    )?;
    tx.execute("DELETE FROM business_profiles WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

fn map_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<BusinessProfile> {
    Ok(BusinessProfile {
        id: row.get(0)?,
        trade_name: row.get(1)?,
        legal_name_public_policy: row.get(2)?,
        business_start_date: row.get(3)?,
        tax_office: row.get(4)?,
        blue_return_enabled: row.get::<_, i64>(5)? == 1,
        invoice_registration_number: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        tax: ProfileTaxSettings {
            taxation_method: row.get(9)?,
            invoice_registered_on: row.get(10)?,
            was_taxable_in_base_period: row.get(11)?,
            base_period_taxable_sales: row.get(12)?,
            simplified_business_class: row.get(13)?,
            business_tax_rate_bps: row.get(14)?,
            blue_deduction_tier: row.get(15)?,
            side_job_enabled: row.get(16)?,
            payroll_enabled: row.get(17)?,
        },
    })
}
