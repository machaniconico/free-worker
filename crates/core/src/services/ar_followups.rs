use super::{
    agenda::AgendaAlert,
    receivables::{self, ReceivableScope},
    records::*,
};
use crate::{
    error::{CoreError, CoreResult},
    util::dates::{due_status, validate_exact_iso_date, DueStatus},
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const ENTITY: &str = "ar_followups";
const GET: &str = "SELECT * FROM ar_followups WHERE id=?1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Followup {
    order_id: i64,
    contacted_on: String,
    channel: String,
    #[serde(default = "no_response")]
    outcome: String,
    next_follow_up_on: Option<String>,
    note: Option<String>,
}
fn no_response() -> String {
    "no_response".into()
}

fn check_order(c: &Connection, id: i64) -> CoreResult<()> {
    if id <= 0 {
        return Err(invalid("invalid_id"));
    }
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM orders WHERE id=?1)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(CoreError::not_found("注文がありません"));
    }
    Ok(())
}

fn items(c: &Connection, id: i64) -> CoreResult<Vec<Value>> {
    rows(
        c,
        "SELECT * FROM ar_followups WHERE order_id=?1 ORDER BY contacted_on DESC,id DESC",
        [id],
    )
}

pub fn list(c: &Connection, id: i64) -> CoreResult<Value> {
    check_order(c, id)?;
    let items = items(c, id)?;
    let current=items.first().map(|x|json!({"followupId":x["id"],"lastContactedOn":x["contactedOn"],"nextFollowUpOn":x["nextFollowUpOn"]}));
    Ok(json!({"orderId":id,"items":items,"current":current}))
}

pub fn save(c: &mut Connection, id: Option<i64>, body: Value, actor: &str) -> CoreResult<Value> {
    if id.is_some() && body.get("orderId").is_some() {
        return Err(invalid("invalid_payload"));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = id.map(|id| one(&tx, GET, id)).transpose()?;
    let f: Followup = merged_input(old.as_ref(), body)?;
    check_order(&tx, f.order_id)?;
    validate_exact_iso_date(&f.contacted_on).map_err(|_| invalid("invalid_contacted_on"))?;
    if f.next_follow_up_on
        .as_ref()
        .is_some_and(|n| n < &f.contacted_on || validate_exact_iso_date(n).is_err())
    {
        return Err(invalid("invalid_next_follow_up"));
    }
    if !matches!(
        f.channel.as_str(),
        "email" | "phone" | "chat" | "letter" | "in_person" | "other"
    ) {
        return Err(invalid("invalid_channel"));
    }
    if !matches!(
        f.outcome.as_str(),
        "no_response" | "promised" | "partial_paid" | "disputed" | "other"
    ) {
        return Err(invalid("invalid_outcome"));
    }
    check_note(f.note.as_deref())?;
    let (key, action) = if let Some(id) = id {
        tx.execute("UPDATE ar_followups SET contacted_on=?1,channel=?2,outcome=?3,next_follow_up_on=?4,note=?5,updated_at=CURRENT_TIMESTAMP WHERE id=?6",
        params![f.contacted_on,f.channel,f.outcome,f.next_follow_up_on,f.note,id])?;
        (id, "update")
    } else {
        tx.execute("INSERT INTO ar_followups(order_id,contacted_on,channel,outcome,next_follow_up_on,note) VALUES(?1,?2,?3,?4,?5,?6)",
        params![f.order_id,f.contacted_on,f.channel,f.outcome,f.next_follow_up_on,f.note])?;
        (tx.last_insert_rowid(), "create")
    };
    let saved = one(&tx, GET, key)?;
    audit(&tx, actor, ENTITY, action, key, old.as_ref(), Some(&saved))?;
    tx.commit()?;
    Ok(saved)
}

pub(super) fn backup_for_order(c: &Connection, id: i64, actor: &str) -> CoreResult<()> {
    for item in items(c, id)? {
        deleting(c, actor, ENTITY, &item)?
    }
    Ok(())
}

pub fn delete(c: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    deleting(&tx, actor, ENTITY, &one(&tx, GET, id)?)?;
    tx.execute("DELETE FROM ar_followups WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Default)]
pub(super) struct Current {
    id: i64,
    pub count: i64,
    pub last: Option<String>,
    pub next: Option<String>,
}

pub(super) fn current(c: &Connection) -> CoreResult<BTreeMap<i64, Current>> {
    let mut stmt=c.prepare("SELECT order_id,id,contacted_on,next_follow_up_on,n FROM
      (SELECT *,count(*) OVER (PARTITION BY order_id) n,
      row_number() OVER (PARTITION BY order_id ORDER BY contacted_on DESC,id DESC) pos FROM ar_followups)
      WHERE pos=1")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            Current {
                id: r.get(1)?,
                last: r.get(2)?,
                next: r.get(3)?,
                count: r.get(4)?,
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub(super) fn agenda_alerts(
    c: &Connection,
    today: &str,
    soon: i64,
) -> CoreResult<Vec<AgendaAlert>> {
    let mut alerts = vec![];
    let mut contacts = current(c)?;
    if contacts.is_empty() {
        return Ok(alerts);
    }
    for r in receivables::list(
        c,
        receivables::resolve_as_of(Some(today))?,
        ReceivableScope::All,
    )? {
        if !r.included || r.outstanding_amount <= 0 {
            continue;
        }
        let Some(f) = contacts.remove(&r.id) else {
            continue;
        };
        let severity = match due_status(f.next.as_deref(), today, soon)? {
            DueStatus::Overdue => "overdue",
            DueStatus::DueSoon => "due_soon",
            _ => continue,
        };
        alerts.push(AgendaAlert {
            kind: "ar_followup_due".into(),
            severity: severity.into(),
            title: format!("入金フォロー: {}", r.order_no),
            due_date: f.next,
            reference: BTreeMap::from([
                ("orderId".into(), json!(r.id)),
                ("followupId".into(), json!(f.id)),
            ]),
        })
    }
    Ok(alerts)
}
