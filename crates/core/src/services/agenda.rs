use std::collections::BTreeMap;

use chrono::Datelike;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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
    alerts.extend(restore_drill_alerts(conn, &today_str)?);
    alerts.extend(backup_alerts(conn, &today_str, stale_days)?);
    alerts.extend(rule_pack_alerts(conn, &today_str, soon_days)?);
    alerts.extend(crate::services::cashflow::shortage_alert(conn, &today_str)?);
    alerts.extend(crate::services::subcontracts::agenda_alerts(
        conn, &today_str, soon_days,
    )?);
    alerts.extend(crate::services::sidejob_payroll::agenda_alerts(
        conn, &today_str, soon_days,
    )?);

    if let Some(checklist) = year_transition_checklist(conn, &today_str, soon_days, &alerts)? {
        alerts.push(checklist);
    }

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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChecklistItem {
    key: &'static str,
    title: String,
    due_date: String,
    status: &'static str,
    source_id: Option<&'static str>,
    covered_by: Vec<&'static str>,
    obligation_id: Option<i64>,
}

impl ChecklistItem {
    fn new(
        key: &'static str,
        title: impl Into<String>,
        due_date: String,
        source_id: Option<&'static str>,
    ) -> Self {
        Self {
            key,
            title: title.into(),
            due_date,
            source_id,
            status: "todo",
            covered_by: Vec::new(),
            obligation_id: None,
        }
    }

    fn covered(&mut self, conn: &Connection, year: i32) -> CoreResult<bool> {
        let row = conn.query_row(
            "SELECT id,status FROM obligations WHERE fiscal_year=?1 AND rule_key=?2 ORDER BY id LIMIT 1",
            rusqlite::params![year, self.key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        ).optional()?;
        let Some((id, status)) = row else {
            return Ok(false);
        };
        if super::obligations::is_closed(&status) {
            self.status = "done";
        } else {
            self.status = "scheduled";
            self.obligation_id = Some(id);
            self.covered_by.push("obligation");
        }
        Ok(true)
    }
}

fn year_transition_checklist(
    conn: &Connection,
    today: &str,
    soon_days: i64,
    alerts: &[AgendaAlert],
) -> CoreResult<Option<AgendaAlert>> {
    use super::sidejob_payroll::{move_due, remittances};
    let today = today.get(..10).unwrap_or_default();
    let date = crate::util::dates::validate_exact_iso_date(today)?;
    let from = match date.month() {
        12 => date.year(),
        1 | 2 => date.year() - 1,
        _ => return Ok(None),
    };
    let to = from + 1;
    let mut calendar = ChecklistItem::new(
        "next_year_calendar",
        format!("{to}年分の税務カレンダーを生成"),
        format!("{from}-12-31"),
        None,
    );
    if !crate::rules::loader::has_active_pack(conn, to)? {
        calendar.status = "blocked";
        calendar.covered_by.push("rule_pack_missing_year");
    } else if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM obligations WHERE fiscal_year=?1 AND auto_generated=1)",
        [to],
        |r| r.get(0),
    )? {
        calendar.status = "done";
    }

    // The salary report already covers all paid workers in this window, even before due_soon.
    let salary_report = alerts.iter().any(|a| {
        a.kind == "payroll_salary_report"
            && a.reference.get("fiscalYear").and_then(Value::as_i64) == Some(i64::from(from))
    });
    let mut withholding = ChecklistItem::new(
        "withholding_special_remittance",
        "源泉所得税の納付を確認",
        move_due(conn, to, 1, 20)?,
        Some("S20"),
    );
    if !withholding.covered(conn, from)? {
        let january = format!("{to}-01-");
        if super::subcontracts::outstanding_withholding(conn, today, false)?
            .iter()
            .any(|d| d.due_date.starts_with(&january))
        {
            withholding.covered_by.push("subcontract_withholding");
        }
        if salary_report
            && remittances(conn, Some(from), today)?
                .iter()
                .any(|d| d.due_date.starts_with(&january))
        {
            withholding.covered_by.push("payroll_withholding");
        }
        withholding.status = if withholding.covered_by.is_empty() {
            "not_applicable"
        } else {
            "scheduled"
        };
    }

    let deadline = move_due(conn, to, 1, 31)?;
    let mut assets = ChecklistItem::new(
        "depreciable_asset_return",
        "償却資産を申告",
        deadline.clone(),
        Some("S18"),
    );
    if !assets.covered(conn, from)?
        && !conn.query_row::<bool, _, _>(
            "SELECT EXISTS(SELECT 1 FROM fixed_assets WHERE depreciable_asset_tax_flag=1)",
            [],
            |r| r.get(0),
        )?
    {
        assets.status = "not_applicable";
    }
    let mut reports = ChecklistItem::new(
        "statutory_reports",
        "法定調書・給与支払報告書を確認",
        deadline,
        Some("S20"),
    );
    if !reports.covered(conn, from)? {
        let paid: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM subcontractor_orders
             WHERE status='paid' AND paid_on >= ?1 AND paid_on < ?2 AND paid_on < ?3)",
            rusqlite::params![format!("{from}-01-01"), format!("{to}-01-01"), format!("{today}~")],
            |r| r.get(0),
        )?;
        if !paid {
            if salary_report {
                reports.status = "scheduled";
                reports.covered_by.push("payroll_salary_report");
            } else {
                reports.status = "not_applicable";
            }
        }
    }

    let mut closing = ChecklistItem::new(
        "annual_closing",
        format!("{from}年分の帳簿を締める"),
        move_due(conn, to, 3, 15)?,
        Some("S22"),
    );
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM period_closures WHERE period_kind='year'
         AND period_key=?1 AND status IN ('soft_closed','hard_locked'))",
        [from.to_string()],
        |r| r.get(0),
    )? {
        closing.status = "done";
    }

    let items = [calendar, withholding, assets, reports, closing];
    let open = items
        .iter()
        .filter(|i| matches!(i.status, "todo" | "blocked"));
    let open_count = open.clone().count();
    let earliest = open.map(|i| &i.due_date).min();
    let due = earliest.or_else(|| {
        items
            .iter()
            .filter(|i| i.status == "scheduled")
            .map(|i| &i.due_date)
            .min()
    });
    let Some(due) = due else { return Ok(None) };
    let severity = match due_status(earliest.map(String::as_str), today, soon_days)? {
        DueStatus::Overdue => "overdue",
        DueStatus::DueSoon => "due_soon",
        _ => "info",
    };
    Ok(Some(AgendaAlert {
        kind: "year_transition_checklist".into(),
        severity: severity.into(),
        title: format!("年跨ぎチェックリスト（{from}年分の締め・{to}年分の準備）"),
        due_date: Some(due.clone()),
        reference: BTreeMap::from([
            ("fromYear".into(), json!(from)),
            ("toYear".into(), json!(to)),
            ("openCount".into(), json!(open_count)),
            ("items".into(), json!(items)),
        ]),
    }))
}

const RESTORE_DRILL_INTERVAL_DAYS: i64 = 90;

fn restore_drill_alerts(conn: &Connection, today: &str) -> CoreResult<Vec<AgendaAlert>> {
    let last: Option<String> = conn.query_row(
        "SELECT substr(MAX(tested_at),1,10) FROM restore_test_logs WHERE result='success'",
        [],
        |r| r.get(0),
    )?;
    let interval = RESTORE_DRILL_INTERVAL_DAYS;
    let (reason, severity, days, due_date) = if let Some(date) = &last {
        let days = diff_days(today, date)?;
        if days <= interval {
            return Ok(vec![]);
        }
        (
            "stale",
            "overdue",
            Some(days),
            Some(crate::util::dates::add_days(date, interval)?),
        )
    } else {
        if !conn.query_row("SELECT EXISTS(SELECT 1 FROM backup_history)", [], |r| {
            r.get::<_, bool>(0)
        })? {
            return Ok(vec![]);
        }
        ("never", "due_soon", None, None)
    };
    Ok(vec![AgendaAlert {
        kind: "restore_drill".into(),
        title: "復元テスト(復元ドリル)を実施してください".into(),
        severity: severity.into(),
        due_date,
        reference: BTreeMap::from([
            ("type".into(), json!("restore_test_logs")),
            ("reason".into(), json!(reason)),
            ("lastSuccessOn".into(), json!(last)),
            ("daysSince".into(), json!(days)),
            ("intervalDays".into(), json!(interval)),
        ]),
    }])
}
