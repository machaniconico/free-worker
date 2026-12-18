use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::validate::{
    deserialize_patch, nullable_text, require_positive_int, require_text,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Customer {
    pub id: i64,
    pub display_name: String,
    pub email_hash: Option<String>,
    pub email_encrypted: Option<String>,
    pub notes: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Consent {
    pub id: i64,
    pub customer_id: i64,
    pub consent_type: String,
    pub consented_at: String,
    pub source: Option<String>,
    pub revoked_at: Option<String>,
    pub evidence_attachment_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCustomerInput {
    pub display_name: String,
    pub notes: Option<String>,
    pub email: Option<String>,
    pub email_hash: Option<String>,
    pub email_encrypted: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCustomerInput {
    pub display_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub notes: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub email: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub email_hash: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub email_encrypted: Option<Option<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantConsentInput {
    pub customer_id: i64,
    pub consent_type: String,
    pub consented_at: String,
    pub source: Option<String>,
    pub evidence_attachment_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeConsentInput {
    pub revoked_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeletedCustomerSnapshot {
    #[serde(flatten)]
    customer: Customer,
    consents: Vec<Consent>,
}

pub fn list_customers(conn: &Connection) -> CoreResult<Vec<Customer>> {
    let mut stmt = conn.prepare(
        "SELECT id, display_name, email_hash, email_encrypted, notes, created_at
         FROM customers ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], map_customer)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_customer(conn: &Connection, id: i64) -> CoreResult<Option<Customer>> {
    conn.query_row(
        "SELECT id, display_name, email_hash, email_encrypted, notes, created_at
         FROM customers WHERE id = ?1",
        [id],
        map_customer,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_customer(
    conn: &mut Connection,
    input: CreateCustomerInput,
    actor: &str,
) -> CoreResult<Customer> {
    let display_name = require_text(Some(&input.display_name), "displayName")?;
    let (email_hash, email_encrypted) = if let Some(raw_email) = input.email.as_deref() {
        let email = nullable_text(Some(raw_email));
        (
            email.map(|e| hash_email(&e)),
            nullable_text(input.email_encrypted.as_deref()),
        )
    } else {
        (
            nullable_text(input.email_hash.as_deref()),
            nullable_text(input.email_encrypted.as_deref()),
        )
    };
    let notes = nullable_text(input.notes.as_deref());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO customers (display_name, email_hash, email_encrypted, notes)
         VALUES (?1, ?2, ?3, ?4)",
        params![display_name, email_hash, email_encrypted, notes],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_customer(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("customer not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        "customer",
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_customer(
    conn: &mut Connection,
    id: i64,
    input: UpdateCustomerInput,
    actor: &str,
) -> CoreResult<Option<Customer>> {
    let Some(before) = get_customer(conn, id)? else {
        return Ok(None);
    };
    let display_name = match input.display_name {
        Some(v) => require_text(Some(&v), "displayName")?,
        None => before.display_name.clone(),
    };
    let notes = match input.notes {
        Some(v) => nullable_text(v.as_deref()),
        None => before.notes.clone(),
    };

    let (email_hash, email_encrypted) = if let Some(email_opt) = input.email {
        let h = nullable_text(email_opt.as_deref()).map(|e| hash_email(&e));
        let enc = match input.email_encrypted {
            Some(v) => nullable_text(v.as_deref()),
            None => None,
        };
        (h, enc)
    } else {
        let h = match input.email_hash {
            Some(v) => nullable_text(v.as_deref()),
            None => before.email_hash.clone(),
        };
        let enc = match input.email_encrypted {
            Some(v) => nullable_text(v.as_deref()),
            None => before.email_encrypted.clone(),
        };
        (h, enc)
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE customers SET display_name = ?1, email_hash = ?2, email_encrypted = ?3, notes = ?4
         WHERE id = ?5",
        params![display_name, email_hash, email_encrypted, notes, id],
    )?;
    let after = get_customer(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("customer not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        "customer",
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_customer(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_customer(conn, id)? else {
        return Ok(false);
    };
    let consents = list_consent_history(conn, id)?;
    let snapshot = DeletedCustomerSnapshot {
        customer: before,
        consents,
    };
    let tx = conn.transaction()?;
    super::classification_rules::delete_scoped_rules(&tx, Some(id), None, actor)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        "customer",
        Some(id.to_string()),
        Some(&snapshot),
        None,
    )?;
    tx.execute("DELETE FROM customers WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn grant_consent(
    conn: &mut Connection,
    input: GrantConsentInput,
    actor: &str,
) -> CoreResult<Consent> {
    let customer_id = require_positive_int(input.customer_id, "customerId")?;
    let consent_type = require_text(Some(&input.consent_type), "consentType")?;
    let consented_at = require_text(Some(&input.consented_at), "consentedAt")?;
    let source = nullable_text(input.source.as_deref());
    let evidence = match input.evidence_attachment_id {
        Some(v) => Some(require_positive_int(v, "evidenceAttachmentId")?),
        None => None,
    };
    if get_customer(conn, customer_id)?.is_none() {
        return Err(CoreError::validation(format!(
            "customer not found: {customer_id}"
        )));
    }

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO consents (customer_id, consent_type, consented_at, source, evidence_attachment_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![customer_id, consent_type, consented_at, source, evidence],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_consent(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("consent not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        "consent",
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn revoke_consent(
    conn: &mut Connection,
    customer_id: i64,
    consent_id: i64,
    input: RevokeConsentInput,
    actor: &str,
) -> CoreResult<Option<Consent>> {
    let Some(before) = get_consent(conn, consent_id)? else {
        return Ok(None);
    };
    if before.customer_id != customer_id {
        return Ok(None);
    }
    let revoked_at = require_text(Some(&input.revoked_at), "revokedAt")?;
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE consents SET revoked_at = ?1 WHERE id = ?2",
        params![revoked_at, consent_id],
    )?;
    let after = get_consent(&tx, consent_id)?
        .ok_or_else(|| CoreError::Internal(format!("consent not found: {consent_id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        "consent",
        Some(consent_id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn list_consent_history(conn: &Connection, customer_id: i64) -> CoreResult<Vec<Consent>> {
    let mut stmt = conn.prepare(
        "SELECT id, customer_id, consent_type, consented_at, source, revoked_at, evidence_attachment_id
         FROM consents WHERE customer_id = ?1 ORDER BY consented_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([customer_id], map_consent)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_consent(conn: &Connection, id: i64) -> CoreResult<Option<Consent>> {
    conn.query_row(
        "SELECT id, customer_id, consent_type, consented_at, source, revoked_at, evidence_attachment_id
         FROM consents WHERE id = ?1",
        [id],
        map_consent,
    )
    .optional()
    .map_err(Into::into)
}

pub fn hash_email(email: &str) -> String {
    let normalized = email.trim().to_lowercase();
    let mut h = Sha256::new();
    h.update(normalized.as_bytes());
    hex::encode(h.finalize())
}

fn map_customer(row: &rusqlite::Row<'_>) -> rusqlite::Result<Customer> {
    Ok(Customer {
        id: row.get(0)?,
        display_name: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
        email_hash: row.get(2)?,
        email_encrypted: row.get(3)?,
        notes: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn map_consent(row: &rusqlite::Row<'_>) -> rusqlite::Result<Consent> {
    Ok(Consent {
        id: row.get(0)?,
        customer_id: row.get(1)?,
        consent_type: row.get(2)?,
        consented_at: row.get(3)?,
        source: row.get(4)?,
        revoked_at: row.get(5)?,
        evidence_attachment_id: row.get(6)?,
    })
}
