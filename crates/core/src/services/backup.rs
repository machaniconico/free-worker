//! ローカル暗号化バックアップ (AES-256-GCM + scrypt + AAD ヘッダ)。
//! Node 版 `packages/core/src/services/backup.ts` の FWBKP001 バイナリ形式と 100% 互換。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use scrypt::{scrypt, Params as ScryptParams};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audit::write_audit;
use crate::db::{migrate, open_db};
use crate::error::{CoreError, CoreResult};
use crate::util::dates::now_iso_utc;

const MAGIC: &[u8; 8] = b"FWBKP001";
const HEADER_LENGTH_BYTES: usize = 4;
const AUTH_TAG_BYTES: usize = 16;
const KEY_BYTES: usize = 32;
const SALT_BYTES: usize = 32;
const IV_BYTES: usize = 12;

/// Node `scryptSync` の既定パラメータ (N=16384=2^14, r=8, p=1, dkLen=32) と完全一致。
const SCRYPT_LOG_N: u8 = 14;
const SCRYPT_R: u32 = 8;
const SCRYPT_P: u32 = 1;

const MAIN_TABLES: &[(&str, &str)] = &[
    ("business_profiles", "SELECT COUNT(*) FROM business_profiles"),
    ("products", "SELECT COUNT(*) FROM products"),
    ("subscription_plans", "SELECT COUNT(*) FROM subscription_plans"),
    ("orders", "SELECT COUNT(*) FROM orders"),
    ("order_items", "SELECT COUNT(*) FROM order_items"),
    ("recurring_billings", "SELECT COUNT(*) FROM recurring_billings"),
    ("invoices", "SELECT COUNT(*) FROM invoices"),
    ("audit_logs", "SELECT COUNT(*) FROM audit_logs"),
    ("backup_history", "SELECT COUNT(*) FROM backup_history"),
    ("restore_test_logs", "SELECT COUNT(*) FROM restore_test_logs"),
    ("subcontractor_orders", "SELECT COUNT(*) FROM subcontractor_orders"),
    ("ar_followups", "SELECT COUNT(*) FROM ar_followups"),
    ("cashflow_fixed_costs", "SELECT COUNT(*) FROM cashflow_fixed_costs"),
];

pub use v2::{
    create_backup_v2, restore_backup_v2, restore_live_database,
    restore_live_database_with_failpoint, validate_backup_archive_path,
};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreOutcome {
    pub restored: bool,
    pub format_version: u32,
    pub backup_sha256: String,
    pub attachment_count: Option<u64>,
    pub pre_restore: BackupHistoryEntry,
    pub row_counts: HashMap<String, i64>,
    pub integrity_check: String,
    pub migrations: i64,
    pub restored_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreFailure {
    #[serde(skip)]
    pub status: u16,
    pub error: String,
    pub message: String,
    pub stage: String,
    pub original_preserved: bool,
    pub restart_required: bool,
    pub pre_restore: Option<BackupHistoryEntry>,
}

impl RestoreFailure {
    pub(crate) fn new(stage: &str, code: &str) -> Self {
        let (status, message) = match code {
            "invalid_payload" => (400, "復元の入力内容を確認してください。"),
            "restore_confirmation_required" => (400, "上書きの確認が必要です。"),
            "backup_not_found" => (404, "バックアップが見つかりません。"),
            "invalid_backup" => (400, "バックアップまたはパスフレーズを確認してください。"),
            "backup_schema_too_new" => (409, "このバックアップには新しいアプリが必要です。"),
            "restore_busy" => (409, "データベースは使用中です。"),
            "restore_leftover_journal" => (409, "復元先の補助ファイルを確認してください。"),
            "pre_restore_failed" => (409, "復元前の退避に失敗しました。"),
            "attachment_conflict" => (409, "既存の証憑と競合しています。"),
            "restore_rollback_failed" => (500, "復元前の状態に戻せません。再起動してください。"),
            "restore_reconnect_failed" => (500, "再接続できません。再起動してください。"),
            _ => (500, "復元できませんでした。"),
        };
        let restart_required =
            matches!(code, "restore_rollback_failed" | "restore_reconnect_failed");
        Self {
            status,
            message: message.into(),
            error: code.into(),
            stage: stage.into(),
            original_preserved: !restart_required,
            restart_required,
            pre_restore: None,
        }
    }
}

#[doc(hidden)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RestoreFailpoint {
    #[default]
    None,
    AfterPreRestore,
    AfterCommit,
    Reconnect,
}

static BACKUP_SOURCES: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();

fn remember_backup_source(file: &Path, db_path: &Path) {
    let sources = BACKUP_SOURCES.get_or_init(Mutex::default);
    if let Ok(mut sources) = sources.lock() {
        // Retain recent in-process history for callers of the standalone test API.
        if sources.len() >= 256 {
            sources.clear();
        }
        sources.insert(file.to_path_buf(), db_path.to_path_buf());
    }
}

const VALID_KINDS: &[&str] = &["manual", "auto", "pre_restore"];

#[derive(Debug, Clone, Default)]
pub struct CreateBackupOptions {
    pub kind: Option<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupHistoryEntry {
    pub id: i64,
    pub file_path: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub encrypted: bool,
    pub kind: String,
    pub note: Option<String>,
    pub created_at: String,
    pub format_version: u32,
    pub attachment_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTestLog {
    pub id: i64,
    pub backup_id: Option<i64>,
    pub backup_file: String,
    pub result: String,
    /// BackupPage UI 互換フィールド
    pub success: bool,
    pub integrity_check: Option<String>,
    pub restored_row_counts: Option<HashMap<String, i64>>,
    pub message: Option<String>,
    pub tested_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupHeader {
    version: u32,
    algorithm: String,
    kdf: String,
    salt: String,
    iv: String,
    source_db_path: String,
    created_at: String,
}

struct ParsedBackupFile {
    header: BackupHeader,
    header_bytes: Vec<u8>,
    ciphertext: Vec<u8>,
    auth_tag: Vec<u8>,
}

pub fn create_backup(
    db_path: &Path,
    passphrase: &str,
    out_dir: &Path,
    options: CreateBackupOptions,
) -> CoreResult<BackupHistoryEntry> {
    assert_usable_passphrase(passphrase)?;
    if !db_path.exists() {
        return Err(CoreError::validation(format!(
            "database file not found: {}",
            db_path.display()
        )));
    }
    let kind = match options.kind.as_deref() {
        None => "manual".to_string(),
        Some(k) if VALID_KINDS.contains(&k) => k.to_string(),
        Some(_) => return Err(CoreError::validation("invalid kind")),
    };

    let source_db_path = fs::canonicalize(db_path).unwrap_or_else(|_| db_path.to_path_buf());
    fs::create_dir_all(out_dir)?;
    let backup_dir = fs::canonicalize(out_dir).unwrap_or_else(|_| out_dir.to_path_buf());
    checkpoint_database(&source_db_path)?;

    let plain_db = fs::read(&source_db_path)?;
    let mut salt = [0u8; SALT_BYTES];
    let mut iv = [0u8; IV_BYTES];
    let mut suffix = [0u8; 4];
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut iv);
    rng.fill_bytes(&mut suffix);

    let key = derive_key(passphrase, &salt)?;
    let created_at = now_iso_utc();
    let filename = format!(
        "free-worker-{}-{}.sqlite.fwbak",
        created_at.replace([':', '.'], "-"),
        hex::encode(suffix)
    );
    let backup_path = backup_dir.join(filename);

    let header = BackupHeader {
        version: 1,
        algorithm: "aes-256-gcm".to_string(),
        kdf: "scrypt".to_string(),
        salt: BASE64.encode(salt),
        iv: BASE64.encode(iv),
        source_db_path: source_db_path.to_string_lossy().to_string(),
        created_at,
    };
    let header_bytes = serde_json::to_vec(&header)?;

    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| CoreError::Internal("cipher init failed".into()))?;
    let nonce = Nonce::from_slice(&iv);
    let encrypted_with_tag = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &plain_db,
                aad: &header_bytes,
            },
        )
        .map_err(|_| CoreError::Internal("encryption failed".into()))?;

    let split_at = encrypted_with_tag.len() - AUTH_TAG_BYTES;
    let (ciphertext, auth_tag) = encrypted_with_tag.split_at(split_at);
    write_backup_file(&backup_path, &header_bytes, ciphertext, auth_tag)?;

    let size_bytes = fs::metadata(&backup_path)?.len() as i64;
    let sha256 = sha256_file(&backup_path)?;
    let backup_path_str = backup_path.to_string_lossy().to_string();

    let mut conn = open_db(&source_db_path)?;
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO backup_history (file_path, sha256, size_bytes, encrypted, kind, note)
         VALUES (?1, ?2, ?3, 1, ?4, ?5)",
        params![backup_path_str, sha256, size_bytes, kind, options.note],
    )?;
    let id = tx.last_insert_rowid();
    let entry = get_backup_history(&tx, id)?;
    write_audit::<(), _>(
        &tx,
        "local_user",
        "create",
        "backup",
        Some(entry.id.to_string()),
        None,
        Some(&entry),
    )?;
    tx.commit()?;
    remember_backup_source(&backup_path, &source_db_path);
    Ok(entry)
}

pub fn restore_backup(file: &Path, passphrase: &str, target_path: &Path) -> CoreResult<()> {
    restore_backup_v2(file, passphrase, target_path)
}

pub fn run_restore_test(file: &Path, passphrase: &str) -> RestoreTestLog {
    let sources = BACKUP_SOURCES.get();
    let known_source = v2::local_file(file)
        .ok()
        .and_then(|path| sources?.lock().ok()?.get(&path).cloned());
    run_restore_test_with_source(file, passphrase, known_source.as_deref())
}

pub fn run_restore_test_for_db(file: &Path, passphrase: &str, source_db: &Path) -> RestoreTestLog {
    run_restore_test_with_source(file, passphrase, Some(source_db))
}

fn run_restore_test_with_source(
    file: &Path,
    passphrase: &str,
    source_db: Option<&Path>,
) -> RestoreTestLog {
    let backup_file = v2::local_file(file).unwrap_or_else(|_| file.to_path_buf());
    let backup_file_str = backup_file.to_string_lossy();
    let backup_id = source_db.and_then(|path| find_backup_id(path, &backup_file_str));
    match v2::test_backup(&backup_file, passphrase) {
        Ok(counts) => record_restore_test(
            source_db,
            backup_id,
            &backup_file_str,
            "success",
            Some("ok".into()),
            Some(counts),
            None,
        ),
        Err(error) => record_restore_test(
            source_db,
            backup_id,
            &backup_file_str,
            "failure",
            None,
            None,
            Some(match error {
                CoreError::Conflict { code, .. } if code == "backup_schema_too_new" => code,
                _ => "invalid_backup".into(),
            }),
        ),
    }
}

pub fn list_backup_history(conn: &Connection) -> CoreResult<Vec<BackupHistoryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, file_path, sha256, size_bytes, encrypted, kind, note, created_at,
           (SELECT CAST(value AS INTEGER) FROM app_settings
            WHERE key = 'backup_v2:' || backup_history.sha256)
         FROM backup_history ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([], map_backup_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_restore_test_logs(conn: &Connection) -> CoreResult<Vec<RestoreTestLog>> {
    let mut stmt = conn.prepare(
        "SELECT id, backup_id, backup_file, result, integrity_check, restored_row_counts, message, tested_at
         FROM restore_test_logs ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([], map_restore_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn checkpoint_database(db_path: &Path) -> CoreResult<()> {
    let mut conn = open_db(db_path)?;
    migrate(&mut conn)?;
    conn.execute_batch("PRAGMA wal_checkpoint(FULL);")?;
    Ok(())
}

fn write_backup_file(
    path: &Path,
    header_bytes: &[u8],
    ciphertext: &[u8],
    auth_tag: &[u8],
) -> CoreResult<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    let header_len = (header_bytes.len() as u32).to_be_bytes();
    f.write_all(MAGIC)?;
    f.write_all(&header_len)?;
    f.write_all(header_bytes)?;
    f.write_all(ciphertext)?;
    f.write_all(auth_tag)?;
    f.sync_all()?;
    Ok(())
}

fn write_private_file(path: &Path, data: &[u8]) -> CoreResult<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

fn parse_backup_file(contents: &[u8]) -> CoreResult<ParsedBackupFile> {
    if contents.len() < MAGIC.len() + HEADER_LENGTH_BYTES + AUTH_TAG_BYTES {
        return Err(CoreError::validation("invalid backup file"));
    }
    if &contents[..MAGIC.len()] != MAGIC {
        return Err(CoreError::validation("invalid backup file"));
    }
    let len_bytes: [u8; 4] = contents[MAGIC.len()..MAGIC.len() + HEADER_LENGTH_BYTES]
        .try_into()
        .map_err(|_| CoreError::validation("invalid backup file"))?;
    let header_len = u32::from_be_bytes(len_bytes) as usize;
    let header_start = MAGIC.len() + HEADER_LENGTH_BYTES;
    let header_end = header_start
        .checked_add(header_len)
        .ok_or_else(|| CoreError::validation("invalid backup file"))?;
    let auth_tag_start = contents.len() - AUTH_TAG_BYTES;
    if header_len == 0 || header_len > 16 * 1024 || header_end > auth_tag_start {
        return Err(CoreError::validation("invalid backup file"));
    }
    let header_bytes = contents[header_start..header_end].to_vec();
    let header: BackupHeader = serde_json::from_slice(&header_bytes)
        .map_err(|_| CoreError::validation("invalid backup file"))?;
    if header.version != 1
        || header.algorithm != "aes-256-gcm"
        || header.kdf != "scrypt"
        || header.salt.is_empty()
        || header.iv.is_empty()
        || header.source_db_path.is_empty()
    {
        return Err(CoreError::validation("invalid backup file"));
    }
    Ok(ParsedBackupFile {
        header,
        header_bytes,
        ciphertext: contents[header_end..auth_tag_start].to_vec(),
        auth_tag: contents[auth_tag_start..].to_vec(),
    })
}

fn decrypt_backup(parsed: &ParsedBackupFile, passphrase: &str) -> CoreResult<Vec<u8>> {
    let salt = BASE64
        .decode(&parsed.header.salt)
        .map_err(|_| CoreError::validation("invalid backup file"))?;
    let iv = BASE64
        .decode(&parsed.header.iv)
        .map_err(|_| CoreError::validation("invalid backup file"))?;
    if salt.len() != SALT_BYTES || iv.len() != IV_BYTES {
        return Err(CoreError::validation("invalid backup file"));
    }
    let key = derive_key(passphrase, &salt)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| CoreError::Internal("cipher init failed".into()))?;
    let nonce = Nonce::from_slice(&iv);
    let mut combined = Vec::with_capacity(parsed.ciphertext.len() + parsed.auth_tag.len());
    combined.extend_from_slice(&parsed.ciphertext);
    combined.extend_from_slice(&parsed.auth_tag);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: &combined,
                aad: &parsed.header_bytes,
            },
        )
        .map_err(|_| CoreError::validation("Unsupported state or unable to authenticate data"))
}

fn derive_key(passphrase: &str, salt: &[u8]) -> CoreResult<[u8; KEY_BYTES]> {
    let params = ScryptParams::new(SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P, KEY_BYTES)
        .map_err(|e| CoreError::Internal(format!("scrypt params error: {e}")))?;
    let mut key = [0u8; KEY_BYTES];
    scrypt(passphrase.as_bytes(), salt, &params, &mut key)
        .map_err(|e| CoreError::Internal(format!("scrypt derive error: {e}")))?;
    Ok(key)
}

fn sha256_file(path: &Path) -> CoreResult<String> {
    let data = fs::read(path)?;
    let mut hasher = Sha256::new();
    hasher.update(&data);
    Ok(hex::encode(hasher.finalize()))
}

pub(super) fn assert_usable_passphrase(passphrase: &str) -> CoreResult<()> {
    if passphrase.chars().count() < 8 {
        return Err(CoreError::validation(
            "passphrase must be at least 8 characters",
        ));
    }
    Ok(())
}

fn find_backup_id(source_db_path: &Path, backup_file: &str) -> Option<i64> {
    if !source_db_path.exists() {
        return None;
    }
    let conn = open_db(source_db_path).ok()?;
    conn.query_row(
        "SELECT id FROM backup_history WHERE file_path = ?1",
        [backup_file],
        |r| r.get(0),
    )
    .optional()
    .ok()
    .flatten()
}

fn count_main_tables(conn: &Connection) -> CoreResult<HashMap<String, i64>> {
    let mut counts = HashMap::new();
    for &(table, sql) in MAIN_TABLES {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [table],
            |r| r.get(0),
        )?;
        if !exists {
            continue;
        }
        let n: i64 = conn.query_row(sql, [], |r| r.get(0))?;
        counts.insert(table.to_string(), n);
    }
    Ok(counts)
}

fn record_restore_test(
    source_db_path: Option<&Path>,
    backup_id: Option<i64>,
    backup_file: &str,
    result: &str,
    integrity_check: Option<String>,
    restored_row_counts: Option<HashMap<String, i64>>,
    message: Option<String>,
) -> RestoreTestLog {
    let fallback = RestoreTestLog {
        id: 0,
        backup_id,
        backup_file: backup_file.to_string(),
        result: result.to_string(),
        success: result == "success",
        integrity_check: integrity_check.clone(),
        restored_row_counts: restored_row_counts.clone(),
        message: message.clone(),
        tested_at: now_iso_utc(),
    };
    let Some(src) = source_db_path else {
        return fallback;
    };
    if !src.exists() {
        return fallback;
    }
    let Ok(mut conn) = open_db(src) else {
        return fallback;
    };
    let counts_json = restored_row_counts
        .as_ref()
        .and_then(|c| serde_json::to_string(c).ok());

    let res: CoreResult<RestoreTestLog> = (|| {
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO restore_test_logs
             (backup_id, backup_file, result, integrity_check, restored_row_counts, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                backup_id,
                backup_file,
                result,
                integrity_check,
                counts_json,
                message
            ],
        )?;
        let id = tx.last_insert_rowid();
        let entry = tx.query_row(
            "SELECT id, backup_id, backup_file, result, integrity_check, restored_row_counts, message, tested_at
             FROM restore_test_logs WHERE id = ?1",
            [id],
            map_restore_row,
        )?;
        write_audit::<(), _>(
            &tx,
            "local_user",
            "restore_test",
            "backup_restore_test",
            Some(entry.id.to_string()),
            None,
            Some(&entry),
        )?;
        tx.commit()?;
        Ok(entry)
    })();
    res.unwrap_or(fallback)
}

fn get_backup_history(conn: &Connection, id: i64) -> CoreResult<BackupHistoryEntry> {
    conn.query_row(
        "SELECT id, file_path, sha256, size_bytes, encrypted, kind, note, created_at,
           (SELECT CAST(value AS INTEGER) FROM app_settings
            WHERE key = 'backup_v2:' || backup_history.sha256)
         FROM backup_history WHERE id = ?1",
        [id],
        map_backup_row,
    )
    .map_err(Into::into)
}

fn map_backup_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BackupHistoryEntry> {
    let attachment_count: Option<u64> = row.get(8)?;
    Ok(BackupHistoryEntry {
        id: row.get(0)?,
        file_path: row.get(1)?,
        sha256: row.get(2)?,
        size_bytes: row.get(3)?,
        encrypted: row.get::<_, i64>(4)? == 1,
        kind: row.get(5)?,
        note: row.get(6)?,
        created_at: row.get(7)?,
        format_version: if attachment_count.is_some() { 2 } else { 1 },
        attachment_count,
    })
}

fn map_restore_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RestoreTestLog> {
    let result: String = row.get(3)?;
    let counts_str: Option<String> = row.get(5)?;
    let counts = counts_str.and_then(|s| serde_json::from_str(&s).ok());
    Ok(RestoreTestLog {
        id: row.get(0)?,
        backup_id: row.get(1)?,
        backup_file: row.get(2)?,
        success: result == "success",
        result,
        integrity_check: row.get(4)?,
        restored_row_counts: counts,
        message: row.get(6)?,
        tested_at: row.get(7)?,
    })
}

pub(super) mod v2 {
    use std::collections::{BTreeMap, HashMap};
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
    use std::path::{Path, PathBuf};

    use flate2::bufread::GzDecoder;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use rusqlite::{DatabaseName, TransactionBehavior};
    use tempfile::{NamedTempFile, TempDir};

    use super::*;
    use crate::db::open_db_readonly;
    use crate::services::attachments::{
        checked_bucket, managed_parts, resolve_confined_attachment_path, MAX_ATTACHMENT_BYTES,
    };
    use crate::settings::set_setting;

    pub(super) const MAGIC_V2: &[u8; 8] = b"FWBKP002";
    // A frame consists of a u32 big-endian plaintext length, a final flag byte,
    // and ciphertext with its 16-byte authentication tag.
    const CHUNK_BYTES: usize = 1024 * 1024;
    const MAX_HEADER_BYTES: usize = 16 * 1024;
    pub(in crate::services) const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;
    pub(in crate::services) const ALGORITHM: &str = "aes-256-gcm-stream";
    const DATABASE_ENTRY: &str = "database.sqlite";
    const MANIFEST_ENTRY: &str = "manifest.json";

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Header {
        version: u32,
        algorithm: String,
        kdf: String,
        salt: String,
        base_nonce: String,
        created_at: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    pub(in crate::services) struct Fingerprint {
        pub(in crate::services) sha256: String,
        pub(in crate::services) size_bytes: u64,
    }

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Manifest {
        version: u32,
        database: Fingerprint,
        attachments: BTreeMap<String, Fingerprint>,
    }

    fn invalid(message: &str) -> CoreError {
        CoreError::validation_coded("invalid_backup", message)
    }

    fn invalid_stream(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    struct StreamCipher {
        cipher: Aes256Gcm,
        header: Vec<u8>,
        base_nonce: [u8; 8],
        index: u32,
    }

    impl StreamCipher {
        fn new(
            passphrase: &str,
            salt: &[u8],
            nonce: &[u8; IV_BYTES],
            header: Vec<u8>,
        ) -> CoreResult<Self> {
            let key = derive_key(passphrase, salt)?;
            let cipher = Aes256Gcm::new_from_slice(&key)
                .map_err(|_| CoreError::Internal("cipher init failed".into()))?;
            let mut base_nonce = [0u8; 8];
            base_nonce.copy_from_slice(&nonce[..8]);
            Ok(Self {
                cipher,
                header,
                base_nonce,
                index: 0,
            })
        }

        fn frame(&mut self, final_byte: u8) -> io::Result<([u8; IV_BYTES], Vec<u8>)> {
            let index = self.index.to_be_bytes();
            let mut nonce = [0u8; IV_BYTES];
            nonce[..8].copy_from_slice(&self.base_nonce);
            nonce[8..].copy_from_slice(&index);
            let mut aad = self.header.clone();
            aad.extend_from_slice(&index);
            aad.push(final_byte);
            if final_byte == 0 {
                self.index = self
                    .index
                    .checked_add(1)
                    .ok_or_else(|| invalid_stream("too many backup frames"))?;
            }
            Ok((nonce, aad))
        }
    }

    pub(in crate::services) struct StreamWriter<W> {
        output: W,
        crypto: StreamCipher,
        pending: Vec<u8>,
    }

    impl<W: Write> StreamWriter<W> {
        fn seal(&mut self, final_byte: u8) -> io::Result<()> {
            let (nonce, aad) = self.crypto.frame(final_byte)?;
            let ciphertext = self
                .crypto
                .cipher
                .encrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &self.pending,
                        aad: &aad,
                    },
                )
                .map_err(|_| invalid_stream("backup frame encryption failed"))?;
            self.output
                .write_all(&(self.pending.len() as u32).to_be_bytes())?;
            self.output.write_all(&[final_byte])?;
            self.output.write_all(&ciphertext)?;
            self.pending.clear();
            Ok(())
        }

        pub(in crate::services) fn finish(mut self) -> io::Result<W> {
            self.seal(1)?;
            self.output.flush()?;
            Ok(self.output)
        }
    }

    impl<W: Write> Write for StreamWriter<W> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            if self.pending.len() == CHUNK_BYTES {
                self.seal(0)?;
            }
            let count = bytes.len().min(CHUNK_BYTES - self.pending.len());
            self.pending.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.output.flush()
        }
    }

    pub(in crate::services) struct StreamReader<R> {
        input: R,
        crypto: StreamCipher,
        current: Cursor<Vec<u8>>,
        finished: bool,
    }

    impl<R: Read> StreamReader<R> {
        fn next(&mut self) -> io::Result<()> {
            let mut frame_header = [0u8; 5];
            self.input.read_exact(&mut frame_header)?;
            let len = u32::from_be_bytes([
                frame_header[0],
                frame_header[1],
                frame_header[2],
                frame_header[3],
            ]) as usize;
            let final_byte = frame_header[4];
            if final_byte > 1 || len > CHUNK_BYTES || (final_byte == 0 && len != CHUNK_BYTES) {
                return Err(invalid_stream("invalid backup frame size or final flag"));
            }
            let mut ciphertext = vec![0u8; len + AUTH_TAG_BYTES];
            self.input.read_exact(&mut ciphertext)?;
            let (nonce, aad) = self.crypto.frame(final_byte)?;
            let plaintext = self
                .crypto
                .cipher
                .decrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| invalid_stream("backup authentication failed"))?;
            if final_byte == 1 {
                if self.input.read(&mut [0u8; 1])? != 0 {
                    return Err(invalid_stream("trailing bytes after final backup frame"));
                }
                self.finished = true;
            }
            self.current = Cursor::new(plaintext);
            Ok(())
        }
    }

    impl<R: Read> Read for StreamReader<R> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if output.is_empty() {
                return Ok(0);
            }
            while self.current.position() as usize == self.current.get_ref().len() && !self.finished
            {
                self.next()?;
            }
            self.current.read(output)
        }
    }

    fn open_stream<R: Read>(input: R, passphrase: &str) -> CoreResult<StreamReader<R>> {
        Ok(open_container(input, passphrase, MAGIC_V2, None)?.0)
    }

    pub(in crate::services) fn open_container<R: Read>(
        mut input: R, passphrase: &str, expected_magic: &[u8; 8], kind: Option<&str>,
    ) -> CoreResult<(StreamReader<R>, Option<i32>)> {
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if &magic != expected_magic {
            return Err(invalid("invalid v2 backup magic"));
        }
        let mut header_len = [0; 4];
        input.read_exact(&mut header_len)?;
        let size = u32::from_be_bytes(header_len) as usize;
        if size == 0 || size > MAX_HEADER_BYTES {
            return Err(invalid("invalid v2 backup header size"));
        }
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes)?;
        let (header, year): (Header, _) = if let Some(kind) = kind {
            let mut fields: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&bytes)?;
            if fields.remove("kind").as_ref().and_then(|v| v.as_str()) != Some(kind) {
                return Err(invalid("invalid stream kind"));
            }
            let year = fields.remove("year").ok_or_else(|| invalid("missing year"))?;
            (serde_json::from_value(serde_json::to_value(fields)?)?, Some(serde_json::from_value(year)?))
        } else {
            (serde_json::from_slice(&bytes)?, None)
        };
        if header.version != 2 || header.algorithm != ALGORITHM || header.kdf != "scrypt" {
            return Err(invalid("unsupported v2 backup header"));
        }
        let salt = BASE64
            .decode(header.salt)
            .map_err(|_| invalid("invalid v2 backup salt"))?;
        if salt.len() != SALT_BYTES {
            return Err(invalid("invalid v2 backup salt"));
        }
        let nonce: [u8; IV_BYTES] = BASE64
            .decode(header.base_nonce)
            .map_err(|_| invalid("invalid v2 backup nonce"))?
            .try_into()
            .map_err(|_| invalid("invalid v2 backup nonce"))?;
        let crypto = StreamCipher::new(passphrase, &salt, &nonce, bytes)?;
        Ok((StreamReader {
            input,
            crypto,
            current: Cursor::new(Vec::new()),
            finished: false,
        }, year))
    }

    fn start_stream<W: Write>(output: W, passphrase: &str) -> CoreResult<StreamWriter<W>> {
        start_container(output, passphrase, MAGIC_V2, &now_iso_utc(), None)
    }

    pub(in crate::services) fn start_container<W: Write>(
        mut output: W, passphrase: &str, magic: &[u8; 8], created_at: &str,
        extra: Option<(&str, i32)>,
    ) -> CoreResult<StreamWriter<W>> {
        let mut salt = [0; SALT_BYTES];
        let mut nonce = [0; IV_BYTES];
        let mut rng = rand::thread_rng();
        rng.fill_bytes(&mut salt);
        rng.fill_bytes(&mut nonce);
        let header = Header {
            version: 2,
            algorithm: ALGORITHM.into(),
            kdf: "scrypt".into(),
            salt: BASE64.encode(&salt),
            base_nonce: BASE64.encode(nonce),
            created_at: created_at.into(),
        };
        let bytes = if let Some((kind, year)) = extra {
            let mut fields = serde_json::to_value(header)?;
            fields["kind"] = kind.into();
            fields["year"] = year.into();
            serde_json::to_vec(&fields)?
        } else {
            serde_json::to_vec(&header)?
        };
        output.write_all(magic)?;
        output.write_all(&(bytes.len() as u32).to_be_bytes())?;
        output.write_all(&bytes)?;
        let crypto = StreamCipher::new(passphrase, &salt, &nonce, bytes)?;
        Ok(StreamWriter {
            output,
            crypto,
            pending: Vec::with_capacity(CHUNK_BYTES),
        })
    }

    pub fn validate_backup_archive_path(path: &str) -> CoreResult<()> {
        if matches!(path, DATABASE_ENTRY | MANIFEST_ENTRY) {
            return Ok(());
        }
        managed_parts(path).map(|_| ())
    }

    fn check_local(path: &Path) -> CoreResult<()> {
        #[cfg(windows)]
        for component in path.ancestors().filter(|path| path.has_root()) {
            match crate::rules::loader::validate_local_path(component) {
                Err(CoreError::Io(error)) if error.kind() == io::ErrorKind::NotFound => continue,
                other => return other,
            }
        }
        #[cfg(not(windows))]
        let _ = path;
        Ok(())
    }

    pub(super) fn local_file(path: &Path) -> CoreResult<PathBuf> {
        let path = std::path::absolute(path)?;
        check_local(&path)?;
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(invalid("backup path must point to a local regular file"));
        }
        Ok(fs::canonicalize(path)?)
    }

    fn sync_directory(path: &Path) -> CoreResult<()> {
        #[cfg(unix)]
        File::open(path)?.sync_all()?;
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    fn local_dir(path: &Path) -> CoreResult<PathBuf> {
        let path = std::path::absolute(path)?;
        check_local(&path)?;
        let missing: Vec<_> = path.ancestors().take_while(|path| !path.exists()).collect();
        fs::create_dir_all(&path)?;
        for directory in missing.into_iter().rev() {
            if let Some(parent) = directory.parent() {
                sync_directory(parent)?;
            }
        }
        Ok(fs::canonicalize(path)?)
    }

    fn private_tempdir() -> CoreResult<TempDir> {
        let parent = std::path::absolute(std::env::temp_dir())?;
        check_local(&parent)?;
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        builder.prefix("free-worker-backup-");
        Ok(builder.tempdir_in(parent)?)
    }

    struct HashReader<R> {
        input: R,
        digest: Sha256,
        size_bytes: u64,
    }

    impl<R> HashReader<R> {
        fn new(input: R) -> Self {
            Self {
                input,
                digest: Sha256::new(),
                size_bytes: 0,
            }
        }

        fn finish(self) -> Fingerprint {
            Fingerprint {
                sha256: hex::encode(self.digest.finalize()),
                size_bytes: self.size_bytes,
            }
        }
    }

    impl<R: Read> Read for HashReader<R> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let len = self.input.read(output)?;
            self.digest.update(&output[..len]);
            self.size_bytes += len as u64;
            Ok(len)
        }
    }

    pub(in crate::services) fn fingerprint(path: &Path) -> CoreResult<Fingerprint> {
        let mut reader = HashReader::new(File::open(path)?);
        io::copy(&mut reader, &mut io::sink())?;
        Ok(reader.finish())
    }

    fn managed_files(conn: &Connection) -> CoreResult<BTreeMap<String, Fingerprint>> {
        let migrated: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('attachments') WHERE name = 'size_bytes')",
            [],
            |row| row.get(0),
        )?;
        let mut attachments = BTreeMap::new();
        if !migrated {
            return Ok(attachments);
        }
        let mut stmt = conn.prepare(
            "SELECT file_path, sha256, size_bytes FROM attachments
             WHERE sha256 IS NOT NULL AND original_filename IS NOT NULL AND size_bytes IS NOT NULL",
        )?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u64>(2)?,
            ))
        })? {
            let (path, sha256, size_bytes) = row?;
            let (_, _, _, digest) = managed_parts(&path)?;
            if sha256 != digest || size_bytes > MAX_ATTACHMENT_BYTES {
                return Err(invalid("invalid managed attachment metadata"));
            }
            let expected = Fingerprint { sha256, size_bytes };
            if attachments
                .insert(path, expected.clone())
                .is_some_and(|old| old != expected)
            {
                return Err(invalid("conflicting managed attachment metadata"));
            }
        }
        Ok(attachments)
    }

    pub(in crate::services) fn append_file<W: Write>(
        archive: &mut tar::Builder<W>,
        archive_name: &str,
        path: &Path,
        expected: &Fingerprint,
    ) -> CoreResult<()> {
        let source = File::open(path)?;
        if source.metadata()?.len() != expected.size_bytes {
            return Err(invalid("file size differs from backup manifest"));
        }
        let mut reader = HashReader::new(source.take(expected.size_bytes));
        archive.append_data(
            &mut entry_header(expected.size_bytes),
            archive_name,
            &mut reader,
        )?;
        if &reader.finish() != expected {
            return Err(invalid("file digest differs from backup manifest"));
        }
        Ok(())
    }

    pub(in crate::services) fn entry_header(size: u64) -> tar::Header {
        let mut header = tar::Header::new_ustar();
        header.set_size(size);
        header.set_mode(0o600);
        header.set_entry_type(tar::EntryType::Regular);
        header
    }

    fn unpack(archive_file: impl Read, passphrase: &str, staging: &Path) -> CoreResult<Manifest> {
        let input = BufReader::new(open_stream(archive_file, passphrase)?);
        let mut archive = tar::Archive::new(GzDecoder::new(input));
        let manifest;
        {
            // Raw entries keep extension records visible so only ordinary files are accepted.
            let mut entries = archive.entries()?.raw(true);
            let mut entry = entries
                .next()
                .ok_or_else(|| invalid("missing backup manifest"))??;
            if entry.path_bytes().as_ref() != MANIFEST_ENTRY.as_bytes()
                || !entry.header().entry_type().is_file()
                || entry.size() > MAX_MANIFEST_BYTES
            {
                return Err(invalid("invalid backup manifest entry"));
            }
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes)?;
            manifest = serde_json::from_slice::<Manifest>(&bytes)?;
            if manifest.version != 2 {
                return Err(invalid("unsupported backup manifest"));
            }
            let mut remaining = BTreeMap::new();
            remaining.insert(DATABASE_ENTRY, &manifest.database);
            for (path, spec) in &manifest.attachments {
                let (_, _, _, digest) = managed_parts(path)?;
                if spec.sha256 != digest || spec.size_bytes > MAX_ATTACHMENT_BYTES {
                    return Err(invalid("invalid attachment manifest entry"));
                }
                remaining.insert(path.as_str(), spec);
            }
            for entry in entries {
                let entry = entry?;
                let name = entry.path_bytes();
                let name =
                    std::str::from_utf8(&name).map_err(|_| invalid("invalid backup entry name"))?;
                validate_backup_archive_path(name)?;
                let expected = remaining
                    .remove(name)
                    .ok_or_else(|| invalid("unexpected or duplicate backup entry"))?;
                let path = staging.join(name);
                if !entry.header().entry_type().is_file() || entry.size() != expected.size_bytes {
                    return Err(invalid("invalid backup entry type or size"));
                }
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut options = OpenOptions::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut file = options.write(true).create_new(true).open(&path)?;
                let mut reader = HashReader::new(entry);
                io::copy(&mut reader, &mut file)?;
                if &reader.finish() != expected {
                    return Err(invalid("backup entry digest mismatch"));
                }
            }
            if !remaining.is_empty() {
                return Err(invalid("missing backup entries"));
            }
        }
        // The iterator consumes the first zero record. Our writer emits exactly two.
        let mut decoder = archive.into_inner();
        let mut terminator = [0u8; 512];
        decoder.read_exact(&mut terminator)?;
        if terminator.iter().any(|byte| *byte != 0) || decoder.read(&mut [0u8; 1])? != 0 {
            return Err(invalid("invalid tar terminator"));
        }
        if !decoder.into_inner().fill_buf()?.is_empty() {
            return Err(invalid("trailing backup data"));
        }
        Ok(manifest)
    }

    fn validate_database(conn: &Connection) -> CoreResult<()> {
        let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if integrity != "ok" {
            return Err(invalid("backup database integrity check failed"));
        }
        if conn
            .prepare("PRAGMA foreign_key_check")?
            .query([])?
            .next()?
            .is_some()
        {
            return Err(invalid("backup database foreign key check failed"));
        }
        Ok(())
    }

    // db::migrate owns the embedded list. Derive the allowlist from it so
    // future Rust-only migrations do not require a second list here.
    fn check_schema(conn: &Connection, reference: &Connection) -> CoreResult<i64> {
        let mut names = conn.prepare("SELECT name FROM schema_migrations")?;
        for name in names.query_map([], |r| r.get::<_, String>(0))? {
            if !reference.query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name=?1)",
                [name?],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(CoreError::conflict(
                    "backup_schema_too_new",
                    "unsupported migration",
                ));
            }
        }
        let mut objects = conn
            .prepare("SELECT type,name,sql FROM sqlite_master WHERE type IN ('trigger','view')")?;
        let mut rows = objects.query([])?;
        while let Some(row) = rows.next()? {
            let sql: String = row.get(2)?;
            let expected: Option<String> = reference
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type=?1 AND name=?2",
                    params![row.get::<_, String>(0)?, row.get::<_, String>(1)?],
                    |r| r.get(0),
                )
                .optional()?;
            if expected.is_none_or(|v| v.replace("\r\n", "\n") != sql.replace("\r\n", "\n")) {
                return Err(invalid("unexpected trigger or view"));
            }
        }
        Ok(reference.query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))?)
    }

    struct StagedBackup {
        sha256: String,
        migrations: i64,
        directory: TempDir,
        manifest: Option<Manifest>,
    }

    impl StagedBackup {
        fn database_path(&self) -> PathBuf {
            self.directory.path().join(DATABASE_ENTRY)
        }

        fn open(file: &Path, passphrase: &str) -> CoreResult<Self> {
            Self::open_checked(file, passphrase, None)
        }

        fn open_checked(file: &Path, passphrase: &str, expected: Option<&str>) -> CoreResult<Self> {
            assert_usable_passphrase(passphrase)?;
            let source_error = |e: CoreError| if expected.is_some() { changed() } else { e };
            let path = local_file(file).map_err(source_error)?;
            let mut input = File::open(&path).map_err(|e| source_error(e.into()))?;
            let mut magic = [0u8; 8];
            if let Err(e) = input.read_exact(&mut magic) {
                if expected.is_some_and(|h| fingerprint(&path).ok().is_none_or(|f| f.sha256 != h)) {
                    return Err(changed());
                }
                return Err(e.into());
            }
            let directory = private_tempdir()?;
            let database = directory.path().join(DATABASE_ENTRY);
            // Hash the exact bytes authenticated by GCM, including the original header.
            use std::io::Seek;
            input.rewind()?;
            let mut reader = HashReader::new(input);
            let decoded = (|| -> CoreResult<Option<Manifest>> {
                match &magic {
                    MAGIC => {
                        let mut bytes = Vec::new();
                        reader.read_to_end(&mut bytes)?;
                        let parsed = parse_backup_file(&bytes)?;
                        drop(bytes);
                        write_private_file(&database, &decrypt_backup(&parsed, passphrase)?)?;
                        Ok(None)
                    }
                    MAGIC_V2 => unpack(&mut reader, passphrase, directory.path()).map(Some),
                    _ => Err(invalid("unsupported backup format")),
                }
            })();
            // Even on decoder failure, compare the actual stream, not a reopened path.
            if expected.is_some() && decoded.is_err() {
                io::copy(&mut reader, &mut io::sink()).map_err(|_| changed())?;
            }
            let sha256 = reader.finish().sha256;
            if expected.is_some_and(|hash| hash != sha256) {
                return Err(changed());
            }
            let manifest = decoded?;
            let mut conn = Connection::open(&database)?;
            conn.pragma_update(None, "trusted_schema", "OFF")?;
            validate_database(&conn)?;
            if let Some(spec) = &manifest {
                if managed_files(&conn)? != spec.attachments {
                    return Err(invalid("backup manifest does not match attachment records"));
                }
            }
            let reference = crate::db::bootstrap_in_memory(false)?;
            check_schema(&conn, &reference)?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            migrate(&mut conn)?;
            let migrations = check_schema(&conn, &reference)?;
            validate_database(&conn)?;
            Ok(Self {
                sha256,
                migrations,
                directory,
                manifest,
            })
        }
    }

    pub(super) fn test_backup(file: &Path, passphrase: &str) -> CoreResult<HashMap<String, i64>> {
        let staged = StagedBackup::open(file, passphrase)?;
        let conn = open_db_readonly(&staged.database_path())?;
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        let mut counts = count_main_tables(&conn)?;
        if let Some(manifest) = staged.manifest {
            counts.insert("attachment_files".into(), manifest.attachments.len() as i64);
        }
        Ok(counts)
    }

    pub fn create_backup_v2(
        db_path: &Path,
        passphrase: &str,
        out_dir: &Path,
        options: CreateBackupOptions,
    ) -> CoreResult<BackupHistoryEntry> {
        assert_usable_passphrase(passphrase)?;
        let db_path = local_file(db_path)?;
        let mut conn = open_db(&db_path)?;
        create_from_connection(&mut conn, &db_path, passphrase, out_dir, options, None)
    }

    fn create_from_connection(
        conn: &mut Connection,
        db_path: &Path,
        passphrase: &str,
        out_dir: &Path,
        options: CreateBackupOptions,
        recovery: Option<&StagedBackup>,
    ) -> CoreResult<BackupHistoryEntry> {
        let kind = options.kind.as_deref().unwrap_or("manual");
        if !VALID_KINDS.contains(&kind) {
            return Err(CoreError::validation("invalid kind"));
        }
        if kind == "pre_restore" && fs::symlink_metadata(out_dir).is_ok_and(|m| !m.is_dir()) {
            return Err(invalid("unsafe pre_restore directory"));
        }
        let out_dir = local_dir(out_dir)?;
        let scratch = private_tempdir()?;
        let snapshot = scratch.path().join(DATABASE_ENTRY);
        let snapshot_name = snapshot
            .to_str()
            .ok_or_else(|| invalid("invalid temporary database path"))?;
        write_private_file(&snapshot, &[])?;
        conn.execute("VACUUM main INTO ?1", [snapshot_name])?;
        let snapshot_conn = open_db_readonly(&snapshot)?;
        validate_database(&snapshot_conn)?;
        let attachments = managed_files(&snapshot_conn)?;
        drop(snapshot_conn);
        let manifest = Manifest {
            version: 2,
            database: fingerprint(&snapshot)?,
            attachments,
        };
        let manifest_bytes = serde_json::to_vec(&manifest)?;
        if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(invalid("backup manifest exceeds supported size"));
        }

        let mut output = NamedTempFile::new_in(&out_dir)?;
        let stream = start_stream(output.as_file_mut(), passphrase)?;
        let compressor = GzEncoder::new(stream, Compression::default());
        let mut archive = tar::Builder::new(compressor);
        archive.append_data(
            &mut entry_header(manifest_bytes.len() as u64),
            MANIFEST_ENTRY,
            manifest_bytes.as_slice(),
        )?;
        append_file(&mut archive, DATABASE_ENTRY, &snapshot, &manifest.database)?;
        let data_dir = db_path
            .parent()
            .ok_or_else(|| invalid("invalid database path"))?;
        for (relative, expected) in &manifest.attachments {
            // A missing local blob can be recovered from the authenticated archive
            // before replacement. Never substitute a mismatching or unsafe live file.
            let file = match resolve_confined_attachment_path(data_dir, relative) {
                Err(CoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
                    let Some(staged) = recovery.filter(|s| {
                        s.manifest.as_ref().and_then(|m| m.attachments.get(relative)) == Some(expected)
                    }) else { return Err(e.into()) };
                    resolve_confined_attachment_path(staged.directory.path(), relative)?
                }
                result => result?,
            };
            append_file(&mut archive, relative, &file, expected)?;
        }
        archive.into_inner()?.finish()?.finish()?;
        output.as_file().sync_all()?;
        let spec = fingerprint(output.path())?;
        let mut random = [0; 8];
        rand::thread_rng().fill_bytes(&mut random);
        // Retain the .fwbak suffix so the existing native picker can open both versions.
        let filename = format!(
            "free-worker-{}-{}.sqlite.fwbak",
            now_iso_utc().replace([':', '.'], "-"),
            hex::encode(random)
        );
        let backup_path = out_dir.join(filename);
        output
            .persist_noclobber(&backup_path)
            .map_err(|e| e.error)?;
        let entry = BackupHistoryEntry {
            id: 0,
            file_path: backup_path.to_string_lossy().into_owned(),
            sha256: spec.sha256,
            size_bytes: spec.size_bytes as i64,
            encrypted: true,
            kind: kind.into(),
            note: options.note,
            created_at: now_iso_utc(),
            format_version: 2,
            attachment_count: Some(manifest.attachments.len() as u64),
        };
        let recorded = (|| {
            sync_directory(&out_dir)?;
            if kind == "pre_restore"
                && StagedBackup::open(&backup_path, passphrase)?.sha256 != entry.sha256
            {
                return Err(invalid("pre_restore digest mismatch"));
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let entry = record_history(&tx, &entry)?;
            tx.commit()?;
            Ok(entry)
        })();
        if recorded.is_err() {
            let _ = fs::remove_file(&backup_path);
        } else {
            remember_backup_source(&backup_path, db_path);
        }
        recorded
    }

    fn insert_history(
        conn: &Connection,
        entry: &BackupHistoryEntry,
    ) -> CoreResult<BackupHistoryEntry> {
        conn.execute(
            "INSERT INTO backup_history
             (file_path, sha256, size_bytes, encrypted, kind, note, created_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6)",
            params![
                entry.file_path,
                entry.sha256,
                entry.size_bytes,
                entry.kind,
                entry.note,
                entry.created_at
            ],
        )?;
        let id = conn.last_insert_rowid();
        if let Some(count) = entry.attachment_count {
            set_setting(
                conn,
                &format!("backup_v2:{}", entry.sha256),
                &count.to_string(),
            )?;
        }
        get_backup_history(conn, id)
    }

    fn record_history(conn: &Connection, entry: &BackupHistoryEntry) -> CoreResult<BackupHistoryEntry> {
        let recorded = insert_history(conn, entry)?;
        let id = recorded.id;
        write_audit::<(), _>(
            conn,
            "local_user",
            "create",
            "backup",
            Some(id.to_string()),
            None,
            Some(&recorded),
        )?;
        Ok(recorded)
    }

    #[derive(Default)]
    struct InstalledAttachments {
        created: Vec<PathBuf>,
        committed: bool,
    }

    impl Drop for InstalledAttachments {
        fn drop(&mut self) {
            if !self.committed {
                for path in &self.created {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    impl InstalledAttachments {
        fn install(staged: &StagedBackup, data_dir: &Path) -> CoreResult<Self> {
            let mut installed = Self::default();
            let Some(manifest) = &staged.manifest else {
                return Ok(installed);
            };
            for (relative, expected) in &manifest.attachments {
                let (year, month, filename, _) = managed_parts(relative)?;
                let bucket = checked_bucket(data_dir, year, month, true)?;
                let destination = bucket.join(filename);
                match fs::symlink_metadata(&destination) {
                    Ok(_) => {
                        let existing = resolve_confined_attachment_path(data_dir, relative)?;
                        if &fingerprint(&existing)? != expected {
                            return Err(CoreError::conflict(
                                "attachment_conflict",
                                "restore attachment differs from existing file",
                            ));
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        let mut temp = NamedTempFile::new_in(&bucket)?;
                        io::copy(
                            &mut File::open(staged.directory.path().join(relative))?,
                            temp.as_file_mut(),
                        )?;
                        temp.as_file().sync_all()?;
                        temp.persist_noclobber(&destination).map_err(|e| e.error)?;
                        installed.created.push(destination);
                        // Sync each level in case checked_bucket created a new attachment tree.
                        for directory in bucket
                            .ancestors()
                            .take_while(|path| path.starts_with(data_dir))
                        {
                            sync_directory(directory)?;
                        }
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(installed)
        }
    }

    fn validate_target_sidecars(target: &Path, target_exists: bool) -> CoreResult<()> {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut name = target.as_os_str().to_owned();
            name.push(suffix);
            let sidecar = PathBuf::from(name);
            match fs::symlink_metadata(&sidecar) {
                Ok(metadata) if target_exists && metadata.is_file() => check_local(&sidecar)?,
                Ok(_) => {
                    return Err(CoreError::conflict(
                        "restore_leftover_journal",
                        "復元先に既存のSQLite補助ファイルがあります。別のデータフォルダへ復元してください",
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn open_existing_target(path: &Path) -> CoreResult<Option<Connection>> {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                let path = local_file(path)?;
                validate_target_sidecars(&path, true)?;
                // Keep SQLite's exclusive lock until replacement and attachment publication finish.
                let conn =
                    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
                conn.busy_timeout(std::time::Duration::from_secs(2))?;
                conn.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")?;
                Ok(Some(conn))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                validate_target_sidecars(path, false)?;
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn restore_lock(data_dir: &Path) -> CoreResult<File> {
        let lock_path = data_dir.join(".free-worker-restore.lock");
        check_local(&lock_path)?;
        let lock = crate::db::open_lock_file(&lock_path)?;
        lock.try_lock().map_err(|error| {
            CoreError::conflict(
                "restore_busy",
                format!("cannot acquire restore lock: {error}"),
            )
        })?;
        Ok(lock)
    }

    fn prepare(
        staged: &StagedBackup,
        active: Option<&Connection>,
        pre_restore: Option<&BackupHistoryEntry>,
        file: Option<&Path>,
    ) -> CoreResult<Option<BackupHistoryEntry>> {
        let target_page_size: Option<i64> = active
            .map(|conn| conn.pragma_query_value(None, "page_size", |row| row.get(0)))
            .transpose()?;
        let staged_database = staged.database_path();
        {
            let mut conn = Connection::open(&staged_database)?;
            conn.pragma_update(None, "trusted_schema", "OFF")?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            // SQLite cannot copy pages of a different size into an open WAL destination.
            if let Some(page_size) = target_page_size {
                let stage_page_size: i64 =
                    conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
                if stage_page_size != page_size {
                    conn.pragma_update(None, "journal_mode", "DELETE")?;
                    conn.pragma_update(None, "page_size", page_size)?;
                    conn.execute_batch("VACUUM")?;
                }
            }

            // Seed the staged database first so even a legacy snapshot ends
            // with the restore audit and reconnect is idempotent.
            crate::seed::seed_sources(&mut conn)?;
            crate::rules::loader::seed_bundled_packs(&mut conn)?;
            let tx = conn.transaction()?;
            let recorded = pre_restore
                .map(|entry| record_history(&tx, entry))
                .transpose()?;
            let mut restored = serde_json::json!({
                "formatVersion": if staged.manifest.is_some() { 2 } else { 1 },
                "preRestoreId": recorded.as_ref().map(|entry|entry.id),
                "attachmentCount":staged.manifest.as_ref().map(|m|m.attachments.len())
            });
            if let Some(file) = file {
                restored["backupSha256"] = staged.sha256.clone().into();
                restored["backupFile"] = file.to_string_lossy().into_owned().into();
            }
            write_audit::<(), _>(
                &tx,
                "local_user",
                "restore",
                "backup",
                None,
                None,
                Some(&restored),
            )?;
            tx.commit()?;
            validate_database(&conn)?;
            Ok(recorded)
        }
    }

    pub fn restore_backup_v2(file: &Path, passphrase: &str, target_path: &Path) -> CoreResult<()> {
        let staged = StagedBackup::open(file, passphrase)?;
        let target = std::path::absolute(target_path)?;
        check_local(&target)?;
        let data_dir = local_dir(
            target
                .parent()
                .ok_or_else(|| invalid("invalid restore destination"))?,
        )?;
        let _lock = restore_lock(&data_dir)?;
        let mut active = open_existing_target(&target)?;
        let pre_restore = active
            .as_mut()
            .map(|conn| {
                create_from_connection(
                    conn,
                    &target,
                    passphrase,
                    &data_dir.join("backups"),
                    CreateBackupOptions {
                        kind: Some("pre_restore".into()),
                        note: None,
                    },
                    Some(&staged),
                )
            })
            .transpose()?;

        prepare(&staged, active.as_ref(), pre_restore.as_ref(), Some(file))?;
        let staged_database = staged.database_path();
        let mut installed = InstalledAttachments::install(&staged, &data_dir)?;
        match active.as_mut() {
            Some(conn) => conn.restore(
                DatabaseName::Main,
                &staged_database,
                None::<fn(rusqlite::backup::Progress)>,
            )?,
            None => {
                let mut temp = NamedTempFile::new_in(&data_dir)?;
                io::copy(&mut File::open(staged_database)?, temp.as_file_mut())?;
                temp.as_file().sync_all()?;
                validate_target_sidecars(&target, false)?;
                temp.persist_noclobber(&target).map_err(|e| e.error)?;
                if let Err(error) = sync_directory(&data_dir) {
                    let _ = fs::remove_file(&target);
                    return Err(error);
                }
            }
        }
        installed.committed = true;
        Ok(())
    }

    fn verify_committed(
        conn: &Connection,
        staged: &StagedBackup,
        entry: &BackupHistoryEntry,
        ticketed: bool,
    ) -> CoreResult<HashMap<String, i64>> {
        validate_database(conn)?;
        let verified: bool = conn.query_row(
            "SELECT (SELECT count(*) FROM schema_migrations)=?1
             AND EXISTS(SELECT 1 FROM backup_history WHERE id=?2 AND kind='pre_restore' AND sha256=?3)
             AND EXISTS(SELECT 1 FROM audit_logs WHERE action='restore' AND entity_type='backup'
               AND json_extract(after_json,'$.preRestoreId')=?2 AND json_extract(after_json,'$.backupSha256') IS ?4)",
            params![staged.migrations, entry.id, entry.sha256, (!ticketed).then_some(&staged.sha256)],
            |r| r.get(0),
        )?;
        if !verified {
            return Err(invalid("restore verification failed"));
        }
        count_main_tables(conn)
    }

    pub fn restore_live_database(
        live: &mut Connection,
        db_file: &Path,
        backup_file: &Path,
        passphrase: &str,
    ) -> Result<RestoreOutcome, RestoreFailure> {
        restore_live_database_with_failpoint(
            live,
            db_file,
            backup_file,
            passphrase,
            RestoreFailpoint::None,
        )
    }

    fn failure(stage: &str, cause: CoreError) -> RestoreFailure {
        let code = match &cause {
            CoreError::Conflict { code, .. } => code.as_str(),
            CoreError::Db(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                "restore_busy"
            }
            _ => match stage {
                "stage_backup" => "invalid_backup",
                "pre_restore" => "pre_restore_failed",
                _ => "restore_failed",
            },
        };
        RestoreFailure::new(stage, code)
    }

    #[doc(hidden)]
    pub fn restore_live_database_with_failpoint(
        live: &mut Connection,
        db_file: &Path,
        backup_file: &Path,
        passphrase: &str,
        failpoint: RestoreFailpoint,
    ) -> Result<RestoreOutcome, RestoreFailure> {
        restore_checked(live, db_file, backup_file, passphrase, failpoint, None)
    }

    pub(super) fn restore_checked(
        live: &mut Connection,
        db_file: &Path,
        backup_file: &Path,
        passphrase: &str,
        failpoint: RestoreFailpoint,
        expected: Option<&str>,
    ) -> Result<RestoreOutcome, RestoreFailure> {
        if !backup_file.is_absolute() || assert_usable_passphrase(passphrase).is_err() {
            return Err(RestoreFailure::new("input", "invalid_payload"));
        }
        let source = local_file(backup_file);
        if expected.is_some() && source.as_deref().ok() != Some(backup_file) {
            return Err(RestoreFailure::new("input", "restore_file_changed"));
        }
        if matches!(&source, Err(CoreError::Io(e)) if e.kind() == io::ErrorKind::NotFound) {
            return Err(RestoreFailure::new("input", "backup_not_found"));
        }
        let placeholder = Connection::open_in_memory()
            .map_err(|_| RestoreFailure::new("lock", "restore_failed"))?;
        let mut digest = None;
        let mut lock = None;
        let mut pre_restore = None;
        let mut stage = "stage_backup";
        let mut rollback_failed = false;
        let mut detached = false;
        let result = (|| -> CoreResult<RestoreOutcome> {
            let source = source?;
            let staged = StagedBackup::open_checked(&source, passphrase, expected)
                .inspect_err(|_| {
                    if expected.is_none() {
                        digest = fingerprint(&source).ok().map(|spec| spec.sha256);
                    }
                })?;
            if expected.is_none() {
                digest = Some(staged.sha256.clone());
            }
            stage = "lock";
            let target = local_file(db_file)?;
            let data_dir = target
                .parent()
                .ok_or_else(|| invalid("invalid restore destination"))?;
            lock = Some(restore_lock(data_dir)?);
            validate_target_sidecars(&target, true)?;
            let _ = live.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            drop(std::mem::replace(live, placeholder));
            detached = true;
            let mut active =
                open_existing_target(&target)?.ok_or_else(|| invalid("missing database"))?;

            stage = "pre_restore";
            let entry = create_from_connection(
                &mut active,
                &target,
                passphrase,
                &data_dir.join("backups"),
                CreateBackupOptions {
                    kind: Some("pre_restore".into()),
                    note: None,
                },
                Some(&staged),
            )?;
            pre_restore = Some(entry.clone());
            if failpoint == RestoreFailpoint::AfterPreRestore {
                return Err(CoreError::conflict("restore_failed", "restore interrupted"));
            }

            stage = "prepare";
            // Capture the committed history and create audit too. The encrypted
            // safety archive itself necessarily predates those two records.
            let rollback = NamedTempFile::new_in(staged.directory.path())?;
            active.backup(DatabaseName::Main, rollback.path(), None)?;
            let recorded = prepare(&staged, Some(&active), Some(&entry), expected.is_none().then_some(backup_file))?
                .ok_or_else(|| invalid("missing pre_restore"))?;
            stage = "attachments";
            let mut installed = InstalledAttachments::install(&staged, data_dir)?;
            stage = "commit";
            active.restore(
                DatabaseName::Main,
                staged.database_path(),
                None::<fn(rusqlite::backup::Progress)>,
            )?;

            stage = "verify";
            let verification = verify_committed(&active, &staged, &recorded, expected.is_some());
            let counts = match verification {
                Ok(counts) if failpoint != RestoreFailpoint::AfterCommit => counts,
                _ => {
                    rollback_failed = active
                        .restore(
                            DatabaseName::Main,
                            rollback.path(),
                            None::<fn(rusqlite::backup::Progress)>,
                        )
                        .is_err()
                        || validate_database(&active).is_err();
                    // If recovery is uncertain, retain files the DB may reference.
                    installed.committed = rollback_failed;
                    return Err(invalid("restore verification failed"));
                }
            };
            installed.committed = true;
            Ok(RestoreOutcome {
                restored: true,
                format_version: if staged.manifest.is_some() { 2 } else { 1 },
                backup_sha256: staged.sha256,
                attachment_count: staged.manifest.as_ref().map(|m| m.attachments.len() as u64),
                pre_restore: recorded,
                row_counts: counts,
                integrity_check: "ok".into(),
                migrations: staged.migrations,
                restored_at: now_iso_utc(),
            })
        })();

        if expected.is_some() && stage == "stage_backup"
            && matches!(&result, Err(CoreError::Conflict { code, .. }) if code == "restore_file_changed")
        {
            return Err(RestoreFailure::new("stage_backup", "restore_file_changed"));
        }
        if rollback_failed {
            let mut err = RestoreFailure::new("verify", "restore_rollback_failed");
            err.pre_restore = pre_restore;
            return Err(err);
        }
        // Do not seed on failure: the original may still have an active writer.
        let reconnect = || {
            if failpoint == RestoreFailpoint::Reconnect {
                return Err(invalid("reconnect interrupted"));
            }
            let path = local_file(db_file)?;
            validate_target_sidecars(&path, true)?;
            if result.is_ok() {
                crate::db::bootstrap(db_file, true)
            } else {
                open_db(db_file)
            }
        };
        match reconnect().or_else(|_| reconnect()) {
            Ok(conn) => *live = conn,
            // An invalid sidecar may prevent reopening even though the original handle is still valid.
            Err(CoreError::Conflict { code, .. })
                if !detached && code == "restore_leftover_journal" => {}
            Err(_) => {
                if !detached {
                    if let Ok(empty) = Connection::open_in_memory() {
                        *live = empty;
                    }
                }
                let mut err = RestoreFailure::new("reconnect", "restore_reconnect_failed");
                err.original_preserved = result.is_err();
                err.pre_restore = result.ok().map(|r| r.pre_restore).or(pre_restore);
                return Err(err);
            }
        }
        result.map_err(|cause| {
            let mut err = failure(stage, cause);
            err.pre_restore = pre_restore;
            let audit = serde_json::json!({
                "code": err.error,
                "stage": stage,
                "backupSha256": digest,
                "preRestoreId": err.pre_restore.as_ref().map(|e| e.id),
            });
            // An external SQLite writer can also block the failure audit.
            let _ = live.busy_timeout(std::time::Duration::from_millis(100));
            let _ = write_audit::<(), _>(
                live,
                "local_user",
                "restore_failed",
                "backup",
                None,
                None,
                Some(&audit),
            );
            let _ = live.busy_timeout(std::time::Duration::from_secs(5));
            err
        })
    }
}

pub const RESTORE_TICKET_TTL_MS: i64 = 600_000;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTicket {
    pub ticket: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub expires_at_ms: i64,
}

struct Selection {
    token: String,
    path: PathBuf,
    issued: i64,
    fingerprint: v2::Fingerprint,
}

#[derive(Default)]
pub struct RestoreTicketStore(Mutex<Option<Selection>>);

fn changed() -> CoreError {
    CoreError::conflict(
        "restore_file_changed",
        "選択後にバックアップファイルが変更されました。もう一度選び直してください。",
    )
}

impl RestoreTicketStore {
    pub fn issue(&self, path: &Path, now_ms: i64) -> CoreResult<RestoreTicket> {
        let invalid = || {
            CoreError::validation_coded(
                "restore_file_invalid",
                "バックアップファイルを選択してください。",
            )
        };
        let path = v2::local_file(path).map_err(|_| invalid())?;
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("fwbak"))
        {
            return Err(invalid());
        }
        let fingerprint = v2::fingerprint(&path).map_err(|_| invalid())?;
        let mut bytes = [0; 16];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| CoreError::Internal("復元チケットを発行できません。".into()))?;
        let ticket = RestoreTicket {
            ticket: hex::encode(bytes),
            file_name: path
                .file_name()
                .ok_or_else(invalid)?
                .to_string_lossy()
                .into_owned(),
            size_bytes: fingerprint.size_bytes,
            expires_at_ms: now_ms.saturating_add(RESTORE_TICKET_TTL_MS),
        };
        *self.0.lock().unwrap() = Some(Selection {
            token: ticket.ticket.clone(),
            path,
            issued: now_ms,
            fingerprint,
        });
        Ok(ticket)
    }

    fn consume(&self, ticket: &str, now_ms: i64) -> CoreResult<Selection> {
        let selected = self
            .0
            .lock()
            .unwrap()
            .take_if(|s| s.token == ticket)
            .ok_or_else(|| {
                CoreError::validation_coded(
                    "restore_ticket_invalid",
                    "復元ファイルの選択が無効です。もう一度ファイルを選んでください。",
                )
            })?;
        if !(0..RESTORE_TICKET_TTL_MS).contains(&now_ms.saturating_sub(selected.issued)) {
            return Err(CoreError::validation_coded(
                "restore_ticket_expired",
                "ファイル選択から時間が経過しました。もう一度ファイルを選んでください。",
            ));
        }
        if v2::local_file(&selected.path).ok().as_ref() != Some(&selected.path)
            || v2::fingerprint(&selected.path).ok().as_ref() != Some(&selected.fingerprint)
        {
            return Err(changed());
        }
        Ok(selected)
    }

    pub fn redeem(&self, ticket: &str, now_ms: i64) -> CoreResult<PathBuf> {
        Ok(self.consume(ticket, now_ms)?.path)
    }
}

pub fn restore_with_ticket(
    live: &mut Connection,
    ctx: &crate::router::RouterContext,
    tickets: &RestoreTicketStore,
    body: Option<serde_json::Value>,
    now_ms: i64,
) -> crate::router::ApiResponse {
    use crate::router::ApiResponse;
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Request {
        ticket: String,
        passphrase: String,
        #[serde(default)]
        confirm_overwrite: bool,
    }
    let Ok(input) = serde_json::from_value::<Request>(body.unwrap_or_default()) else {
        return ApiResponse::json(400, RestoreFailure::new("input", "invalid_payload"));
    };
    if !input.confirm_overwrite {
        return ApiResponse::json(
            400,
            RestoreFailure::new("input", "restore_confirmation_required"),
        );
    }
    let selected = match tickets.consume(&input.ticket, now_ms) {
        Ok(selection) => selection,
        Err(e) => return ApiResponse::from_error(e),
    };
    match v2::restore_checked(
        live,
        &ctx.db_file,
        &selected.path,
        &input.passphrase,
        RestoreFailpoint::None,
        Some(&selected.fingerprint.sha256),
    ) {
        Ok(outcome) => ApiResponse::ok(outcome),
        Err(e) if e.error == "restore_file_changed" => ApiResponse::from_error(changed()),
        Err(e) => ApiResponse::json(e.status, e),
    }
}
