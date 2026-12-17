use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::dates::{due_status, DueStatus};
use crate::util::validate::{deserialize_patch, nullable_text, require_text_coded};

const ENTITY_TYPE: &str = "obligation";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Obligation {
    pub id: i64,
    pub category: String,
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<String>,
    pub recurrence: Option<String>,
    pub status: String,
    pub source_id: Option<String>,
    pub evidence_attachment_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObligationWithDueStatus {
    #[serde(flatten)]
    pub obligation: Obligation,
    pub due_status: DueStatus,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateObligationInput {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<String>,
    pub recurrence: Option<String>,
    pub status: Option<String>,
    pub source_id: Option<String>,
    pub evidence_attachment_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateObligationInput {
    pub category: Option<String>,
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub due_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub recurrence: Option<Option<String>>,
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub source_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub evidence_attachment_id: Option<Option<i64>>,
}

pub fn create_obligation(
    conn: &mut Connection,
    input: CreateObligationInput,
    actor: &str,
) -> CoreResult<Obligation> {
    let category = require_text_coded(Some(&input.category), "category", "category_required")?;
    let title = require_text_coded(Some(&input.title), "title", "title_required")?;
    let description = nullable_text(input.description.as_deref());
    let due_date = nullable_text(input.due_date.as_deref());
    let recurrence = nullable_text(input.recurrence.as_deref());
    let status = nullable_text(input.status.as_deref()).unwrap_or_else(|| "未着手".to_string());
    let source_id = nullable_text(input.source_id.as_deref());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO obligations
          (category, title, description, due_date, recurrence, status, source_id, evidence_attachment_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            category,
            title,
            description,
            due_date,
            recurrence,
            status,
            source_id,
            input.evidence_attachment_id
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_obligation(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("obligation not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        ENTITY_TYPE,
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn get_obligation(conn: &Connection, id: i64) -> CoreResult<Option<Obligation>> {
    conn.query_row(
        "SELECT id, category, title, description, due_date, recurrence, status, source_id, evidence_attachment_id, created_at
         FROM obligations WHERE id = ?1",
        [id],
        map_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn list_obligations(conn: &Connection) -> CoreResult<Vec<Obligation>> {
    let mut stmt = conn.prepare(
        "SELECT id, category, title, description, due_date, recurrence, status, source_id, evidence_attachment_id, created_at
         FROM obligations ORDER BY due_date IS NULL, due_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], map_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_with_due_status(
    conn: &Connection,
    today: &str,
) -> CoreResult<Vec<ObligationWithDueStatus>> {
    let items = list_obligations(conn)?;
    let mut out = Vec::with_capacity(items.len());
    for ob in items {
        let ds = due_status(ob.due_date.as_deref(), today, 14)?;
        out.push(ObligationWithDueStatus {
            obligation: ob,
            due_status: ds,
        });
    }
    Ok(out)
}

pub fn update_obligation(
    conn: &mut Connection,
    id: i64,
    input: UpdateObligationInput,
    actor: &str,
) -> CoreResult<Obligation> {
    let before = get_obligation(conn, id)?
        .ok_or_else(|| CoreError::not_found(format!("obligation not found: {id}")))?;

    let category = match input.category {
        Some(v) => require_text_coded(Some(&v), "category", "category_required")?,
        None => before.category.clone(),
    };
    let title = match input.title {
        Some(v) => require_text_coded(Some(&v), "title", "title_required")?,
        None => before.title.clone(),
    };
    let description = match input.description {
        Some(v) => nullable_text(v.as_deref()),
        None => before.description.clone(),
    };
    let due_date = match input.due_date {
        Some(v) => nullable_text(v.as_deref()),
        None => before.due_date.clone(),
    };
    let recurrence = match input.recurrence {
        Some(v) => nullable_text(v.as_deref()),
        None => before.recurrence.clone(),
    };
    let status = match input.status {
        Some(v) => require_text_coded(Some(&v), "status", "status_required")?,
        None => before.status.clone(),
    };
    let source_id = match input.source_id {
        Some(v) => nullable_text(v.as_deref()),
        None => before.source_id.clone(),
    };
    let evidence_attachment_id = match input.evidence_attachment_id {
        Some(v) => v,
        None => before.evidence_attachment_id,
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE obligations SET
           category = ?1, title = ?2, description = ?3, due_date = ?4,
           recurrence = ?5, status = ?6, source_id = ?7, evidence_attachment_id = ?8
         WHERE id = ?9",
        params![
            category,
            title,
            description,
            due_date,
            recurrence,
            status,
            source_id,
            evidence_attachment_id,
            id
        ],
    )?;
    let after = get_obligation(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("obligation not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        ENTITY_TYPE,
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(after)
}

pub fn update_obligation_status(
    conn: &mut Connection,
    id: i64,
    status: &str,
    actor: &str,
) -> CoreResult<Obligation> {
    update_obligation(
        conn,
        id,
        UpdateObligationInput {
            status: Some(status.to_string()),
            ..Default::default()
        },
        actor,
    )
}

pub fn delete_obligation(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<()> {
    let before = get_obligation(conn, id)?
        .ok_or_else(|| CoreError::not_found(format!("obligation not found: {id}")))?;
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ENTITY_TYPE,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM obligations WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(())
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Obligation> {
    Ok(Obligation {
        id: row.get(0)?,
        category: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        due_date: row.get(4)?,
        recurrence: row.get(5)?,
        status: row.get(6)?,
        source_id: row.get(7)?,
        evidence_attachment_id: row.get(8)?,
        created_at: row.get(9)?,
    })
}

pub(super) fn is_closed(status: &str) -> bool {
    matches!(
        status,
        "done" | "skipped" | "cancelled" | "完了" | "対応済み" | "取消"
    )
}
