use super::{
    accounting_export::{self as journal, Format, JournalBook},
    apportionment::yen_total,
    records::*,
};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::{dates::validate_exact_iso_date, hash},
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    format: String,
    from: String,
    to: String,
    mode: String,
    digest: Option<String>,
    confirm: Option<bool>,
    note: Option<String>,
}
pub(super) struct Preview {
    book: JournalBook,
    year: i32,
    format: Format,
    pub(super) body: Value,
    pub(super) items: Vec<Value>,
}

fn diff(c: &Connection, fmt: &str, from: &str, to: &str) -> CoreResult<Preview> {
    diff_on(c, fmt, from, to, None)
}

pub(super) fn diff_on(
    c: &Connection, fmt: &str, from: &str, to: &str, as_of: Option<&str>,
) -> CoreResult<Preview> {
    let format = Format::parse(fmt)?;
    if validate_exact_iso_date(from).is_err() || validate_exact_iso_date(to).is_err() || from > to {
        return Err(invalid("invalid_period"));
    }
    if from[..4] != to[..4] {
        return Err(invalid("export_period_cross_year"));
    }
    let year = from[..4].parse().map_err(|_| invalid("invalid_period"))?;
    let mut book = journal::journals_on(c, year, as_of)?;
    book.journal
        .retain(|j| (from..=to).contains(&j.date.as_str()));
    // Each key has its own history, even across overlapping date ranges.
    let mut last = BTreeMap::new();
    let history = rows(
        c,
        "WITH history AS (
             SELECT journal_key,source,source_id,journal_date AS date,memo,amount,
            content_sha256,
                    batch_id AS last_batch_id,change_kind,
                    row_number() OVER (PARTITION BY journal_key ORDER BY batch_id DESC)
            AS position
             FROM export_batch_items i JOIN export_batches b ON b.id=i.batch_id
             WHERE b.status='issued' AND b.format=?1 AND journal_date BETWEEN ?2 AND ?3
         )
         SELECT journal_key,source,source_id,date,memo,amount,content_sha256,last_batch_id
         FROM history WHERE position=1 AND change_kind!='removed'",
        params![fmt, from, to],
    )?;
    for row in history {
        let key = row["journalKey"].as_str().unwrap().to_owned();
        last.insert(key, row);
    }
    let mut seq = HashMap::new();
    let mut items = vec![];
    for j in &book.journal {
        let base = format!("{}:{}:{}", j.source.key(), j.source_id, j.date);
        let n = seq.entry(base.clone()).or_insert(0);
        let key = format!("{base}:{n}");
        *n += 1;
        let sha = hash(
            &json!({"v":1,"source":j.source,"sourceId":j.source_id,"date":j.date,"memo":j.memo,"debit":j.debit,"credit":j.credit}),
        )?;
        let old = last.remove(&key);
        let status = match &old {
            None => "unexported",
            Some(v) if v["contentSha256"] == sha => "exported",
            _ => "changed",
        };
        let amount = yen_total(j.debit.iter().map(|l| i128::from(l.amount)).sum())?;
        items.push(json!({"journalKey":key,"source":j.source,"sourceId":j.source_id,"date":j.date,"memo":j.memo,"amount":amount,"contentSha256":sha,"status":status,"lastBatchId":old.map(|v|v["lastBatchId"].clone())}));
    }
    for mut row in last.into_values() {
        row["status"] = json!("removed");
        items.push(row);
    }
    let mut summary = BTreeMap::from([
        ("changed", 0),
        ("exported", 0),
        ("unexported", 0),
        ("removed", 0),
    ]);
    for item in &items {
        *summary.get_mut(item["status"].as_str().unwrap()).unwrap() += 1;
    }
    let digest = hash(&(fmt, from, to, &items))?;
    let body = json!({"format":fmt,"from":from,"to":to,"summary":summary,"digest":digest,"warnings":book.warnings,"journals":items});
    Ok(Preview {
        book,
        year,
        format,
        body,
        items,
    })
}

fn batches(
    c: &Connection,
    id: Option<i64>,
    fmt: Option<&String>,
    year: Option<&String>,
) -> CoreResult<Vec<Value>> {
    rows(
        c,
        "SELECT id,format,period_from,period_to,mode,status,hash_version,journal_count,
            debit_total,credit_total,filename,csv_sha256,note,created_at,voided_at,void_reason FROM
            export_batches WHERE (?1 IS NULL OR id=?1) AND (?2 IS NULL OR format=?2) AND (?3 IS NULL
            OR substr(period_from,1,4)=?3) ORDER BY id DESC",
        params![id, fmt, year],
    )
}

fn batch(c: &Connection, id: i64) -> CoreResult<Value> {
    batches(c, Some(id), None, None)?
        .pop()
        .ok_or_else(|| CoreError::not_found("export_batch"))
}

fn create(c: &Connection, req: Request, actor: &str) -> CoreResult<Value> {
    if req.confirm != Some(true) || req.digest.is_none() {
        return Err(invalid("export_confirmation_required"));
    }
    let full = match req.mode.as_str() {
        "full" => true,
        "diff" => false,
        _ => return Err(invalid("invalid_payload")),
    };
    let Preview {
        mut book,
        year,
        format,
        body,
        mut items,
    } = diff(c, &req.format, &req.from, &req.to)?;
    if body["digest"].as_str() != req.digest.as_deref() {
        return Err(conflict("export_preview_stale"));
    }
    if !full {
        // Current entries come first in journal order. Removed keys have no CSV row.
        let mut current = items.iter();
        book.journal
            .retain(|_| current.next().unwrap()["status"] != "exported");
        items.retain(|i| i["status"] != "exported");
        if items.is_empty() {
            return Err(conflict("nothing_to_export"));
        }
    }
    let rendered = journal::render(book, year, format)?;
    let csv = rendered.csv();
    let sha = hex::encode(Sha256::digest(csv.as_bytes()));
    c.execute(
        "INSERT INTO export_batches(format,period_from,period_to,mode,journal_count,debit_total,
            credit_total,filename,csv_sha256,csv_text,note)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            req.format,
            req.from,
            req.to,
            req.mode,
            rendered.journals.len(),
            rendered.totals.debit,
            rendered.totals.credit,
            rendered.filename,
            sha,
            csv,
            req.note,
        ],
    )?;
    let id = c.last_insert_rowid();
    let mut manual = vec![];
    for mut item in items {
        let kind = match item["status"].as_str() {
            Some("exported") => "unchanged",
            Some("unexported") => "new",
            Some("removed") => "removed",
            _ => "changed",
        };
        c.execute(
            "INSERT INTO export_batch_items(batch_id,journal_key,source,source_id,journal_date,
            change_kind,content_sha256,memo,amount)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id,
                item["journalKey"].as_str(),
                item["source"].as_str(),
                item["sourceId"].as_i64(),
                item["date"].as_str(),
                kind,
                item["contentSha256"].as_str(),
                item["memo"].as_str(),
                item["amount"].as_i64()
            ],
        )?;
        if matches!(kind, "removed" | "changed") {
            item["kind"] = json!(kind);
            manual.push(item)
        }
    }
    let out = batch(c, id)?;
    audit(c, actor, "export_batch", "create", id, None, Some(&out))?;
    Ok(json!({"batch":out,"csv":csv,"manualActions":manual}))
}

pub(crate) fn route(
    c: &mut Connection,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let tx = c.transaction_with_behavior(if m == "GET" {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    let get = |k: &str| q.get(k).map(String::as_str).unwrap_or_default();
    let out = match (m, path) {
        ("GET", ["diff"]) => {
            ApiResponse::ok(diff(&tx, get("format"), get("from"), get("to"))?.body)
        }
        ("POST", ["batches"]) => ApiResponse::created(create(&tx, input(body)?, actor)?),
        ("GET", ["batches"]) => {
            ApiResponse::ok(batches(&tx, None, q.get("format"), q.get("year"))?)
        }
        ("GET", ["batches", s]) => {
            let id = id(s)?;
            let mut b = batch(&tx, id)?;
            b["items"] = json!(rows(
                &tx,
                "SELECT * FROM export_batch_items WHERE batch_id=?1 ORDER BY id",
                [id]
            )?);
            ApiResponse::ok(b)
        }
        ("GET", ["batches", s, "csv"]) => {
            let id = id(s)?;
            batch(&tx, id)?;
            ApiResponse::csv(tx.query_row(
                "SELECT csv_text FROM export_batches WHERE id=?1",
                [id],
                |r| r.get(0),
            )?)
        }
        ("POST", ["batches", s, "void"]) => {
            let id = id(s)?;
            let reason = void_reason(body)?;
            let old = batch(&tx, id)?;
            if old["status"] != "issued" {
                return Err(conflict("export_batch_voided"));
            }
            tx.execute(
                "UPDATE export_batches SET status='voided',voided_at=CURRENT_TIMESTAMP,void_reason=?2
            WHERE id=?1",
                params![id, reason],
            )?;
            let new = batch(&tx, id)?;
            audit(
                &tx,
                actor,
                "export_batch",
                "void",
                id,
                Some(&old),
                Some(&new),
            )?;
            ApiResponse::ok(new)
        }
        _ => return Err(CoreError::not_found("accounting-export")),
    };
    tx.commit()?;
    Ok(out)
}
