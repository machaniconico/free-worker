use std::fs::File;
use std::io::Read;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::Serialize;
use serde_json::{json, Value};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};

use super::canonical::{canonical_json, pack_sha256};
use super::schema::{is_source, valid_key, valid_year, ProvisionalItem, RulePackV1};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const BUNDLED: &[&str] = &[
    include_str!("../../rules/jp-sole-2025-v1.json"),
    include_str!("../../rules/jp-sole-2026-v1.json"),
    include_str!("../../rules/jp-sole-2027-v1.json"),
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackMeta {
    pub id: i64,
    pub pack_id: String,
    pub fiscal_year: i32,
    pub version: String,
    pub schema_version: i64,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub checked_on: String,
    pub source_origin: String,
    pub sha256: String,
    pub is_active: bool,
    pub created_at: String,
}

fn read_meta(row: &Row<'_>) -> rusqlite::Result<PackMeta> {
    Ok(PackMeta {
        id: row.get(0)?,
        pack_id: row.get(1)?,
        fiscal_year: row.get(2)?,
        version: row.get(3)?,
        schema_version: row.get(4)?,
        effective_from: row.get(5)?,
        effective_until: row.get(6)?,
        checked_on: row.get(7)?,
        source_origin: row.get(8)?,
        sha256: row.get(9)?,
        is_active: row.get(10)?,
        created_at: row.get(11)?,
    })
}

pub fn list_packs(conn: &Connection, year: Option<i32>) -> CoreResult<Vec<PackMeta>> {
    if let Some(year) = year {
        valid_year(year)?;
    }
    let mut stmt = conn.prepare(
        "SELECT id, pack_id, fiscal_year, version, schema_version, effective_from, effective_until,
                checked_on, source_origin, sha256, is_active, created_at
         FROM tax_rule_packs WHERE (?1 IS NULL OR fiscal_year = ?1)
         ORDER BY fiscal_year DESC, is_active DESC, id DESC",
    )?;
    let rows = stmt.query_map([year], read_meta)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(super) fn get_pack(conn: &Connection, id: &str) -> CoreResult<PackMeta> {
    if !valid_key(id) {
        return Err(CoreError::validation("パックIDが無効です"));
    }
    conn.query_row(
        "SELECT id, pack_id, fiscal_year, version, schema_version, effective_from, effective_until,
                checked_on, source_origin, sha256, is_active, created_at
         FROM tax_rule_packs WHERE pack_id = ?1",
        [id],
        read_meta,
    )
    .optional()?
    .ok_or_else(|| CoreError::not_found(format!("ルールパック {id} が見つかりません")))
}

pub(super) fn active_pack(conn: &Connection, year: i32) -> CoreResult<PackMeta> {
    conn.query_row(
        "SELECT id, pack_id, fiscal_year, version, schema_version, effective_from, effective_until,
                checked_on, source_origin, sha256, is_active, created_at
         FROM tax_rule_packs WHERE fiscal_year = ?1 AND is_active = 1",
        [year],
        read_meta,
    )
    .optional()?
    .ok_or_else(|| CoreError::not_found(format!("{year} 年分の有効なルールパックがありません")))
}

pub fn validate_pack(value: &Value) -> CoreResult<RulePackV1> {
    if let Some(raw) = value.get("provisional") {
        let invalid = || CoreError::validation("provisional が無効です");
        let items = raw
            .as_array()
            .filter(|a| a.len() <= 32)
            .ok_or_else(invalid)?;
        let mut paths = std::collections::BTreeSet::new();
        for raw in items {
            if !raw.is_object() {
                return Err(invalid());
            }
            let item: ProvisionalItem =
                serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
            if !(1..=250).contains(&item.path.chars().count())
                || item
                    .path
                    .split('.')
                    .try_fold(&value["rules"], |node, key| {
                        node.as_object()?.get(key).filter(|_| !key.is_empty())
                    })
                    .is_none()
                || !paths.insert(item.path)
                || !(1..=200).contains(&item.reason.trim().chars().count())
                || !matches!(
                    item.basis.as_str(),
                    "carry_forward" | "pending_legislation" | "unpublished" | "unverified"
                )
                || raw
                    .get("sourceId")
                    .is_some_and(|v| !v.as_str().is_some_and(is_source))
                || raw.get("reviewAfter").is_some_and(|v| {
                    !v.as_str()
                        .is_some_and(|s| crate::util::dates::validate_exact_iso_date(s).is_ok())
                })
            {
                return Err(invalid());
            }
        }
    }
    let pack = serde_json::from_value::<RulePackV1>(value.clone())?;
    if pack.sha256 != pack_sha256(value)? {
        return Err(CoreError::validation_coded(
            "SHA256_MISMATCH",
            "ルールパックのSHA-256が一致しません",
        ));
    }
    pack.validate()?;
    Ok(pack)
}

pub(crate) fn load_pack_rules(conn: &Connection, meta: &PackMeta) -> CoreResult<Value> {
    Ok(load_pack(conn, meta)?.0)
}

pub(super) fn load_pack(
    conn: &Connection,
    meta: &PackMeta,
) -> CoreResult<(Value, Vec<ProvisionalItem>)> {
    let raw = stored_pack(conn, &meta.pack_id)?;
    let value: Value = serde_json::from_str(&raw)?;
    let pack = validate_pack(&value)?;
    if pack.pack_id != meta.pack_id
        || pack.sha256 != meta.sha256
        || pack.fiscal_year != meta.fiscal_year
    {
        return Err(CoreError::Internal(
            "保存されたルールパックのメタデータが一致しません".into(),
        ));
    }
    Ok((value["rules"].clone(), pack.provisional))
}

fn stored_pack(conn: &Connection, id: &str) -> CoreResult<String> {
    Ok(conn.query_row(
        "SELECT rules_json FROM tax_rule_packs WHERE pack_id = ?1",
        [id],
        |r| r.get(0),
    )?)
}

pub fn seed_bundled_packs(conn: &mut Connection) -> CoreResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for text in BUNDLED {
        let value: Value = serde_json::from_str(text)?;
        let pack = validate_pack(&value)?;
        match get_pack(&tx, &pack.pack_id) {
            Ok(existing) => merge_bundled_pack(&tx, &existing, &pack)?,
            Err(CoreError::NotFound(_)) => {
                let active = !has_active_pack(&tx, pack.fiscal_year)?;
                insert_pack(&tx, &value, &pack, "bundled", active, "system", "seed")?;
            }
            Err(e) => return Err(e),
        }
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn has_active_pack(conn: &Connection, year: i32) -> CoreResult<bool> {
    match active_pack(conn, year) {
        Ok(_) => Ok(true),
        Err(CoreError::NotFound(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn merge_bundled_pack(
    tx: &Transaction<'_>,
    existing: &PackMeta,
    bundled: &RulePackV1,
) -> CoreResult<()> {
    load_pack_rules(tx, existing)?;
    if existing.sha256 != bundled.sha256 {
        let details = json!({
            "packId": existing.pack_id,
            "sha256": existing.sha256,
            "bundledSha256": bundled.sha256,
            "fiscalYear": bundled.fiscal_year,
        });
        let recorded: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM audit_logs
             WHERE action = 'seed_conflict' AND entity_type = 'tax_rule_pack'
               AND entity_id = ?1 AND after_json = ?2)",
            params![existing.pack_id, serde_json::to_string(&details)?],
            |r| r.get(0),
        )?;
        if !recorded {
            write_audit(
                tx,
                "system",
                "seed_conflict",
                "tax_rule_pack",
                Some(existing.pack_id.clone()),
                None::<&()>,
                Some(&details),
            )?;
        }
        return Ok(());
    }
    if existing.source_origin == "imported" {
        let active = existing.is_active || !has_active_pack(tx, bundled.fiscal_year)?;
        tx.execute(
            "UPDATE tax_rule_packs SET source_origin = 'bundled', is_active = ?1 WHERE pack_id = ?2",
            params![active, existing.pack_id],
        )?;
        let row = get_pack(tx, &existing.pack_id)?;
        write_audit(
            tx,
            "system",
            "seed",
            "tax_rule_pack",
            Some(existing.pack_id.clone()),
            Some(existing),
            Some(&row),
        )?;
    }
    Ok(())
}

fn insert_pack(
    tx: &Transaction<'_>,
    value: &Value,
    pack: &RulePackV1,
    origin: &str,
    active: bool,
    actor: &str,
    action: &str,
) -> CoreResult<PackMeta> {
    tx.execute(
        "INSERT INTO tax_rule_packs (pack_id, fiscal_year, version, schema_version, effective_from,
            effective_until, checked_on, source_origin, sha256, rules_json, is_active)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            pack.pack_id,
            pack.fiscal_year,
            pack.version,
            pack.schema_version,
            pack.effective_from,
            pack.effective_until,
            pack.checked_on,
            origin,
            pack.sha256,
            canonical_json(value)?,
            active
        ],
    )?;
    let row = get_pack(tx, &pack.pack_id)?;
    write_audit(
        tx,
        actor,
        action,
        "tax_rule_pack",
        Some(row.pack_id.clone()),
        None::<&()>,
        Some(&row),
    )?;
    Ok(row)
}

pub fn import_pack(
    conn: &mut Connection,
    value: Value,
    actor: &str,
) -> CoreResult<(PackMeta, bool)> {
    if serde_json::to_vec(&value)?.len() > MAX_BYTES {
        return Err(CoreError::validation(
            "ルールパックは2 MiB以下にしてください",
        ));
    }
    let pack = validate_pack(&value)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match get_pack(&tx, &pack.pack_id) {
        Ok(existing) if existing.sha256 == pack.sha256 => Ok((existing, false)),
        Ok(_) => Err(CoreError::conflict(
            "rule_pack_id_conflict",
            "同じIDの別内容のルールパックが存在します",
        )),
        Err(CoreError::NotFound(_)) => {
            let row = insert_pack(&tx, &value, &pack, "imported", false, actor, "import")?;
            tx.commit()?;
            Ok((row, true))
        }
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
pub(crate) fn validate_local_path(path: &Path) -> CoreResult<()> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};

    #[link(name = "kernel32")]
    extern "system" {
        #[link_name = "GetDriveTypeW"]
        fn get_drive_type_w(root: *const u16) -> u32;
    }

    let local_path_error = || {
        CoreError::validation(
            "共有、クラウド管理、リンクを含まないローカルドライブのパスを選択してください",
        )
    };
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(local_path_error());
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(local_path_error());
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return Err(local_path_error()),
    };
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root は GetDriveTypeW が要求する終端NUL付きの絶対ドライブルート。
    let drive_type = unsafe { get_drive_type_w(root.as_ptr()) };
    if !matches!(drive_type, 2 | 3 | 5 | 6) {
        return Err(local_path_error());
    }

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let components = path.ancestors().collect::<Vec<_>>();
    for component in components.into_iter().rev() {
        if !component.has_root() {
            continue;
        }
        if std::fs::symlink_metadata(component)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(local_path_error());
        }
    }
    Ok(())
}

fn read_pack_file(path: &Path) -> CoreResult<Value> {
    if !path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return Err(CoreError::validation(
            "拡張子が .json のファイルを選択してください",
        ));
    }
    #[cfg(windows)]
    validate_local_path(path)?;
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(CoreError::validation("通常ファイルを選択してください"));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(CoreError::validation("通常ファイルを選択してください"));
    }
    let mut limited = file.take((MAX_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(CoreError::validation(
            "ルールパックは2 MiB以下にしてください",
        ));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn import_pack_file(
    conn: &mut Connection,
    path: &Path,
    actor: &str,
) -> CoreResult<(PackMeta, bool)> {
    import_pack(conn, read_pack_file(path)?, actor)
}

pub fn activate_pack(conn: &mut Connection, id: &str, actor: &str) -> CoreResult<PackMeta> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let selected = get_pack(&tx, id)?;
    if selected.is_active {
        return Ok(selected);
    }
    let previous = match active_pack(&tx, selected.fiscal_year) {
        Ok(previous) => Some(previous),
        Err(CoreError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };
    super::resolver::validate_pack_overrides(&tx, &selected)?;
    tx.execute(
        "UPDATE tax_rule_packs SET is_active = 0 WHERE fiscal_year = ?1 AND is_active = 1",
        [selected.fiscal_year],
    )?;
    tx.execute(
        "UPDATE tax_rule_packs SET is_active = 1 WHERE pack_id = ?1",
        [id],
    )?;
    let row = get_pack(&tx, id)?;
    write_audit(
        &tx,
        actor,
        "activate",
        "tax_rule_pack",
        Some(id.into()),
        previous.as_ref(),
        Some(&row),
    )?;
    tx.commit()?;
    Ok(row)
}

pub fn delete_pack(conn: &mut Connection, id: &str, actor: &str) -> CoreResult<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = get_pack(&tx, id)?;
    if row.is_active || row.source_origin == "bundled" {
        return Err(CoreError::conflict(
            "rule_pack_protected",
            "有効または同梱のルールパックは削除できません",
        ));
    }
    let referenced: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM fiscal_year_snapshots WHERE rule_pack_id = ?1)",
        [id],
        |row| row.get(0),
    )?;
    if referenced {
        return Err(CoreError::conflict(
            "rule_pack_in_use",
            "申告スナップショットが参照しているルールパックは削除できません",
        ));
    }
    let before = json!({ "pack": row, "backup": stored_pack(&tx, id)? });
    write_audit(
        &tx,
        actor,
        "delete",
        "tax_rule_pack",
        Some(id.into()),
        Some(&before),
        None::<&()>,
    )?;
    tx.execute("DELETE FROM tax_rule_packs WHERE pack_id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}
