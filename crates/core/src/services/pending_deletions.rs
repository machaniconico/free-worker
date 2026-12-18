use super::{expenses, period_guard, records::*, sales};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    rules::canonical::canonical_sha256,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const WINDOW_MS: i64 = 10_000;
pub type PendingDeletion = Value;
pub type CommitDueResult = Value;

fn list(c: &Connection, status: &str, id: Option<i64>) -> CoreResult<Vec<Value>> {
    rows(
        c,
        "SELECT id,entity_type,entity_id,status,requested_at_ms,due_at_ms,resolved_at_ms,failure_code
         FROM pending_deletions WHERE (?1='all' OR status=?1) AND (?2 IS NULL OR id=?2) ORDER BY id",
        params![status,id],
    )
}
fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    list(c, "all", Some(id))?
        .pop()
        .ok_or_else(|| CoreError::not_found("pending_deletion"))
}

fn fingerprint(
    c: &Connection,
    kind: &str,
    id: i64,
    actor: &str,
    check: bool,
) -> CoreResult<String> {
    let missing = || CoreError::not_found("対象が見つかりません");
    let value = match kind {
        "expense" => {
            let row = expenses::get_expense(c, id)?.ok_or_else(missing)?;
            if check {
                expenses::check_delete(c, actor, &row)?
            }
            serde_json::to_value(row)?
        }
        "order" => {
            let row = sales::get_order(c, id)?.ok_or_else(missing)?;
            if check {
                sales::check_delete(c, actor, &row)?
            }
            serde_json::to_value(row)?
        }
        _ => return Err(invalid("invalid_entity_type")),
    };
    canonical_sha256(&value)
}

pub fn register(
    c: &mut Connection,
    kind: &str,
    entity_id: i64,
    actor: &str,
    now: i64,
) -> CoreResult<PendingDeletion> {
    let _scope = period_guard::scope(None);
    if entity_id <= 0 {
        return Err(invalid("invalid_id"));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<i64> = tx
        .query_row(
            "SELECT id FROM pending_deletions
         WHERE entity_type=?1 AND entity_id=?2 AND status='pending'",
            params![kind, entity_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        return Err(CoreError::Details {
            status: 409,
            body: json!({"error":"deletion_already_pending","message":"すでに削除待ちです","id":id}),
        });
    }
    let hash = fingerprint(&tx, kind, entity_id, actor, true)?;
    let due = now
        .checked_add(WINDOW_MS)
        .ok_or_else(|| invalid("invalid_time"))?;
    tx.execute(
        "INSERT INTO pending_deletions(entity_type,entity_id,entity_fingerprint,requested_at_ms,due_at_ms)
         VALUES(?1,?2,?3,?4,?5)",
        params![kind,entity_id,hash,now,due],
    )?;
    let id = tx.last_insert_rowid();
    let row = get(&tx, id)?;
    audit(
        &tx,
        actor,
        "pending_deletion",
        "create",
        id,
        None,
        Some(&row),
    )?;
    tx.commit()?;
    Ok(row)
}

fn finish(
    c: &Connection,
    before: &Value,
    actor: &str,
    now: i64,
    status: &str,
    action: &str,
    code: Option<&str>,
) -> CoreResult<Value> {
    let id = before["id"].as_i64().unwrap();
    c.execute(
        "UPDATE pending_deletions SET status=?1,resolved_at_ms=?2,failure_code=?3 WHERE id=?4",
        params![status, now, code, id],
    )?;
    let after = get(c, id)?;
    audit(
        c,
        actor,
        "pending_deletion",
        action,
        id,
        Some(before),
        Some(&after),
    )?;
    Ok(after)
}

pub fn cancel(c: &mut Connection, id: i64, actor: &str, now: i64) -> CoreResult<PendingDeletion> {
    if id <= 0 {
        return Err(invalid("invalid_id"));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = get(&tx, id)?;
    if before["status"] == "cancelled" {
        return Ok(before);
    }
    if before["status"] != "pending" {
        return Err(conflict("deletion_not_pending"));
    }
    if now >= before["dueAtMs"].as_i64().unwrap() {
        return Err(conflict("deletion_window_expired"));
    }
    let after = finish(&tx, &before, actor, now, "cancelled", "cancel", None)?;
    tx.commit()?;
    Ok(after)
}

fn commit_one(c: &mut Connection, id: i64, actor: &str, now: i64) -> CoreResult<Option<Value>> {
    let mut tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(hash) = tx
        .query_row(
            "SELECT entity_fingerprint FROM pending_deletions
         WHERE id=?1 AND status='pending' AND due_at_ms<=?2",
            params![id, now],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let before = get(&tx, id)?;
    let kind = before["entityType"].as_str().unwrap();
    let target = before["entityId"].as_i64().unwrap();
    let failure = match fingerprint(&tx, kind, target, actor, false) {
        Err(CoreError::NotFound(_)) => Some("target_missing".to_owned()),
        Err(e) => return Err(e),
        Ok(current) if current != hash => Some("target_changed".to_owned()),
        Ok(_) => {
            // A linked fee can fail its own guard after an order's payments were removed.
            // Roll back all target writes before recording any such failure.
            let attempt = tx.savepoint()?;
            let result = if kind == "order" {
                sales::delete_order_in_tx(&attempt, target, actor)
            } else {
                expenses::delete_expense_in_tx(&attempt, target, actor)
            };
            match result {
                Ok(true) => {
                    attempt.commit()?;
                    None
                }
                Ok(false) => Some("target_missing".into()),
                Err(CoreError::PeriodClosed { code, .. }) => Some(code.into()),
                Err(CoreError::Conflict { code, .. })
                    if code == "order_has_reconciled_payment" || code == "linked_fee_expense" =>
                {
                    Some(code)
                }
                Err(e) => return Err(e),
            }
        }
    };
    let (status, action) = if failure.is_some() {
        ("failed", "fail")
    } else {
        ("committed", "commit")
    };
    let row = finish(&tx, &before, actor, now, status, action, failure.as_deref())?;
    tx.commit()?;
    Ok(Some(row))
}

fn record_failure(
    c: &mut Connection,
    id: i64,
    actor: &str,
    now: i64,
    error: CoreError,
) -> CoreResult<Option<Value>> {
    // commit_one rolled back. Another worker may have resolved this row since then.
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = get(&tx, id)?;
    if before["status"] != "pending" {
        return Ok(None);
    }
    let code = match error {
        CoreError::Conflict { code, .. } | CoreError::Validation { code, .. } => code,
        CoreError::Db(_) => "database_error".into(),
        _ => "internal_error".into(),
    };
    let row = finish(&tx, &before, actor, now, "failed", "fail", Some(&code))?;
    tx.commit()?;
    Ok(Some(row))
}

pub fn commit_due(c: &mut Connection, actor: &str, now: i64) -> CoreResult<CommitDueResult> {
    let _scope = period_guard::scope(None);
    let due = rows(
        c,
        "SELECT id FROM pending_deletions WHERE status='pending' AND due_at_ms<=?1 ORDER BY id",
        [now],
    )?;
    let mut committed = vec![];
    let mut failed = vec![];
    let mut error = None;
    for item in due {
        let id = item["id"].as_i64().unwrap();
        match commit_one(c, id, actor, now).or_else(|e| record_failure(c, id, actor, now, e)) {
            Ok(Some(row)) if row["status"] == "committed" => committed.push(id),
            Ok(Some(row)) => failed.push(json!({"id":id,"failureCode":row["failureCode"]})),
            Ok(None) => (),
            Err(e) => error = Some(e),
        }
    }
    if let Some(e) = error {
        return Err(e);
    }
    let remaining: i64 = c.query_row(
        "SELECT count(*) FROM pending_deletions WHERE status='pending'",
        [],
        |r| r.get(0),
    )?;
    Ok(json!({"committed":committed,"failed":failed,"remaining":remaining}))
}

pub(crate) fn route(
    c: &mut Connection,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
    now: i64,
) -> CoreResult<ApiResponse> {
    Ok(match (m, path) {
        ("GET", []) => {
            let status = q.get("status").map(String::as_str).unwrap_or("pending");
            if !matches!(
                status,
                "pending" | "all" | "cancelled" | "failed" | "committed"
            ) {
                return Err(invalid("invalid_status"));
            }
            ApiResponse::ok(json!({"items":list(c,status,None)?}))
        }
        ("POST", []) => ApiResponse::created(register(
            c,
            body["entityType"]
                .as_str()
                .ok_or_else(|| invalid("invalid_entity_type"))?,
            body["entityId"]
                .as_i64()
                .ok_or_else(|| invalid("invalid_id"))?,
            actor,
            now,
        )?),
        ("POST", ["commit-due"]) => ApiResponse::ok(commit_due(c, actor, now)?),
        ("POST", [key, "cancel"]) => ApiResponse::ok(cancel(
            c,
            id(key).map_err(|_| invalid("invalid_id"))?,
            actor,
            now,
        )?),
        _ => return Err(CoreError::not_found("pending_deletion")),
    })
}
