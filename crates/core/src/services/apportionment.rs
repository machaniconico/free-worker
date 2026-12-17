use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::expenses::{update_expense_in_tx, ExpenseTaxPatch, UpdateExpenseInput};
use crate::util::money::{apply_bps, tax_from_inclusive_percent, RoundMode};
use crate::util::validate::{deserialize_patch, nullable_text, require_text};

const ENTITY: &str = "apportionment_rule";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApportionmentRule {
    pub id: i64,
    pub category: String,
    pub business_use_ratio_bps: i64,
    pub basis_note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateApportionmentRuleInput {
    pub category: String,
    pub business_use_ratio_bps: i64,
    pub basis_note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateApportionmentRuleInput {
    pub category: Option<String>,
    pub business_use_ratio_bps: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub basis_note: Option<Option<String>>,
    #[serde(default)]
    pub apply_to_existing: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApportionmentSummary {
    pub year: i32,
    pub gross_total: i64,
    pub deductible_total: i64,
    pub owner_draw_total: i64,
    pub deductible_tax_total: i64,
}

fn map_rule(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApportionmentRule> {
    Ok(ApportionmentRule {
        id: row.get(0)?,
        category: row.get(1)?,
        business_use_ratio_bps: row.get(2)?,
        basis_note: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
    })
}

pub fn list_rules(conn: &Connection) -> CoreResult<Vec<ApportionmentRule>> {
    let mut stmt = conn.prepare(
        "SELECT id, category, business_use_ratio_bps, basis_note, created_at, updated_at
         FROM apportionment_rules ORDER BY category, id",
    )?;
    let records = stmt
        .query_map([], map_rule)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records)
}

pub fn get_rule(conn: &Connection, id: i64) -> CoreResult<Option<ApportionmentRule>> {
    Ok(conn
        .query_row(
            "SELECT id, category, business_use_ratio_bps, basis_note, created_at, updated_at
         FROM apportionment_rules WHERE id = ?1",
            [id],
            map_rule,
        )
        .optional()?)
}

pub(crate) fn default_ratio(conn: &Connection, category: &str) -> CoreResult<i64> {
    Ok(conn
        .query_row(
            "SELECT business_use_ratio_bps FROM apportionment_rules WHERE category = ?1",
            [category],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(10_000))
}

fn ensure_unique_category(
    conn: &Connection,
    category: &str,
    except: Option<i64>,
) -> CoreResult<()> {
    let duplicate: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM apportionment_rules
         WHERE category = ?1 AND (?2 IS NULL OR id <> ?2))",
        params![category, except],
        |row| row.get(0),
    )?;
    if duplicate {
        return Err(CoreError::conflict(
            "duplicate_category",
            "このカテゴリには家事按分ルールが設定済みです",
        ));
    }
    Ok(())
}

pub fn create_rule(
    conn: &mut Connection,
    input: CreateApportionmentRuleInput,
    actor: &str,
) -> CoreResult<ApportionmentRule> {
    let category = require_text(Some(&input.category), "category")?;
    let basis = nullable_text(input.basis_note.as_deref());
    apply_bps(0, input.business_use_ratio_bps, RoundMode::Floor)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure_unique_category(&tx, &category, None)?;
    tx.execute(
        "INSERT INTO apportionment_rules (category, business_use_ratio_bps, basis_note)
         VALUES (?1, ?2, ?3)",
        params![category, input.business_use_ratio_bps, basis],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_rule(&tx, id)?
        .ok_or_else(|| CoreError::Internal("created rule was not found".into()))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        ENTITY,
        Some(id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_rule(
    conn: &mut Connection,
    id: i64,
    input: UpdateApportionmentRuleInput,
    actor: &str,
) -> CoreResult<Option<ApportionmentRule>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_rule(&tx, id)? else {
        return Ok(None);
    };
    let category = require_text(
        input.category.as_deref().or(Some(&before.category)),
        "category",
    )?;
    let ratio = input
        .business_use_ratio_bps
        .unwrap_or(before.business_use_ratio_bps);
    let basis = input
        .basis_note
        .map(|value| nullable_text(value.as_deref()))
        .unwrap_or_else(|| before.basis_note.clone());
    apply_bps(0, ratio, RoundMode::Floor)?;
    ensure_unique_category(&tx, &category, Some(id))?;
    tx.execute(
        "UPDATE apportionment_rules SET category = ?1, business_use_ratio_bps = ?2,
            basis_note = ?3, updated_at = CURRENT_TIMESTAMP WHERE id = ?4",
        params![category, ratio, basis, id],
    )?;
    let after = get_rule(&tx, id)?
        .ok_or_else(|| CoreError::Internal("updated rule was not found".into()))?;
    write_audit(
        &tx,
        actor,
        "update",
        ENTITY,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    if input.apply_to_existing {
        let mut stmt = tx.prepare(
            "SELECT id FROM expenses WHERE category = ?1 AND business_use_ratio_bps <> ?2 ORDER BY id",
        )?;
        let ids = stmt
            .query_map(params![category, ratio], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        drop(stmt);
        for expense_id in ids {
            update_expense_in_tx(
                &tx,
                expense_id,
                UpdateExpenseInput::default(),
                ExpenseTaxPatch {
                    business_use_ratio_bps: Some(ratio),
                    ..ExpenseTaxPatch::default()
                },
                actor,
            )?;
        }
    }
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_rule(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get_rule(&tx, id)? else {
        return Ok(false);
    };
    backup_deleted_row(&tx, actor, ENTITY, id, &before)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ENTITY,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM apportionment_rules WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

// Retain a complete local row preimage, separate from the redacted public audit entry.
pub(crate) fn backup_deleted_row(
    conn: &Connection,
    actor: &str,
    entity: &str,
    id: i64,
    before: &impl Serialize,
) -> CoreResult<()> {
    let mut unique = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut unique);
    let key = format!("row_backup:{entity}:{id}:{}", hex::encode(unique));
    let value = serde_json::to_string(before)?;
    conn.execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    let summary = serde_json::json!({ "entityType": entity, "entityId": id });
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        "row_backup",
        Some(key),
        None,
        Some(&summary),
    )
}

pub(crate) fn yen_total(amount: i128) -> CoreResult<i64> {
    i64::try_from(amount).map_err(|_| {
        CoreError::validation_coded(
            "amount_out_of_range",
            "合計金額が記録できる範囲を超えています",
        )
    })
}

pub(crate) fn raw_expense_tax(
    amount: i64,
    invoice_status: &str,
    raw: Option<i64>,
    rate_bps: i64,
) -> i64 {
    if invoice_status == "tax_exempt_or_out_of_scope" || rate_bps == 0 {
        0
    } else {
        raw.unwrap_or_else(|| tax_from_inclusive_percent(amount, rate_bps / 100, RoundMode::Floor))
    }
}

pub fn summarize(conn: &Connection, year: i32) -> CoreResult<ApportionmentSummary> {
    if !(2000..=2100).contains(&year) {
        return Err(CoreError::validation(
            "年分は2000年〜2100年で指定してください",
        ));
    }
    let start = format!("{year}-01");
    let end = format!("{}-01", year + 1);
    let mut stmt = conn.prepare(
        "SELECT amount_tax_included, tax_amount, tax_rate_bps, invoice_status, business_use_ratio_bps
         FROM expenses WHERE spent_at >= ?1 AND spent_at < ?2",
    )?;
    let mut rows = stmt.query(params![start, end])?;
    let (mut gross, mut deductible, mut tax) = (0i128, 0i128, 0i128);
    while let Some(row) = rows.next()? {
        let amount: i64 = row.get(0)?;
        let tax_amount = row.get(1)?;
        let rate = row.get(2)?;
        let status: String = row.get(3)?;
        let ratio = row.get(4)?;
        gross += i128::from(amount);
        deductible += i128::from(apply_bps(amount, ratio, RoundMode::Floor)?);
        tax += i128::from(apply_bps(
            raw_expense_tax(amount, &status, tax_amount, rate),
            ratio,
            RoundMode::Floor,
        )?);
    }
    Ok(ApportionmentSummary {
        year,
        gross_total: yen_total(gross)?,
        deductible_total: yen_total(deductible)?,
        owner_draw_total: yen_total(gross - deductible)?,
        deductible_tax_total: yen_total(tax)?,
    })
}
