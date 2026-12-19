//! 年次決算の読み取り専用診断。パックからは同じスナップショットを渡す。
use super::{
    accounting_export::Format,
    export_batches, period_guard, receivables,
    records::{invalid, rows},
    subcontracts,
};
use crate::{
    error::{CoreError, CoreResult},
    rules::{resolver::resolve_rules_on, schema::valid_year},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

pub(super) const NOTICE: &str = "本診断・本パックは申告準備のための実務メモです。最終的な税務判断は、税理士等の専門家に確認のうえご自身で行ってください。";

pub(crate) fn parse_format(value: &str) -> CoreResult<Format> {
    Format::parse(value).map_err(|_| invalid("invalid_format"))
}
pub(super) fn validate_year(year: i32) -> CoreResult<()> {
    valid_year(year).map_err(|_| invalid("invalid_year"))
}

pub fn preflight(
    conn: &mut Connection,
    year: i32,
    format: Option<Format>,
    as_of: &str,
) -> CoreResult<Value> {
    let tx = conn.transaction()?;
    let result = collect(&tx, year, format, as_of)?;
    tx.commit()?;
    Ok(result)
}

fn sample(id: &Value, label: &str) -> Value {
    json!({"id":id,"label":format!("{label} #{id}")})
}

fn journal_diff(
    tx: &Connection,
    format: Option<Format>,
    from: &str,
    to: &str,
    as_of: &str,
) -> CoreResult<(Vec<Value>, Value)> {
    let formats = match format {
        Some(f) => vec![f.key().to_owned()],
        None => tx
            .prepare(
                "SELECT DISTINCT format FROM export_batches
             WHERE status='issued' AND period_from<=?2 AND period_to>=?1
             ORDER BY format",
            )?
            .query_map([from, to], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?,
    };
    let mut samples = vec![];
    let mut details = vec![];
    for fmt in formats {
        let diff = export_batches::diff_on(tx, &fmt, from, to, Some(as_of))?;
        let mut summary = diff.body["summary"].clone();
        summary["format"] = json!(fmt);
        details.push(summary);
        for row in diff.items {
            if row["status"] == "changed" || row["status"] == "unexported" {
                samples.push(json!({
                    "id": row["journalKey"],
                    "label": format!("{} {}",fmt,row["status"].as_str().unwrap_or_default())
                }));
            }
        }
    }
    samples.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let mut result = json!({"formats":details});
    if details.is_empty() {
        result["status"] = json!("no_export_history");
    }
    Ok((samples, result))
}

pub(super) fn received(tx: &Connection, year: i32) -> CoreResult<Vec<Value>> {
    subcontracts::received_reports_in_tx(tx, Some(year))?
        .into_iter()
        .map(|r| Ok(serde_json::to_value(r)?))
        .collect()
}

pub(super) fn collect(
    tx: &Connection,
    year: i32,
    format: Option<Format>,
    as_of: &str,
) -> CoreResult<Value> {
    validate_year(year)?;
    let day = receivables::resolve_as_of(Some(as_of))?;
    let from = format!("{year}-01-01");
    let to = format!("{year}-12-31");
    let next = format!("{}-01-01", year + 1);
    let (period, deposits) = period_guard::period_with_samples(tx, &year.to_string())?;
    let closure = json!({
        "status": period["status"],
        "hardLocked": period["status"]=="hard_locked",
        "closedAt": period["closedAt"],
        "filedOn": period["filedOn"],
        "reopenedAt": period["reopenedAt"]
    });
    let mut items = vec![];
    let mut blockers = 0usize;
    let mut warnings = 0usize;
    let mut blocker_items = 0;
    let mut warning_items = 0;
    let mut add = |key: &str,
                   blocker: bool,
                   source: Option<&str>,
                   mut samples: Vec<Value>,
                   details: Value|
     -> CoreResult<()> {
        let count = samples.len();
        if blocker {
            blockers += count;
            blocker_items += usize::from(count > 0);
        } else {
            warnings += count;
            warning_items += usize::from(count > 0);
        }
        samples.truncate(20);
        let checked: Option<String> = tx.query_row(
            "SELECT (SELECT checked_on FROM sources WHERE id=?1)",
            [source],
            |r| r.get(0),
        )?;
        items.push(json!({
            "key": key,
            "severity": if blocker{"blocker"}else{"warning"},
            "sourceId": source,
            "checkedOn": checked,
            "count": count,
            "scope": if key=="unfiled_inbox"{"all"}else{"year"},
            "samples": samples,
            "truncated": count>20,
            "details": details
        }));
        Ok(())
    };
    let inbox = rows(
        tx,
        "SELECT i.id FROM attachment_inbox i JOIN attachments a ON a.id=i.attachment_id
         WHERE i.status='pending' AND a.deleted_at IS NULL ORDER BY i.id",
        [],
    )?;
    add(
        "unfiled_inbox",
        false,
        Some("S16"),
        inbox
            .iter()
            .map(|r| sample(&r["id"], "未整理証憑"))
            .collect(),
        json!({}),
    )?;
    add(
        "unmatched_deposits",
        true,
        Some("S2"),
        deposits
            .iter()
            .map(|id| sample(&json!(id), "未消込入金"))
            .collect(),
        json!({}),
    )?;
    let (samples, details) = journal_diff(tx, format, &from, &to, as_of)?;
    add("journal_export_diff", false, None, samples, details)?;
    let mut reports = received(tx, year)?;
    reports.sort_by_key(|r| r["id"].as_i64());
    add(
        "withholding_report_discrepancy",
        true,
        Some("S20"),
        reports
            .iter()
            .filter(|r| {
                r["reconciliationStatus"] == "discrepancy"
                    || (r["staleResolution"] == true && r["liveStatus"] == "discrepancy")
            })
            .map(|r| sample(&r["id"], "受領調書"))
            .collect(),
        json!({}),
    )?;
    let deductions = rows(
        tx,
        "SELECT id FROM deduction_records
         WHERE fiscal_year=?1 AND certificate_received_flag=0 ORDER BY id",
        [year],
    )?;
    add(
        "missing_deduction_certificates",
        false,
        Some("S22"),
        deductions
            .iter()
            .map(|r| sample(&r["id"], "控除証明書"))
            .collect(),
        json!({}),
    )?;
    let ids = tx
        .prepare(
            "SELECT id FROM orders WHERE ordered_at>=?1 AND ordered_at<?2
          UNION SELECT order_id FROM order_receivable_events
          WHERE kind='refund' AND effective_on>=?1 AND effective_on<?2 ORDER BY 1",
        )?
        .query_map(params![from, next], |r| r.get(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    let refunds = receivables::for_ids(tx, day, &ids)?;
    add(
        "legacy_refund_unknown_amount",
        true,
        Some("S2"),
        refunds
            .iter()
            .filter(|r| r.warnings.iter().any(|w| w == "unknown_refund_amount"))
            .map(|r| sample(&json!(r.id), "返金額不明"))
            .collect(),
        json!({}),
    )?;
    let expenses = rows(
        tx,
        "SELECT id FROM expenses
          WHERE spent_at>=?1 AND spent_at<?2 AND attachment_id IS NULL ORDER BY id",
        params![from, next],
    )?;
    add(
        "expenses_without_evidence",
        false,
        Some("S16"),
        expenses
            .iter()
            .map(|r| sample(&r["id"], "証憑未添付経費"))
            .collect(),
        json!({}),
    )?;
    let rule_pack = match resolve_rules_on(tx, year, as_of) {
        Ok(r) => {
            let mut entries: Vec<_> = r
                .provisional
                .into_iter()
                .filter(|p| !p.overridden)
                .collect();
            entries.sort_by(|a, b| a.path.cmp(&b.path));
            add(
                "provisional_rules",
                false,
                None,
                entries
                    .iter()
                    .map(|p| json!({"id":p.path,"label":p.warning()}))
                    .collect(),
                json!({"entries":entries}),
            )?;
            json!({
                "status": "ok",
                "packId": r.pack.pack_id,
                "sha256": r.pack.sha256,
                "resolvedSha256": r.resolved_sha256,
                "resolution": r.resolution,
                "snapshotId": r.snapshot_id,
                "provisionalCount": entries.len()
            })
        }
        Err(CoreError::NotFound(_)) => {
            add(
                "provisional_rules",
                false,
                None,
                vec![json!({"id":year,"label":"対象年分のルールパックが未収録です。"})],
                json!({"rulePackStatus":"missing","entries":[]}),
            )?;
            json!({
                "status": "missing",
                "packId": null,
                "sha256": null,
                "resolvedSha256": null,
                "resolution": null,
                "snapshotId": null,
                "provisionalCount": null
            })
        }
        Err(e) => return Err(e),
    };
    Ok(json!({
        "year": year,
        "asOf": as_of,
        "closure": closure,
        "rulePack": rule_pack,
        "summary": {
            "blockers": blockers,
            "warnings": warnings,
            "blockerItems": blocker_items,
            "warningItems": warning_items,
            "readyToClose": blockers==0
        },
        "items": items,
        "notice": NOTICE
    }))
}
