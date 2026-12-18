use std::collections::HashMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use chrono::Datelike;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::csv::serialize_csv;
use crate::util::dates::validate_exact_iso_date;

pub const MAX_ATTACHMENT_BYTES: u64 = 50 * 1024 * 1024;
const CATEGORIES: &[&str] = &[
    "invoice_issued",
    "invoice_received",
    "receipt",
    "quote",
    "contract",
    "delivery_note",
    "purchase_order",
    "bank_statement",
    "tax_certificate",
    "withholding_slip",
    "other",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentInput {
    pub transaction_date: String,
    pub amount_tax_included: i64,
    pub counterparty: String,
    pub doc_category: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: i64,
    pub file_path: String,
    pub sha256: Option<String>,
    pub managed: bool,
    pub label: Option<String>,
    pub transaction_date: Option<String>,
    pub amount_tax_included: Option<i64>,
    pub counterparty: Option<String>,
    pub doc_category: String,
    pub original_filename: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub deleted_at: Option<String>,
    pub deletion_reason: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct AttachmentFilter {
    pub from: Option<String>,
    pub to: Option<String>,
    pub min_amount: Option<i64>,
    pub max_amount: Option<i64>,
    pub counterparty: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentVerification {
    pub status: &'static str,
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
}

fn read_attachment(row: &Row<'_>) -> rusqlite::Result<Attachment> {
    let sha256: Option<String> = row.get(2)?;
    let original_filename: Option<String> = row.get(8)?;
    let size_bytes: Option<i64> = row.get(10)?;
    // 0009 以前の行にも既存のハッシュがあり得る。取込時の属性が揃う行だけを管理対象にする。
    let managed = sha256.is_some() && original_filename.is_some() && size_bytes.is_some();
    Ok(Attachment {
        id: row.get(0)?,
        file_path: row.get(1)?,
        sha256,
        managed,
        label: row.get(3)?,
        transaction_date: row.get(4)?,
        amount_tax_included: row.get(5)?,
        counterparty: row.get(6)?,
        doc_category: row.get(7)?,
        original_filename,
        mime_type: row.get(9)?,
        size_bytes,
        deleted_at: row.get(11)?,
        deletion_reason: row.get(12)?,
        created_at: row.get(13)?,
    })
}

fn attachment(conn: &Connection, id: i64) -> CoreResult<Attachment> {
    conn.query_row(
        "SELECT id, file_path, sha256, label, transaction_date, amount_tax_included, counterparty,
         doc_category, original_filename, mime_type, size_bytes, deleted_at, deletion_reason, created_at
         FROM attachments WHERE id = ?1",
        [id], read_attachment,
    ).optional()?.ok_or_else(|| CoreError::not_found("証憑が見つかりません"))
}

fn active_attachment(conn: &Connection, id: i64) -> CoreResult<Attachment> {
    let row = attachment(conn, id)?;
    if row.deleted_at.is_some() {
        return Err(CoreError::not_found("証憑が見つかりません"));
    }
    Ok(row)
}

pub(super) fn mime_type(ext: &str) -> Option<&'static str> {
    match ext {
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "csv" => Some("text/csv"),
        "txt" => Some("text/plain"),
        _ => None,
    }
}

fn validation(message: &str) -> CoreError {
    CoreError::validation_coded("invalid_attachment", message)
}

fn path_error() -> CoreError {
    validation("証憑の保管パスが無効です")
}

pub(crate) fn managed_parts(relative: &str) -> CoreResult<(&str, &str, &str, &str)> {
    let mut parts = relative.split('/');
    let (Some("attachments"), Some(year), Some(month), Some(name), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(path_error());
    };
    if year.len() != 4
        || !year.bytes().all(|b| b.is_ascii_digit())
        || month.len() != 2
        || !month.bytes().all(|b| b.is_ascii_digit())
        || !month.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n))
    {
        return Err(path_error());
    }
    let (digest, ext) = name.split_once('.').ok_or_else(path_error)?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || mime_type(ext).is_none()
    {
        return Err(path_error());
    }
    Ok((year, month, name, digest))
}

pub(super) fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x0400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn directory(path: &Path, create: bool) -> CoreResult<()> {
    if create {
        match fs::create_dir(path) {
            Ok(()) =>
            {
                #[cfg(unix)]
                if let Some(parent) = path.parent() {
                    File::open(parent)?.sync_all()?;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || is_link(&meta) {
        return Err(path_error());
    }
    Ok(())
}

pub(crate) fn checked_bucket(data_dir: &Path, year: &str, month: &str, create: bool) -> CoreResult<PathBuf> {
    let local = std::path::absolute(data_dir)?;
    #[cfg(windows)]
    crate::rules::loader::validate_local_path(&local)?;
    let mut path = fs::canonicalize(local)?;
    for segment in ["attachments", year, month] {
        path.push(segment);
        directory(&path, create)?;
    }
    Ok(path)
}

pub fn resolve_confined_attachment_path(data_dir: &Path, relative: &str) -> CoreResult<PathBuf> {
    let (year, month, name, _) = managed_parts(relative)?;
    let bucket = checked_bucket(data_dir, year, month, false)?;
    let candidate = bucket.join(name);
    let meta = fs::symlink_metadata(&candidate)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(path_error());
    }
    let canonical = fs::canonicalize(&candidate)?;
    if canonical.parent() != Some(bucket.as_path()) {
        return Err(path_error());
    }
    Ok(canonical)
}

pub(super) fn normalized_input(
    mut input: AttachmentInput,
    default_category: &str,
) -> CoreResult<AttachmentInput> {
    validate_exact_iso_date(&input.transaction_date)?;
    input.counterparty = input.counterparty.trim().to_owned();
    if input.amount_tax_included < 0
        || input.counterparty.is_empty()
        || input.counterparty.chars().count() > 500
    {
        return Err(validation(
            "取引金額は0円以上、取引先名は1〜500文字で入力してください",
        ));
    }
    let category = input.doc_category.as_deref().unwrap_or(default_category);
    if !CATEGORIES.contains(&category) {
        return Err(validation("証憑の区分が無効です"));
    }
    input.doc_category = Some(category.to_owned());
    input.label = input
        .label
        .map(|label| label.trim().to_owned())
        .filter(|text| !text.is_empty());
    if input
        .label
        .as_ref()
        .is_some_and(|label| label.chars().count() > 500)
    {
        return Err(validation("ラベルは500文字以下で入力してください"));
    }
    Ok(input)
}

fn copy_hashed(mut source: impl Read, mut output: impl Write) -> CoreResult<(String, u64)> {
    let mut buffer = [0u8; 64 * 1024];
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > MAX_ATTACHMENT_BYTES {
            return Err(validation("証憑ファイルは50 MiB以下にしてください"));
        }
        hasher.update(&buffer[..count]);
        output.write_all(&buffer[..count])?;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

fn hash_file(path: &Path) -> CoreResult<(String, u64)> {
    copy_hashed(File::open(path)?, io::sink())
}

pub fn ingest_attachment_file(
    conn: &mut Connection,
    data_dir: &Path,
    source_file: &Path,
    input: AttachmentInput,
    actor: &str,
) -> CoreResult<Attachment> {
    let input = normalized_input(input, "other")?;
    let date = validate_exact_iso_date(&input.transaction_date)?;
    store_file(conn, data_dir, source_file, date, Some(input), actor).map(|(a, _)| a)
}

// Both entry points use the same confined staging, no-clobber publish and rollback.
pub(super) fn store_file(
    conn: &mut Connection, data_dir: &Path, source_file: &Path, date: chrono::NaiveDate,
    input: Option<AttachmentInput>, actor: &str,
) -> CoreResult<(Attachment, Option<serde_json::Value>)> {
    let extension = source_file
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| validation("証憑ファイルの拡張子を指定してください"))?;
    let mime = mime_type(&extension)
        .ok_or_else(|| validation("この拡張子の証憑ファイルは取り込めません"))?;
    #[cfg(windows)]
    crate::rules::loader::validate_local_path(source_file)?;
    let source_meta = fs::symlink_metadata(source_file)?;
    if !source_meta.is_file() || is_link(&source_meta) {
        return Err(validation(
            "証憑にはローカルの通常ファイルを選択してください",
        ));
    }
    if source_meta.len() > MAX_ATTACHMENT_BYTES {
        return Err(validation("証憑ファイルは50 MiB以下にしてください"));
    }
    let source = File::open(source_file)?;
    let source_meta = source.metadata()?;
    if !source_meta.is_file() || is_link(&source_meta) {
        return Err(validation(
            "証憑にはローカルの通常ファイルを選択してください",
        ));
    }
    let original = source_file
        .file_name()
        .ok_or_else(path_error)?
        .to_string_lossy()
        .into_owned();
    let year = format!("{:04}", date.year());
    let month = format!("{:02}", date.month());
    let bucket = checked_bucket(data_dir, &year, &month, true)?;
    let mut staged = NamedTempFile::new_in(&bucket)?;
    let (digest, size) = copy_hashed(source, staged.as_file_mut())?;
    staged.as_file().sync_all()?;

    let dest_name = format!("{digest}.{extension}");
    let relative = format!("attachments/{year}/{month}/{dest_name}");
    let dest = bucket.join(dest_name);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if checked_bucket(data_dir, &year, &month, false)? != bucket {
        return Err(path_error());
    }
    if input.is_none() {
        if size == 0 { return Err(super::records::invalid("empty_file")); }
        let existing = tx.query_row("SELECT id FROM attachments WHERE sha256=?1 AND original_filename IS NOT NULL
            AND size_bytes IS NOT NULL ORDER BY id LIMIT 1", [&digest], |r| r.get::<_,i64>(0)).optional()?;
        if let Some(id) = existing {
            let row = attachment(&tx, id)?;
            let result = super::attachment_inbox::duplicate(&tx, &row, actor)?;
            tx.commit()?;
            return Ok((row, Some(result)));
        }
    }
    let created_file = match staged.persist_noclobber(&dest) {
        Ok(_) => true,
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = resolve_confined_attachment_path(data_dir, &relative)?;
            if hash_file(&existing)? != (digest.clone(), size) {
                return Err(CoreError::conflict(
                    "attachment_content_conflict",
                    "既存の証憑ファイルとの整合性を確認できません",
                ));
            }
            false
        }
        Err(error) => return Err(error.error.into()),
    };
    let write = (|| -> CoreResult<(Attachment, Option<serde_json::Value>)> {
        #[cfg(unix)]
        if created_file {
            File::open(&bucket)?.sync_all()?;
        }
        tx.execute(
            "INSERT INTO attachments (file_path, sha256, label, transaction_date, amount_tax_included,
             counterparty, doc_category, original_filename, mime_type, size_bytes)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![relative, digest, input.as_ref().and_then(|i| i.label.as_deref()),
                input.as_ref().map(|i| &i.transaction_date), input.as_ref().map(|i| i.amount_tax_included),
                input.as_ref().map(|i| &i.counterparty), input.as_ref().and_then(|i| i.doc_category.as_deref()).unwrap_or("other"),
                original, mime, size as i64],
        )?;
        let row = attachment(&tx, tx.last_insert_rowid())?;
        write_audit(
            &tx,
            actor,
            "create",
            "attachment",
            Some(row.id.to_string()),
            None::<&()>,
            Some(&row),
        )?;
        let result = if input.is_none() {
            Some(super::attachment_inbox::add(&tx, &row, &dest, actor)?)
        } else { None };
        Ok((row, result))
    })();
    match write {
        Ok(row) => {
            if let Err(error) = tx.commit() {
                if created_file {
                    cleanup_unreferenced_file(conn, &relative, &dest);
                }
                return Err(error.into());
            }
            Ok(row)
        }
        Err(error) => {
            if created_file {
                fs::remove_file(&dest)?;
            }
            Err(error)
        }
    }
}

// コミット失敗時は、新規ファイルだけを参照がないと確認して片付ける。
fn cleanup_unreferenced_file(conn: &mut Connection, relative: &str, path: &Path) {
    if let Ok(tx) = conn.transaction_with_behavior(TransactionBehavior::Immediate) {
        let referenced: rusqlite::Result<bool> = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachments WHERE file_path = ?1)",
            [relative],
            |row| row.get(0),
        );
        if matches!(referenced, Ok(false)) {
            let _ = fs::remove_file(path);
        }
    }
}

fn validate_filter(filter: &AttachmentFilter) -> CoreResult<()> {
    if let Some(from) = &filter.from {
        validate_exact_iso_date(from)?;
    }
    if let Some(to) = &filter.to {
        validate_exact_iso_date(to)?;
    }
    if filter
        .from
        .as_ref()
        .zip(filter.to.as_ref())
        .is_some_and(|(from, to)| from > to)
        || filter.min_amount.is_some_and(|amount| amount < 0)
        || filter.max_amount.is_some_and(|amount| amount < 0)
        || filter
            .min_amount
            .zip(filter.max_amount)
            .is_some_and(|(min, max)| min > max)
    {
        return Err(validation("検索範囲が無効です"));
    }
    Ok(())
}

pub fn list_attachments(
    conn: &Connection,
    filter: &AttachmentFilter,
) -> CoreResult<Vec<Attachment>> {
    validate_filter(filter)?;
    let counterparty = filter
        .counterparty
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut query = conn.prepare(
        "SELECT id, file_path, sha256, label, transaction_date, amount_tax_included, counterparty,
         doc_category, original_filename, mime_type, size_bytes, deleted_at, deletion_reason, created_at
         FROM attachments WHERE deleted_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM attachment_inbox i WHERE i.attachment_id=attachments.id AND i.status!='filed')
           AND (?1 IS NULL OR transaction_date >= ?1) AND (?2 IS NULL OR transaction_date <= ?2)
           AND (?3 IS NULL OR amount_tax_included >= ?3) AND (?4 IS NULL OR amount_tax_included <= ?4)
           AND (?5 IS NULL OR instr(lower(counterparty), lower(?5)) > 0)
         ORDER BY transaction_date DESC, id DESC",
    )?;
    let rows = query.query_map(
        params![
            filter.from,
            filter.to,
            filter.min_amount,
            filter.max_amount,
            counterparty
        ],
        read_attachment,
    )?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn export_attachments(conn: &Connection, filter: &AttachmentFilter) -> CoreResult<String> {
    const COLUMNS: &[&str] = &[
        "transactionDate",
        "amountTaxIncluded",
        "counterparty",
        "docCategory",
        "originalFilename",
        "sha256",
        "label",
    ];
    let rows: Vec<HashMap<String, String>> = list_attachments(conn, filter)?
        .into_iter()
        .map(|row| {
            HashMap::from([
                (
                    "transactionDate".into(),
                    row.transaction_date.unwrap_or_default(),
                ),
                (
                    "amountTaxIncluded".into(),
                    row.amount_tax_included
                        .map(|amount| amount.to_string())
                        .unwrap_or_default(),
                ),
                ("counterparty".into(), row.counterparty.unwrap_or_default()),
                ("docCategory".into(), row.doc_category),
                (
                    "originalFilename".into(),
                    row.original_filename.unwrap_or_default(),
                ),
                ("sha256".into(), row.sha256.unwrap_or_default()),
                ("label".into(), row.label.unwrap_or_default()),
            ])
        })
        .collect();
    Ok(serialize_csv(&rows, Some(COLUMNS), true))
}

pub fn update_attachment(
    conn: &mut Connection,
    id: i64,
    input: AttachmentInput,
    actor: &str,
) -> CoreResult<Attachment> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_filed(&tx, Some(id))?;
    let after = update_in_tx(&tx, id, input, actor)?;
    tx.commit()?;
    Ok(after)
}

pub(super) fn require_filed(conn: &Connection, id: Option<i64>) -> CoreResult<()> {
    if let Some(id) = id {
        if unfiled(conn, id)? { return Err(super::records::conflict("attachment_unfiled")); }
    }
    Ok(())
}

pub(crate) fn unfiled(conn: &Connection, id: i64) -> CoreResult<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM attachment_inbox WHERE attachment_id=?1 AND status!='filed')",
        [id], |r| r.get(0))?)
}

pub(super) fn update_in_tx(tx: &Connection, id: i64, input: AttachmentInput, actor: &str) -> CoreResult<Attachment> {
    let before = active_attachment(tx, id)?;
    let input = normalized_input(input, &before.doc_category)?;
    tx.execute(
        "UPDATE attachments SET transaction_date = ?1, amount_tax_included = ?2,
         counterparty = ?3, doc_category = ?4, label = ?5 WHERE id = ?6",
        params![
            input.transaction_date,
            input.amount_tax_included,
            input.counterparty,
            input.doc_category,
            input.label,
            id
        ],
    )?;
    let after = attachment(tx, id)?;
    write_audit(
        tx,
        actor,
        "update",
        "attachment",
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    Ok(after)
}

pub fn delete_attachment(
    conn: &mut Connection,
    id: i64,
    reason: &str,
    actor: &str,
) -> CoreResult<()> {
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 2000 {
        return Err(validation("削除理由を1〜2000文字で入力してください"));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = active_attachment(&tx, id)?;
    tx.execute(
        "UPDATE attachments SET deleted_at = CURRENT_TIMESTAMP, deletion_reason = ?1 WHERE id = ?2",
        params![reason, id],
    )?;
    let after = attachment(&tx, id)?;
    write_audit(
        &tx,
        actor,
        "delete",
        "attachment",
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(())
}

pub fn verify_attachment(
    conn: &Connection,
    data_dir: &Path,
    id: i64,
) -> CoreResult<AttachmentVerification> {
    let row = active_attachment(conn, id)?;
    if !row.managed {
        return Ok(AttachmentVerification {
            status: "unmanaged",
            sha256: row.sha256,
            actual_sha256: None,
        });
    }
    let expected = row
        .sha256
        .ok_or_else(|| CoreError::Internal("管理中の証憑のハッシュがありません".into()))?;
    let path = match resolve_confined_attachment_path(data_dir, &row.file_path) {
        Ok(path) => path,
        Err(CoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(AttachmentVerification {
                status: "missing",
                sha256: Some(expected),
                actual_sha256: None,
            });
        }
        Err(error) => return Err(error),
    };
    let (_, _, _, file_digest) = managed_parts(&row.file_path)?;
    let (actual, size) = match hash_file(&path) {
        Ok(result) => result,
        Err(CoreError::Validation { .. }) => {
            return Ok(AttachmentVerification {
                status: "mismatch",
                sha256: Some(expected),
                actual_sha256: None,
            });
        }
        Err(error) => return Err(error),
    };
    let status = if actual == expected
        && file_digest == expected
        && row
            .size_bytes
            .is_none_or(|expected_size| expected_size == size as i64)
    {
        "ok"
    } else {
        "mismatch"
    };
    Ok(AttachmentVerification {
        status,
        sha256: Some(expected),
        actual_sha256: Some(actual),
    })
}

pub fn verified_attachment_path(
    conn: &Connection,
    data_dir: &Path,
    id: i64,
) -> CoreResult<PathBuf> {
    let row = active_attachment(conn, id)?;
    if verify_attachment(conn, data_dir, id)?.status != "ok" {
        return Err(CoreError::conflict(
            "attachment_unverified",
            "整合性を確認できないため証憑を開けません",
        ));
    }
    resolve_confined_attachment_path(data_dir, &row.file_path)
}
