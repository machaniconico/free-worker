use super::records::*;
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::bank_text::normalize,
};
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Rule {
    name: String,
    priority: Option<i64>,
    enabled: Option<bool>,
    bank_account_id: Option<i64>,
    direction: Option<String>,
    match_type: Option<String>,
    pattern: String,
    amount_min: Option<i64>,
    amount_max: Option<i64>,
    action: String,
    customer_id: Option<i64>,
    exclude_reason: Option<String>,
    vendor_id: Option<i64>,
    expense_category: Option<String>,
    invoice_status: Option<String>,
    tax_rate_bps: Option<i64>,
    withdrawal_kind: Option<String>,
}

pub(super) fn valid_reason(v: &str) -> bool {
    matches!(
        v,
        "owner_transfer" | "already_recorded" | "non_business" | "interest" | "other"
    )
}

fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    let mut r = one(c, "SELECT * FROM classification_rules WHERE id=?1", id)?;
    r["enabled"] = json!(r["enabled"] == 1);
    Ok(r)
}

pub(super) fn list(c: &Connection) -> CoreResult<Vec<Value>> {
    let mut rules = rows(
        c,
        "SELECT * FROM classification_rules ORDER BY priority,id",
        [],
    )?;
    for r in &mut rules {
        r["enabled"] = json!(r["enabled"] == 1);
    }
    Ok(rules)
}

pub(super) fn suggest(rules: &[Value], t: &Value) -> Value {
    let desc = t["descriptionNorm"].as_str().unwrap();
    let amount = t["amount"].as_i64().unwrap();
    for r in rules {
        if r["enabled"] != true
            || (!r["bankAccountId"].is_null() && r["bankAccountId"] != t["bankAccountId"])
            || (r["direction"] != "any" && r["direction"] != t["direction"])
            || r["amountMin"].as_i64().is_some_and(|x| x > amount)
            || r["amountMax"].as_i64().is_some_and(|x| x < amount)
        {
            continue;
        }
        let pattern = r["patternNorm"].as_str().unwrap();
        let hit = match r["matchType"].as_str() {
            Some("exact") => desc == pattern,
            Some("prefix") => desc.starts_with(pattern),
            _ => desc.contains(pattern),
        };
        if hit {
            if matches!(r["action"].as_str(), Some("expense_proposal" | "withdrawal_kind")) {
                return json!({"ruleId":r["id"],"action":r["action"],"vendorId":r["vendorId"],
                    "expenseCategory":r["expenseCategory"],"invoiceStatus":r["invoiceStatus"],
                    "taxRateBps":r["taxRateBps"],"withdrawalKind":r["withdrawalKind"]});
            }
            return json!({"ruleId":r["id"],"action":r["action"],"customerId":r["customerId"],"excludeReason":r["excludeReason"]});
        }
    }
    Value::Null
}

fn save(c: &Connection, actor: &str, key: Option<i64>, body: Value) -> CoreResult<Value> {
    let err = || invalid("invalid_classification_rule");
    let r: Rule = input(body).map_err(|_| err())?;
    let norm = normalize(&r.pattern);
    let expense_fields = r.vendor_id.is_some() || r.expense_category.is_some()
        || r.invoice_status.is_some() || r.tax_rate_bps.is_some();
    let outbound = r.direction.as_deref() == Some("out") && r.customer_id.is_none() && r.exclude_reason.is_none();
    let valid = match r.action.as_str() {
        "expense_proposal" => outbound && r.withdrawal_kind.is_none()
            && r.expense_category.as_ref().is_some_and(|s| !s.trim().is_empty())
            && (r.vendor_id.is_none() || c.query_row("SELECT EXISTS(SELECT 1 FROM vendors WHERE id=?1 AND is_active=1)", [r.vendor_id], |row| row.get::<_,bool>(0))?),
        "withdrawal_kind" => outbound && !expense_fields && r.withdrawal_kind.is_some(),
        _ if expense_fields || r.withdrawal_kind.is_some() => false,
        "customer" => r.customer_id.is_some() && r.exclude_reason.is_none(),
        "exclude" => {
            r.customer_id.is_none() && r.exclude_reason.as_deref().is_some_and(valid_reason)
        }
        _ => false,
    };
    if !valid || r.name.trim().is_empty() || norm.chars().count() < 2 {
        return Err(err());
    }
    let old = key.map(|i| get(c, i)).transpose()?;
    c.execute(
        "INSERT INTO classification_rules(id,name,priority,enabled,bank_account_id,direction,
            match_type,pattern,pattern_norm,amount_min,amount_max,action,customer_id,exclude_reason,
            vendor_id,expense_category,invoice_status,tax_rate_bps,withdrawal_kind)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
        ON CONFLICT(id) DO UPDATE SET name=excluded.name,priority=excluded.priority,
            enabled=excluded.enabled,bank_account_id=excluded.bank_account_id,
        direction=excluded.direction,match_type=excluded.match_type,
            pattern=excluded.pattern,pattern_norm=excluded.pattern_norm,
        amount_min=excluded.amount_min,amount_max=excluded.amount_max,
            action=excluded.action,customer_id=excluded.customer_id,
            exclude_reason=excluded.exclude_reason,vendor_id=excluded.vendor_id,
            expense_category=excluded.expense_category,invoice_status=excluded.invoice_status,
            tax_rate_bps=excluded.tax_rate_bps,withdrawal_kind=excluded.withdrawal_kind,updated_at=CURRENT_TIMESTAMP",
        params![
            key,
            r.name,
            r.priority.unwrap_or(100),
            r.enabled.unwrap_or(true),
            r.bank_account_id,
            r.direction.as_deref().unwrap_or("any"),
            r.match_type.as_deref().unwrap_or("contains"),
            r.pattern,
            norm,
            r.amount_min,
            r.amount_max,
            r.action,
            r.customer_id,
            r.exclude_reason,
            r.vendor_id,
            r.expense_category,
            r.invoice_status,
            r.tax_rate_bps,
            r.withdrawal_kind,
        ],
    )
    .map_err(|e| {
        if e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
            err()
        } else {
            e.into()
        }
    })?;
    let id = key.unwrap_or_else(|| c.last_insert_rowid());
    let out = get(c, id)?;
    audit(
        c,
        actor,
        "classification_rule",
        if key.is_some() { "update" } else { "create" },
        id,
        old.as_ref(),
        Some(&out),
    )?;
    Ok(out)
}

fn delete(c: &Connection, id: i64, actor: &str) -> CoreResult<()> {
    deleting(c, actor, "classification_rule", &get(c, id)?)?;
    c.execute("DELETE FROM classification_rules WHERE id=?1", [id])?;
    Ok(())
}

pub(super) fn delete_scoped_rules(
    c: &Connection,
    customer: Option<i64>,
    account: Option<i64>,
    actor: &str,
) -> CoreResult<()> {
    for r in rows(
        c,
        "SELECT id FROM classification_rules WHERE customer_id=?1 OR bank_account_id=?2",
        params![customer, account],
    )? {
        delete(c, r["id"].as_i64().unwrap(), actor)?
    }
    Ok(())
}

pub(super) fn route(
    c: &Connection,
    m: &str,
    path: &[&str],
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    Ok(match (m, path) {
        ("GET", []) => ApiResponse::ok(list(c)?),
        ("GET", [s]) => ApiResponse::ok(get(c, id(s)?)?),
        ("POST", []) => ApiResponse::created(save(c, actor, None, body)?),
        ("PUT", [s]) => ApiResponse::ok(save(c, actor, Some(id(s)?), body)?),
        ("DELETE", [s]) => {
            delete(c, id(s)?, actor)?;
            ApiResponse::no_content()
        }
        _ => return Err(CoreError::not_found("rule")),
    })
}
