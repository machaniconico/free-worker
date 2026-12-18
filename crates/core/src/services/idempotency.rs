use super::{expenses, quotes, records::*, sales};
use crate::{error::CoreResult, router::ApiResponse, rules::canonical::canonical_sha256};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;

pub(super) fn key<'a>(v: &'a Value, code: &str) -> CoreResult<&'a str> {
    v.as_str()
        .filter(|s| {
            (8..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
        .ok_or_else(|| invalid(code))
}

pub(super) fn execute(
    conn: &mut Connection,
    scope: &str,
    key: &str,
    request: &Value,
    write: impl FnOnce(&Connection) -> CoreResult<ApiResponse>,
) -> CoreResult<ApiResponse> {
    let hash = canonical_sha256(request)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let prior = tx
        .query_row(
            "SELECT request_hash,response_status,response_json FROM idempotency_keys
         WHERE scope=?1 AND key=?2",
            params![scope, key],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u16>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((saved, status, body)) = prior {
        if hash != saved {
            return Err(conflict("idempotency_key_reused"));
        }
        return Ok(ApiResponse::json(
            status,
            serde_json::from_str::<Value>(&body)?,
        ));
    }
    let response = write(&tx)?;
    let entity = scope.split('.').next();
    let id = response.body["id"]
        .as_i64()
        .or_else(|| response.body["item"]["id"].as_i64());
    tx.execute(
        "INSERT INTO idempotency_keys(scope,key,request_hash,response_status,response_json,entity_type,entity_id)
         VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![scope,key,hash,response.status,serde_json::to_string(&response.body)?,entity,id],
    )?;
    tx.commit()?;
    Ok(response)
}

pub(crate) fn create(
    conn: &mut Connection,
    kind: &str,
    mut body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let value = body
        .as_object_mut()
        .and_then(|m| m.remove("idempotencyKey"))
        .unwrap_or_default();
    let key = key(&value, "invalid_idempotency_key")?;
    let scope = match kind {
        "sales" => "order.create",
        "expenses" => "expense.create",
        _ => "quote.create",
    };
    execute(conn, scope, key, &body, |tx| {
        Ok(match kind {
            "expenses" => ApiResponse::created(expenses::create_with_attachment_check(
                tx,
                input(body.clone())?,
                actor,
            )?),
            "sales" => ApiResponse::created(sales::create_with_receivables(
                tx,
                input(body.clone())?,
                actor,
            )?),
            _ => ApiResponse::created(quotes::create_quote_in_tx(tx, input(body.clone())?, actor)?),
        })
    })
}
