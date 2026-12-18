use super::records::*;
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashMap;

fn validate(form: &str) -> CoreResult<()> {
    if matches!(form, "expense" | "order" | "quote") {
        Ok(())
    } else {
        Err(invalid("invalid_form_type"))
    }
}
fn list(c: &Connection, form: Option<&str>, target: Option<i64>) -> CoreResult<Vec<Value>> {
    let mut items = rows(
        c,
        "SELECT id,form_type,nullif(target_id,0) AS target_id,version,payload_json,created_at,updated_at
         FROM form_drafts WHERE (?1 IS NULL OR form_type=?1) AND (?2 IS NULL OR target_id=?2)
         ORDER BY updated_at DESC,id DESC",
        params![form,target],
    )?;
    for item in &mut items {
        item["payload"] = serde_json::from_str(item["payloadJson"].as_str().unwrap())?;
        item.as_object_mut().unwrap().remove("payloadJson");
    }
    Ok(items)
}
pub(crate) fn route(
    c: &mut Connection,
    m: &str,
    path: &[&str],
    query: &HashMap<String, String>,
    body: Value,
) -> CoreResult<ApiResponse> {
    if m == "GET" && path.is_empty() {
        let form = query.get("formType").map(String::as_str);
        if let Some(f) = form {
            validate(f)?
        }
        return Ok(ApiResponse::ok(json!({"items":list(c,form,None)?})));
    }
    let &[form, target] = path else {
        return Err(CoreError::not_found("draft"));
    };
    validate(form)?;
    let target = if target == "new" {
        0
    } else {
        id(target).map_err(|_| invalid("invalid_id"))?
    };
    let get = |db: &Connection| Ok::<_, CoreError>(list(db, Some(form), Some(target))?.pop());
    match m {
        "GET" => Ok(ApiResponse::ok(
            get(c)?.ok_or_else(|| CoreError::not_found("draft"))?,
        )),
        "DELETE" => {
            c.execute(
                "DELETE FROM form_drafts WHERE form_type=?1 AND target_id=?2",
                params![form, target],
            )?;
            Ok(ApiResponse::no_content())
        }
        "PUT" => {
            if !body["payload"].is_object() {
                return Err(invalid("invalid_draft"));
            }
            let base: Option<i64> =
                input(body["baseVersion"].clone()).map_err(|_| invalid("invalid_draft"))?;
            let payload = serde_json::to_string(&body["payload"])?;
            if payload.len() > 65536 {
                return Err(invalid("draft_too_large"));
            }
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let current = get(&tx)?.and_then(|d| d["version"].as_i64());
            if base != current {
                return Err(CoreError::Details {
                    status: 409,
                    body: json!({"error":"draft_version_conflict","message":"下書きが更新されています","currentVersion":current}),
                });
            }
            tx.execute(
                "INSERT INTO form_drafts(form_type,target_id,payload_json) VALUES(?1,?2,?3)
                 ON CONFLICT(form_type,target_id) DO UPDATE SET payload_json=excluded.payload_json,
                 version=version+1,updated_at=CURRENT_TIMESTAMP",
                params![form, target, payload],
            )?;
            let result = get(&tx)?;
            tx.commit()?;
            Ok(ApiResponse::json(
                if current.is_some() { 200 } else { 201 },
                result,
            ))
        }
        _ => Err(CoreError::not_found("draft")),
    }
}
