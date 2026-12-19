use std::collections::HashMap;

use rusqlite::{
    params, params_from_iter, Connection, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::util::csv::serialize_csv;
use crate::util::hash;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub entity_type: String,
    pub entity_id: Option<String>,
    pub before_json: Option<String>,
    pub after_json: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditFilter {
    pub entity_type: Option<String>,
    pub action: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

const CSV_COLUMNS: &[&str] = &[
    "id",
    "createdAt",
    "actor",
    "action",
    "entityType",
    "entityId",
    "beforeJson",
    "afterJson",
];

pub fn write_audit<B: Serialize, A: Serialize>(
    conn: &Connection,
    actor: &str,
    action: &str,
    entity_type: &str,
    entity_id: Option<String>,
    before: Option<&B>,
    after: Option<&A>,
) -> CoreResult<()> {
    let before_json = match before {
        Some(v) => Some(serde_json::to_string(v)?),
        None => None,
    };
    let after_json = match after {
        Some(v) => Some(serde_json::to_string(v)?),
        None => None,
    };
    let tx = conn
        .is_autocommit()
        .then(|| Transaction::new_unchecked(conn, TransactionBehavior::Immediate))
        .transpose()?;
    let mut anchor = read_anchor(conn)?;
    if anchor.hash.is_none() {
        seal_anchor(conn)?;
        anchor = read_anchor(conn)?;
    }
    let last: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT id,entry_hash FROM audit_logs ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (last_id, last_hash) = last.unwrap_or_default();
    let id = last_id
        .max(anchor.last_id)
        .checked_add(1)
        .ok_or_else(|| crate::error::CoreError::Internal("audit id overflow".into()))?;
    let prev = if last_id <= anchor.last_id {
        anchor.hash.unwrap_or_default()
    } else {
        last_hash.unwrap_or_else(|| format!("unchained:{last_id}"))
    };
    let created_at = conn.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    let row = AuditLogEntry {
        id,
        created_at,
        actor: actor.into(),
        action: action.into(),
        entity_type: entity_type.into(),
        entity_id,
        before_json,
        after_json,
    };
    let hash = entry_hash(&row, &prev)?;
    conn.execute(
        "INSERT INTO audit_logs(id,created_at,actor,action,entity_type,entity_id,before_json,after_json,prev_hash,entry_hash)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![id,row.created_at,actor,action,entity_type,row.entity_id,row.before_json,row.after_json,prev,hash],
    )?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(())
}

pub fn list_audit(conn: &Connection, filter: &AuditFilter) -> CoreResult<Vec<AuditLogEntry>> {
    let mut conditions: Vec<String> = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if let Some(et) = filter
        .entity_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        values.push(et.to_string());
        conditions.push(format!("entity_type = ?{}", values.len()));
    }
    if let Some(act) = filter
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        values.push(act.to_string());
        conditions.push(format!("action = ?{}", values.len()));
    }
    if let Some(from) = filter
        .from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        values.push(from.to_string());
        conditions.push(format!("created_at >= ?{}", values.len()));
    }
    if let Some(to) = filter
        .to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        values.push(to.to_string());
        conditions.push(format!("created_at <= ?{}", values.len()));
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    };
    let sql = format!(
        "SELECT id, actor, action, entity_type, entity_id, before_json, after_json, created_at
         FROM audit_logs{}
         ORDER BY created_at DESC, id DESC",
        where_clause
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), audit_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn export_audit_csv(conn: &Connection, filter: &AuditFilter) -> CoreResult<String> {
    let entries = list_audit(conn, filter)?;
    let rows: Vec<HashMap<String, String>> = entries
        .into_iter()
        .map(|e| {
            let mut m = HashMap::new();
            m.insert("id".into(), e.id.to_string());
            m.insert("createdAt".into(), e.created_at);
            m.insert("actor".into(), e.actor);
            m.insert("action".into(), e.action);
            m.insert("entityType".into(), e.entity_type);
            m.insert("entityId".into(), e.entity_id.unwrap_or_default());
            m.insert("beforeJson".into(), e.before_json.unwrap_or_default());
            m.insert("afterJson".into(), e.after_json.unwrap_or_default());
            m
        })
        .collect();
    Ok(serialize_csv(&rows, Some(CSV_COLUMNS), false))
}

fn audit_row(row: &rusqlite::Row) -> rusqlite::Result<AuditLogEntry> {
    Ok(AuditLogEntry {
        id: row.get(0)?,
        actor: row.get(1)?,
        action: row.get(2)?,
        entity_type: row.get(3)?,
        entity_id: row.get(4)?,
        before_json: row.get(5)?,
        after_json: row.get(6)?,
        created_at: row.get(7)?,
    })
}
fn entry_hash(r: &AuditLogEntry, prev: &str) -> CoreResult<String> {
    hash(&(
        "FWAUD1",
        r.id,
        &r.created_at,
        &r.actor,
        &r.action,
        &r.entity_type,
        &r.entity_id,
        &r.before_json,
        &r.after_json,
        prev,
    ))
}

#[derive(Default)]
struct Anchor {
    last_id: i64,
    count: i64,
    hash: Option<String>,
    at: Option<String>,
}
fn read_anchor(conn: &Connection) -> CoreResult<Anchor> {
    Ok(conn
        .query_row(
            "SELECT anchor_last_id, anchor_row_count, anchor_hash, anchored_at
         FROM audit_chain_anchor WHERE id=1",
            [],
            |r| {
                Ok(Anchor {
                    last_id: r.get(0)?,
                    count: r.get(1)?,
                    hash: r.get(2)?,
                    at: r.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn legacy(conn: &Connection, a: &Anchor) -> CoreResult<(i64, i64, String)> {
    let mut stmt = conn.prepare(
        "SELECT id, actor, action, entity_type, entity_id, before_json, after_json, created_at
         FROM audit_logs WHERE id<=?1 ORDER BY id",
    )?;
    let mut digest = Sha256::new();
    let (mut count, mut last) = (0, 0);
    for r in stmt.query_map([a.last_id], audit_row)? {
        let r = r?;
        count += 1;
        last = r.id;
        digest.update(serde_json::to_vec(&(
            r.id,
            r.created_at,
            r.actor,
            r.action,
            r.entity_type,
            r.entity_id,
            r.before_json,
            r.after_json,
        ))?);
        digest.update(b"\n");
    }
    Ok((
        count,
        last,
        hash(&(
            "FWAUD1-ANCHOR",
            a.last_id,
            a.count,
            hex::encode(digest.finalize()),
        ))?,
    ))
}
pub fn seal_anchor(conn: &Connection) -> CoreResult<()> {
    let a = read_anchor(conn)?;
    if a.at.is_some() && a.hash.is_none() {
        let (_, _, digest) = legacy(conn, &a)?;
        conn.execute(
            "UPDATE audit_chain_anchor SET anchor_hash=?1 WHERE id=1 AND anchor_hash IS NULL",
            [digest],
        )?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditVerifyReport {
    pub ok: bool,
    pub status: &'static str,
    pub anchor: Value,
    pub legacy_count: i64,
    pub chained_count: i64,
    pub head_id: i64,
    pub head_hash: Option<String>,
    pub break_count: i64,
    pub first_break: Option<Value>,
    pub checked_at: String,
    pub limitations: [&'static str; 1],
}

pub fn verify_chain(
    conn: &Connection,
    expected_head: Option<(i64, &str)>,
) -> CoreResult<AuditVerifyReport> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let a = read_anchor(conn)?;
    let (legacy_count, last, computed) = legacy(conn, &a)?;
    let mut first_break = None;
    let mut break_count = 0;
    let mut record = |kind: &str, id: Option<i64>| {
        break_count += 1;
        first_break.get_or_insert_with(|| json!({"kind":kind,"id":id}));
    };
    if a.hash.is_none() {
        record("anchor_unsealed", None);
    }
    if legacy_count != a.count
        || last != a.last_id
        || a.hash.as_ref().is_some_and(|h| *h != computed)
    {
        record("legacy_modified", None);
    }
    let mut head_id = a.last_id;
    let mut head_hash = a.hash.clone();
    let mut expected = a.hash.clone();
    let mut chained_count = 0;
    let mut found = expected_head.is_none();
    let mut stmt = conn.prepare(
        "SELECT id, actor, action, entity_type, entity_id, before_json, after_json, created_at,
                prev_hash, entry_hash FROM audit_logs WHERE id>?1 ORDER BY id",
    )?;
    let mut rows = stmt.query([a.last_id])?;
    while let Some(row) = rows.next()? {
        let r = audit_row(row)?;
        let (Some(prev), Some(entry)) = (
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
        ) else {
            record("unchained_row", Some(r.id));
            expected = Some(format!("unchained:{}", r.id));
            continue;
        };
        if expected.as_ref() != Some(&prev) {
            record("prev_hash_mismatch", Some(r.id));
        } else if entry != entry_hash(&r, &prev)? {
            record("entry_hash_mismatch", Some(r.id));
        }
        found |= expected_head.is_some_and(|(id, h)| id == r.id && entry.eq_ignore_ascii_case(h));
        head_id = r.id;
        head_hash = Some(entry.clone());
        expected = Some(entry);
        chained_count += 1;
    }
    if !found {
        record("expected_head_missing", None);
    }
    let ok = break_count == 0;
    Ok(AuditVerifyReport {
        ok,
        status: if ok { "ok" } else { "broken" },
        anchor: json!({"lastId":a.last_id,"rowCount":a.count,"anchoredAt":a.at,"sealed":a.hash.is_some()}),
        legacy_count,
        chained_count,
        head_id,
        head_hash,
        break_count,
        first_break,
        checked_at: crate::util::dates::now_iso_utc(),
        limitations: ["tail_truncation_requires_expected_head"],
    })
}
