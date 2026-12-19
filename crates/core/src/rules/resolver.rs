use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::tax_report::AnnualReportTotals;
use crate::util::dates::{add_days, today_iso, validate_exact_iso_date};

use super::canonical::{canonical_json, canonical_sha256, sha256_text};
use super::loader::{active_pack, get_pack, load_pack, load_pack_rules, PackMeta};
use super::schema::{date_range, valid_year, ProvisionalItem, RulesV1};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRules {
    pub pack: PackMeta,
    pub rules: Value,
    pub provisional: Vec<ProvisionalView>,
    pub overrides_applied: Vec<String>,
    pub resolution: &'static str,
    pub resolved_sha256: String,
    pub snapshot_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OverrideInput {
    pub fiscal_year: i32,
    pub rule_path: String,
    pub value: Value,
    pub reason: String,
    pub source_url: Option<String>,
    pub effective_from: Option<String>,
    pub effective_until: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleOverride {
    pub id: i64,
    pub fiscal_year: i32,
    pub rule_path: String,
    pub value: Value,
    pub reason: String,
    pub source_url: Option<String>,
    pub effective_from: Option<String>,
    pub effective_until: Option<String>,
    pub enabled: bool,
}

fn read_override(row: &Row<'_>) -> rusqlite::Result<RuleOverride> {
    let raw: String = row.get(3)?;
    Ok(RuleOverride {
        id: row.get(0)?,
        fiscal_year: row.get(1)?,
        rule_path: row.get(2)?,
        value: parse_column(3, &raw)?,
        reason: row.get(4)?,
        source_url: row.get(5)?,
        effective_from: row.get(6)?,
        effective_until: row.get(7)?,
        enabled: row.get(8)?,
    })
}

fn parse_column(column: usize, text: &str) -> rusqlite::Result<Value> {
    serde_json::from_str(text).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(err),
        )
    })
}

pub fn list_overrides(conn: &Connection, year: Option<i32>) -> CoreResult<Vec<RuleOverride>> {
    if let Some(year) = year {
        valid_year(year)?;
    }
    let mut stmt = conn.prepare(
        "SELECT id, fiscal_year, rule_path, override_value_json, reason, source_url, effective_from,
         effective_until, enabled FROM tax_rule_overrides
         WHERE (?1 IS NULL OR fiscal_year = ?1) ORDER BY fiscal_year DESC, rule_path",
    )?;
    let rows = stmt.query_map([year], read_override)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn find_override(conn: &Connection, year: i32, path: &str) -> CoreResult<Option<RuleOverride>> {
    Ok(conn.query_row(
        "SELECT id, fiscal_year, rule_path, override_value_json, reason, source_url, effective_from,
         effective_until, enabled FROM tax_rule_overrides WHERE fiscal_year = ?1 AND rule_path = ?2",
        params![year, path],
        read_override,
    ).optional()?)
}

fn field_mut<'a>(mut root: &'a mut Value, path: &str) -> CoreResult<&'a mut Value> {
    if path.is_empty() || path.len() > 250 || path.split('.').any(|key| key.is_empty()) {
        return Err(CoreError::validation("変更ルールのパスが無効です"));
    }
    for key in path.split('.') {
        let next = match root {
            Value::Object(obj) => obj.get_mut(key),
            Value::Array(array) => key
                .parse::<usize>()
                .ok()
                .filter(|i| i.to_string() == key)
                .and_then(|i| array.get_mut(i)),
            _ => None,
        };
        root = next.ok_or_else(|| {
            CoreError::validation(format!("ルールのパスが見つかりません: {path}"))
        })?;
    }
    Ok(root)
}

fn validate_rules(value: &Value, year: i32) -> CoreResult<RulesV1> {
    let parsed: RulesV1 = serde_json::from_value(value.clone())?;
    parsed.validate(year)?;
    Ok(parsed)
}

fn apply_overrides(
    base: &Value,
    existing: &[RuleOverride],
    year: i32,
    as_of: &str,
) -> CoreResult<(Value, Vec<String>)> {
    let mut rules = base.clone();
    let mut applied = Vec::new();
    for entry in existing.iter().filter(|entry| {
        entry.enabled
            && entry
                .effective_from
                .as_deref()
                .is_none_or(|from| from <= as_of)
            && entry
                .effective_until
                .as_deref()
                .is_none_or(|until| as_of <= until)
    }) {
        *field_mut(&mut rules, &entry.rule_path)? = entry.value.clone();
        applied.push(entry.rule_path.clone());
    }
    validate_rules(&rules, year)?;
    Ok((rules, applied))
}

pub(super) fn validate_pack_overrides(conn: &Connection, pack: &PackMeta) -> CoreResult<()> {
    let base = load_pack_rules(conn, pack)?;
    let overrides = list_overrides(conn, Some(pack.fiscal_year))?;
    let mut dates = BTreeSet::from(["0000-01-01".to_string()]);
    for entry in overrides.iter().filter(|entry| entry.enabled) {
        if let Some(start) = &entry.effective_from {
            dates.insert(start.clone());
        }
        if let Some(end) = &entry.effective_until {
            if end.as_str() < "9999-12-31" {
                dates.insert(add_days(end, 1)?);
            }
        }
    }
    for date in dates {
        apply_overrides(&base, &overrides, pack.fiscal_year, &date)?;
    }
    Ok(())
}

pub fn put_override(
    conn: &mut Connection,
    input: OverrideInput,
    actor: &str,
) -> CoreResult<(RuleOverride, bool)> {
    valid_year(input.fiscal_year)?;
    date_range(
        input.effective_from.as_deref(),
        input.effective_until.as_deref(),
    )?;
    let reason = input.reason.trim();
    if reason.is_empty() || reason.chars().count() > 2000 {
        return Err(CoreError::validation(
            "上書き理由を1〜2000文字で入力してください",
        ));
    }
    if let Some(source) = &input.source_url {
        let url =
            url::Url::parse(source).map_err(|_| CoreError::validation("出典URLが無効です"))?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(CoreError::validation(
                "出典URLは認証情報を含まないHTTPS URLで指定してください",
            ));
        }
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pack = active_pack(&tx, input.fiscal_year)?;
    let mut base = load_pack_rules(&tx, &pack)?;
    *field_mut(&mut base, &input.rule_path)? = input.value.clone();
    validate_rules(&base, input.fiscal_year)?;
    let before = find_override(&tx, input.fiscal_year, &input.rule_path)?;
    tx.execute(
        "INSERT INTO tax_rule_overrides (fiscal_year, rule_path, override_value_json, reason,
            source_url, effective_from, effective_until, enabled)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (fiscal_year, rule_path) DO UPDATE SET
            override_value_json = excluded.override_value_json, reason = excluded.reason,
            source_url = excluded.source_url, effective_from = excluded.effective_from,
            effective_until = excluded.effective_until, enabled = excluded.enabled,
            updated_at = CURRENT_TIMESTAMP",
        params![
            input.fiscal_year,
            input.rule_path,
            canonical_json(&input.value)?,
            reason,
            input.source_url,
            input.effective_from,
            input.effective_until,
            input.enabled.unwrap_or(true)
        ],
    )?;
    validate_pack_overrides(&tx, &pack)?;
    let after = find_override(&tx, input.fiscal_year, &input.rule_path)?
        .ok_or_else(|| CoreError::Internal("保存した上書き設定が見つかりません".into()))?;
    let created = before.is_none();
    let before = before.as_ref().map(|entry| override_audit(entry, &pack));
    let details = override_audit(&after, &pack);
    write_audit(
        &tx,
        actor,
        if created { "create" } else { "update" },
        "tax_rule_override",
        Some(after.id.to_string()),
        before.as_ref(),
        Some(&details),
    )?;
    tx.commit()?;
    Ok((after, created))
}

pub fn delete_override(
    conn: &mut Connection,
    year: i32,
    path: &str,
    actor: &str,
) -> CoreResult<()> {
    valid_year(year)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = find_override(&tx, year, path)?
        .ok_or_else(|| CoreError::not_found("上書き設定が見つかりません"))?;
    let pack = active_pack(&tx, year)?;
    let details = override_audit(&before, &pack);
    write_audit(
        &tx,
        actor,
        "delete",
        "tax_rule_override",
        Some(before.id.to_string()),
        Some(&details),
        None::<&()>,
    )?;
    tx.execute("DELETE FROM tax_rule_overrides WHERE id = ?1", [before.id])?;
    validate_pack_overrides(&tx, &pack)?;
    tx.commit()?;
    Ok(())
}

fn override_audit(entry: &RuleOverride, pack: &PackMeta) -> Value {
    json!({ "packId": pack.pack_id, "sha256": pack.sha256, "rulePath": entry.rule_path,
        "override": entry })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionalView {
    pub path: String,
    pub reason: String,
    pub basis: String,
    pub source_id: Option<String>,
    pub review_after: Option<String>,
    pub overridden: bool,
}

impl ProvisionalView {
    pub fn warning(&self) -> String {
        format!("要確認: 暫定値を含みます（{}）— {}", self.path, self.reason)
    }
}

fn provisional_views(items: Vec<ProvisionalItem>, applied: &[String]) -> Vec<ProvisionalView> {
    fn descendant(path: &str, parent: &str) -> bool {
        path.strip_prefix(parent)
            .is_some_and(|suffix| suffix.starts_with('.'))
    }
    items
        .into_iter()
        .map(|item| ProvisionalView {
            overridden: applied
                .iter()
                .any(|p| p == &item.path || descendant(p, &item.path) || descendant(&item.path, p)),
            path: item.path,
            reason: item.reason,
            basis: item.basis,
            source_id: item.source_id,
            review_after: item.review_after,
        })
        .collect()
}

fn resolve_active(conn: &Connection, year: i32, as_of: &str) -> CoreResult<ResolvedRules> {
    let pack = active_pack(conn, year)?;
    let (base, items) = load_pack(conn, &pack)?;
    let existing = list_overrides(conn, Some(year))?;
    let (rules, overrides_applied) = apply_overrides(&base, &existing, year, as_of)?;
    Ok(ResolvedRules {
        pack,
        resolved_sha256: canonical_sha256(&rules)?,
        rules,
        provisional: provisional_views(items, &overrides_applied),
        overrides_applied,
        resolution: "active",
        snapshot_id: None,
    })
}

pub fn resolve_rules_on(conn: &Connection, year: i32, as_of: &str) -> CoreResult<ResolvedRules> {
    valid_year(year)?;
    validate_exact_iso_date(as_of)?;
    if let Some((id, pack_id, raw, sha)) = locked_rules(conn, year)? {
        let rules: Value = serde_json::from_str(&raw)?;
        if sha256_text(&raw) != sha || canonical_sha256(&rules)? != sha {
            return Err(CoreError::Internal(
                "申告スナップショットのルールに整合性エラーがあります".into(),
            ));
        }
        validate_rules(&rules, year)?;
        let pack = get_pack(conn, &pack_id)?;
        return Ok(ResolvedRules {
            provisional: provisional_views(load_pack(conn, &pack)?.1, &[]),
            pack,
            rules,
            overrides_applied: Vec::new(),
            resolution: "snapshot",
            resolved_sha256: sha,
            snapshot_id: Some(id),
        });
    }
    resolve_active(conn, year, as_of)
}

pub fn resolve_rules(conn: &Connection, year: i32) -> CoreResult<ResolvedRules> {
    valid_year(year)?;
    let today = today_iso();
    let begin = format!("{year}-01-01");
    let end = format!("{year}-12-31");
    resolve_rules_on(conn, year, &today.clamp(begin, end))
}

pub fn typed_rules(conn: &Connection, year: i32) -> CoreResult<RulesV1> {
    let resolved = resolve_rules(conn, year)?;
    validate_rules(&resolved.rules, year)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotInput {
    pub fiscal_year: i32,
    pub snapshot_kind: SnapshotKind,
    #[serde(alias = "locked")]
    pub lock: Option<bool>,
    pub filed_on: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotKind {
    Draft,
    Filed,
    Amended,
}

impl SnapshotKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Filed => "filed",
            Self::Amended => "amended",
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalSnapshot {
    pub id: i64,
    pub fiscal_year: i32,
    pub snapshot_kind: String,
    pub rule_pack_id: String,
    pub resolved_rules: Value,
    pub resolved_rules_sha256: String,
    pub summary: Value,
    pub summary_sha256: String,
    pub locked: bool,
    pub filed_on: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
}

fn read_snapshot(row: &Row<'_>) -> rusqlite::Result<FiscalSnapshot> {
    let rules: String = row.get(4)?;
    let summary: String = row.get(6)?;
    Ok(FiscalSnapshot {
        id: row.get(0)?,
        fiscal_year: row.get(1)?,
        snapshot_kind: row.get(2)?,
        rule_pack_id: row.get(3)?,
        resolved_rules: parse_column(4, &rules)?,
        resolved_rules_sha256: row.get(5)?,
        summary: parse_column(6, &summary)?,
        summary_sha256: row.get(7)?,
        locked: row.get(8)?,
        filed_on: row.get(9)?,
        note: row.get(10)?,
        created_at: row.get(11)?,
    })
}

type LockedRules = (i64, String, String, String);

fn locked_rules(conn: &Connection, year: i32) -> CoreResult<Option<LockedRules>> {
    Ok(conn
        .query_row(
            "SELECT id, rule_pack_id, resolved_rules_json, resolved_rules_sha256
         FROM fiscal_year_snapshots WHERE fiscal_year = ?1 AND locked = 1
         ORDER BY (snapshot_kind <> 'draft') DESC, filed_on DESC, created_at DESC, id DESC LIMIT 1",
            [year],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?)
}

pub fn list_snapshots(conn: &Connection, year: Option<i32>) -> CoreResult<Vec<FiscalSnapshot>> {
    if let Some(year) = year {
        valid_year(year)?;
    }
    let mut stmt = conn.prepare(
        "SELECT id, fiscal_year, snapshot_kind, rule_pack_id, resolved_rules_json, resolved_rules_sha256,
           summary_json, summary_sha256, locked, filed_on, note, created_at FROM fiscal_year_snapshots
         WHERE (?1 IS NULL OR fiscal_year = ?1) ORDER BY fiscal_year DESC, id DESC",
    )?;
    let rows = stmt.query_map([year], read_snapshot)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

// 明細を複製せず、年分の合計だけを固定する。SQLite の整数 SUM は
// i64 の範囲を超えた場合にエラーとなり、誤った合計の確定を防ぐ。
fn snapshot_totals(conn: &Connection, year: i32) -> CoreResult<AnnualReportTotals> {
    let start = format!("{year:04}-");
    let end = format!("{:04}-", year + 1);
    let (sales, tax, withholding): (i64, i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(subtotal_tax_included), 0), COALESCE(SUM(tax_amount), 0),
                COALESCE(SUM(withholding_tax), 0)
         FROM orders WHERE ordered_at >= ?1 AND ordered_at < ?2
           AND substr(ordered_at, 6, 2) GLOB '[0-9][0-9]'",
        params![start, end],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let expenses: i64 = conn.query_row(
        "SELECT COALESCE(SUM(amount_tax_included), 0) FROM expenses
         WHERE spent_at >= ?1 AND spent_at < ?2
           AND substr(spent_at, 6, 2) GLOB '[0-9][0-9]'",
        params![start, end],
        |row| row.get(0),
    )?;
    let gross = sales
        .checked_sub(expenses)
        .ok_or_else(|| CoreError::validation("年分の損益が記録可能な金額の範囲を超えています"))?;
    Ok(AnnualReportTotals {
        sales_tax_included: sales,
        tax_amount: tax,
        withholding_tax: withholding,
        expense_tax_included: expenses,
        gross_profit: gross,
    })
}

pub fn create_snapshot(
    conn: &mut Connection,
    input: SnapshotInput,
    actor: &str,
) -> CoreResult<FiscalSnapshot> {
    valid_year(input.fiscal_year)?;
    let filing = input.snapshot_kind != SnapshotKind::Draft;
    if filing && input.filed_on.is_none() {
        return Err(CoreError::validation("申告日を指定してください"));
    }
    if let Some(date) = &input.filed_on {
        validate_exact_iso_date(date)?;
        if date > &today_iso() {
            return Err(CoreError::validation("未来の日付は申告日に指定できません"));
        }
    }
    if filing && input.lock == Some(false) {
        return Err(CoreError::validation(
            "提出済みの申告スナップショットはロックが必要です",
        ));
    }
    let locked = input.lock.unwrap_or(filing);
    if input
        .note
        .as_ref()
        .is_some_and(|note| note.chars().count() > 2000)
    {
        return Err(CoreError::validation(
            "備考は2000文字以下で入力してください",
        ));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous_filing: Option<String> = tx
        .query_row(
            "SELECT filed_on FROM fiscal_year_snapshots
         WHERE fiscal_year = ?1 AND locked = 1 AND snapshot_kind IN ('filed', 'amended')
         ORDER BY filed_on DESC, created_at DESC, id DESC LIMIT 1",
            [input.fiscal_year],
            |row| row.get(0),
        )
        .optional()?;
    match input.snapshot_kind {
        SnapshotKind::Filed if previous_filing.is_some() => {
            return Err(CoreError::conflict(
                "fiscal_year_filed",
                "この年分には提出済みの申告スナップショットがあります",
            ));
        }
        SnapshotKind::Amended => {
            let previous_filed_on = previous_filing.as_deref().ok_or_else(|| {
                CoreError::conflict(
                    "no_previous_filing",
                    "修正申告の前に提出済みの申告を記録してください",
                )
            })?;
            if input
                .filed_on
                .as_deref()
                .is_some_and(|date| date < previous_filed_on)
            {
                return Err(CoreError::validation(
                    "修正申告日は前回の申告日以降にしてください",
                ));
            }
        }
        _ => {}
    }
    let resolved = resolve_rules(&tx, input.fiscal_year)?;
    if input.snapshot_kind == SnapshotKind::Draft && resolved.snapshot_id.is_some() {
        return Err(CoreError::conflict(
            "fiscal_year_locked",
            "この年分は申告時のルールで固定されています",
        ));
    }
    let rule_json = canonical_json(&resolved.rules)?;
    let totals = snapshot_totals(&tx, input.fiscal_year)?;
    let summary_json = canonical_json(&serde_json::to_value(totals)?)?;
    let summary_sha256 = sha256_text(&summary_json);
    tx.execute(
        "INSERT INTO fiscal_year_snapshots (fiscal_year, snapshot_kind, rule_pack_id, resolved_rules_json,
            resolved_rules_sha256, summary_json, summary_sha256, locked, filed_on, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![input.fiscal_year, input.snapshot_kind.as_str(), resolved.pack.pack_id, rule_json,
            resolved.resolved_sha256, summary_json, summary_sha256, locked, input.filed_on, input.note],
    )?;
    let id = tx.last_insert_rowid();
    let snapshot = tx.query_row(
        "SELECT id, fiscal_year, snapshot_kind, rule_pack_id, resolved_rules_json, resolved_rules_sha256,
           summary_json, summary_sha256, locked, filed_on, note, created_at
         FROM fiscal_year_snapshots WHERE id = ?1",
        [id],
        read_snapshot,
    )?;
    let audit = json!({ "packId": snapshot.rule_pack_id, "sha256": snapshot.resolved_rules_sha256,
        "fiscalYear": snapshot.fiscal_year, "locked": snapshot.locked, "summarySha256": snapshot.summary_sha256,
        "snapshotKind": snapshot.snapshot_kind, "previousSnapshotId": resolved.snapshot_id });
    write_audit(
        &tx,
        actor,
        "create",
        "fiscal_year_snapshot",
        Some(id.to_string()),
        None::<&()>,
        Some(&audit),
    )?;
    tx.commit()?;
    Ok(snapshot)
}
