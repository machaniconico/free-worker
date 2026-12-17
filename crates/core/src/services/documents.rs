use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::validate::{deserialize_patch, nullable_text, require_text};

const ENTITY: &str = "document_version";
pub const DOCUMENT_TYPES: &[&str] = &[
    "tokushoho",
    "terms",
    "privacy",
    "contract_template",
    "license",
    "other",
];
const DOCUMENT_STATES: &[&str] = &["draft", "published", "archived"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentVersion {
    pub id: i64,
    pub doc_type: String,
    pub title: String,
    pub version_label: String,
    pub body: String,
    pub state: String,
    pub effective_date: Option<String>,
    pub next_review_date: Option<String>,
    pub source_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDocumentVersionInput {
    pub doc_type: String,
    pub title: String,
    pub version_label: String,
    pub body: String,
    pub state: Option<String>,
    pub effective_date: Option<String>,
    pub next_review_date: Option<String>,
    pub source_id: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDocumentVersionInput {
    pub doc_type: Option<String>,
    pub title: Option<String>,
    pub version_label: Option<String>,
    pub body: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub state: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub effective_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub next_review_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub source_id: Option<Option<String>>,
}

#[derive(Serialize)]
struct PublishBefore<'a> {
    target: &'a DocumentVersion,
    archived: &'a [DocumentVersion],
}

pub fn list_document_versions(conn: &Connection) -> CoreResult<Vec<DocumentVersion>> {
    let mut stmt = conn.prepare(
        "SELECT id, doc_type, title, version_label, body, state, effective_date, next_review_date, source_id, created_at
         FROM document_versions ORDER BY doc_type ASC, created_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([], map_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_document_versions_by_type(
    conn: &Connection,
    doc_type: &str,
) -> CoreResult<Vec<DocumentVersion>> {
    parse_doc_type(doc_type)?;
    let mut stmt = conn.prepare(
        "SELECT id, doc_type, title, version_label, body, state, effective_date, next_review_date, source_id, created_at
         FROM document_versions WHERE doc_type = ?1 ORDER BY created_at DESC, id DESC",
    )?;
    let rows = stmt.query_map([doc_type], map_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_document_version(conn: &Connection, id: i64) -> CoreResult<Option<DocumentVersion>> {
    conn.query_row(
        "SELECT id, doc_type, title, version_label, body, state, effective_date, next_review_date, source_id, created_at
         FROM document_versions WHERE id = ?1",
        [id],
        map_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_document_version(
    conn: &mut Connection,
    input: CreateDocumentVersionInput,
    actor: &str,
) -> CoreResult<DocumentVersion> {
    let doc_type = parse_doc_type(&input.doc_type)?;
    let title = require_text(Some(&input.title), "title")?;
    let version_label = require_text(Some(&input.version_label), "versionLabel")?;
    let body = require_text(Some(&input.body), "body")?;
    let state = match input.state.as_deref() {
        None => "draft".to_string(),
        Some(s) => parse_doc_state(s)?,
    };
    let effective_date = nullable_text(input.effective_date.as_deref());
    let next_review_date = nullable_text(input.next_review_date.as_deref());
    let source_id = nullable_text(input.source_id.as_deref());

    let tx = conn.transaction()?;
    if state == "published" {
        archive_published_for_type(&tx, &doc_type, None)?;
    }
    tx.execute(
        "INSERT INTO document_versions
          (doc_type, title, version_label, body, state, effective_date, next_review_date, source_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            doc_type,
            title,
            version_label,
            body,
            state,
            effective_date,
            next_review_date,
            source_id
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_document_version(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("document version not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        ENTITY,
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_document_version(
    conn: &mut Connection,
    id: i64,
    input: UpdateDocumentVersionInput,
    actor: &str,
) -> CoreResult<Option<DocumentVersion>> {
    let Some(before) = get_document_version(conn, id)? else {
        return Ok(None);
    };
    let doc_type = match input.doc_type {
        Some(v) => parse_doc_type(&v)?,
        None => before.doc_type.clone(),
    };
    let title = match input.title {
        Some(v) => require_text(Some(&v), "title")?,
        None => before.title.clone(),
    };
    let version_label = match input.version_label {
        Some(v) => require_text(Some(&v), "versionLabel")?,
        None => before.version_label.clone(),
    };
    let body = match input.body {
        Some(v) => require_text(Some(&v), "body")?,
        None => before.body.clone(),
    };
    let state = match input.state {
        Some(Some(v)) => parse_doc_state(&v)?,
        Some(None) => "draft".to_string(),
        None => before.state.clone(),
    };
    let effective_date = match input.effective_date {
        Some(v) => nullable_text(v.as_deref()),
        None => before.effective_date.clone(),
    };
    let next_review_date = match input.next_review_date {
        Some(v) => nullable_text(v.as_deref()),
        None => before.next_review_date.clone(),
    };
    let source_id = match input.source_id {
        Some(v) => nullable_text(v.as_deref()),
        None => before.source_id.clone(),
    };

    let tx = conn.transaction()?;
    if state == "published" {
        archive_published_for_type(&tx, &doc_type, Some(id))?;
    }
    tx.execute(
        "UPDATE document_versions SET
           doc_type = ?1, title = ?2, version_label = ?3, body = ?4, state = ?5,
           effective_date = ?6, next_review_date = ?7, source_id = ?8
         WHERE id = ?9",
        params![
            doc_type,
            title,
            version_label,
            body,
            state,
            effective_date,
            next_review_date,
            source_id,
            id
        ],
    )?;
    let after = get_document_version(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("document version not found: {id}")))?;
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

pub fn publish_document_version(
    conn: &mut Connection,
    id: i64,
    actor: &str,
) -> CoreResult<Option<DocumentVersion>> {
    let Some(before) = get_document_version(conn, id)? else {
        return Ok(None);
    };
    if before.state == "published" {
        return Ok(Some(before));
    }
    let tx = conn.transaction()?;
    let archived = archive_published_for_type(&tx, &before.doc_type, Some(id))?;
    tx.execute(
        "UPDATE document_versions SET state = 'published' WHERE id = ?1",
        [id],
    )?;
    let after = get_document_version(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("document version not found: {id}")))?;
    let snap = PublishBefore {
        target: &before,
        archived: &archived,
    };
    write_audit(
        &tx,
        actor,
        "publish",
        ENTITY,
        Some(id.to_string()),
        Some(&snap),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_document_version(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_document_version(conn, id)? else {
        return Ok(false);
    };
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ENTITY,
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM document_versions WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

fn archive_published_for_type(
    conn: &Connection,
    doc_type: &str,
    except_id: Option<i64>,
) -> CoreResult<Vec<DocumentVersion>> {
    let mut stmt = conn.prepare(
        "SELECT id, doc_type, title, version_label, body, state, effective_date, next_review_date, source_id, created_at
         FROM document_versions
         WHERE doc_type = ?1 AND state = 'published' AND (?2 IS NULL OR id <> ?2)
         ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![doc_type, except_id], map_row)?;
    let mut published = Vec::new();
    for r in rows {
        published.push(r?);
    }
    if !published.is_empty() {
        conn.execute(
            "UPDATE document_versions SET state = 'archived'
             WHERE doc_type = ?1 AND state = 'published' AND (?2 IS NULL OR id <> ?2)",
            params![doc_type, except_id],
        )?;
    }
    Ok(published)
}

pub fn parse_doc_type(value: &str) -> CoreResult<String> {
    if !DOCUMENT_TYPES.contains(&value) {
        return Err(CoreError::validation_coded(
            "invalid_doc_type",
            format!("docType must be one of: {}", DOCUMENT_TYPES.join(", ")),
        ));
    }
    Ok(value.to_string())
}

fn parse_doc_state(value: &str) -> CoreResult<String> {
    if !DOCUMENT_STATES.contains(&value) {
        return Err(CoreError::validation(format!(
            "state must be one of: {}",
            DOCUMENT_STATES.join(", ")
        )));
    }
    Ok(value.to_string())
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentVersion> {
    Ok(DocumentVersion {
        id: row.get(0)?,
        doc_type: row.get(1)?,
        title: row.get(2)?,
        version_label: row.get(3)?,
        body: row.get(4)?,
        state: row.get(5)?,
        effective_date: row.get(6)?,
        next_review_date: row.get(7)?,
        source_id: row.get(8)?,
        created_at: row.get(9)?,
    })
}
