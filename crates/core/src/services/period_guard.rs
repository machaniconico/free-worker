use super::{
    backup::{create_backup_v2, CreateBackupOptions},
    records::*,
};
use crate::{
    audit::write_audit,
    error::{CoreError, CoreResult},
    router::{ApiResponse, RouterContext},
    util::dates::{today_iso, validate_exact_iso_date, validate_year_month},
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
};

pub struct ClosingOverride {
    pub reason: String,
}
thread_local! {static OVERRIDE:RefCell<Option<ClosingOverride>>=const{RefCell::new(None)};}
pub struct ScopeGuard(Option<ClosingOverride>, std::marker::PhantomData<*mut ()>);
impl Drop for ScopeGuard {
    fn drop(&mut self) {
        OVERRIDE.replace(self.0.take());
    }
}
pub fn scope(o: Option<ClosingOverride>) -> ScopeGuard {
    ScopeGuard(OVERRIDE.replace(o), std::marker::PhantomData)
}

pub(super) fn reason(s: Option<&str>) -> CoreResult<&str> {
    s.map(str::trim)
        .filter(|r| (1..=200).contains(&r.chars().count()) && !r.chars().any(char::is_control))
        .ok_or_else(|| invalid("reason_required"))
}

pub(crate) fn extract(body: &mut Value) -> CoreResult<Option<ClosingOverride>> {
    let Some(o) = body
        .as_object_mut()
        .and_then(|m| m.remove("closingOverride"))
    else {
        return Ok(None);
    };
    let err = || invalid("invalid_closing_override");
    if o["confirm"] != true || o.as_object().map(|m| m.len()) != Some(2) {
        return Err(err());
    }
    Ok(Some(ClosingOverride {
        reason: reason(o["reason"].as_str()).map_err(|_| err())?.into(),
    }))
}
pub(crate) struct Touch<'a> {
    pub entity: &'a str,
    pub entity_id: Option<i64>,
    pub dates: &'a [&'a str],
    pub years: &'a [i32],
}

pub(super) fn dates(
    c: &Connection,
    actor: &str,
    entity: &str,
    entity_id: Option<i64>,
    dates: &[&str],
) -> CoreResult<()> {
    assert_writable(
        c,
        actor,
        Touch {
            entity,
            entity_id,
            dates,
            years: &[],
        },
    )
}

pub(crate) fn assert_writable(c: &Connection, actor: &str, t: Touch<'_>) -> CoreResult<()> {
    if c.is_autocommit() {
        return Err(CoreError::Internal(
            "period guard requires transaction".into(),
        ));
    }
    let mut keys: BTreeSet<String> = t.years.iter().map(|y| format!("{y:04}")).collect();
    for d in t.dates {
        keys.extend(period_keys(d));
    }
    if keys.is_empty() {
        return Ok(());
    }
    let periods = rows(
        c,
        "SELECT period_kind AS kind,period_key AS key,status FROM period_closures
         WHERE period_key IN (SELECT value FROM json_each(?1)) AND status!='reopened'
         ORDER BY period_key",
        [serde_json::to_string(&keys)?],
    )?;
    if periods.is_empty() {
        return Ok(());
    }
    let reason = OVERRIDE.with_borrow(|o| o.as_ref().map(|v| v.reason.clone()));
    let hard = periods.iter().any(|p| p["status"] == "hard_locked");
    if hard || reason.is_none() {
        return Err(CoreError::PeriodClosed {
            code: if hard {
                "period_locked"
            } else {
                "period_soft_closed"
            },
            periods,
        });
    }
    for p in periods {
        let key = p["key"].as_str().unwrap();
        reopen(c, key, "override", reason.as_deref().unwrap(), None)?;
        write_audit(
            c, actor, "reopen", "period_closure", Some(format!("{}:{key}", kind(key)?)),
            Some(&p), Some(&json!({"status":"reopened","trigger":"override","reason":reason})),
        )?;
        write_audit(
            c,
            actor,
            "override",
            "period_closure",
            Some(format!("{}:{key}", kind(key)?)),
            Some(&p),
            Some(
                &json!({"reason":reason,"entityType":t.entity,"entityId":t.entity_id,"dates":t.dates}),
            ),
        )?;
    }
    Ok(())
}

/// 日付文字列から判定対象の期間キー(年・月)を取り出す。
/// 崩れた日付でも先頭 4 桁の年と、日部分の区切りが欠けた場合を含む YYYY-MM を判定する。
fn period_keys(d: &str) -> Vec<String> {
    if let Some(month) = d.get(..7).filter(|m| validate_year_month(m).is_ok()) {
        return vec![month.into(), month[..4].into()];
    }
    let b = d.as_bytes();
    let Some(year) = d.get(..4).filter(|y| y.bytes().all(|c| c.is_ascii_digit())) else {
        return vec![];
    };
    let mut out = vec![year.into()];
    // 区切り 1 文字の後に続く 1〜2 桁(3 桁目は数字以外)を月として読む。
    if b.len() > 5 && !b[4].is_ascii_digit() {
        let digits = b[5..].iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=2).contains(&digits) {
            let month: u32 = d[5..5 + digits].parse().unwrap_or(0);
            if (1..=12).contains(&month) {
                out.push(format!("{year}-{month:02}"));
            }
        }
    }
    out
}

fn kind(key: &str) -> CoreResult<&'static str> {
    if key.len() == 4 && key.bytes().all(|b| b.is_ascii_digit()) {
        Ok("year")
    } else if validate_year_month(key).is_ok() {
        Ok("month")
    } else {
        Err(invalid("invalid_period"))
    }
}

fn reopen(
    c: &Connection,
    key: &str,
    trigger: &str,
    reason: &str,
    sha: Option<&str>,
) -> CoreResult<()> {
    c.execute(
        "UPDATE period_closures SET status='reopened',reopened_at=CURRENT_TIMESTAMP,
            reopen_trigger=?2,reopen_reason=?3,unlock_backup_sha256=?4,updated_at=CURRENT_TIMESTAMP
            WHERE period_key=?1",
        params![key, trigger, reason, sha],
    )?;
    Ok(())
}

fn period(c: &Connection, key: &str) -> CoreResult<Value> {
    Ok(period_with_samples(c, key)?.0)
}

pub(super) fn period_with_samples(c: &Connection, key: &str) -> CoreResult<(Value, Vec<i64>)> {
    let mut v = rows(
        c,
        "SELECT period_key AS key, period_kind AS kind, status, closed_at, close_note,
         filed_on, reopened_at, reopen_reason, reopen_trigger, unlock_backup_sha256
         FROM period_closures WHERE period_key=?1",
        [key],
    )?
    .pop()
    .unwrap_or(json!({
        "key":key,"kind":kind(key)?,"status":"open","closedAt":null,
        "reopenedAt":null,"reopenReason":null,"reopenTrigger":null
    }));
    let (staged, withdrawals, ids): (i64, i64, String) = c.query_row(
        "SELECT count(*) FILTER(WHERE r.status='staged'),
         count(*) FILTER(WHERE r.id IS NULL AND b.direction='out' AND b.excluded_at IS NULL),
         json_group_array(b.id ORDER BY b.id) FILTER(WHERE r.id IS NULL AND b.direction='in' AND b.excluded_at IS NULL)
         FROM bank_transactions b LEFT JOIN reconciliations r
         ON r.bank_transaction_id=b.id AND r.status IN ('staged','confirmed')
         WHERE b.booked_on>=?1 AND b.booked_on<?2",
        params![key, format!("{key}~")],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let deposits: Vec<i64> = serde_json::from_str(&ids)?;
    v["counts"] = json!({"stagedReconciliations":staged,"unmatchedDeposits":deposits.len(),"unmatchedWithdrawals":withdrawals});
    v["effectiveStatus"] = v["status"].clone();
    if key.len() == 7 {
        let parent: String = c.query_row(
            "SELECT coalesce((SELECT status FROM period_closures WHERE period_key=?1),'open')",
            [&key[..4]],
            |r| r.get(0),
        )?;
        if parent == "hard_locked" || parent == "soft_closed" && v["status"] != "hard_locked" {
            v["effectiveStatus"] = json!(parent)
        }
    }
    Ok((v, deposits))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Close {
    mode: Option<String>,
    confirm: Option<bool>,
    note: Option<String>,
    filed_on: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reopen {
    confirm: Option<bool>,
    reason: Option<String>,
    passphrase: Option<String>,
}

fn check_parent(c: &Connection, key: &str) -> CoreResult<()> {
    if key.len() == 7 && period(c, &key[..4])?["status"] == "hard_locked" {
        return Err(conflict("period_locked"));
    }
    Ok(())
}

fn check_reopen(old: &Value, has_passphrase: bool) -> CoreResult<()> {
    if !matches!(old["status"].as_str(), Some("soft_closed" | "hard_locked")) {
        return Err(conflict("period_not_closed"));
    }
    if old["kind"] == "year" && old["status"] == "hard_locked" && !has_passphrase {
        return Err(invalid("unlock_backup_required"));
    }
    Ok(())
}

pub(crate) fn route(
    c: &mut Connection,
    ctx: &RouterContext,
    m: &str,
    path: &[&str],
    q: &HashMap<String, String>,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    if m == "GET" && path.is_empty() {
        let y = q.get("year").ok_or_else(|| invalid("invalid_period"))?;
        if kind(y)? != "year" {
            return Err(invalid("invalid_period"));
        }
        let tx = c.transaction()?;
        let year = period(&tx, y)?;
        let months = (1..=12)
            .map(|n| period(&tx, &format!("{y}-{n:02}")))
            .collect::<CoreResult<Vec<_>>>()?;
        return Ok(ApiResponse::ok(json!({"year":year,"months":months})));
    }
    let ("POST", [key, action @ ("close" | "reopen")]) = (m, path) else {
        return Err(CoreError::not_found("closing"));
    };
    let k = kind(key)?;
    let check_confirmation = |confirm| {
        if confirm == Some(true) {
            Ok(())
        } else {
            Err(invalid("closing_confirmation_required"))
        }
    };
    let mut sha = None;
    let mut why = None;
    if *action == "reopen" {
        let req: Reopen = input(body.clone())?;
        check_confirmation(req.confirm)?;
        why = Some(reason(req.reason.as_deref())?.to_owned());
        let pass = req.passphrase.filter(|s| !s.is_empty());
        // バックアップは別接続で履歴を書き込むため、作成前と書込トランザクション内で検証する。
        check_parent(c, key)?;
        check_reopen(&period(c, key)?, pass.is_some())?;
        if let Some(pass) = pass {
            sha = Some(
                create_backup_v2(
                    &ctx.db_file,
                    &pass,
                    &ctx.data_dir.join("backups"),
                    CreateBackupOptions {
                        kind: Some("auto".into()),
                        note: Some(format!("pre_{k}_unlock:{key}")),
                    },
                )?
                .sha256,
            );
        }
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_parent(&tx, key)?;
    let old = period(&tx, key)?;
    let mut warnings = vec![];
    let mut applied = None;
    if let Some(r) = why {
        check_reopen(&old, sha.is_some())?;
        reopen(&tx, key, "manual", &r, sha.as_deref())?;
    } else {
        let req: Close = input(body)?;
        check_confirmation(req.confirm)?;
        if *key >= &today_iso()[..key.len()] {
            return Err(invalid("period_not_ended"));
        }
        if let Some(d) = &req.filed_on {
            validate_exact_iso_date(d)?;
        }
        let hard = match req.mode.as_deref() {
            Some("hard") => true,
            Some("soft") => false,
            None => k == "year" || month_mode(&tx)? == "hard",
            _ => return Err(invalid("invalid_payload")),
        };
        applied = Some((hard, req.mode.is_some()));
        let status = if hard { "hard_locked" } else { "soft_closed" };
        if old["status"] == status {
            return Err(conflict("period_already_closed"));
        }
        if old["status"] == "hard_locked" {
            return Err(conflict("period_locked"));
        }
        if old["counts"]["stagedReconciliations"] != 0 {
            if hard {
                return Err(conflict("period_has_staged_work"));
            }
            warnings.push("period_has_staged_work");
        }
        if old["counts"]["unmatchedWithdrawals"] != 0 {
            if hard && withdrawal_policy(&tx)? == "block" {
                return Err(conflict("period_has_unmatched_withdrawals"));
            }
            warnings.push("period_has_unmatched_withdrawals");
        }
        tx.execute(
            "INSERT INTO period_closures(period_kind,period_key,status,closed_at,close_note,filed_on)
            VALUES(?1,?2,?3,CURRENT_TIMESTAMP,?4,?5)
        ON CONFLICT(period_kind,period_key) DO UPDATE SET status=excluded.status,
            closed_at=CURRENT_TIMESTAMP,close_note=excluded.close_note,filed_on=excluded.filed_on,
            reopened_at=NULL,reopen_reason=NULL,reopen_trigger=NULL,unlock_backup_sha256=NULL,
            updated_at=CURRENT_TIMESTAMP",
            params![k, key, status, req.note, req.filed_on],
        )?;
    }
    let mut out = period(&tx, key)?;
    if let Some((hard, explicit)) = applied {
        out["appliedMode"] = json!(if hard { "hard" } else { "soft" });
        out["modeSource"] = json!(if explicit { "explicit" } else { "default_policy" });
    }
    out["warnings"] = json!(warnings);
    write_audit(
        &tx,
        actor,
        action,
        "period_closure",
        Some(format!("{k}:{key}")),
        Some(&old),
        Some(&out),
    )?;
    tx.commit()?;
    Ok(ApiResponse::ok(out))
}

const MONTH_MODE: &str = "closing.month_default_mode";

fn month_mode(c: &Connection) -> CoreResult<&'static str> {
    Ok(if crate::settings::get_setting(c, MONTH_MODE)?.as_deref() == Some("hard") {
        "hard"
    } else {
        "soft"
    })
}

pub(crate) fn policy(c: &Connection) -> CoreResult<Value> {
    Ok(json!({"monthDefaultMode":month_mode(c)?, "yearDefaultMode":"hard"}))
}

pub(crate) fn set_policy(c: &mut Connection, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Policy {
        month_default_mode: String,
    }
    let req: Policy = input(body)?;
    let mode = req.month_default_mode.as_str();
    if !matches!(mode, "soft" | "hard") {
        return Err(invalid("invalid_payload"));
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = policy(&tx)?;
    let after = json!({"monthDefaultMode":mode, "yearDefaultMode":"hard"});
    if before != after {
        crate::settings::set_setting(&tx, MONTH_MODE, mode)?;
        write_audit(&tx, actor, "update", "app_setting", Some(MONTH_MODE.into()),
            Some(&before), Some(&after))?;
    }
    tx.commit()?;
    Ok(after)
}

const WITHDRAWALS: &str = "closing.unmatched_withdrawals_hard_policy";

fn withdrawal_policy(c: &Connection) -> CoreResult<String> {
    Ok(crate::settings::get_setting(c, WITHDRAWALS)?.unwrap_or_else(|| "warn".into()))
}

pub(crate) fn reconciliation_policy(
    c: &mut Connection,
    body: Option<Value>,
    actor: &str,
) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Policy {
        unmatched_withdrawals_on_hard_lock: String,
    }

    let tx = c.transaction_with_behavior(if body.is_some() {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let before = withdrawal_policy(&tx)?;
    let mut mode = before.clone();
    if let Some(body) = body {
        let req: Policy = input(body).map_err(|_| invalid("invalid_payload"))?;
        mode = req.unmatched_withdrawals_on_hard_lock;
        if !matches!(mode.as_str(), "warn" | "block") {
            return Err(invalid("invalid_payload"));
        }
        if before != mode {
            crate::settings::set_setting(&tx, WITHDRAWALS, &mode)?;
            write_audit(
                &tx,
                actor,
                "update",
                "app_setting",
                Some(WITHDRAWALS.into()),
                Some(&before),
                Some(&mode),
            )?;
        }
    }
    tx.commit()?;
    Ok(json!({"unmatchedWithdrawalsOnHardLock":mode}))
}
