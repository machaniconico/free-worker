use free_worker_core::db::bootstrap_in_memory;
use free_worker_core::router::{dispatch, RouterContext};
use free_worker_core::settings::claim_startup_notification;
use serde_json::json;
use tempfile::TempDir;

fn ctx(dir: &TempDir) -> RouterContext {
    RouterContext {
        data_dir: dir.path().to_path_buf(),
        db_file: dir.path().join("app.db"),
    }
}

#[test]
fn tax_calendar_generate_and_list() {
    let dir = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let rc = ctx(&dir);

    let res = dispatch(
        &mut conn,
        &rc,
        "POST",
        "/api/tax-calendar/generate",
        Some(json!({"fiscalYear": 2025})),
    );
    assert_eq!(res.status, 200);
    let items = res.body["items"].as_array().unwrap();
    assert_eq!(res.body["inserted"].as_u64().unwrap(), items.len() as u64);
    assert!(items.len() > 0);
    assert_eq!(res.body["fiscalYear"].as_u64().unwrap(), 2025);

    let income_tax = items
        .iter()
        .find(|i| i["ruleKey"] == "income_tax_return")
        .expect("income_tax_return item missing");
    assert_eq!(income_tax["dueDate"], "2026-03-16");

    let repeat = dispatch(
        &mut conn,
        &rc,
        "POST",
        "/api/tax-calendar/generate",
        Some(json!({"fiscalYear": 2025})),
    );
    assert_eq!(repeat.status, 200);
    assert_eq!(repeat.body["inserted"].as_u64().unwrap(), 0);
    assert_eq!(
        repeat.body["unchanged"].as_u64().unwrap(),
        items.len() as u64
    );
    assert_eq!(repeat.body["items"].as_array().unwrap(), items);

    let list = dispatch(&mut conn, &rc, "GET", "/api/tax-calendar?year=2025", None);
    assert_eq!(list.status, 200);
    assert!(list.body.is_array());
}

#[test]
fn tax_calendar_agenda_alerts() {
    let dir = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let rc = ctx(&dir);

    conn.execute(
        "UPDATE tax_rule_packs SET checked_on = ?1 WHERE fiscal_year = ?2",
        rusqlite::params!["2025-10-01", 2026],
    )
    .unwrap();

    let missing = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-10-31", None);
    assert_eq!(missing.status, 200);
    let has_2027_absent = missing.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_missing_year" && a["ref"]["fiscalYear"] == 2027);
    assert!(!has_2027_absent);

    let present = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-11-01", None);
    assert_eq!(present.status, 200);
    let has_2027_absent_present = present.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_missing_year" && a["ref"]["fiscalYear"] == 2027);
    assert!(has_2027_absent_present);

    for alert in present.body["alerts"].as_array().unwrap() {
        assert!(alert["kind"].is_string());
        assert!(alert["severity"].is_string());
        assert!(alert["ref"].is_object());
    }

    let not_stale = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-07-28", None);
    assert!(!not_stale.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_stale"));

    let due_soon = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-07-29", None);
    assert!(due_soon.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_stale" && a["severity"] == "due_soon"));

    let due_soon2 = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-10-01", None);
    assert!(due_soon2.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_stale" && a["severity"] == "due_soon"));

    let overdue = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-10-02", None);
    assert!(overdue.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "rule_pack_stale" && a["severity"] == "overdue"));

    let law_transition = dispatch(&mut conn, &rc, "GET", "/api/agenda?today=2026-10-01", None);
    assert!(law_transition.body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["kind"] == "law_transition" && a["ref"]["key"] == "invoice_80_to_70_stepdown"));
}

#[test]
fn tax_calendar_startup_notification() {
    let dir = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let rc = ctx(&dir);

    let first = claim_startup_notification(&mut conn, "2026-11-28", true).unwrap();
    assert!(first);
    let repeat = claim_startup_notification(&mut conn, "2026-11-28", true).unwrap();
    assert!(!repeat);
    let next_day = claim_startup_notification(&mut conn, "2026-11-29", true).unwrap();
    assert!(next_day);

    let get = dispatch(&mut conn, &rc, "GET", "/api/settings/startup-notification", None);
    assert_eq!(get.status, 200);
    assert_eq!(get.body["enabled"], true);

    let put = dispatch(
        &mut conn,
        &rc,
        "PUT",
        "/api/settings/startup-notification",
        Some(json!({"enabled": false})),
    );
    assert_eq!(put.status, 200);

    let disabled_claim = claim_startup_notification(&mut conn, "2026-11-30", true).unwrap();
    assert!(!disabled_claim);

    let confirm = dispatch(&mut conn, &rc, "GET", "/api/settings/startup-notification", None);
    assert_eq!(confirm.status, 200);
    assert_eq!(confirm.body["enabled"], false);

    let bad_put = dispatch(
        &mut conn,
        &rc,
        "PUT",
        "/api/settings/startup-notification",
        Some(json!({"enabled": "no"})),
    );
    assert_eq!(bad_put.status, 400);
}

#[test]
fn tax_calendar_generate_2026_and_agenda_simplified_election() {
    let dir = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let context = ctx(&dir);
    let resp = dispatch(&mut conn, &context, "POST", "/api/tax-calendar/generate", Some(json!({"fiscalYear": 2026})));
    assert_eq!(resp.status, 200, "{}", resp.body);
    let items = resp.body["items"].as_array().expect("items array");
    let find = |key: &str| items.iter().find(|i| i["ruleKey"] == key).unwrap_or_else(|| panic!("{key} not found"));
    assert_eq!(find("income_tax_return")["dueDate"], "2027-03-15");
    assert_eq!(find("simplified_tax_election")["dueDate"], "2026-12-31");

    let agenda = dispatch(&mut conn, &context, "GET", "/api/agenda?today=2026-12-30", None);
    assert_eq!(agenda.status, 200, "{}", agenda.body);
    let alerts = agenda.body["alerts"].as_array().expect("alerts array");
    let alert = alerts
        .iter()
        .find(|a| a["ref"]["key"] == "simplified_tax_election")
        .expect("simplified_tax_election alert not found");
    assert_eq!(alert["ref"]["basis"], "guidance");
    assert_eq!(alert["dueDate"], "2026-12-31");
}

#[test]
fn tax_calendar_generate_rolls_back_on_audit_failure() {
    let dir = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let context = ctx(&dir);
    conn.execute_batch(
        "CREATE TEMP TRIGGER abort_calendar_audit BEFORE INSERT ON main.audit_logs \
         WHEN new.entity_type = 'tax_calendar' AND new.action = 'generate' \
         BEGIN SELECT RAISE(ABORT, 'synthetic audit failure'); END;",
    )
    .unwrap();
    let audit_before: i64 = conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0)).unwrap();

    let resp = dispatch(&mut conn, &context, "POST", "/api/tax-calendar/generate", Some(json!({"fiscalYear": 2026})));
    assert_eq!(resp.status, 400, "{}", resp.body);

    let obligations: i64 = conn
        .query_row("SELECT COUNT(*) FROM obligations WHERE fiscal_year = ?1", [2026], |r| r.get(0))
        .unwrap();
    assert_eq!(obligations, 0);
    let audit_after: i64 = conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0)).unwrap();
    assert_eq!(audit_after, audit_before);
}
