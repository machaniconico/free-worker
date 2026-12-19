//! プレビューにはマッピング済みの値だけを保存し、確定時に重複を再検査する。
use super::{
    apportionment::{backup_deleted_row, yen_total},
    backup::{create_backup_v2, CreateBackupOptions},
    expenses, payments, receivables, sales,
};
use crate::{
    audit::write_audit,
    error::{CoreError, CoreResult},
    router::RouterContext,
    rules::canonical::canonical_sha256,
    util::{
        csv::visit_csv_strict,
        dates::validate_exact_iso_date,
        encoding::{decode_text, TextEncoding},
        money::{parse_yen_cell, YenParseError},
        validate::nullable_text,
    },
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior::Immediate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::util::hash;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Column {
    column: String,
}

fn first_row() -> usize {
    1
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportProfileInput {
    name: String,
    target: String,
    source_key: String,
    #[serde(default)]
    encoding: TextEncoding,
    #[serde(default = "first_row")]
    header_row: usize,
    mapping: BTreeMap<String, Column>,
    defaults: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportProfile {
    id: i64,
    #[serde(flatten)]
    input: ImportProfileInput,
    created_at: String,
    updated_at: String,
}

fn invalid_profile() -> CoreError {
    CoreError::validation_coded("invalid_import_profile", "取込プロファイルの設定が不正です")
}

pub(super) fn valid_source_key(key: &str) -> bool {
    (1..=32).contains(&key.len())
        && key.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || (i > 0 && matches!(b, b'_' | b'-'))
        })
}

impl ImportProfileInput {
    fn validate(&self) -> CoreResult<()> {
        let valid_key = valid_source_key(&self.source_key);
        let defaults = self.defaults.as_object().ok_or_else(invalid_profile)?;
        let text = |k: &str| {
            self.defaults[k]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.trim().chars().count() <= 200)
        };
        let mapped = |k: &str| self.mapping.contains_key(k);
        let valid = match self.target.as_str() {
            "sales" => {
                mapped("orderedAt")
                    && mapped("grossAmount")
                    && text("channel")
                    && defaults
                        .keys()
                        .all(|k| matches!(k.as_str(), "channel" | "paymentMethod"))
                    && self.mapping.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "orderedAt"
                                | "grossAmount"
                                | "externalTxnId"
                                | "feeAmount"
                                | "netAmount"
                                | "taxAmount"
                                | "paidOn"
                                | "currency"
                        )
                    })
            }
            "expenses" => {
                mapped("spentAt")
                    && mapped("amount")
                    && text("category")
                    && matches!(
                        self.defaults["invoiceStatus"].as_str(),
                        Some("qualified" | "non_qualified" | "tax_exempt_or_out_of_scope")
                    )
                    && matches!(self.defaults["taxRateBps"].as_i64(), Some(0 | 800 | 1000))
                    && defaults.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "category" | "invoiceStatus" | "taxRateBps" | "paymentMethod"
                        )
                    })
                    && self.mapping.keys().all(|k| {
                        matches!(
                            k.as_str(),
                            "spentAt"
                                | "amount"
                                | "externalTxnId"
                                | "taxAmount"
                                | "vendor"
                                | "category"
                                | "purpose"
                                | "paymentMethod"
                                | "currency"
                        )
                    })
            }
            _ => false,
        };
        if !valid
            || !valid_key
            || self.name.trim().is_empty()
            || !(1..=100).contains(&self.header_row)
            || self.mapping.values().any(|v| v.column.trim().is_empty())
            || (defaults.contains_key("paymentMethod") && !text("paymentMethod"))
        {
            return Err(invalid_profile());
        }
        Ok(())
    }
}

fn profiles(conn: &Connection, id: Option<i64>) -> CoreResult<Vec<ImportProfile>> {
    let mut stmt =
        conn.prepare("SELECT * FROM import_profiles WHERE ?1 IS NULL OR id=?1 ORDER BY id DESC")?;
    let mut rows = stmt.query([id])?;
    let mut result = Vec::new();
    while let Some(r) = rows.next()? {
        result.push(ImportProfile {
            id: r.get("id")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
            input: ImportProfileInput {
                name: r.get("name")?,
                target: r.get("target")?,
                source_key: r.get("source_key")?,
                encoding: serde_json::from_value(Value::String(r.get("encoding")?))?,
                header_row: r.get("header_row")?,
                mapping: serde_json::from_str(&r.get::<_, String>("mapping_json")?)?,
                defaults: serde_json::from_str(&r.get::<_, String>("defaults_json")?)?,
            },
        });
    }
    Ok(result)
}
pub fn list_import_profiles(conn: &Connection) -> CoreResult<Vec<ImportProfile>> {
    profiles(conn, None)
}
pub fn get_import_profile(conn: &Connection, id: i64) -> CoreResult<Option<ImportProfile>> {
    Ok(profiles(conn, Some(id))?.pop())
}

fn save_profile(
    conn: &mut Connection,
    id: Option<i64>,
    p: ImportProfileInput,
    actor: &str,
) -> CoreResult<Option<ImportProfile>> {
    p.validate()?;
    let tx = conn.transaction_with_behavior(Immediate)?;
    let before = if let Some(id) = id {
        let Some(old) = get_import_profile(&tx, id)? else {
            return Ok(None);
        };
        Some(old)
    } else {
        None
    };
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM import_profiles WHERE name=?1 AND id IS NOT ?2)",
        params![p.name.trim(), id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(CoreError::conflict(
            "import_profile_name_taken",
            "同名の取込プロファイルがあります",
        ));
    }
    let encoding = serde_json::to_value(p.encoding)?;
    let sql = if id.is_some() {
        "UPDATE import_profiles SET name=?1,target=?2,source_key=?3,encoding=?4,header_row=?5,
            mapping_json=?6,defaults_json=?7,updated_at=CURRENT_TIMESTAMP WHERE id=?8"
    } else {
        "INSERT INTO import_profiles(name,target,source_key,encoding,header_row,mapping_json,defaults_json,id)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)"
    };
    tx.execute(
        sql,
        params![
            p.name.trim(),
            p.target,
            p.source_key,
            encoding.as_str(),
            p.header_row,
            serde_json::to_string(&p.mapping)?,
            p.defaults.to_string(),
            id
        ],
    )?;
    let id = id.unwrap_or_else(|| tx.last_insert_rowid());
    let after = get_import_profile(&tx, id)?;
    write_audit(
        &tx,
        actor,
        if before.is_some() { "update" } else { "create" },
        "import_profile",
        Some(id.to_string()),
        before.as_ref(),
        after.as_ref(),
    )?;
    tx.commit()?;
    Ok(after)
}
pub fn create_import_profile(
    conn: &mut Connection,
    input: ImportProfileInput,
    actor: &str,
) -> CoreResult<ImportProfile> {
    save_profile(conn, None, input, actor)?
        .ok_or_else(|| CoreError::Internal("取込プロファイルがありません".into()))
}
pub fn update_import_profile(
    conn: &mut Connection,
    id: i64,
    input: ImportProfileInput,
    actor: &str,
) -> CoreResult<Option<ImportProfile>> {
    save_profile(conn, Some(id), input, actor)
}
pub fn delete_import_profile(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(Immediate)?;
    let Some(before) = get_import_profile(&tx, id)? else {
        return Ok(false);
    };
    backup_deleted_row(&tx, actor, "import_profile", id, &before)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        "import_profile",
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM import_profiles WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StageImportInput {
    profile_id: i64,
    file_name: String,
    content_base64: String,
    encoding: Option<TextEncoding>,
    #[serde(default)]
    allow_duplicate_file: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmImportInput {
    confirm: bool,
    preview_digest: String,
    #[serde(default)]
    skip_error_rows: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevertImportInput {
    confirm: bool,
    #[serde(default)]
    reason: String,
    passphrase: Option<String>,
    #[serde(default)]
    skip_full_backup: bool,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportRow {
    row_no: usize,
    status: String,
    external_txn_id: Option<String>,
    dedupe_key: Option<String>,
    duplicate_reason: Option<String>,
    occurred_on: Option<String>,
    gross_amount: Option<i64>,
    fee_amount: i64,
    net_amount: Option<i64>,
    tax_amount: Option<i64>,
    normalized: Value,
    errors: Vec<Value>,
    order_id: Option<i64>,
    payment_id: Option<i64>,
    expense_id: Option<i64>,
    #[serde(skip)]
    fingerprint: Option<String>,
}
#[derive(Serialize, Default)]
struct Counts {
    ready: usize,
    duplicate: usize,
    error: usize,
    imported: usize,
    skipped: usize,
    reverted: usize,
}
#[derive(Serialize)]
struct Totals {
    gross: i64,
    fee: i64,
    net: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportBatch {
    id: i64,
    profile_id: Option<i64>,
    target: String,
    source_key: String,
    file_name: String,
    file_sha256: String,
    file_size_bytes: usize,
    detected_encoding: String,
    had_bom: bool,
    duplicate_file_ack: bool,
    status: String,
    preview_digest: String,
    row_count: usize,
    counts: Counts,
    totals: Totals,
    staged_at: String,
    confirmed_at: Option<String>,
    discarded_at: Option<String>,
    reverted_at: Option<String>,
    revert_reason: Option<String>,
    revert_backup_sha256: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    batch: ImportBatch,
    rows: Vec<ImportRow>,
    rows_truncated: bool,
}
pub struct ImportRowQuery {
    pub status: Option<String>,
    pub offset: i64,
    pub limit: i64,
}
#[derive(Serialize)]
pub struct ImportRowPage {
    total: usize,
    rows: Vec<ImportRow>,
}

fn summary(conn: &Connection, id: i64) -> CoreResult<(Counts, Totals)> {
    let mut counts = Counts::default();
    let (mut gross, mut fee) = (0i128, 0i128);
    let mut stmt = conn.prepare_cached(
        "SELECT row_status,gross_amount,fee_amount FROM import_row_links WHERE batch_id=?1",
    )?;
    let mut rows = stmt.query([id])?;
    while let Some(r) = rows.next()? {
        let status = r.get::<_, String>(0)?;
        match status.as_str() {
            "ready" => counts.ready += 1,
            "imported" => counts.imported += 1,
            "reverted" => counts.reverted += 1,
            "duplicate" => {
                counts.duplicate += 1;
                continue;
            }
            "skipped" => {
                counts.skipped += 1;
                continue;
            }
            _ => {
                counts.error += 1;
                continue;
            }
        }
        gross += i128::from(r.get::<_, i64>(1)?);
        fee += i128::from(r.get::<_, i64>(2)?);
    }
    Ok((
        counts,
        Totals {
            gross: yen_total(gross)?,
            fee: yen_total(fee)?,
            net: yen_total(gross - fee)?,
        },
    ))
}

fn batches(
    conn: &Connection,
    id: Option<i64>,
    status: Option<&str>,
) -> CoreResult<Vec<ImportBatch>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM import_batches
         WHERE (?1 IS NULL OR id=?1) AND (?2 IS NULL OR status=?2) ORDER BY id DESC",
    )?;
    let mut rows = stmt.query(params![id, status])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        let id = r.get("id")?;
        let (counts, totals) = summary(conn, id)?;
        result.push(ImportBatch {
            id,
            counts,
            totals,
            profile_id: r.get("profile_id")?,
            target: r.get("target")?,
            source_key: r.get("source_key")?,
            file_name: r.get("file_name")?,
            file_sha256: r.get("file_sha256")?,
            file_size_bytes: r.get("file_size_bytes")?,
            detected_encoding: r.get("detected_encoding")?,
            had_bom: r.get("had_bom")?,
            duplicate_file_ack: r.get("duplicate_file_ack")?,
            status: r.get("status")?,
            preview_digest: r.get("preview_digest")?,
            row_count: r.get("row_count")?,
            staged_at: r.get("staged_at")?,
            confirmed_at: r.get("confirmed_at")?,
            discarded_at: r.get("discarded_at")?,
            reverted_at: r.get("reverted_at")?,
            revert_reason: r.get("revert_reason")?,
            revert_backup_sha256: r.get("revert_backup_sha256")?,
        });
    }
    Ok(result)
}
pub fn list_import_batches(
    conn: &Connection,
    status: Option<&str>,
) -> CoreResult<Vec<ImportBatch>> {
    batches(conn, None, status)
}
pub fn get_import_batch(conn: &Connection, id: i64) -> CoreResult<Option<ImportBatch>> {
    Ok(batches(conn, Some(id), None)?.pop())
}
fn batch(conn: &Connection, id: i64) -> CoreResult<ImportBatch> {
    get_import_batch(conn, id)?.ok_or_else(|| CoreError::not_found("import_batch"))
}

fn read_rows(
    conn: &Connection,
    id: i64,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> CoreResult<Vec<ImportRow>> {
    let mut stmt = conn.prepare(
        "SELECT * FROM import_row_links
         WHERE batch_id=?1 AND (?2 IS NULL OR row_status=?2) ORDER BY row_no LIMIT ?3 OFFSET ?4",
    )?;
    let mut rows = stmt.query(params![id, status, limit, offset])?;
    let mut result = vec![];
    while let Some(r) = rows.next()? {
        let gross_amount = r.get::<_, Option<i64>>("gross_amount")?;
        let fee_amount = r.get("fee_amount")?;
        result.push(ImportRow {
            row_no: r.get("row_no")?,
            status: r.get("row_status")?,
            external_txn_id: r.get("external_txn_id")?,
            dedupe_key: r.get("dedupe_key")?,
            duplicate_reason: r.get("duplicate_reason")?,
            occurred_on: r.get("occurred_on")?,
            gross_amount,
            fee_amount,
            net_amount: gross_amount.map(|g| g - fee_amount),
            tax_amount: r.get("tax_amount")?,
            normalized: serde_json::from_str(
                r.get::<_, Option<String>>("normalized_json")?
                    .as_deref()
                    .unwrap_or("null"),
            )?,
            errors: serde_json::from_str(
                r.get::<_, Option<String>>("errors_json")?
                    .as_deref()
                    .unwrap_or("[]"),
            )?,
            order_id: r.get("order_id")?,
            payment_id: r.get("payment_id")?,
            expense_id: r.get("expense_id")?,
            fingerprint: r.get("entity_fingerprint")?,
        });
    }
    Ok(result)
}
pub fn list_import_rows(
    conn: &Connection,
    id: i64,
    q: ImportRowQuery,
) -> CoreResult<Option<ImportRowPage>> {
    let total = conn
        .query_row(
            "SELECT (SELECT count(*) FROM import_row_links
         WHERE batch_id=?1 AND (?2 IS NULL OR row_status=?2))
         FROM import_batches WHERE id=?1",
            params![id, q.status],
            |r| r.get(0),
        )
        .optional()?;
    let Some(total) = total else { return Ok(None) };
    Ok(Some(ImportRowPage {
        total,
        rows: read_rows(
            conn,
            id,
            q.status.as_deref(),
            q.limit.clamp(0, 500),
            q.offset,
        )?,
    }))
}

pub(super) fn date(s: &str) -> Option<String> {
    let (day, time) = s
        .split_once(['T', ' '])
        .map_or((s, None), |(d, t)| (d, Some(t)));
    if let Some(time) = time {
        if chrono::NaiveTime::parse_from_str(time, "%H:%M:%S%.f").is_err()
            && chrono::DateTime::parse_from_rfc3339(s).is_err()
        {
            return None;
        }
    }
    if validate_exact_iso_date(day).is_ok() {
        return Some(day.into());
    }
    let (year, month, d) = if let Some((y, md)) = day.split_once('/') {
        let (m, d) = md.split_once('/')?;
        (y, m, d)
    } else {
        let (y, md) = day.strip_suffix('日')?.split_once('年')?;
        let (m, d) = md.split_once('月')?;
        (y, m, d)
    };
    if year.len() != 4 || !(1..=2).contains(&month.len()) || !(1..=2).contains(&d.len()) {
        return None;
    }
    let iso = format!("{year}-{month:0>2}-{d:0>2}");
    validate_exact_iso_date(&iso).ok().map(|_| iso)
}

impl ImportRow {
    fn error(&mut self, field: &str, code: &str, message: &str) {
        self.status = "error".into();
        self.errors
            .push(json!({"field":field,"code":code,"message":message}));
    }
    fn amount(&mut self, field: &str, value: &str, cp932: bool) -> Option<i64> {
        let (code, message) = match parse_yen_cell(value, cp932) {
            Ok(v) => return Some(v),
            Err(YenParseError::Missing) => ("missing_amount", "金額が空です"),
            Err(YenParseError::Invalid) => ("invalid_amount", "金額の形式が不正です"),
            Err(YenParseError::Decimal) => ("decimal_amount", "整数円を指定してください"),
            Err(YenParseError::OutOfRange) => ("amount_out_of_range", "金額が範囲外です"),
        };
        self.error(field, code, message);
        None
    }
    fn order_no(&self, batch: i64, source: &str) -> String {
        match &self.external_txn_id {
            Some(ext) => format!("{source}:{ext}"),
            None => format!("IMP-{batch}-{}", self.row_no),
        }
    }
}

fn normalize(
    p: &ImportProfileInput,
    columns: &BTreeMap<&str, usize>,
    cells: &[String],
    width: usize,
    row_no: usize,
    cp932: bool,
) -> ImportRow {
    let mut row = ImportRow {
        row_no,
        status: "ready".into(),
        normalized: json!({}),
        ..Default::default()
    };
    if cells.len() != width {
        row.error("row", "column_count_mismatch", "ヘッダと列数が異なります");
        return row;
    }
    let cell = |field: &str| columns.get(field).map_or("", |&i| cells[i].trim());
    let (date_field, amount_field) = if p.target == "sales" {
        ("orderedAt", "grossAmount")
    } else {
        ("spentAt", "amount")
    };
    row.occurred_on = date(cell(date_field));
    if row.occurred_on.is_none() {
        row.error(date_field, "invalid_date", "日付が不正です")
    }
    row.normalized[date_field] = json!(row.occurred_on);
    if columns.contains_key("externalTxnId") {
        let ext = cell("externalTxnId");
        if ext.is_empty() {
            row.error("externalTxnId", "missing_external_id", "外部IDが空です")
        } else if ext.chars().count() > 128 || ext.chars().any(char::is_control) {
            row.error("externalTxnId", "invalid_external_id", "外部IDが不正です")
        } else {
            row.external_txn_id = Some(ext.into());
            row.normalized["externalTxnId"] = json!(ext)
        }
    }
    if columns.contains_key("currency") {
        let currency = cell("currency");
        if !matches!(currency, "" | "円") && !currency.eq_ignore_ascii_case("JPY") {
            row.error("currency", "foreign_currency", "円以外は取り込めません")
        } else {
            row.normalized["currency"] = json!("JPY")
        }
    }
    for field in ["vendor", "category", "purpose", "paymentMethod"] {
        if columns.contains_key(field) {
            let text = cell(field);
            if text.chars().count() > 200 {
                row.error(field, "text_too_long", "200文字以内で指定してください")
            } else {
                row.normalized[field] = json!(nullable_text(Some(text)))
            }
        }
    }
    let gross = row.amount(amount_field, cell(amount_field), cp932);
    if gross.is_some_and(|g| g <= 0) {
        row.error(
            amount_field,
            "amount_not_positive",
            "金額は正の整数で指定してください",
        )
    }
    row.gross_amount = gross.filter(|g| *g > 0);
    row.normalized[amount_field] = json!(gross);
    if !cell("taxAmount").is_empty() {
        if let Some(tax) = row.amount("taxAmount", cell("taxAmount"), cp932) {
            if tax < 0 {
                row.error("taxAmount", "negative_tax", "税額が負です")
            } else if row.gross_amount.is_some_and(|g| tax > g) {
                row.error("taxAmount", "tax_exceeds_gross", "税額が総額を超えています")
            } else {
                row.tax_amount = Some(tax)
            }
            row.normalized["taxAmount"] = json!(tax);
        }
    }
    if p.target == "sales" {
        let paid = cell("paidOn");
        if !paid.is_empty() {
            match date(paid) {
                None => row.error("paidOn", "invalid_date", "入金日が不正です"),
                Some(day) => {
                    if row.occurred_on.as_ref().is_some_and(|d| d > &day) {
                        row.error("paidOn", "paid_before_ordered", "入金日が注文日より前です")
                    }
                    row.normalized["paidOn"] = json!(day);
                }
            }
        }
        if columns.contains_key("feeAmount") {
            let fee = if cell("feeAmount").is_empty() {
                Some(0)
            } else {
                row.amount("feeAmount", cell("feeAmount"), cp932)
            };
            row.normalized["feeAmount"] = json!(fee);
            if let Some(fee) = fee {
                if fee < 0 {
                    row.error("feeAmount", "negative_fee", "手数料が負です")
                } else if row.gross_amount.is_some_and(|g| fee > g) {
                    row.error(
                        "feeAmount",
                        "fee_exceeds_gross",
                        "手数料が総額を超えています",
                    )
                } else {
                    row.fee_amount = fee
                }
                if fee > 0 && paid.is_empty() {
                    row.error(
                        "paidOn",
                        "fee_requires_paid_on",
                        "手数料には入金日が必要です",
                    )
                }
                if !paid.is_empty() && Some(fee) == row.gross_amount {
                    row.error(
                        "netAmount",
                        "net_not_positive",
                        "入金額は正の整数で指定してください",
                    )
                }
            }
        }
        if columns.contains_key("netAmount") {
            if let Some(net) = row.amount("netAmount", cell("netAmount"), cp932) {
                row.normalized["netAmount"] = json!(net);
                if row.gross_amount.is_some_and(|g| g - row.fee_amount != net) {
                    row.error(
                        "netAmount",
                        "amount_mismatch",
                        "入金額が総額と手数料の差に一致しません",
                    )
                }
            }
        }
    }
    row.net_amount = row.gross_amount.map(|g| g - row.fee_amount);
    row
}

fn parse_rows(p: &ImportProfileInput, text: &str, cp932: bool) -> CoreResult<Vec<ImportRow>> {
    let mut columns = BTreeMap::new();
    let mut rows = vec![];
    let mut occurrences = HashMap::new();
    let mut width = 0;
    visit_csv_strict(text, |row_no, cells| {
        if row_no < p.header_row {
            return Ok(());
        }
        if row_no == p.header_row {
            width = cells.len();
            let header = &cells;
            for (field, col) in &p.mapping {
                let mut matches = header
                    .iter()
                    .enumerate()
                    .filter(|(_, h)| h.trim() == col.column.trim());
                let (i, _) = matches.next().ok_or_else(|| {
                    CoreError::validation_coded(
                        "missing_column",
                        format!("{field} に対応する列がありません"),
                    )
                })?;
                if matches.next().is_some() {
                    return Err(CoreError::validation_coded(
                        "ambiguous_column",
                        format!("{field} に対応する列が複数あります"),
                    ));
                }
                columns.insert(field.as_str(), i);
            }
            return Ok(());
        }
        if cells.len() == 1 && cells[0].trim().is_empty() {
            return Ok(());
        }
        if rows.len() >= 20000 {
            return Err(CoreError::validation_coded(
                "too_many_rows",
                "データ行は2万行までです",
            ));
        }
        let mut row = normalize(p, &columns, &cells, width, row_no, cp932);
        if row.errors.is_empty() {
            row.dedupe_key = Some(match &row.external_txn_id {
                Some(ext) => format!("ext|{}|{}|{ext}", p.target, p.source_key),
                None => {
                    let digest = canonical_sha256(&row.normalized)?;
                    let n = occurrences.entry(digest.clone()).or_insert(0);
                    *n += 1;
                    format!("row|{}|{}|{digest}|{n}", p.target, p.source_key)
                }
            });
        }
        rows.push(row);
        Ok(())
    })?;
    if rows.is_empty() {
        return Err(CoreError::validation_coded(
            "empty_csv",
            "データ行がありません",
        ));
    }
    Ok(rows)
}

fn classify(
    conn: &Connection,
    id: i64,
    p: &ImportProfileInput,
    rows: &mut [ImportRow],
) -> CoreResult<()> {
    let mut imported = conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM import_row_links
         WHERE row_status='imported' AND dedupe_key=?1)",
    )?;
    let mut existing =
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM orders WHERE order_no=?1)")?;
    let mut seen = HashSet::new();
    for row in rows {
        if !row.errors.is_empty() {
            continue;
        }
        let key = row.dedupe_key.as_deref().ok_or_else(stale)?;
        let reason = if !seen.insert(key) {
            Some("in_file")
        } else if imported.query_row([key], |r| r.get::<_, bool>(0))? {
            Some("imported_row")
        } else if p.target == "sales"
            && existing.query_row([row.order_no(id, &p.source_key)], |r| r.get::<_, bool>(0))?
        {
            Some("existing_order_no")
        } else {
            None
        };
        row.duplicate_reason = reason.map(str::to_owned);
        row.status = if reason.is_some() {
            "duplicate"
        } else {
            "ready"
        }
        .into();
    }
    Ok(())
}

fn audit_batch(conn: &Connection, b: &ImportBatch, actor: &str, action: &str) -> CoreResult<()> {
    let mut summary = json!({
        "counts":b.counts, "totals":b.totals, "fileSha256":b.file_sha256,
        "previewDigest":b.preview_digest, "reason":b.revert_reason
    });
    if action == "stage" && b.duplicate_file_ack {
        summary["reason"] = json!("duplicate_file_ack")
    }
    write_audit::<(), _>(
        conn,
        actor,
        action,
        "import_batch",
        Some(b.id.to_string()),
        None,
        Some(&summary),
    )
}
fn preview(
    conn: &Connection,
    id: i64,
    p: &ImportProfileInput,
    mut rows: Vec<ImportRow>,
    actor: &str,
    action: &str,
) -> CoreResult<ImportPreview> {
    classify(conn, id, p, &mut rows)?;
    if action == "stage" {
        let mut insert = conn.prepare(
            "INSERT INTO import_row_links
            (batch_id,row_no,row_status,external_txn_id,dedupe_key,duplicate_reason,
             occurred_on,gross_amount,fee_amount,tax_amount,normalized_json,errors_json)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        )?;
        for r in &rows {
            insert.execute(params![
                id,
                r.row_no,
                r.status,
                r.external_txn_id,
                r.dedupe_key,
                r.duplicate_reason,
                r.occurred_on,
                r.gross_amount,
                r.fee_amount,
                r.tax_amount,
                r.normalized.to_string(),
                serde_json::to_string(&r.errors)?
            ])?;
        }
    } else {
        let mut update = conn.prepare(
            "UPDATE import_row_links SET row_status=?1,duplicate_reason=?2
            WHERE batch_id=?3 AND row_no=?4",
        )?;
        for r in &rows {
            update.execute(params![r.status, r.duplicate_reason, id, r.row_no])?;
        }
    }
    let digest = hash(&(id, p, &rows))?;
    conn.execute(
        "UPDATE import_batches SET preview_digest=?1 WHERE id=?2",
        params![digest, id],
    )?;
    let batch = batch(conn, id)?;
    audit_batch(conn, &batch, actor, action)?;
    let rows_truncated = rows.len() > 200;
    rows.truncate(200);
    Ok(ImportPreview {
        batch,
        rows,
        rows_truncated,
    })
}

pub(crate) fn active_file(conn: &Connection, sha: &str) -> CoreResult<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT id,status FROM import_batches
         WHERE file_sha256=?1 AND status IN ('staged','confirmed') ORDER BY id DESC LIMIT 1",
            [sha],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}
pub(super) fn decode_file(content: &str) -> CoreResult<(Vec<u8>, String)> {
    const MAX: usize = 10_485_760;
    let large = || CoreError::validation_coded("file_too_large", "CSV は10 MiBまでです");
    if content.len() > MAX.div_ceil(3) * 4 {
        return Err(large());
    }
    let bytes = STANDARD
        .decode(content)
        .map_err(|_| CoreError::validation_coded("invalid_base64", "Base64 が不正です"))?;
    if bytes.len() > MAX {
        return Err(large());
    }
    let sha = hex::encode(Sha256::digest(&bytes));
    Ok((bytes, sha))
}

pub fn stage_import(
    conn: &mut Connection,
    input: StageImportInput,
    actor: &str,
) -> CoreResult<ImportPreview> {
    let (bytes, sha) = decode_file(&input.content_base64)?;
    let tx = conn.transaction_with_behavior(Immediate)?;
    let profile = get_import_profile(&tx, input.profile_id)?
        .ok_or_else(|| CoreError::not_found("import_profile"))?;
    if !input.allow_duplicate_file && active_file(&tx, &sha)?.is_some() {
        return Err(CoreError::conflict("duplicate_file", sha));
    }
    let p = &profile.input;
    let decoded = decode_text(&bytes, input.encoding.unwrap_or(p.encoding))?;
    let rows = parse_rows(p, &decoded.text, decoded.encoding == "cp932")?;
    tx.execute("INSERT INTO import_batches(profile_id,profile_snapshot_json,target,source_key,file_name,
         file_sha256,file_size_bytes,detected_encoding,had_bom,duplicate_file_ack,preview_digest,row_count)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![
            profile.id,serde_json::to_string(&profile)?,p.target,p.source_key,input.file_name,
            sha,bytes.len(),decoded.encoding,decoded.had_bom,input.allow_duplicate_file,sha,rows.len()
        ],
    )?;
    let result = preview(&tx, tx.last_insert_rowid(), p, rows, actor, "stage")?;
    tx.commit()?;
    Ok(result)
}

fn staged(b: &ImportBatch) -> CoreResult<()> {
    if b.status != "staged" {
        return Err(CoreError::conflict(
            "batch_not_staged",
            "プレビュー中のバッチではありません",
        ));
    }
    Ok(())
}
fn snapshot(conn: &Connection, id: i64) -> CoreResult<ImportProfile> {
    let data: String = conn.query_row(
        "SELECT profile_snapshot_json FROM import_batches WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&data)?)
}
pub fn refresh_import_batch(
    conn: &mut Connection,
    id: i64,
    actor: &str,
) -> CoreResult<Option<ImportPreview>> {
    let tx = conn.transaction_with_behavior(Immediate)?;
    let Some(b) = get_import_batch(&tx, id)? else {
        return Ok(None);
    };
    staged(&b)?;
    let rows = read_rows(&tx, id, None, -1, 0)?;
    let result = preview(&tx, id, &snapshot(&tx, id)?.input, rows, actor, "refresh")?;
    tx.commit()?;
    Ok(Some(result))
}
fn stale() -> CoreError {
    CoreError::conflict("preview_stale", "プレビューを更新してください")
}

fn create_entities(
    conn: &Connection,
    id: i64,
    p: &ImportProfileInput,
    row: &mut ImportRow,
    actor: &str,
) -> CoreResult<()> {
    let amount = row.gross_amount.ok_or_else(stale)?;
    let day = row.occurred_on.clone().ok_or_else(stale)?;
    let text = |key: &str| {
        nullable_text(
            row.normalized[key]
                .as_str()
                .or_else(|| p.defaults[key].as_str()),
        )
    };
    if p.target == "expenses" {
        let expense = expenses::create_expense_in_tx(
            conn,
            expenses::CreateExpenseInput {
                spent_at: day,
                vendor: text("vendor"),
                category: text("category").ok_or_else(invalid_profile)?,
                amount_tax_included: amount,
                tax_amount: row.tax_amount,
                payment_method: text("paymentMethod"),
                purpose: text("purpose"),
                attachment_id: None,
            },
            expenses::ExpenseTaxPatch {
                invoice_status: text("invoiceStatus"),
                tax_rate_bps: p.defaults["taxRateBps"].as_i64(),
                ..Default::default()
            },
            actor,
        )?;
        row.expense_id = Some(expense.id);
    } else {
        let order = sales::create_order_in_tx(
            conn,
            sales::CreateOrderInput {
                category: None,
                expected_payment_method: None,
                order_no: row.order_no(id, &p.source_key),
                customer_id: None,
                ordered_at: day,
                channel: text("channel").ok_or_else(invalid_profile)?,
                subtotal_tax_included: amount,
                tax_amount: row.tax_amount,
                withholding_tax: None,
                payment_status: None,
                delivery_status: None,
                refund_status: None,
                items: None,
                invoice: None,
            },
            actor,
        )?;
        receivables::initial_state(conn, &order, actor)?;
        row.order_id = Some(order.id);
        if let Some(paid_on) = text("paidOn") {
            let payment = payments::record_payment_with_fees_in_tx(
                conn,
                payments::RecordPaymentWithFeesInput {
                    payment: payments::RecordPaymentInput {
                        order_id: order.id,
                        paid_on,
                        amount: row.net_amount.ok_or_else(stale)?,
                        method: text("paymentMethod"),
                        note: Some(format!("CSV取込 batch={id} row={}", row.row_no)),
                    },
                    fee_amount: row.fee_amount,
                    withholding_applied: 0,
                },
                actor,
            )?;
            row.payment_id = Some(payment.id);
            row.expense_id = payment.fee_expense_id;
        }
    }
    let fingerprint = fingerprint(conn, row)?.ok_or_else(stale)?;
    conn.prepare_cached(
        "UPDATE import_row_links SET row_status='imported',order_id=?1,payment_id=?2,
        expense_id=?3,entity_fingerprint=?4 WHERE batch_id=?5 AND row_no=?6",
    )?
    .execute(params![
        row.order_id,
        row.payment_id,
        row.expense_id,
        fingerprint,
        id,
        row.row_no
    ])?;
    Ok(())
}

fn fingerprint(conn: &Connection, r: &ImportRow) -> CoreResult<Option<String>> {
    let expense = r
        .expense_id
        .map(|id| expenses::get_expense(conn, id))
        .transpose()?
        .flatten();
    if let Some(id) = r.order_id {
        let Some(order) = sales::get_order(conn, id)? else {
            return Ok(None);
        };
        let payments = payments::list_payments_by_order(conn, id)?;
        Ok(Some(hash(
            &json!({"order":order,"payments":payments,"feeExpense":expense}),
        )?))
    } else {
        expense.as_ref().map(hash).transpose()
    }
}

pub fn confirm_import_batch(
    conn: &mut Connection,
    id: i64,
    input: ConfirmImportInput,
    actor: &str,
) -> CoreResult<ImportBatch> {
    if !input.confirm || input.preview_digest.trim().is_empty() {
        return Err(CoreError::validation_coded(
            "import_confirmation_required",
            "プレビューを確認してください",
        ));
    }
    let tx = conn.transaction_with_behavior(Immediate)?;
    let before = batch(&tx, id)?;
    staged(&before)?;
    if before.preview_digest != input.preview_digest {
        return Err(stale());
    }
    let p = snapshot(&tx, id)?.input;
    let mut rows = read_rows(&tx, id, None, -1, 0)?;
    if hash(&(id, &p, &rows))? != before.preview_digest {
        return Err(stale());
    }
    classify(&tx, id, &p, &mut rows)?;
    if hash(&(id, &p, &rows))? != before.preview_digest {
        return Err(stale());
    }
    if before.counts.error > 0 && !input.skip_error_rows {
        return Err(CoreError::conflict(
            "batch_has_errors",
            "エラー行があります",
        ));
    }
    if before.counts.ready == 0 {
        return Err(CoreError::conflict(
            "nothing_to_import",
            "取込可能な行がありません",
        ));
    }
    for row in rows.iter_mut().filter(|r| r.status == "ready") {
        create_entities(&tx, id, &p, row, actor)?;
    }
    tx.execute(
        "UPDATE import_row_links SET row_status='skipped' WHERE batch_id=?1 AND row_status='error'",
        [id],
    )?;
    tx.execute(
        "UPDATE import_batches SET status='confirmed',confirmed_at=CURRENT_TIMESTAMP WHERE id=?1",
        [id],
    )?;
    let after = batch(&tx, id)?;
    audit_batch(&tx, &after, actor, "confirm")?;
    tx.commit()?;
    Ok(after)
}

// 内部のリンクIDや照合用ハッシュを含む全列を退避する。API 用の表示データとは分ける。
fn backup_batch(conn: &Connection, id: i64, actor: &str) -> CoreResult<()> {
    fn records(conn: &Connection, sql: &str, id: i64) -> CoreResult<Vec<Value>> {
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query([id])?;
        let mut result = vec![];
        while let Some(r) = rows.next()? {
            let mut obj = json!({});
            for (i, key) in r.as_ref().column_names().iter().enumerate() {
                use rusqlite::types::ValueRef;
                obj[*key] = match r.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Text(_) => Value::String(r.get(i)?),
                    _ => return Err(CoreError::Internal("取込履歴の列型が不正です".into())),
                };
            }
            result.push(obj)
        }
        Ok(result)
    }
    let header = records(conn, "SELECT * FROM import_batches WHERE id=?1", id)?.pop();
    let links = records(
        conn,
        "SELECT * FROM import_row_links WHERE batch_id=?1 ORDER BY row_no",
        id,
    )?;
    backup_deleted_row(
        conn,
        actor,
        "import_batch",
        id,
        &json!({"batch":header,"rows":links}),
    )
}

pub fn discard_import_batch(
    conn: &mut Connection,
    id: i64,
    actor: &str,
) -> CoreResult<ImportBatch> {
    let tx = conn.transaction_with_behavior(Immediate)?;
    let b = batch(&tx, id)?;
    staged(&b)?;
    backup_batch(&tx, id, actor)?;
    audit_batch(&tx, &b, actor, "discard")?;
    tx.execute("DELETE FROM import_row_links WHERE batch_id=?1", [id])?;
    tx.execute(
        "UPDATE import_batches SET status='discarded',discarded_at=CURRENT_TIMESTAMP WHERE id=?1",
        [id],
    )?;
    let after = batch(&tx, id)?;
    tx.commit()?;
    Ok(after)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertOutcome {
    batch: ImportBatch,
    deleted_orders: usize,
    deleted_payments: usize,
    deleted_expenses: usize,
    already_missing_count: usize,
    backup_sha256: Option<String>,
}
#[derive(Debug)]
pub enum RevertFailure {
    Error(CoreError),
    Blocked(Vec<Value>),
}
impl From<CoreError> for RevertFailure {
    fn from(e: CoreError) -> Self {
        Self::Error(e)
    }
}
impl From<rusqlite::Error> for RevertFailure {
    fn from(e: rusqlite::Error) -> Self {
        Self::Error(e.into())
    }
}

fn confirmed(conn: &Connection, id: i64) -> CoreResult<()> {
    if batch(conn, id)?.status != "confirmed" {
        return Err(CoreError::conflict(
            "batch_not_confirmed",
            "確定済みのバッチではありません",
        ));
    }
    Ok(())
}

// ON DELETE SET NULL も他の取引を変えてしまうので、削除前に検出する。
fn references(conn: &Connection, row: &ImportRow, blockers: &mut Vec<Value>) -> CoreResult<()> {
    if let Some(id) = row.order_id {
        if super::bank_reconciliation::linked(conn, Some(id), None)? {
            blockers.push(json!({"rowNo":row.row_no,"entityType":"order","entityId":id,"reason":"reconciled"}));
        }
        if conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM quotes WHERE converted_order_id=?1
            UNION ALL SELECT 1 FROM recurring_billings WHERE last_generated_order_id=?1
            UNION ALL SELECT 1 FROM issued_documents WHERE order_id=?1
            UNION ALL SELECT 1 FROM cashflow_schedules WHERE linked_order_id=?1)",
            )?
            .query_row([id], |r| r.get::<_, bool>(0))?
        {
            blockers.push(json!({"rowNo":row.row_no,"entityType":"order","entityId":id,"reason":"referenced"}));
        }
    }
    if let Some(id) = row.expense_id {
        if conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id=?1
            AND id IS NOT ?2
            UNION ALL SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=?1 AND status='confirmed'
            UNION ALL SELECT 1 FROM fixed_assets WHERE expense_id=?1
            UNION ALL SELECT 1 FROM cashflow_schedules WHERE linked_expense_id=?1
            UNION ALL SELECT 1 FROM subcontractor_orders WHERE expense_id=?1
            UNION ALL SELECT 1 FROM payroll_payments WHERE expense_id=?1)",
            )?
            .query_row(params![id, row.payment_id], |r| r.get::<_, bool>(0))?
        {
            blockers.push(json!({"rowNo":row.row_no,"entityType":"expense","entityId":id,"reason":"referenced"}));
        }
    }
    Ok(())
}

pub fn revert_import_batch(
    conn: &mut Connection,
    ctx: &RouterContext,
    id: i64,
    input: RevertImportInput,
    actor: &str,
) -> Result<RevertOutcome, RevertFailure> {
    if !input.confirm {
        return Err(CoreError::validation_coded(
            "revert_confirmation_required",
            "取消を確認してください",
        )
        .into());
    }
    let reason = input.reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 {
        return Err(CoreError::validation_coded(
            "revert_reason_required",
            "取消理由を500文字以内で入力してください",
        )
        .into());
    }
    if input.passphrase.is_some() == input.skip_full_backup {
        return Err(CoreError::validation_coded(
            "revert_backup_choice_required",
            "バックアップ方法を選択してください",
        )
        .into());
    }
    confirmed(conn, id)?;
    let backup_sha256 = if let Some(pass) = input.passphrase {
        Some(
            create_backup_v2(
                &ctx.db_file,
                &pass,
                &ctx.data_dir.join("backups"),
                CreateBackupOptions {
                    kind: Some("auto".into()),
                    note: Some(format!("pre_import_revert:batch={id}")),
                },
            )?
            .sha256,
        )
    } else {
        None
    };
    let tx = conn.transaction_with_behavior(Immediate)?;
    confirmed(&tx, id)?;
    let rows = read_rows(&tx, id, Some("imported"), -1, 0)?;
    let mut blockers = vec![];
    let mut existing = vec![];
    // INTEGER PRIMARY KEY は削除後に再利用される。同じ値で再作成された取引も保護する。
    let confirmation: i64 = tx.query_row(
        "SELECT id FROM audit_logs WHERE entity_type='import_batch' AND entity_id=?1
         AND action='confirm' ORDER BY id DESC LIMIT 1",
        [id.to_string()],
        |r| r.get(0),
    )?;
    let mut replaced = tx.prepare(
        "SELECT EXISTS(SELECT 1 FROM audit_logs WHERE entity_type=?1 AND entity_id=?2
         AND id>?3 AND action IN ('create','delete'))",
    )?;
    for r in &rows {
        let Some(current) = fingerprint(&tx, r)? else {
            continue;
        };
        let (kind, entity_id) = match (r.order_id, r.expense_id) {
            (Some(order), _) => ("order", order),
            (_, Some(expense)) => ("expense", expense),
            _ => return Err(CoreError::Internal("取込先がありません".into()).into()),
        };
        references(&tx, r, &mut blockers)?;
        if Some(&current) != r.fingerprint.as_ref()
            || replaced.query_row(params![kind, entity_id.to_string(), confirmation], |r| {
                r.get::<_, bool>(0)
            })?
        {
            blockers.push(json!({
                "rowNo": r.row_no, "entityType":kind, "entityId":entity_id, "reason":"modified"
            }));
        } else {
            existing.push(r);
        }
    }
    drop(replaced);
    if !blockers.is_empty() {
        return Err(RevertFailure::Blocked(blockers));
    }
    backup_batch(&tx, id, actor)?;
    for r in &existing {
        if let Some(order) = r.order_id {
            // 注文削除が入金と連結手数料経費のバックアップ・監査・削除も行う。
            sales::delete_order_in_tx(&tx, order, actor)?;
        } else if let Some(expense) = r.expense_id {
            expenses::delete_expense_in_tx(&tx, expense, actor)?;
        }
    }
    tx.execute("UPDATE import_row_links SET row_status='reverted' WHERE batch_id=?1 AND row_status='imported'",[id])?;
    tx.execute("UPDATE import_batches SET status='reverted',reverted_at=CURRENT_TIMESTAMP,revert_reason=?1,
        revert_backup_sha256=?2 WHERE id=?3",params![reason,backup_sha256,id])?;
    let batch = batch(&tx, id)?;
    audit_batch(&tx, &batch, actor, "revert")?;
    tx.commit()?;
    Ok(RevertOutcome {
        batch,
        deleted_orders: existing.iter().filter(|r| r.order_id.is_some()).count(),
        deleted_payments: existing.iter().filter(|r| r.payment_id.is_some()).count(),
        deleted_expenses: existing.iter().filter(|r| r.expense_id.is_some()).count(),
        already_missing_count: rows.len() - existing.len(),
        backup_sha256,
    })
}
