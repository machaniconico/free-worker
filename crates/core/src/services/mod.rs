pub mod accountant_pack;
pub mod year_end_close;
pub mod accounting_export;
pub mod agenda;
pub mod apportionment;
pub mod ar_aging;
pub mod ar_followups;
pub mod attachment_inbox;
pub mod attachments;
pub mod backup;
pub mod bank_reconciliation;
pub mod cashflow;
pub mod classification_rules;
pub mod content;
pub mod credit_notes;
pub mod csv_import;
pub mod customers;
pub mod documents;
pub mod expenses;
pub mod export_batches;
pub mod fixed_assets;
pub mod fixed_costs;
pub(crate) mod form_drafts;
pub(crate) mod idempotency;
pub mod inbox_extract;
pub mod invoice_tax_sim;
pub mod invoice_view;
pub mod ledger_list;
pub mod legal_generator;
pub mod metrics;
pub mod obligations;
pub mod payments;
pub mod pending_deletions;
pub mod period_guard;
pub mod print_views;
pub mod products;
pub mod profile;
pub mod quotes;
pub mod receivables;
pub mod recurring_billing;
pub mod sales;
pub mod search;
pub mod sidejob_payroll;
pub mod subcontracts;
pub mod subscription_metrics;
mod bank_withdrawals;
pub(crate) mod platform_payouts;
pub mod tax_report;
pub mod tax_reserve;

// Closed projections of integer/text columns for the local JSON API.
mod records {
    pub const DISCLAIMER: &str = "実務メモです。専門家に確認のうえ、最終判断はご自身で行ってください。";
    use crate::{
        audit::write_audit,
        error::{CoreError, CoreResult},
    };
    use rusqlite::{types::ValueRef, Connection, Params};
    use serde_json::{json, Value};

    pub fn rows(c: &Connection, sql: &'static str, p: impl Params) -> CoreResult<Vec<Value>> {
        let mut stmt = c.prepare_cached(sql)?;
        let keys: Vec<_> = stmt
            .column_names()
            .into_iter()
            .map(|name| {
                let mut parts = name.split('_');
                let mut key = parts.next().unwrap_or_default().to_string();
                for part in parts {
                    let mut chars = part.chars();
                    if let Some(ch) = chars.next() {
                        key.push(ch.to_ascii_uppercase());
                        key.push_str(chars.as_str())
                    }
                }
                key
            })
            .collect();
        let mut result = Vec::new();
        let mut cursor = stmt.query(p)?;
        while let Some(row) = cursor.next()? {
            let mut item = json!({});
            for (i, key) in keys.iter().enumerate() {
                item[key] = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => json!(n),
                    ValueRef::Text(_) => json!(row.get::<_, String>(i)?),
                    _ => return Err(CoreError::Internal(format!("unexpected column {key}"))),
                }
            }
            result.push(item);
        }
        Ok(result)
    }
    pub fn one(c: &Connection, sql: &'static str, id: i64) -> CoreResult<Value> {
        rows(c, sql, [id])?
            .pop()
            .ok_or_else(|| CoreError::not_found("対象が見つかりません"))
    }
    pub fn id(s: &str) -> CoreResult<i64> {
        s.parse()
            .ok()
            .filter(|i| *i > 0)
            .ok_or_else(|| CoreError::validation("invalid id"))
    }
    pub fn audit(
        c: &Connection,
        actor: &str,
        entity: &str,
        action: &str,
        id: i64,
        before: Option<&Value>,
        after: Option<&Value>,
    ) -> CoreResult<()> {
        write_audit(
            c,
            actor,
            action,
            entity,
            Some(id.to_string()),
            before,
            after,
        )
    }
    pub fn deleting(c: &Connection, actor: &str, entity: &str, row: &Value) -> CoreResult<()> {
        let id = row["id"]
            .as_i64()
            .ok_or_else(|| CoreError::Internal("missing row id".into()))?;
        super::apportionment::backup_deleted_row(c, actor, entity, id, row)?;
        audit(c, actor, entity, "delete", id, Some(row), None)
    }
    pub fn invalid(code: &str) -> CoreError {
        CoreError::validation_coded(code, code)
    }
    pub fn conflict(code: &str) -> CoreError {
        CoreError::conflict(code, code)
    }
    pub fn input<T: serde::de::DeserializeOwned>(v: Value) -> CoreResult<T> {
        serde_json::from_value(v).map_err(|e| CoreError::validation(e.to_string()))
    }

    pub fn merged_input<T: serde::de::DeserializeOwned>(
        old: Option<&Value>, patch: Value,
    ) -> CoreResult<T> {
        let mut row = old.and_then(Value::as_object).cloned().unwrap_or_default();
        for key in ["id", "createdAt", "updatedAt"] {
            row.remove(key);
        }
        let Value::Object(changes) = patch else { return Err(invalid("invalid_payload")); };
        row.extend(changes);
        input(Value::Object(row))
    }

    pub fn line_error(err: CoreError, line: usize) -> CoreError {
        let mut response = crate::router::ApiResponse::from_error(err);
        response.body["lineNo"] = json!(line);
        CoreError::Details {status:response.status, body:response.body}
    }

    pub fn check_note(note: Option<&str>) -> CoreResult<()> {
        if note.is_some_and(|s| s.chars().count() > 1000) {
            return Err(invalid("note_too_long"));
        }
        Ok(())
    }

    pub fn void_reason(body: Value) -> CoreResult<String> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            confirm: Option<bool>,
            reason: Option<String>,
        }
        let req: Request = input(body)?;
        if req.confirm != Some(true) {
            return Err(invalid("void_confirmation_required"));
        }
        Ok(super::period_guard::reason(req.reason.as_deref())?.to_owned())
    }
}
