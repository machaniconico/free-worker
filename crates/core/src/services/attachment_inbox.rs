use super::{
    attachments::{self, Attachment, AttachmentInput},
    expenses, idempotency, inbox_extract, period_guard,
    records::*,
    sales, tax_reserve,
};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::{dates::validate_exact_iso_date, money::parse_yen_cell},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const MAX_BATCH_FILES: usize = 50;
#[derive(Default)]
pub struct DropTokenStore(Mutex<HashMap<String, (i64, Vec<PathBuf>)>>);
impl DropTokenStore {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn issue(&self, paths: &[PathBuf], now: i64) -> String {
        let token = hex::encode(rand::random::<[u8; 16]>());
        let mut tokens = self.0.lock().unwrap();
        tokens.retain(|_, (issued, _)| now.saturating_sub(*issued) < 60_000);
        tokens.insert(token.clone(), (now, paths.to_vec()));
        token
    }
    pub fn take(&self, token: &str, now: i64) -> CoreResult<Vec<PathBuf>> {
        self.0
            .lock()
            .unwrap()
            .remove(token)
            .filter(|(issued, _)| (0..60_000).contains(&now.saturating_sub(*issued)))
            .map(|(_, paths)| paths)
            .ok_or_else(|| invalid("invalid_drop_token"))
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ImportBatchResult {
    results: Vec<Value>,
    added: usize,
    duplicate: usize,
    rejected: usize,
}

fn reject(path: &Path) -> Option<&'static str> {
    let name = path.to_string_lossy();
    if name.starts_with(r"\\") || name.starts_with("//") {
        return Some("network_path_rejected");
    }
    #[cfg(windows)]
    if crate::rules::loader::validate_local_path(path).is_err() {
        return Some("network_path_rejected");
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Some("unreadable");
    };
    if attachments::is_link(&meta) {
        return Some("symlink_rejected");
    }
    if !meta.is_file() {
        return Some("not_a_file");
    }
    if meta.len() == 0 {
        return Some("empty_file");
    }
    if meta.len() > attachments::MAX_ATTACHMENT_BYTES {
        return Some("file_too_large");
    }
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    attachments::mime_type(&ext)
        .is_none()
        .then_some("unsupported_type")
}

pub fn import_files(
    c: &mut Connection,
    dir: &Path,
    paths: &[PathBuf],
    actor: &str,
    today: &str,
) -> CoreResult<ImportBatchResult> {
    if paths.len() > MAX_BATCH_FILES {
        return Err(invalid("batch_too_large"));
    }
    let date = validate_exact_iso_date(today)?;
    let mut result = ImportBatchResult::default();
    for (index, path) in paths.iter().enumerate() {
        let mut item = if let Some(reason) = reject(path) {
            json!({"outcome":"rejected","reason":reason})
        } else {
            match attachments::store_file(c, dir, path, date, None, actor) {
                Ok((_, Some(item))) => item,
                Ok((_, None)) => return Err(CoreError::Internal("missing inbox result".into())),
                Err(CoreError::Io(_)) => json!({"outcome":"rejected","reason":"unreadable"}),
                Err(CoreError::Validation { code, .. } | CoreError::Conflict { code, .. }) => {
                    json!({"outcome":"rejected","reason":code})
                }
                Err(_) => json!({"outcome":"rejected","reason":"store_failed"}),
            }
        };
        item["index"] = json!(index);
        item["filename"] = json!(path.file_name().unwrap_or_default().to_string_lossy());
        match item["outcome"].as_str() {
            Some("added") => result.added += 1,
            Some("duplicate") => result.duplicate += 1,
            _ => result.rejected += 1,
        }
        result.results.push(item)
    }
    Ok(result)
}

fn prefix(path: &Path) -> CoreResult<Vec<u8>> {
    let mut bytes = vec![];
    fs::File::open(path)?
        .take((inbox_extract::SCAN + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}
pub(super) fn add(c: &Connection, row: &Attachment, path: &Path, actor: &str) -> CoreResult<Value> {
    let candidates = inbox_extract::extract_candidates(
        row.original_filename.as_deref().unwrap(),
        &prefix(path)?,
    );
    c.execute(
        "INSERT INTO attachment_inbox(attachment_id,candidates_json) VALUES(?1,?2)",
        params![row.id, serde_json::to_string(&candidates)?],
    )?;
    let id = c.last_insert_rowid();
    audit(
        c,
        actor,
        "attachment_inbox",
        "create",
        id,
        None,
        Some(&get(c, id)?),
    )?;
    Ok(json!({"outcome":"added","attachmentId":row.id,"inboxId":id}))
}
pub(super) fn duplicate(c: &Connection, row: &Attachment, actor: &str) -> CoreResult<Value> {
    let inbox = c
        .query_row(
            "SELECT id,status FROM attachment_inbox WHERE attachment_id=?1",
            [row.id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let deleted = row.deleted_at.is_some();
    let id = inbox.as_ref().map(|v| v.0);
    let mut status = inbox.as_ref().map_or("registered", |v| v.1.as_str());
    let reopened = !deleted && status == "skipped";
    if reopened {
        transition(c, &get(c, id.unwrap())?, actor, "reopen", None)?;
        status = "pending";
    }
    Ok(
        json!({"outcome":"duplicate","inboxId":id,"attachmentId":row.id,"status":status,"deleted":deleted,"reopened":reopened}),
    )
}

fn items(
    c: &Connection,
    status: Option<&str>,
    cursor: i64,
    limit: i64,
    id: Option<i64>,
) -> CoreResult<Vec<Value>> {
    let mut result = rows(c,
        "SELECT i.id,i.status,i.attachment_id,a.original_filename,a.mime_type,a.size_bytes,a.sha256,
         i.candidates_json,i.resolved_action,i.resolved_entity_type,i.resolved_entity_id,i.created_at,i.resolved_at,
         a.deleted_at IS NOT NULL AS deleted FROM attachment_inbox i JOIN attachments a ON a.id=i.attachment_id
         WHERE (?1 IS NULL OR (i.status=?1 AND a.deleted_at IS NULL)) AND i.id>?2 AND (?3 IS NULL OR i.id=?3) ORDER BY i.id LIMIT ?4",
        params![status,cursor,id,limit],
    )?;
    for item in &mut result {
        item["deleted"] = json!(item["deleted"] == 1);
        item["candidates"] = serde_json::from_str(item["candidatesJson"].as_str().unwrap())?;
        item.as_object_mut().unwrap().remove("candidatesJson");
    }
    Ok(result)
}
fn get(c: &Connection, id: i64) -> CoreResult<Value> {
    items(c, None, 0, 1, Some(id))?
        .pop()
        .ok_or_else(|| CoreError::not_found("attachment_inbox"))
}
fn list(c: &mut Connection, q: &HashMap<String, String>) -> CoreResult<Value> {
    let status = q.get("status").map_or("pending", String::as_str);
    if !matches!(status, "pending" | "skipped" | "filed") {
        return Err(invalid("invalid_status"));
    }
    let cursor = q
        .get("cursor")
        .map(|s| id(s).map_err(|_| invalid("invalid_cursor")))
        .transpose()?
        .unwrap_or(0);
    let limit = super::search::limit(q, "limit", 50, 100).map_err(|_| invalid("invalid_limit"))?;
    let tx = c.transaction()?;
    let mut entries = items(&tx, Some(status), cursor, limit as i64 + 1, None)?;
    let next = if entries.len() > limit {
        entries.pop();
        entries.last().unwrap()["id"].clone()
    } else {
        Value::Null
    };
    let mut counts = json!({"pending":0,"filed":0,"skipped":0});
    for row in rows(
        &tx,
        "SELECT i.status,count(*) AS n FROM attachment_inbox i JOIN attachments a ON a.id=i.attachment_id
         WHERE a.deleted_at IS NULL GROUP BY i.status",
        [],
    )? {
        counts[row["status"].as_str().unwrap()]=row["n"].clone();
    }
    Ok(json!({"items":entries,"nextCursor":next,"counts":counts}))
}

fn verified(c: &Connection, dir: &Path, item: &Value) -> CoreResult<PathBuf> {
    attachments::verified_attachment_path(c, dir, item["attachmentId"].as_i64().unwrap())
        .map_err(|_| conflict("attachment_unverified"))
}
fn preview(c: &Connection, dir: &Path, item: &Value, page: usize) -> CoreResult<Value> {
    if item["deleted"] == true {
        return Err(CoreError::not_found("attachment"));
    }
    let path = verified(c, dir, item)?;
    let mime = item["mimeType"].as_str().unwrap_or_default();
    let mut result = json!({
        "kind":"none","mimeType":mime,"page":page,"pageCount":1,
        "text":null,"truncated":false,"dataBase64":null,"tooLarge":false
    });
    if mime.starts_with("image/") {
        result["kind"] = json!("image");
        if item["sizeBytes"].as_u64().unwrap_or_default() > inbox_extract::SCAN as u64 {
            result["tooLarge"] = json!(true)
        } else {
            result["dataBase64"] = json!(STANDARD.encode(prefix(&path)?))
        }
    } else {
        let (text, _, truncated) = inbox_extract::text(
            item["originalFilename"].as_str().unwrap_or_default(),
            &prefix(&path)?,
        );
        let count = text.chars().count();
        result["truncated"] = json!(truncated || count > 64000);
        if count > 0 {
            result["kind"] = json!("text");
            result["pageCount"] = json!(count.div_ceil(4000).min(16));
            result["text"] = json!(text
                .chars()
                .skip((page - 1) * 4000)
                .take(4000)
                .collect::<String>());
        }
    }
    if page > result["pageCount"].as_u64().unwrap() as usize {
        return Err(invalid("invalid_page"));
    }
    Ok(result)
}

type Target = (&'static str, i64);
fn transition(
    c: &Connection,
    before: &Value,
    actor: &str,
    action: &str,
    target: Option<Target>,
) -> CoreResult<Value> {
    let id = before["id"].as_i64().unwrap();
    let (status, event) = match action {
        "skip" => ("skipped", "skip"),
        "reopen" => ("pending", "reopen"),
        _ => ("filed", "resolve"),
    };
    c.execute(
        "UPDATE attachment_inbox SET status=?1,resolved_action=?2,resolved_entity_type=?3,resolved_entity_id=?4,
         resolved_at=CASE WHEN ?1='pending' THEN NULL ELSE CURRENT_TIMESTAMP END WHERE id=?5",
        params![status,target.map(|_|action),target.map(|t|t.0),target.map(|t|t.1),id],
    )?;
    let after = get(c, id)?;
    audit(
        c,
        actor,
        "attachment_inbox",
        event,
        id,
        Some(before),
        Some(&after),
    )?;
    Ok(after)
}

fn metadata(mut v: Value) -> CoreResult<AttachmentInput> {
    let err = || invalid("invalid_attachment");
    let raw = v["amountTaxIncluded"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.bytes().all(|b| b.is_ascii_digit())
                && (*s == "0" || !s.starts_with('0'))
        })
        .ok_or_else(err)?;
    v["amountTaxIncluded"] = json!(parse_yen_cell(raw, false).map_err(|_| err())?);
    attachments::normalized_input(input(v).map_err(|_| err())?, "other").map_err(|_| err())
}

fn check_link(old: Option<i64>, att: i64) -> CoreResult<()> {
    if old.is_some_and(|id| id != att) {
        return Err(conflict("attachment_link_conflict"));
    }
    Ok(())
}

fn link(c: &Connection, actor: &str, action: &str, id: i64, att: i64) -> CoreResult<Target> {
    let missing = || CoreError::not_found("対象が見つかりません");
    let (entity, target, sql, old) = match action {
        "linkExpense" => {
            let expense = expenses::get_expense(c, id)?.ok_or_else(missing)?;
            check_link(expense.attachment_id, att)?;
            expenses::guard_expense(c, actor, id, &[&expense.spent_at])?;
            expenses::update_expense_in_tx(
                c,
                id,
                expenses::UpdateExpenseInput {
                    attachment_id: Some(Some(att)),
                    ..Default::default()
                },
                Default::default(),
                actor,
            )?;
            return Ok(("expense", id));
        }
        "linkDeduction" => {
            let d = tax_reserve::get_deduction(c, id)?.ok_or_else(missing)?;
            check_link(d.attachment_id, att)?;
            period_guard::assert_writable(
                c,
                actor,
                period_guard::Touch {
                    entity: "deduction_record",
                    entity_id: Some(id),
                    dates: &d.paid_on.as_deref().into_iter().collect::<Vec<_>>(),
                    years: &[d.fiscal_year],
                },
            )?;
            (
                "deduction_record",
                ("deduction",id),
                "UPDATE deduction_records SET attachment_id=?1,updated_at=CURRENT_TIMESTAMP WHERE id=?2",
                d.attachment_id,
            )
        }
        "linkInvoice" => {
            let order = sales::get_order(c, id)?.ok_or_else(missing)?;
            let inv = order
                .invoice
                .ok_or_else(|| conflict("invoice_not_issued"))?;
            check_link(inv.attachment_id, att)?;
            period_guard::dates(c, actor, "order", Some(id), &[&order.ordered_at])?;
            (
                "order",
                ("invoice", inv.id),
                "UPDATE invoices SET attachment_id=?1 WHERE id=?2",
                inv.attachment_id,
            )
        }
        "linkReceipt" => {
            let doc = one(
                c,
                "SELECT doc_type,status,issued_on,attachment_id FROM issued_documents WHERE id=?1",
                id,
            )?;
            if doc["docType"] != "receipt" || doc["status"] != "issued" {
                return Err(conflict("receipt_not_issued"));
            }
            let old = doc["attachmentId"].as_i64();
            check_link(old, att)?;
            period_guard::dates(
                c,
                actor,
                "issued_documents",
                Some(id),
                &[doc["issuedOn"].as_str().unwrap()],
            )?;
            (
                "issued_documents",
                ("receipt", id),
                "UPDATE issued_documents SET attachment_id=?1 WHERE id=?2",
                old,
            )
        }
        _ => return Err(invalid("invalid_action")),
    };
    c.execute(sql, params![att, target.1])?;
    audit(
        c,
        actor,
        entity,
        "update",
        id,
        Some(&json!({"attachmentId":old})),
        Some(&json!({"attachmentId":att})),
    )?;
    Ok(target)
}

fn resolve(
    c: &mut Connection,
    dir: &Path,
    id: i64,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let key = idempotency::key(&body["requestId"], "invalid_request_id")?;
    let a = &body["action"];
    let bad = || invalid("invalid_action");
    let action = a["type"].as_str().ok_or_else(bad)?;
    let field = match action {
        "linkExpense" => "expenseId",
        "linkDeduction" => "deductionId",
        "linkInvoice" => "orderId",
        "linkReceipt" => "issuedDocumentId",
        "skip" | "reopen" => "",
        "createExpense" => "expense",
        _ => return Err(bad()),
    };
    let filing = !field.is_empty();
    if a.as_object().unwrap().len() != if filing { 3 } else { 1 } {
        return Err(bad());
    }
    let mut target_id = 0;
    let mut expense = None;
    let meta = if filing {
        if action == "createExpense" {
            if a[field].get("attachmentId").is_some() {
                return Err(bad());
            }
            expense = Some(
                input::<expenses::CreateExpenseWithTaxInput>(a[field].clone())
                    .map_err(|_| bad())?,
            );
        } else {
            target_id = a[field]
                .as_i64()
                .filter(|v| *v > 0)
                .ok_or_else(|| invalid("invalid_id"))?
        }
        Some(metadata(a["metadata"].clone())?)
    } else {
        None
    };
    idempotency::execute(
        c,
        "attachment_inbox.resolve",
        key,
        &json!({"id":id,"action":a}),
        |tx| {
            let before = get(tx, id)?;
            if before["deleted"] == true {
                return Err(conflict("attachment_deleted"));
            }
            if action == "reopen" {
                if before["status"] != "skipped" {
                    return Err(conflict("inbox_not_skipped"));
                }
            } else if before["status"] != "pending" {
                return Err(conflict("inbox_not_pending"));
            }
            let att = before["attachmentId"].as_i64().unwrap();
            let target = if let Some(meta) = meta {
                verified(tx, dir, &before)?;
                let target = if let Some(mut req) = expense {
                    req.expense.attachment_id = Some(att);
                    (
                        "expense",
                        expenses::create_expense_in_tx(tx, req.expense, req.tax, actor)?.id,
                    )
                } else {
                    link(tx, actor, action, target_id, att)?
                };
                attachments::update_in_tx(tx, att, meta, actor)?;
                Some(target)
            } else {
                None
            };
            let item = transition(tx, &before, actor, action, target)?;
            Ok(ApiResponse::ok(
                json!({"item":item,"target":target.map(|(kind,id)|json!({"entityType":kind,"entityId":id}))}),
            ))
        },
    )
}
pub(crate) fn route(
    c: &mut Connection,
    dir: &Path,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let parse = |s: &str| id(s).map_err(|_| invalid("invalid_id"));
    Ok(match (m, path) {
        ("GET", []) => ApiResponse::ok(list(c, q)?),
        ("GET", [s]) => ApiResponse::ok(get(c, parse(s)?)?),
        ("GET", [s, "preview"]) => {
            let page =
                super::search::limit(q, "page", 1, 16).map_err(|_| invalid("invalid_page"))?;
            ApiResponse::ok(preview(c, dir, &get(c, parse(s)?)?, page)?)
        }
        ("POST", [s, "resolve"]) => return resolve(c, dir, parse(s)?, body, actor),
        _ => return Err(CoreError::not_found("attachment_inbox")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::bootstrap_in_memory;

    fn audits(c: &Connection) -> i64 {
        c.query_row("SELECT count(*) FROM audit_logs", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn batch_limits_preserve_prior_audits_and_add_two_per_new_file() -> CoreResult<()> {
        let mut c = bootstrap_in_memory(true)?;
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let paths: Vec<_> = (0..=50).map(|i| dir.join(format!("{i}.txt"))).collect();
        for (i, path) in paths.iter().enumerate() {
            fs::write(path, format!("synthetic {i}"))?;
        }
        let baseline = audits(&c);
        let import = |db: &mut Connection, paths: &[PathBuf]| {
            import_files(db, dir, paths, "test", "2024-04-01")
        };
        assert!(import(&mut c, &paths).is_err());
        assert!(import(&mut c, &[])?.results.is_empty());
        assert_eq!(audits(&c), baseline);
        assert_eq!(import(&mut c, &paths[..1])?.added, 1);
        assert_eq!(audits(&c), baseline + 2);
        let batch = import(&mut c, &paths[1..])?;
        assert_eq!(batch.added, 50);
        for (i, item) in batch.results.iter().enumerate() {
            assert_eq!(item["filename"], format!("{}.txt", i + 1));
        }
        assert_eq!(audits(&c), baseline + 102);
        Ok(())
    }

    #[test]
    fn receipt_state_and_request_replay_preserve_independent_import_audits() -> CoreResult<()> {
        let mut c = bootstrap_in_memory(true)?;
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let import = |db: &mut Connection, name: &str| -> CoreResult<i64> {
            let file = dir.join(name);
            fs::write(&file, name)?;
            let batch = import_files(db, dir, &[file], "test", "2024-04-01")?;
            Ok(batch.results[0]["inboxId"].as_i64().unwrap())
        };
        let first = import(&mut c, "first.txt")?;
        let mut request = json!({"requestId":"receipt-01","action":{"type":"linkReceipt",
            "metadata":{"amountTaxIncluded":"500","transactionDate":"2024-04-01","counterparty":"合成商店"}}});
        for (kind, status) in [
            ("delivery_note", "issued"),
            ("receipt", "draft"),
            ("receipt", "voided"),
            ("receipt", "issued"),
        ] {
            c.execute("INSERT INTO issued_documents(doc_type,doc_no,issued_on,counterparty_name,amount_tax_included,status,snapshot_json)
                VALUES(?1,?2,?3,?4,?5,?6,?7)", params![kind,format!("{kind}-{status}"),"2024-04-01","合成商店",500,status,"{}"])?;
            let doc = c.last_insert_rowid();
            request["action"]["issuedDocumentId"] = json!(doc);
            let before = audits(&c);
            let response = resolve(&mut c, dir, first, request.clone(), "test");
            if kind != "receipt" || status != "issued" {
                assert!(
                    matches!(response,Err(CoreError::Conflict{code,..}) if code=="receipt_not_issued")
                );
                assert_eq!(audits(&c), before);
                continue;
            }
            let saved = response?;
            assert_eq!(saved.body["item"]["status"], "filed");
            let linked: i64 = c.query_row(
                "SELECT attachment_id FROM issued_documents WHERE id=?1",
                [doc],
                |r| r.get(0),
            )?;
            assert_eq!(saved.body["item"]["attachmentId"], linked);
            assert_eq!(
                resolve(&mut c, dir, first, request.clone(), "test")?.body,
                saved.body
            );
            assert_eq!(audits(&c), before + 3);
            let second = import(&mut c, "second.txt")?;
            assert!(
                matches!(resolve(&mut c,dir,second,request.clone(),"test"),Err(CoreError::Conflict{code,..}) if code=="idempotency_key_reused")
            );
            assert_eq!(audits(&c), before + 5);
            assert_eq!(get(&c, second)?["status"], "pending");
        }
        Ok(())
    }
}
