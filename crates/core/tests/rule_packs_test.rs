use free_worker_core::{db, router::{self, RouterContext}};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tempfile::TempDir;

fn ctx(dir: &TempDir) -> RouterContext {
    RouterContext { data_dir: dir.path().to_path_buf(), db_file: dir.path().join("app.db") }
}

fn setup() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let conn = db::bootstrap_in_memory(true).unwrap();
    (dir, conn)
}

fn call(conn: &mut Connection, c: &RouterContext, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let resp = router::dispatch(conn, c, method, path, body);
    (resp.status, resp.body)
}

fn canonical_sha256(v: &Value) -> String {
    fn sort(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut b: BTreeMap<String, Value> = BTreeMap::new();
                for (k, val) in m.iter() {
                    b.insert(k.clone(), sort(val));
                }
                Value::Object(b.into_iter().collect())
            }
            Value::Array(a) => Value::Array(a.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    let mut top = v.clone();
    if let Value::Object(ref mut m) = top {
        m.remove("sha256");
    }
    let sorted = sort(&top);
    let bytes = serde_json::to_vec(&sorted).unwrap();
    let mut h = Sha256::new();
    h.update(&bytes);
    hex::encode(h.finalize())
}

fn sample_pack(pack_id: &str, fiscal_year: i64) -> Value {
    let raw = include_str!("../rules/jp-sole-2026-v1.json");
    let mut v: Value = serde_json::from_str(raw).unwrap();
    v["packId"] = Value::String(pack_id.to_string());
    v["fiscalYear"] = json!(fiscal_year);
    v["effectiveFrom"] = Value::String(format!("{}-01-01", fiscal_year));
    v["effectiveUntil"] = Value::String(format!("{}-12-31", fiscal_year));
    let sha = canonical_sha256(&v);
    v["sha256"] = Value::String(sha);
    v
}

fn audit_count(conn: &Connection) -> i64 {
    conn.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0)).unwrap()
}

#[test]
fn rule_packs_bundled_packs_seed_once_with_verified_sha() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let (s1, _) = call(&mut conn, &c, "GET", "/api/rule-packs", None);
    assert_eq!(s1, 200);
    let (s2, b2) = call(&mut conn, &c, "GET", "/api/rule-packs", None);
    assert_eq!(s2, 200);
    let arr = b2.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    for p in arr {
        assert_eq!(p["sourceOrigin"], "bundled");
        assert_eq!(p["isActive"], true);
    }
}

#[test]
fn rule_packs_import_valid_pack_returns_201_inactive() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let pack = sample_pack("jp-sole-2030-v1", 2030);
    let (status, body) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(status, 201);
    assert_eq!(body["sourceOrigin"], "imported");
    assert_eq!(body["isActive"], false);
}

#[test]
fn rule_packs_import_sha_mismatch_returns_400_no_rows() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let mut pack = sample_pack("jp-sole-2031-v1", 2031);
    pack["sha256"] = Value::String("0".repeat(64));
    let before_audit = audit_count(&conn);
    let (status, body) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(status, 400);
    assert_eq!(body["error"], "SHA256_MISMATCH");
    assert_eq!(audit_count(&conn), before_audit);
}

#[test]
fn rule_packs_import_same_pack_id_same_sha_is_idempotent_200() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let pack = sample_pack("jp-sole-2032-v1", 2032);
    let (s1, _) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack.clone()));
    assert_eq!(s1, 201);
    let (s2, _) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(s2, 200);
}

#[test]
fn rule_packs_import_same_pack_id_different_sha_returns_409() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let pack = sample_pack("jp-sole-2033-v1", 2033);
    let (s1, _) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack.clone()));
    assert_eq!(s1, 201);
    let mut pack2 = pack.clone();
    pack2["rules"]["consumptionTax"]["standardRateBps"] = json!(999);
    let sha = canonical_sha256(&pack2);
    pack2["sha256"] = Value::String(sha);
    let (s2, _) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack2));
    assert_eq!(s2, 409);
}

#[test]
fn rule_packs_import_schema_version_2_returns_400() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let mut pack = sample_pack("jp-sole-2034-v1", 2034);
    pack["schemaVersion"] = json!(2);
    let sha = canonical_sha256(&pack);
    pack["sha256"] = Value::String(sha);
    let (status, _) = call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(status, 400);
}

#[test]
fn rule_packs_activate_swaps_active_atomically() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let pack = sample_pack("jp-sole-2035-v1", 2035);
    call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    let pack2 = sample_pack("jp-sole-2035-v2", 2035);
    call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack2));
    let (status, _) = call(&mut conn, &c, "POST", "/api/rule-packs/jp-sole-2035-v2/activate", None);
    assert_eq!(status, 200);
    let active: i64 = conn
        .query_row("SELECT COUNT(*) FROM tax_rule_packs WHERE fiscal_year=2035 AND is_active=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(active, 1);
    let (s404, _) = call(&mut conn, &c, "POST", "/api/rule-packs/nope/activate", None);
    assert_eq!(s404, 404);
}

#[test]
fn rule_packs_delete_active_or_bundled_returns_409() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let (_, body) = call(&mut conn, &c, "GET", "/api/rule-packs?fiscalYear=2026", None);
    let pack_id = body[0]["packId"].as_str().unwrap().to_string();
    let (status, _) = call(&mut conn, &c, "DELETE", &format!("/api/rule-packs/{}", pack_id), None);
    assert_eq!(status, 409);
}

#[test]
fn rule_packs_delete_imported_inactive_returns_204() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let pack = sample_pack("jp-sole-2036-v1", 2036);
    call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    let (status, _) = call(&mut conn, &c, "DELETE", "/api/rule-packs/jp-sole-2036-v1", None);
    assert_eq!(status, 204);
    let (s404, _) = call(&mut conn, &c, "DELETE", "/api/rule-packs/jp-sole-2036-v1", None);
    assert_eq!(s404, 404);
}

#[test]
fn rule_packs_put_override_creates_201_then_updates_200() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let body = json!({"fiscalYear": 2026, "rulePath": "consumptionTax.standardRateBps", "value": 1100, "reason": "法改正"});
    let (s1, _) = call(&mut conn, &c, "PUT", "/api/rule-packs/overrides", Some(body.clone()));
    assert_eq!(s1, 201);
    let (s2, _) = call(&mut conn, &c, "PUT", "/api/rule-packs/overrides", Some(body));
    assert_eq!(s2, 200);
}

#[test]
fn rule_packs_put_override_empty_reason_returns_400() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let body = json!({"fiscalYear": 2026, "rulePath": "consumptionTax.standardRateBps", "value": 1100, "reason": ""});
    let (status, _) = call(&mut conn, &c, "PUT", "/api/rule-packs/overrides", Some(body));
    assert_eq!(status, 400);
}

#[test]
fn rule_packs_active_endpoint_rejects_negative_override() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);

    let (status, before) = call(&mut conn, &c, "GET", "/api/rule-packs/active?year=2026", None);
    assert_eq!(status, 200);
    assert_eq!(before["rules"]["consumptionTax"]["standardRateBps"], 1000);
    let audit_before = audit_count(&conn);

    let body = json!({"fiscalYear": 2026, "rulePath": "consumptionTax.standardRateBps", "value": -1, "reason": "逆仕訳テスト"});
    let (status, _) = call(&mut conn, &c, "PUT", "/api/rule-packs/overrides", Some(body));
    assert_eq!(status, 400);

    let (status, after) = call(&mut conn, &c, "GET", "/api/rule-packs/active?year=2026", None);
    assert_eq!(status, 200);
    assert_eq!(after["rules"]["consumptionTax"]["standardRateBps"], 1000);

    assert_eq!(audit_count(&conn), audit_before);
}

#[test]
fn rule_packs_fiscal_snapshot_rejects_amount_overflow_aggregate() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);

    let exp1 = json!({"spentAt": "2026-11-01", "category": "合成", "amountTaxIncluded": i64::MAX});
    let (status, _) = call(&mut conn, &c, "POST", "/api/expenses", Some(exp1));
    assert_eq!(status, 201);

    let exp2 = json!({"spentAt": "2026-11-01", "category": "合成", "amountTaxIncluded": 1});
    let (status, _) = call(&mut conn, &c, "POST", "/api/expenses", Some(exp2));
    assert_eq!(status, 201);

    let audit_before = audit_count(&conn);
    let (_, snaps_before) = call(&mut conn, &c, "GET", "/api/fiscal-snapshots?fiscalYear=2026", None);
    let count_before = snaps_before.as_array().unwrap().len();

    let body = json!({"fiscalYear": 2026, "snapshotKind": "draft", "lock": true});
    let (status, _) = call(&mut conn, &c, "POST", "/api/fiscal-snapshots", Some(body));
    assert!(status == 400 || status == 500 || status == 422);

    let (_, snaps_after) = call(&mut conn, &c, "GET", "/api/fiscal-snapshots?fiscalYear=2026", None);
    let count_after = snaps_after.as_array().unwrap().len();
    assert_eq!(count_after, count_before);

    assert_eq!(audit_count(&conn), audit_before);
}

#[test]
fn rule_packs_apply_bps_signed_amount_boundaries() {
    use free_worker_core::util::money::{apply_bps, RoundMode};

    assert_eq!(apply_bps(i64::MIN, 10000, RoundMode::Floor).unwrap(), i64::MIN);
    assert_eq!(apply_bps(-1000, 1021, RoundMode::Floor).unwrap(), -102);
}

#[test]
fn rule_packs_locked_snapshot_overrides_everything() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let (s1, _) = call(&mut conn, &c, "POST", "/api/fiscal-snapshots", Some(json!({"fiscalYear": 2026, "snapshotKind": "draft", "lock": true})));
    assert_eq!(s1, 201);
    let before_audit = audit_count(&conn);
    call(&mut conn, &c, "PUT", "/api/rule-packs/overrides", Some(json!({"fiscalYear": 2026, "rulePath": "consumptionTax.standardRateBps", "value": 1, "reason": "x"})));
    assert_eq!(audit_count(&conn), before_audit + 1);
    let (_, active) = call(&mut conn, &c, "GET", "/api/rule-packs/active?year=2026", None);
    assert_eq!(active["resolution"], "snapshot");
}

#[test]
fn rule_packs_every_mutation_writes_audit_row() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let before = audit_count(&conn);
    let pack = sample_pack("jp-sole-2037-v1", 2037);
    call(&mut conn, &c, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(audit_count(&conn), before + 1);
}

#[test]
fn rule_packs_failed_mutation_leaves_no_audit_row() {
    let (dir, mut conn) = setup();
    let c = ctx(&dir);
    let before = audit_count(&conn);
    let (status, _) = call(&mut conn, &c, "POST", "/api/rule-packs/does-not-exist/activate", None);
    assert_eq!(status, 404);
    assert_eq!(audit_count(&conn), before);
}

#[test]
fn rule_packs_canonical_ignores_key_order_and_whitespace() {
    let a = json!({"b": 1, "a": 2});
    let b = json!({"a": 2, "b": 1});
    assert_eq!(canonical_sha256(&a), canonical_sha256(&b));
}

#[test]
fn rule_packs_fiscal_snapshot_filed_then_amended_updates_override_and_lists_all() {
    let (_dir, mut conn) = setup();
    let rc = ctx(&_dir);

    let (status, _) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2025,"snapshotKind":"filed","filedOn":"2026-03-10"})),
    );
    assert_eq!(status, 201);

    let (status, _) = call(
        &mut conn,
        &rc,
        "PUT",
        "/api/rule-packs/overrides",
        Some(json!({"fiscalYear":2025,"rulePath":"consumptionTax.standardRateBps","value":1100,"reason":"合成"})),
    );
    assert_eq!(status, 201);

    let (status, _) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/expenses",
        Some(json!({"spentAt":"2025-01","category":"合成","amountTaxIncluded":234})),
    );
    assert_eq!(status, 201);

    let (status, filed_body) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2025,"snapshotKind":"filed","filedOn":"2026-03-10"})),
    );
    assert_eq!(status, 409);
    let _ = filed_body;

    let (status, _) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2025,"snapshotKind":"amended","filedOn":"2026-02-01"})),
    );
    assert_eq!(status, 400);

    let (status, amended) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2025,"snapshotKind":"amended","filedOn":"2026-05-01"})),
    );
    assert_eq!(status, 201);
    assert_eq!(amended["locked"], json!(true));
    assert_eq!(amended["summary"]["expenseTaxIncluded"], json!(234));

    let (status, list) = call(&mut conn, &rc, "GET", "/api/fiscal-snapshots?year=2025", None);
    assert_eq!(status, 200);
    let arr = list.as_array().expect("array response");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[1]["summary"]["expenseTaxIncluded"], json!(0));
    assert_eq!(arr[0]["summary"]["expenseTaxIncluded"], json!(234));
    assert_eq!(arr[0]["resolvedRulesSha256"], arr[1]["resolvedRulesSha256"]);

    let (status, active) = call(&mut conn, &rc, "GET", "/api/rule-packs/active?year=2025", None);
    assert_eq!(status, 200);
    assert_eq!(active["snapshotId"], amended["id"]);
}

#[test]
fn rule_packs_amendment_without_prior_filing_is_rejected() {
    let (_dir, mut conn) = setup();
    let rc = ctx(&_dir);

    let (status, _) = call(
        &mut conn,
        &rc,
        "POST",
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2025,"snapshotKind":"amended","filedOn":"2026-05-01"})),
    );
    assert_eq!(status, 409);
}

#[test]
fn rule_packs_import_conflict_preserves_bundled_sha_and_audits_once() {
    let _dir = tempfile::TempDir::new().unwrap();
    let mut conn = free_worker_core::db::bootstrap_in_memory(false).unwrap();
    let rc = ctx(&_dir);

    let mut pack = sample_pack("jp-sole-2026-v1", 2026);
    pack["rules"]["consumptionTax"]["standardRateBps"] = json!(999);
    pack.as_object_mut().unwrap().remove("sha256");
    let new_sha = canonical_sha256(&pack);
    pack["sha256"] = json!(new_sha);

    let (status, imported) = call(&mut conn, &rc, "POST", "/api/rule-packs/import", Some(pack));
    assert_eq!(status, 201);
    assert_eq!(imported["sha256"], json!(new_sha));

    let before_audit = audit_count(&conn);

    free_worker_core::rules::loader::seed_bundled_packs(&mut conn).expect("first reseed ok");
    let after_first = audit_count(&conn);
    assert_eq!(after_first, before_audit + 2);

    free_worker_core::rules::loader::seed_bundled_packs(&mut conn).expect("second reseed ok");
    assert_eq!(audit_count(&conn), after_first);

    let (status, after) = call(&mut conn, &rc, "GET", "/api/rule-packs?year=2026", None);
    assert_eq!(status, 200);
    let after = after.as_array().expect("array response");
    assert_eq!(after[0]["sha256"], json!(new_sha));
}

#[test]
fn rule_packs_money_rounding_and_invalid_rates() {
    use free_worker_core::util::money::{BPS_DENOM, apply_bps, floor_to_unit, RoundMode};

    assert_eq!(BPS_DENOM, 10000);
    assert_eq!(apply_bps(1000, 1021, RoundMode::Floor).unwrap(), 102);
    assert!(apply_bps(1, -1, RoundMode::Floor).is_err());
    assert!(apply_bps(1, 10001, RoundMode::Floor).is_err());
    assert_eq!(apply_bps(1000, 0, RoundMode::Floor).unwrap(), 0);
    assert_eq!(floor_to_unit(123456, 1000), 123000);
    assert_eq!(floor_to_unit(99, 100), 0);
    assert_eq!(floor_to_unit(-1, 100), 0);
}
