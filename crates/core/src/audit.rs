use std::collections::HashMap;

use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::util::csv::serialize_csv;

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
    conn.execute(
        "INSERT INTO audit_logs (actor, action, entity_type, entity_id, before_json, after_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![actor, action, entity_type, entity_id, before_json, after_json],
    )?;
    Ok(())
}

pub fn list_audit(conn: &Connection, filter: &AuditFilter) -> CoreResult<Vec<AuditLogEntry>> {
    let mut conditions: Vec<String> = Vec::new();
    let mut values: Vec<String> = Vec::new();

    if let Some(et) = filter.entity_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        values.push(et.to_string());
        conditions.push(format!("entity_type = ?{}", values.len()));
    }
    if let Some(act) = filter.action.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        values.push(act.to_string());
        conditions.push(format!("action = ?{}", values.len()));
    }
    if let Some(from) = filter.from.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        values.push(from.to_string());
        conditions.push(format!("created_at >= ?{}", values.len()));
    }
    if let Some(to) = filter.to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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
    let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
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
    })?;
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
