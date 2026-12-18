use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::CoreResult;
use crate::rules::calendar::rule_pack_alerts;
use crate::util::dates::{diff_days, due_status, today_iso, DueStatus};

const DEFAULT_SOON_DAYS: i64 = 14;
const DEFAULT_STALE_DAYS: i64 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgendaAlert {
    pub kind: String,
    pub severity: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(rename = "ref")]
    pub reference: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodayAgenda {
    pub today: String,
    pub alerts: Vec<AgendaAlert>,
}

#[derive(Debug, Clone, Default)]
pub struct TodayAgendaOptions {
    pub soon_days: Option<i64>,
    pub stale_days: Option<i64>,
}

pub fn today_agenda(
    conn: &Connection,
    today: Option<&str>,
    opts: TodayAgendaOptions,
) -> CoreResult<TodayAgenda> {
    let today_str = match today {
        Some(s) => s.to_string(),
        None => today_iso(),
    };
    let soon_days = opts.soon_days.unwrap_or(DEFAULT_SOON_DAYS);
    let stale_days = opts.stale_days.unwrap_or(DEFAULT_STALE_DAYS);

    let mut alerts = Vec::new();
    alerts.extend(super::ar_followups::agenda_alerts(conn, &today_str, soon_days)?);
    alerts.extend(obligation_alerts(conn, &today_str, soon_days)?);
    alerts.extend(task_alerts(conn, &today_str, soon_days)?);
    alerts.extend(document_review_alerts(conn, &today_str, soon_days)?);
    alerts.extend(backup_alerts(conn, &today_str, stale_days)?);
    alerts.extend(rule_pack_alerts(conn, &today_str, soon_days)?);
    alerts.extend(crate::services::cashflow::shortage_alert(conn, &today_str)?);
    alerts.extend(crate::services::subcontracts::agenda_alerts(
        conn, &today_str, soon_days,
    )?);
    alerts.extend(crate::services::sidejob_payroll::agenda_alerts(
        conn, &today_str, soon_days,
    )?);

    let mut recurring = conn.prepare("SELECT id, plan_name, next_billing_date FROM recurring_billings
        WHERE status='active' AND next_billing_date <= ?1 ORDER BY id")?;
    let mut rows = recurring.query([&today_str])?;
    while let Some(row) = rows.next()? {
        let date: String = row.get(2)?;
        alerts.push(AgendaAlert {
            kind: "recurring_billing".into(),
            severity: if date < today_str { "overdue" } else { "due_soon" }.into(),
            title: format!("定期請求の生成待ち: {}", row.get::<_, String>(1)?),
            due_date: Some(date),
            reference: BTreeMap::from([("recurringBillingId".into(), row.get::<_, i64>(0)?.into())]),
        });
    }

    alerts.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then_with(|| {
                a.due_date
                    .as_deref()
                    .unwrap_or("9999-12-31")
                    .cmp(b.due_date.as_deref().unwrap_or("9999-12-31"))
            })
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.title.cmp(&b.title))
    });

    Ok(TodayAgenda {
        today: today_str,
        alerts,
    })
}

fn obligation_alerts(
    conn: &Connection,
    today: &str,
    soon_days: i64,
) -> CoreResult<Vec<AgendaAlert>> {
    let mut stmt = conn.prepare(
        "SELECT id, category, title, due_date, status
         FROM obligations
         WHERE due_date IS NOT NULL
         ORDER BY due_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, category, title, due_date, status) = r?;
        if super::obligations::is_closed(&status) {
            continue;
        }
        let ds = due_status(due_date.as_deref(), today, soon_days)?;
        let sev = match ds {
            DueStatus::Overdue => "overdue",
            DueStatus::DueSoon => "due_soon",
            _ => continue,
        };
        let mut reference = BTreeMap::new();
        reference.insert("type".into(), Value::String("obligation".into()));
        reference.insert("id".into(), Value::from(id));
        reference.insert("category".into(), Value::String(category));
        reference.insert("status".into(), Value::String(status));
        out.push(AgendaAlert {
            kind: "obligation".into(),
            severity: sev.into(),
            title,
            due_date,
            reference,
        });
    }
    Ok(out)
}

fn task_alerts(conn: &Connection, today: &str, soon_days: i64) -> CoreResult<Vec<AgendaAlert>> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, title, status, priority, due_date
         FROM tasks
         WHERE due_date IS NOT NULL AND status <> 'done'
         ORDER BY due_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, project_id, title, status, priority, due_date) = r?;
        let ds = due_status(due_date.as_deref(), today, soon_days)?;
        let sev = match ds {
            DueStatus::Overdue => "overdue",
            DueStatus::DueSoon => "due_soon",
            _ => continue,
        };
        let mut reference = BTreeMap::new();
        reference.insert("type".into(), Value::String("task".into()));
        reference.insert("id".into(), Value::from(id));
        reference.insert(
            "projectId".into(),
            project_id.map(Value::from).unwrap_or(Value::Null),
        );
        reference.insert("status".into(), Value::String(status));
        reference.insert("priority".into(), Value::String(priority));
        out.push(AgendaAlert {
            kind: "task".into(),
            severity: sev.into(),
            title,
            due_date,
            reference,
        });
    }
    Ok(out)
}

fn document_review_alerts(
    conn: &Connection,
    today: &str,
    soon_days: i64,
) -> CoreResult<Vec<AgendaAlert>> {
    let mut stmt = conn.prepare(
        "SELECT id, doc_type, title, version_label, state, next_review_date
         FROM document_versions
         WHERE next_review_date IS NOT NULL AND state <> 'archived'
         ORDER BY next_review_date ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for r in rows {
        let (id, doc_type, title, version_label, state, next_review_date) = r?;
        let ds = due_status(next_review_date.as_deref(), today, soon_days)?;
        let sev = match ds {
            DueStatus::Overdue => "overdue",
            DueStatus::DueSoon => "due_soon",
            _ => continue,
        };
        let mut reference = BTreeMap::new();
        reference.insert("type".into(), Value::String("document_version".into()));
        reference.insert("id".into(), Value::from(id));
        reference.insert("docType".into(), Value::String(doc_type));
        reference.insert("versionLabel".into(), Value::String(version_label));
        reference.insert("state".into(), Value::String(state));
        out.push(AgendaAlert {
            kind: "document_review".into(),
            severity: sev.into(),
            title: format!("{title} の見直し"),
            due_date: next_review_date,
            reference,
        });
    }
    Ok(out)
}

fn backup_alerts(conn: &Connection, today: &str, stale_days: i64) -> CoreResult<Vec<AgendaAlert>> {
    let latest: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, created_at FROM backup_history ORDER BY created_at DESC, id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((id, created_at)) = latest else {
        let mut reference = BTreeMap::new();
        reference.insert("type".into(), Value::String("backup_history".into()));
        reference.insert("reason".into(), Value::String("empty".into()));
        return Ok(vec![AgendaAlert {
            kind: "backup".into(),
            severity: "overdue".into(),
            title: "バックアップ未実施".into(),
            due_date: None,
            reference,
        }]);
    };

    let last_backup_date: String = created_at.chars().take(10).collect();
    if diff_days(today, &last_backup_date)? < stale_days {
        return Ok(Vec::new());
    }

    let mut reference = BTreeMap::new();
    reference.insert("type".into(), Value::String("backup_history".into()));
    reference.insert("id".into(), Value::from(id));
    reference.insert(
        "lastBackupDate".into(),
        Value::String(last_backup_date.clone()),
    );
    Ok(vec![AgendaAlert {
        kind: "backup".into(),
        severity: "overdue".into(),
        title: "バックアップ未実施".into(),
        due_date: Some(last_backup_date),
        reference,
    }])
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "overdue" => 0,
        "due_soon" => 1,
        _ => 2,
    }
}
