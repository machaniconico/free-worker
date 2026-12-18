use std::collections::BTreeMap;

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::loader::{list_packs, load_pack_rules};
use crate::rules::resolver::resolve_rules;
use crate::rules::schema::{valid_year, AssetRules, RulesV1};
use crate::services::apportionment::{backup_deleted_row, yen_total};
use crate::services::profile::{list_profiles, BusinessProfile};
use crate::util::dates::validate_exact_iso_date;
use crate::util::money::{apply_bps, RoundMode, BPS_DENOM};
use crate::util::validate::{deserialize_patch, nullable_text, require_text};

const ENTITY: &str = "fixed_assets";
const MODERN_STRAIGHT_LINE_START: &str = "2007-04-01";

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    #[default]
    Tangible,
    Software,
    Vehicle,
}

impl AssetKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Tangible => "tangible",
            Self::Software => "software",
            Self::Vehicle => "vehicle",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DepreciationMethod {
    ImmediateExpense,
    #[serde(rename = "lump_sum_3y")]
    LumpSum3y,
    BlueSmallAsset,
    StraightLine,
}

impl DepreciationMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::ImmediateExpense => "immediate_expense",
            Self::LumpSum3y => "lump_sum_3y",
            Self::BlueSmallAsset => "blue_small_asset",
            Self::StraightLine => "straight_line",
        }
    }
}

fn decode_enum<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    column: usize,
) -> rusqlite::Result<T> {
    let value: String = row.get(column)?;
    T::deserialize(serde::de::value::StringDeserializer::<serde_json::Error>::new(value)).map_err(
        |error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        },
    )
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetDetails {
    pub asset_code: String,
    pub name: String,
    pub category: String,
    pub asset_kind: AssetKind,
    pub acquisition_date: String,
    pub in_service_date: String,
    pub cost_tax_included: i64,
    pub method: DepreciationMethod,
    pub useful_life_years: Option<u32>,
    pub business_use_ratio_bps: i64,
    pub salvage_value: i64,
    pub disposed_date: Option<String>,
    pub disposal_proceeds: Option<i64>,
    pub depreciable_asset_tax_flag: bool,
    pub expense_id: Option<i64>,
    pub attachment_id: Option<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FixedAsset {
    pub id: i64,
    #[serde(flatten)]
    pub details: AssetDetails,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetPatch {
    pub asset_code: Option<String>,
    pub name: Option<String>,
    pub category: Option<String>,
    pub asset_kind: Option<AssetKind>,
    pub acquisition_date: Option<String>,
    pub in_service_date: Option<String>,
    pub cost_tax_included: Option<i64>,
    pub method: Option<DepreciationMethod>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub useful_life_years: Option<Option<u32>>,
    pub business_use_ratio_bps: Option<i64>,
    pub salvage_value: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub disposed_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub disposal_proceeds: Option<Option<i64>>,
    pub depreciable_asset_tax_flag: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub expense_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub attachment_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub note: Option<Option<String>>,
}

impl AssetPatch {
    fn resolve(self, old: Option<&AssetDetails>) -> CoreResult<AssetDetails> {
        let text = |patch: Option<String>, current: Option<&str>, label: &str| {
            require_text(patch.as_deref().or(current), label)
        };
        let method = self
            .method
            .or_else(|| old.map(|asset| asset.method))
            .ok_or_else(|| CoreError::validation("償却方法を指定してください。"))?;
        let salvage_value = i64::from(method == DepreciationMethod::StraightLine);
        if self
            .salvage_value
            .is_some_and(|requested| requested != salvage_value)
        {
            return Err(CoreError::validation(
                "備忘価額は定額法が1円、その他は0円です。",
            ));
        }
        Ok(AssetDetails {
            asset_code: text(
                self.asset_code,
                old.map(|a| a.asset_code.as_str()),
                "資産コード",
            )?,
            name: text(self.name, old.map(|a| a.name.as_str()), "資産名")?,
            category: text(self.category, old.map(|a| a.category.as_str()), "区分")?,
            asset_kind: self
                .asset_kind
                .or_else(|| old.map(|a| a.asset_kind))
                .unwrap_or_default(),
            acquisition_date: text(
                self.acquisition_date,
                old.map(|a| a.acquisition_date.as_str()),
                "取得日",
            )?,
            in_service_date: text(
                self.in_service_date,
                old.map(|a| a.in_service_date.as_str()),
                "事業供用日",
            )?,
            cost_tax_included: self
                .cost_tax_included
                .or_else(|| old.map(|a| a.cost_tax_included))
                .ok_or_else(|| CoreError::validation("取得価額を入力してください。"))?,
            method,
            useful_life_years: self
                .useful_life_years
                .unwrap_or_else(|| old.and_then(|a| a.useful_life_years)),
            business_use_ratio_bps: self
                .business_use_ratio_bps
                .or_else(|| old.map(|a| a.business_use_ratio_bps))
                .unwrap_or(BPS_DENOM as i64),
            salvage_value,
            disposed_date: self
                .disposed_date
                .unwrap_or_else(|| old.and_then(|a| a.disposed_date.clone())),
            disposal_proceeds: self
                .disposal_proceeds
                .unwrap_or_else(|| old.and_then(|a| a.disposal_proceeds)),
            depreciable_asset_tax_flag: self
                .depreciable_asset_tax_flag
                .or_else(|| old.map(|a| a.depreciable_asset_tax_flag))
                .unwrap_or(true),
            expense_id: self
                .expense_id
                .unwrap_or_else(|| old.and_then(|a| a.expense_id)),
            attachment_id: self
                .attachment_id
                .unwrap_or_else(|| old.and_then(|a| a.attachment_id)),
            note: nullable_text(
                self.note
                    .unwrap_or_else(|| old.and_then(|a| a.note.clone()))
                    .as_deref(),
            ),
        })
    }
}

fn row_asset(row: &Row<'_>) -> rusqlite::Result<FixedAsset> {
    Ok(FixedAsset {
        id: row.get(0)?,
        details: AssetDetails {
            asset_code: row.get(1)?,
            name: row.get(2)?,
            category: row.get(3)?,
            asset_kind: decode_enum(row, 4)?,
            acquisition_date: row.get(5)?,
            in_service_date: row.get(6)?,
            cost_tax_included: row.get(7)?,
            method: decode_enum(row, 8)?,
            useful_life_years: row.get(9)?,
            business_use_ratio_bps: row.get(10)?,
            salvage_value: row.get(11)?,
            disposed_date: row.get(12)?,
            disposal_proceeds: row.get(13)?,
            depreciable_asset_tax_flag: row.get(14)?,
            expense_id: row.get(15)?,
            attachment_id: row.get(16)?,
            note: row.get(17)?,
        },
        created_at: row.get(18)?,
        updated_at: row.get(19)?,
    })
}

pub fn list(conn: &Connection) -> CoreResult<Vec<FixedAsset>> {
    let mut stmt = conn.prepare(
        "SELECT id, asset_code, name, category, asset_kind, acquisition_date, in_service_date,
                cost_tax_included, method, useful_life_years, business_use_ratio_bps, salvage_value,
                disposed_date, disposal_proceeds, depreciable_asset_tax_flag, expense_id, attachment_id,
                note, created_at, updated_at
         FROM fixed_assets ORDER BY acquisition_date, id",
    )?;
    let rows = stmt.query_map([], row_asset)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn get(conn: &Connection, id: i64) -> CoreResult<Option<FixedAsset>> {
    Ok(conn.query_row(
        "SELECT id, asset_code, name, category, asset_kind, acquisition_date, in_service_date,
                cost_tax_included, method, useful_life_years, business_use_ratio_bps, salvage_value,
                disposed_date, disposal_proceeds, depreciable_asset_tax_flag, expense_id, attachment_id,
                note, created_at, updated_at
         FROM fixed_assets WHERE id = ?1", [id], row_asset,
    ).optional()?)
}

struct ResolvedAssetRules {
    assets: AssetRules,
    pack_id: String,
    projected: bool,
}

fn asset_rules(conn: &Connection, year: i32) -> CoreResult<ResolvedAssetRules> {
    match resolve_rules(conn, year) {
        Ok(resolved) => {
            let rules: RulesV1 = serde_json::from_value(resolved.rules)?;
            Ok(ResolvedAssetRules {
                assets: rules.assets,
                pack_id: resolved.pack.pack_id,
                projected: false,
            })
        }
        Err(error @ CoreError::NotFound(_)) => {
            let locked: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM fiscal_year_snapshots WHERE fiscal_year = ?1 AND locked = 1)",
                [year], |row| row.get(0),
            )?;
            if locked {
                return Err(error);
            }
            let pack = list_packs(conn, None)?
                .into_iter()
                .find(|meta| meta.source_origin == "bundled")
                .ok_or(error)?;
            let rules: RulesV1 = serde_json::from_value(load_pack_rules(conn, &pack)?)?;
            Ok(ResolvedAssetRules {
                assets: rules.assets,
                pack_id: pack.pack_id,
                projected: true,
            })
        }
        Err(error) => Err(error),
    }
}

fn check_date(text: &str) -> CoreResult<NaiveDate> {
    let parsed = validate_exact_iso_date(text)?;
    valid_year(parsed.year())?;
    Ok(parsed)
}

fn opening_cap(profile: Option<&BusinessProfile>, year: i32, annual: i64) -> CoreResult<i64> {
    let opening = profile
        .and_then(|p| p.business_start_date.as_deref())
        .map(validate_exact_iso_date)
        .transpose()?;
    match opening {
        Some(opening) if opening.year() == year => {
            yen_total(i128::from(annual) * i128::from(13 - opening.month()) / 12)
        }
        _ => Ok(annual),
    }
}

fn blue_cost_used(conn: &Connection, year: i32, omit: Option<i64>) -> CoreResult<i64> {
    let start = format!("{year}-01-01");
    let end = format!("{year}-12-31");
    let mut stmt = conn.prepare(
        "SELECT cost_tax_included FROM fixed_assets
         WHERE method = 'blue_small_asset' AND in_service_date BETWEEN ?1 AND ?2
           AND (?3 IS NULL OR id <> ?3)",
    )?;
    let rows = stmt.query_map(params![start, end, omit], |row| row.get::<_, i64>(0))?;
    let mut sum = 0i128;
    for value in rows {
        sum += i128::from(value?);
    }
    yen_total(sum)
}

fn validate_details(
    conn: &Connection,
    value: &AssetDetails,
    old: Option<&FixedAsset>,
) -> CoreResult<()> {
    let id = old.map(|asset| asset.id);
    let blue_purchase_unchanged = old.is_some_and(|asset| {
        let before = &asset.details;
        before.method == value.method
            && before.cost_tax_included == value.cost_tax_included
            && before.acquisition_date == value.acquisition_date
            && before.in_service_date == value.in_service_date
    });
    let acquisition = check_date(&value.acquisition_date)?;
    let service = check_date(&value.in_service_date)?;
    if service < acquisition {
        return Err(CoreError::validation(
            "事業供用日は取得日以降にしてください。",
        ));
    }
    if let Some(disposed) = value.disposed_date.as_deref().map(check_date).transpose()? {
        if disposed < service {
            return Err(CoreError::validation(
                "除却・売却日は事業供用日以降にしてください。",
            ));
        }
    }
    if value
        .disposal_proceeds
        .is_some_and(|amount| amount < 0 || value.disposed_date.is_none())
    {
        return Err(CoreError::validation(
            "除却・売却日を指定し、売却額は0円以上にしてください。",
        ));
    }
    if value.cost_tax_included <= 0 {
        return Err(CoreError::validation("取得価額は1円以上にしてください。"));
    }
    apply_bps(0, value.business_use_ratio_bps, RoundMode::Floor)?;
    if value
        .useful_life_years
        .is_some_and(|years| !(2..=50).contains(&years))
    {
        return Err(CoreError::validation(
            "耐用年数は2〜50年で指定してください。",
        ));
    }

    match value.method {
        DepreciationMethod::ImmediateExpense if value.cost_tax_included >= 100_000 => {
            return Err(CoreError::validation(
                "即時経費の取得価額は10万円未満です。",
            ));
        }
        DepreciationMethod::LumpSum3y if !(100_000..200_000).contains(&value.cost_tax_included) => {
            return Err(CoreError::validation(
                "一括償却の取得価額は10万円以上20万円未満です。",
            ));
        }
        DepreciationMethod::StraightLine if value.useful_life_years.is_none() => {
            return Err(CoreError::validation("定額法には耐用年数が必要です。"));
        }
        DepreciationMethod::BlueSmallAsset if !blue_purchase_unchanged => {
            let profile = list_profiles(conn)?.into_iter().next();
            if !profile
                .as_ref()
                .is_some_and(|profile| profile.blue_return_enabled)
            {
                return Err(CoreError::validation(
                    "少額減価償却資産の特例には青色申告の設定が必要です。",
                ));
            }
            let rules = asset_rules(conn, service.year())?;
            let day = value.acquisition_date.as_str();
            let term = rules
                .assets
                .small_asset_special
                .iter()
                .find(|term| {
                    term.effective_from.as_str() <= day && day <= term.effective_until.as_str()
                })
                .ok_or_else(|| {
                    CoreError::validation("取得日が少額減価償却資産の特例の期間外です。")
                })?;
            if !(100_000..term.exclusive_max_cost_yen).contains(&value.cost_tax_included) {
                return Err(CoreError::validation(format!(
                    "取得日の特例対象は10万円以上{}円未満です。",
                    term.exclusive_max_cost_yen
                )));
            }
            let cap = opening_cap(profile.as_ref(), service.year(), term.annual_cap_yen)?;
            let used = blue_cost_used(conn, service.year(), id)?;
            if i128::from(used) + i128::from(value.cost_tax_included) > i128::from(cap) {
                return Err(CoreError::conflict(
                    "asset_annual_cap_exceeded",
                    format!(
                        "{}年分の少額減価償却資産の上限{}円を超えます。",
                        service.year(),
                        cap
                    ),
                ));
            }
        }
        _ => {}
    }
    let duplicate: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM fixed_assets WHERE asset_code = ?1 AND (?2 IS NULL OR id <> ?2))",
        params![value.asset_code, id], |row| row.get(0),
    )?;
    if duplicate {
        return Err(CoreError::conflict(
            "asset_code_exists",
            "同じ資産コードが登録されています。",
        ));
    }
    if let Some(expense_id) = value.expense_id {
        let amount: Option<i64> = conn
            .query_row(
                "SELECT amount_tax_included FROM expenses WHERE id = ?1",
                [expense_id],
                |row| row.get(0),
            )
            .optional()?;
        if !amount.is_some_and(|amount| amount > 0) {
            return Err(CoreError::validation("紐付ける取得経費が見つかりません。"));
        }
    }
    if let Some(attachment_id) = value.attachment_id {
        let attached: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachments WHERE id = ?1 AND deleted_at IS NULL)",
            [attachment_id],
            |row| row.get(0),
        )?;
        if !attached {
            return Err(CoreError::validation("紐付ける証憑が見つかりません。"));
        }
    }
    Ok(())
}

/// 固定資産の日付(取得・供用・除却)が影響する締め期間を返す。
/// 償却は取得/供用年以降の各年の年末(除却年は除却日)に計上されるため、最も早い年以降で
/// 締め行のある年すべてと、締め行のある各年の 12 月を対象にする。除却月などは日付側で判定される。
pub(super) fn affected_periods(conn: &Connection, dates: &[&str]) -> CoreResult<(Vec<String>, Vec<i32>)> {
    let Some(start) = dates.iter().filter_map(|d| d.get(..4)?.parse::<i32>().ok()).min() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut months = Vec::new();
    let mut years = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT period_kind, period_key FROM period_closures
         WHERE period_key >= ?1 AND (period_kind = 'year' OR substr(period_key, 6) = '12')",
    )?;
    let rows = stmt.query_map([format!("{start:04}")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (kind, key) = row?;
        if kind == "year" {
            years.extend(key.parse::<i32>().ok());
        } else {
            months.push(key);
        }
    }
    Ok((months, years))
}

fn guard_asset(
    conn: &Connection,
    actor: &str,
    id: Option<i64>,
    old: Option<&AssetDetails>,
    new: Option<&AssetDetails>,
) -> CoreResult<()> {
    use super::period_guard::{assert_writable, Touch};
    let linked = super::expenses::linked_expense_dates(
        conn, old.and_then(|a| a.expense_id), new.and_then(|a| a.expense_id),
    )?;
    // 取得日・供用日・除却日(旧・新)はいずれも仕訳と償却額に効く。
    let mut dates: Vec<&str> = old.into_iter().chain(new)
        .flat_map(|a| [Some(a.acquisition_date.as_str()), Some(a.in_service_date.as_str()), a.disposed_date.as_deref()])
        .flatten()
        .collect();
    let (months, years) = affected_periods(conn, &dates)?;
    dates.extend(months.iter().map(String::as_str));
    dates.extend(linked.iter().map(String::as_str));
    assert_writable(conn, actor, Touch { entity: ENTITY, entity_id: id, dates: &dates, years: &years })
}

pub fn create(conn: &mut Connection, input: AssetPatch, actor: &str) -> CoreResult<FixedAsset> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = input.resolve(None)?;
    validate_details(&tx, &row, None)?;
    guard_asset(&tx, actor, None, None, Some(&row))?;
    tx.execute(
        "INSERT INTO fixed_assets
         (asset_code, name, category, asset_kind, acquisition_date, in_service_date, cost_tax_included,
          method, useful_life_years, business_use_ratio_bps, salvage_value, disposed_date, disposal_proceeds,
          depreciable_asset_tax_flag, expense_id, attachment_id, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![row.asset_code, row.name, row.category, row.asset_kind.as_str(),
            row.acquisition_date, row.in_service_date, row.cost_tax_included, row.method.as_str(),
            row.useful_life_years, row.business_use_ratio_bps, row.salvage_value, row.disposed_date,
            row.disposal_proceeds, row.depreciable_asset_tax_flag, row.expense_id, row.attachment_id, row.note],
    )?;
    let id = tx.last_insert_rowid();
    let created = get(&tx, id)?
        .ok_or_else(|| CoreError::Internal("固定資産を保存できませんでした。".into()))?;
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

pub fn update(
    conn: &mut Connection,
    id: i64,
    input: AssetPatch,
    actor: &str,
) -> CoreResult<Option<FixedAsset>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get(&tx, id)? else {
        return Ok(None);
    };
    let row = input.resolve(Some(&before.details))?;
    validate_details(&tx, &row, Some(&before))?;
    guard_asset(&tx, actor, Some(id), Some(&before.details), Some(&row))?;
    backup_deleted_row(&tx, actor, ENTITY, id, &before)?;
    tx.execute(
        "UPDATE fixed_assets SET asset_code = ?1, name = ?2, category = ?3, asset_kind = ?4,
         acquisition_date = ?5, in_service_date = ?6, cost_tax_included = ?7, method = ?8,
         useful_life_years = ?9, business_use_ratio_bps = ?10, salvage_value = ?11, disposed_date = ?12,
         disposal_proceeds = ?13, depreciable_asset_tax_flag = ?14, expense_id = ?15, attachment_id = ?16,
         note = ?17, updated_at = CURRENT_TIMESTAMP WHERE id = ?18",
        params![row.asset_code, row.name, row.category, row.asset_kind.as_str(),
            row.acquisition_date, row.in_service_date, row.cost_tax_included, row.method.as_str(),
            row.useful_life_years, row.business_use_ratio_bps, row.salvage_value, row.disposed_date,
            row.disposal_proceeds, row.depreciable_asset_tax_flag, row.expense_id, row.attachment_id, row.note, id],
    )?;
    let after = get(&tx, id)?
        .ok_or_else(|| CoreError::Internal("固定資産を更新できませんでした。".into()))?;
    write_audit(
        &tx,
        actor,
        "update",
        ENTITY,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(before) = get(&tx, id)? else {
        return Ok(false);
    };
    guard_asset(&tx, actor, Some(id), Some(&before.details), None)?;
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
    tx.execute("DELETE FROM fixed_assets WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepreciationRow {
    pub asset_id: i64,
    pub asset_code: String,
    pub name: String,
    pub method: DepreciationMethod,
    pub months: Option<u32>,
    pub rate_bps: Option<i64>,
    pub raw_depreciation: Option<i64>,
    pub deductible_depreciation: Option<i64>,
    pub opening_book_value: Option<i64>,
    pub closing_book_value: Option<i64>,
    pub disposed_date: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepreciationYear {
    pub year: i32,
    pub rule_pack_id: String,
    pub projected: bool,
    pub rows: Vec<DepreciationRow>,
    pub raw_total: i64,
    pub business_total: i64,
    pub blue_small_asset_annual_cap: Option<i64>,
    pub blue_small_asset_used: i64,
    pub warnings: Vec<String>,
}

fn rules_for_year<'a>(
    conn: &Connection,
    cache: &'a mut BTreeMap<i32, ResolvedAssetRules>,
    year: i32,
) -> CoreResult<&'a ResolvedAssetRules> {
    use std::collections::btree_map::Entry;
    Ok(match cache.entry(year) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(asset_rules(conn, year)?),
    })
}

fn active_months(service: NaiveDate, disposed: Option<NaiveDate>, year: i32) -> u32 {
    if year < service.year() || disposed.is_some_and(|date| year > date.year()) {
        return 0;
    }
    let first = if year == service.year() {
        (service.month(), service.day())
    } else {
        (1, 1)
    };
    let last = disposed
        .filter(|date| date.year() == year)
        .map_or((12, 31), |date| (date.month(), date.day()));
    if last < first {
        return 0;
    }
    // Article 132 rounds the fraction of the whole calendar interval once.
    // https://laws.e-gov.go.jp/law/340CO0000000096#Mp-At_132
    (last.0 - first.0 + u32::from(last.1 >= first.1)).max(1)
}

fn depreciation_row(
    conn: &Connection,
    cache: &mut BTreeMap<i32, ResolvedAssetRules>,
    asset: &FixedAsset,
    service: NaiveDate,
    year: i32,
) -> CoreResult<DepreciationRow> {
    let a = &asset.details;
    let mut row = DepreciationRow {
        asset_id: asset.id,
        asset_code: a.asset_code.clone(),
        name: a.name.clone(),
        method: a.method,
        months: None,
        rate_bps: None,
        raw_depreciation: None,
        deductible_depreciation: None,
        opening_book_value: None,
        closing_book_value: None,
        disposed_date: a.disposed_date.clone(),
    };
    if a.method == DepreciationMethod::StraightLine
        && a.acquisition_date.as_str() < MODERN_STRAIGHT_LINE_START
    {
        return Ok(row);
    }
    let disposed = a.disposed_date.as_deref().map(check_date).transpose()?;
    let mut balance = a.cost_tax_included;
    let mut raw = 0;
    for period in service.year().min(year)..=year {
        let opening = balance;
        raw = match a.method {
            DepreciationMethod::ImmediateExpense | DepreciationMethod::BlueSmallAsset => {
                if period == service.year() {
                    a.cost_tax_included
                } else {
                    0
                }
            }
            DepreciationMethod::LumpSum3y => match period - service.year() {
                0 | 1 => a.cost_tax_included / 3,
                2 => balance,
                _ => 0,
            },
            DepreciationMethod::StraightLine => {
                let rules = rules_for_year(conn, cache, period)?;
                let rate = a
                    .useful_life_years
                    .and_then(|years| rules.assets.straight_line_rate_bps_by_life.get(&years))
                    .copied()
                    .ok_or_else(|| {
                        CoreError::validation("耐用年数に対応する定額法の償却率がありません。")
                    })?;
                let months = active_months(service, disposed, period);
                if period == year {
                    row.months = Some(months);
                    row.rate_bps = Some(rate);
                }
                let calculated =
                    i128::from(a.cost_tax_included) * i128::from(rate) * i128::from(months)
                        / (BPS_DENOM * 12);
                yen_total(calculated)?.min((balance - 1).max(0))
            }
        };
        balance -= raw;
        if period == year {
            row.opening_book_value = Some(opening);
        }
    }
    row.raw_depreciation = Some(raw);
    row.deductible_depreciation = Some(apply_bps(raw, a.business_use_ratio_bps, RoundMode::Floor)?);
    row.closing_book_value = Some(balance);
    Ok(row)
}

pub fn depreciation_year(conn: &Connection, year: i32) -> CoreResult<DepreciationYear> {
    valid_year(year)?;
    let mut cache = BTreeMap::new();
    let target = rules_for_year(conn, &mut cache, year)?;
    let pack_id = target.pack_id.clone();
    let projected = target.projected;
    let year_start = format!("{year}-01-01");
    let year_end = format!("{year}-12-31");
    let small_asset_terms = target.assets.small_asset_special.clone();
    let annual_cap = small_asset_terms
        .iter()
        .filter(|term| term.effective_from <= year_end && term.effective_until >= year_start)
        .map(|term| term.annual_cap_yen)
        .max();
    let profile = list_profiles(conn)?.into_iter().next();
    let mut warnings = Vec::new();
    if projected {
        warnings
            .push("対象年分のルールパックがないため、登録済みの法令情報による試算です。".into());
    }
    let mut rows = Vec::new();
    let mut carried_cap: Option<i64> = None;
    let (mut raw_total, mut business_total) = (0i128, 0i128);
    for asset in list(conn)? {
        if asset.details.acquisition_date > year_end {
            continue;
        }
        let service = check_date(&asset.details.in_service_date)?;
        if asset.details.method == DepreciationMethod::BlueSmallAsset && service.year() == year {
            let day = asset.details.acquisition_date.as_str();
            if let Some(term) = small_asset_terms.iter().find(|term| {
                term.effective_from.as_str() <= day && day <= term.effective_until.as_str()
            }) {
                carried_cap = Some(
                    carried_cap.map_or(term.annual_cap_yen, |cap| cap.min(term.annual_cap_yen)),
                );
            }
        }
        let row = depreciation_row(conn, &mut cache, &asset, service, year)?;
        if let Some(raw) = row.raw_depreciation {
            raw_total += i128::from(raw);
            business_total += i128::from(row.deductible_depreciation.unwrap_or_default());
        } else {
            warnings.push(format!(
                "{}は旧定額法の対象です。償却額は税務資料を確認してください。",
                asset.details.asset_code
            ));
        }
        rows.push(row);
    }
    if !projected && cache.values().any(|resolution| resolution.projected) {
        warnings.push(
            "期首簿価の計算で、専用パックがない過年度に登録済みの法令情報を使用しています。".into(),
        );
    }
    let cap = carried_cap
        .or(annual_cap)
        .map(|cap| opening_cap(profile.as_ref(), year, cap))
        .transpose()?;
    let used = blue_cost_used(conn, year, None)?;
    if cap.is_some_and(|annual| used > annual) {
        warnings.push("登録済みの少額減価償却資産が、現在の年分上限を超えています。".into());
    }
    Ok(DepreciationYear {
        year,
        rule_pack_id: pack_id,
        projected,
        rows,
        raw_total: yen_total(raw_total)?,
        business_total: yen_total(business_total)?,
        blue_small_asset_annual_cap: cap,
        blue_small_asset_used: used,
        warnings,
    })
}

/// Amount already included in ordinary expenses that is recorded as an asset acquisition.
pub(crate) fn capitalized_expenses_in_year(conn: &Connection, year: i32) -> CoreResult<i64> {
    let start = format!("{year}-01");
    let end = format!("{}-01", year + 1);
    let mut stmt = conn.prepare(
        "SELECT e.id, e.amount_tax_included, e.business_use_ratio_bps, f.cost_tax_included
         FROM expenses e JOIN fixed_assets f ON f.expense_id = e.id
         WHERE e.spent_at >= ?1 AND e.spent_at < ?2 AND e.amount_tax_included > 0",
    )?;
    let mut rows = stmt.query(params![start, end])?;
    let mut acquisitions = BTreeMap::<i64, (i64, i64, i128)>::new();
    while let Some(row) = rows.next()? {
        let (id, gross, ratio, cost): (i64, i64, i64, i64) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        acquisitions.entry(id).or_insert((gross, ratio, 0)).2 += i128::from(cost);
    }
    let mut deducted = 0i128;
    for (gross, ratio, cost) in acquisitions.into_values() {
        let remaining = yen_total((i128::from(gross) - cost).max(0))?;
        deducted += i128::from(
            apply_bps(gross, ratio, RoundMode::Floor)?
                - apply_bps(remaining, ratio, RoundMode::Floor)?,
        );
    }
    yen_total(deducted)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepreciableTaxRow {
    pub asset_id: i64,
    pub asset_code: String,
    pub name: String,
    pub category: String,
    pub acquisition_date: String,
    pub cost_tax_included: i64,
    pub useful_life_years: Option<u32>,
    pub estimated_assessed_value: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepreciableTaxYear {
    pub year: i32,
    pub as_of: String,
    pub rows: Vec<DepreciableTaxRow>,
    pub estimated_assessed_total: Option<i64>,
    pub exemption_threshold_yen: i64,
    pub below_exemption_estimate: Option<bool>,
    pub guidance: String,
    pub warnings: Vec<String>,
}

// Fixed Asset Valuation Standards, Tokyo FY2026 guide, "減価残存率表".
// https://www.tax.metro.tokyo.lg.jp/documents/d/tax/R8_shinkokutebiki_1page
// Residual rates are in thousandths, ordered by useful life 2 through 50.
const MUNICIPAL_FIRST_RESIDUAL: [i64; 49] = [
    658, 732, 781, 815, 840, 860, 875, 887, 897, 905, 912, 919, 924, 929, 933, 936, 940, 943, 945,
    948, 950, 952, 954, 956, 957, 959, 960, 962, 963, 964, 965, 966, 967, 968, 969, 970, 970, 971,
    972, 972, 973, 974, 974, 975, 975, 976, 976, 977, 977,
];
const MUNICIPAL_LATER_RESIDUAL: [i64; 49] = [
    316, 464, 562, 631, 681, 720, 750, 774, 794, 811, 825, 838, 848, 858, 866, 873, 880, 886, 891,
    896, 901, 905, 908, 912, 915, 918, 921, 924, 926, 928, 931, 933, 934, 936, 938, 940, 941, 943,
    944, 945, 947, 948, 949, 950, 951, 952, 953, 954, 955,
];

fn estimated_assessment(asset: &AssetDetails, year: i32) -> CoreResult<Option<i64>> {
    let Some(index) = asset
        .useful_life_years
        .filter(|life| (2..=50).contains(life))
        .map(|life| (life - 2) as usize)
    else {
        return Ok(None);
    };
    let acquired = check_date(&asset.acquisition_date)?;
    // 賦課期日当日の取得は評価上は前年12月取得と扱う。
    let first_year = acquired.year() + i32::from(acquired.month() != 1 || acquired.day() != 1);
    let floor = apply_bps(asset.cost_tax_included, 500, RoundMode::Floor)?;
    let mut balance = apply_bps(
        asset.cost_tax_included,
        MUNICIPAL_FIRST_RESIDUAL[index] * 10,
        RoundMode::Floor,
    )?;
    for _ in first_year..year {
        balance = apply_bps(
            balance,
            MUNICIPAL_LATER_RESIDUAL[index] * 10,
            RoundMode::Floor,
        )?;
        if balance <= floor {
            break;
        }
    }
    Ok(Some(balance.max(floor)))
}

pub fn depreciable_tax_year(conn: &Connection, year: i32) -> CoreResult<DepreciableTaxYear> {
    valid_year(year)?;
    let as_of = format!("{year}-01-01");
    let resolution = asset_rules(conn, year)?;
    // The 2026 bundled pack covers FY2026. In later projected years, use the enacted
    // threshold under Local Tax Act Art. 351 as amended by Act No. 2 of 2026.
    let threshold = if resolution.projected && year >= 2027 {
        1_800_000
    } else {
        resolution.assets.depreciable_asset_tax_exemption_yen
    };
    let mut rows = Vec::new();
    let mut total = 0i128;
    let mut complete = true;
    for asset in list(conn)? {
        let a = asset.details;
        if a.asset_kind != AssetKind::Tangible
            || !a.depreciable_asset_tax_flag
            || !matches!(
                a.method,
                DepreciationMethod::BlueSmallAsset | DepreciationMethod::StraightLine
            )
            || a.acquisition_date > as_of
            || a.disposed_date
                .as_deref()
                .is_some_and(|date| date <= as_of.as_str())
        {
            continue;
        }
        let estimate = estimated_assessment(&a, year)?;
        if let Some(value) = estimate {
            total += i128::from(value);
        } else {
            complete = false;
        }
        rows.push(DepreciableTaxRow {
            asset_id: asset.id,
            asset_code: a.asset_code,
            name: a.name,
            category: a.category,
            acquisition_date: a.acquisition_date,
            cost_tax_included: a.cost_tax_included,
            useful_life_years: a.useful_life_years,
            estimated_assessed_value: estimate,
        });
    }
    let total = complete.then(|| yen_total(total)).transpose()?;
    let below = total.map(|total| total < threshold);
    let mut warnings = vec![
        "評価額は同一自治体・課税標準の特例なしと仮定した概算です。帳簿価額とは異なります。".into(),
        "事業に使用できる未稼働の資産も申告対象です。まだ使用できない資産は、一覧への算入設定を確認してください。".into(),
    ];
    if !complete {
        warnings.push("耐用年数が未入力の対象資産があり、評価額合計は試算できません。".into());
    }
    if resolution.projected {
        warnings
            .push("対象年分のルールパックがないため、登録済みの法令情報による試算です。".into());
    }
    let lead = match below {
        Some(true) => "推定の課税標準額は免税点未満です。",
        Some(false) => "推定の課税標準額は免税点以上です。",
        None => "免税点未満かどうかは自治体の評価額で確認してください。",
    };
    Ok(DepreciableTaxYear {
        year, as_of, rows, estimated_assessed_total: total, exemption_threshold_yen: threshold,
        below_exemption_estimate: below,
        guidance: format!("{lead} 免税点は自治体が評価する課税標準額の合計{}円です。免税点未満でも申告の要否を自治体に確認してください。提出期限は原則1月31日です。休日の場合の期限は提出先の自治体で確認してください。", threshold),
        warnings,
    })
}
