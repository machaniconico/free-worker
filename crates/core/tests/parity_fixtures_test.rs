//! Wave 9-1 (R3) 受け入れテスト: TS/Rust 共通突合(SPEC 1.8 / 2.3)。
//!
//! フィクスチャの契約(packages/core/test/parity-fixtures.test.ts と共通):
//! - money-vectors.json の args は位置引数の配列。
//!   taxFromInclusive / exclusiveFromInclusive / inclusiveFromExclusive: [amount, ratePercent, mode]
//!   yearlyToMonthly / formatYen / computeWithholdingTax: [amount]
//!   sumTaxIncluded: [[[unitPrice, quantity], ...]]
//!   applyBpsFloor: [amount, bps]
//! - 失敗期待は `"error": true` または `"expected": {"error": true}`。
//! - marker は app_settings の `restore_marker` の値。
//! - rowCounts は {テーブル名: 件数}。seed の再適用で増えるテーブルは含めない。
//!
//! 期待値は実装の出力から生成しない(独立オラクル)。

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use free_worker_core::db::{bootstrap, bootstrap_in_memory, MIGRATION_COUNT};
use free_worker_core::error::CoreResult;
use free_worker_core::router::{dispatch, RouterContext};
use free_worker_core::settings::get_setting;
use free_worker_core::util::money::{
    apply_bps, compute_withholding_tax, exclusive_from_inclusive_percent, format_yen,
    inclusive_from_exclusive_percent, sum_tax_included, tax_from_inclusive_percent,
    yearly_to_monthly_round, RoundMode,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const FROZEN: [&str; 16] = [
    "0001_init.sql",
    "0002_app_extensions.sql",
    "0003_withholding_tax.sql",
    "0004_quotes.sql",
    "0005_recurring_billings.sql",
    "0006_payment_records.sql",
    "0007_rule_packs.sql",
    "0008_tax_calendar_deductions_reserves.sql",
    "0009_ebookkeeping_attachments.sql",
    "0010_expense_tax_and_payment_fees.sql",
    "0011_fixed_assets_and_documents.sql",
    "0012_cashflow_and_subcontractors.sql",
    "0013_accounting_mappings.sql",
    "0014_sidejob_and_payroll.sql",
    "0015_subcontract_terms.sql",
    "0016_received_report_resolution.sql",
];

const FUNCTIONS: [&str; 8] = [
    "taxFromInclusive",
    "exclusiveFromInclusive",
    "inclusiveFromExclusive",
    "yearlyToMonthly",
    "sumTaxIncluded",
    "formatYen",
    "computeWithholdingTax",
    "applyBpsFloor",
];

fn repo_root() -> PathBuf {
    fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("repository root")
}

fn fixture_path(name: &str) -> PathBuf {
    repo_root().join("fixtures/parity").join(name)
}

fn fixture_json(name: &str) -> Value {
    let path = fixture_path(name);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("missing fixture {}: {e}", path.display()));
    serde_json::from_str(&raw).expect("fixture is JSON")
}

fn int(value: &Value) -> i64 {
    value
        .as_i64()
        .unwrap_or_else(|| panic!("integer expected: {value}"))
}

fn mode(value: &Value) -> RoundMode {
    match value.as_str() {
        Some("floor") => RoundMode::Floor,
        Some("round") => RoundMode::Round,
        Some("ceil") => RoundMode::Ceil,
        other => panic!("unknown round mode: {other:?}"),
    }
}

fn evaluate(function: &str, args: &Value) -> CoreResult<Value> {
    Ok(match function {
        "taxFromInclusive" => json!(tax_from_inclusive_percent(
            int(&args[0]),
            int(&args[1]),
            mode(&args[2])
        )),
        "exclusiveFromInclusive" => json!(exclusive_from_inclusive_percent(
            int(&args[0]),
            int(&args[1]),
            mode(&args[2])
        )),
        "inclusiveFromExclusive" => json!(inclusive_from_exclusive_percent(
            int(&args[0]),
            int(&args[1]),
            mode(&args[2])
        )),
        "yearlyToMonthly" => json!(yearly_to_monthly_round(int(&args[0]))),
        "sumTaxIncluded" => {
            let items: Vec<(i64, i64)> = args[0]
                .as_array()
                .expect("items array")
                .iter()
                .map(|item| (int(&item[0]), int(&item[1])))
                .collect();
            json!(sum_tax_included(&items))
        }
        "formatYen" => json!(format_yen(int(&args[0]))),
        "computeWithholdingTax" => json!(compute_withholding_tax(int(&args[0]))?),
        "applyBpsFloor" => json!(apply_bps(int(&args[0]), int(&args[1]), RoundMode::Floor)?),
        other => panic!("unknown function: {other}"),
    })
}

#[test]
fn parity_money_vectors_match_rust() {
    let fixture = fixture_json("money-vectors.json");
    assert_eq!(fixture["version"], 1);
    let cases = fixture["cases"].as_array().expect("cases");
    assert!(cases.len() >= 2000, "only {} cases", cases.len());

    let mut seen = BTreeSet::new();
    let mut mismatches = Vec::new();
    for case in cases {
        let function = case["fn"].as_str().expect("fn");
        seen.insert(function.to_string());
        let expects_error = case["error"] == true || case["expected"]["error"] == true;
        let matched = match evaluate(function, &case["args"]) {
            Ok(actual) => !expects_error && actual == case["expected"],
            Err(_) => expects_error,
        };
        if !matched {
            mismatches.push(case["id"].to_string());
        }
    }

    assert!(
        mismatches.is_empty(),
        "{} mismatches, first: {:?}",
        mismatches.len(),
        &mismatches[..mismatches.len().min(20)]
    );
    for function in FUNCTIONS {
        assert!(seen.contains(function), "no case for {function}");
    }
}

#[test]
fn parity_money_anchor_values() {
    use RoundMode::{Ceil, Floor, Round};

    for (inclusive, rate, round_mode, expected) in [
        (1100, 10, Floor, 100),
        (1280, 10, Floor, 116),
        (1280, 10, Round, 116),
        (1280, 10, Ceil, 117),
        (0, 10, Floor, 0),
        (10, 10, Floor, 0),
        (11, 10, Floor, 1),
        (-1100, 10, Floor, -100),
        (-1280, 10, Floor, -117),
        (-1280, 10, Round, -116),
        (-1280, 10, Ceil, -116),
        (1080, 8, Floor, 80),
    ] {
        assert_eq!(
            tax_from_inclusive_percent(inclusive, rate, round_mode),
            expected,
            "tax_from_inclusive({inclusive}, {rate})"
        );
    }
    assert_eq!(exclusive_from_inclusive_percent(1280, 10, Floor), 1164);

    for (exclusive, expected) in [(5, 6), (15, 17), (-5, -5), (-15, -16)] {
        assert_eq!(
            inclusive_from_exclusive_percent(exclusive, 10, Round),
            expected,
            "inclusive_from_exclusive({exclusive})"
        );
    }
    for (amount, expected) in [
        (6, 1),
        (18, 2),
        (-6, 0),
        (120_000, 10_000),
        (100_000, 8_333),
    ] {
        assert_eq!(
            yearly_to_monthly_round(amount),
            expected,
            "monthly({amount})"
        );
    }
    for (base, expected) in [
        (0, 0),
        (9, 0),
        (10, 1),
        (10_000, 1_021),
        (999_999, 102_099),
        (1_000_000, 102_100),
        (1_000_001, 102_100),
        (1_004_897, 103_099),
        (1_004_898, 103_100),
        (1_500_000, 204_200),
        (2_000_000, 306_300),
    ] {
        assert_eq!(
            compute_withholding_tax(base).expect("non-negative base"),
            expected,
            "withholding({base})"
        );
    }
    assert!(compute_withholding_tax(-1).is_err());

    for (amount, bps, expected) in [
        (1_000, 3_333, 333),
        (-1_000, 3_333, -333),
        (1, 9_999, 0),
        (9_999, 1, 0),
        (10_000, 1, 1),
        (123_456, 0, 0),
        (-123_456, 0, 0),
        (123_456, 10_000, 123_456),
        (-123_456, 10_000, -123_456),
    ] {
        assert_eq!(
            apply_bps(amount, bps, Floor).expect("valid bps"),
            expected,
            "apply_bps({amount}, {bps})"
        );
    }
    assert!(apply_bps(100, 10_001, Floor).is_err());
    assert!(apply_bps(100, -1, Floor).is_err());

    for (amount, expected) in [
        (0, "¥0"),
        (999, "¥999"),
        (1_000, "¥1,000"),
        (1_234_567, "¥1,234,567"),
        (-500, "-¥500"),
    ] {
        assert_eq!(format_yen(amount), expected);
    }

    assert_eq!(sum_tax_included(&[(1_100, 2), (500, 3)]), 3_700);
    assert_eq!(sum_tax_included(&[]), 0);
}

#[test]
fn parity_migrations_frozen_set_matches_manifest() {
    let dir = repo_root().join("packages/core/migrations");
    let names: BTreeSet<String> = fs::read_dir(&dir)
        .expect("migrations dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.to_ascii_lowercase().ends_with(".sql"))
        .collect();
    let frozen: BTreeSet<String> = FROZEN.iter().map(|s| s.to_string()).collect();
    // 集合の一致により 0017 以上のファイルがないことも保証される。
    assert_eq!(names, frozen);

    let manifest = fixture_json("migrations-frozen.json");
    assert_eq!(manifest["maxNodeMigration"], 16);
    let files = manifest["files"].as_array().expect("files");
    assert_eq!(files.len(), FROZEN.len());
    let listed: BTreeSet<String> = files
        .iter()
        .map(|f| f["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(listed, frozen);
    for file in files {
        let name = file["name"].as_str().expect("name");
        let text = fs::read_to_string(dir.join(name))
            .expect("read migration")
            .replace("\r\n", "\n");
        assert_eq!(
            file["sha256"],
            hex::encode(Sha256::digest(text.as_bytes())),
            "{name}"
        );
    }
}

#[test]
fn parity_rust_embedded_migrations_start_with_frozen_set() {
    let conn = bootstrap_in_memory(false).expect("bootstrap in memory");
    let names: Vec<String> = conn
        .prepare("SELECT name FROM schema_migrations ORDER BY name LIMIT 16")
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("names");
    assert_eq!(names, FROZEN);
}

struct Restored {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
    manifest: Value,
}

/// Node 製 v1 フィクスチャを新規データフォルダーへルート経由で復元する。
fn restore_node_fixture() -> Restored {
    let manifest = fixture_json("node-v1-backup.json");
    let backup = fixture_path("node-v1-backup.fwbak");
    let bytes = fs::read(&backup).expect("read node fixture");
    assert!(bytes.len() <= 512 * 1024, "fixture must be <= 512KB");
    assert_eq!(manifest["sha256"], hex::encode(Sha256::digest(&bytes)));
    assert_eq!(manifest["migrations"], 16);

    let tmp = TempDir::new().expect("tempdir");
    let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize");
    let db_file = data_dir.join("free-worker.sqlite");
    let mut conn = bootstrap(&db_file, true).expect("bootstrap new data folder");
    let ctx = RouterContext { data_dir, db_file };

    let res = dispatch(
        &mut conn,
        &ctx,
        "POST",
        "/api/backup/restore",
        Some(json!({
            "filePath": backup.to_str().expect("utf8 path"),
            "passphrase": manifest["passphrase"],
            "confirmOverwrite": true,
        })),
    );
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["formatVersion"], 1);
    assert_eq!(res.body["migrations"], MIGRATION_COUNT);

    Restored {
        _tmp: tmp,
        ctx,
        conn,
        manifest,
    }
}

#[test]
fn parity_node_v1_backup_fixture_restores_in_rust() {
    let restored = restore_node_fixture();

    assert_eq!(
        get_setting(&restored.conn, "restore_marker").expect("marker"),
        restored.manifest["marker"].as_str().map(str::to_string),
    );
    let row_counts = restored.manifest["rowCounts"]
        .as_object()
        .expect("rowCounts");
    assert!(!row_counts.is_empty());
    for (table, expected) in row_counts {
        assert!(
            table.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
            "unsafe table name: {table}"
        );
        let actual: i64 = restored
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |r| {
                r.get(0)
            })
            .expect("row count");
        assert_eq!(*expected, actual, "{table}");
    }
}

/// JSON Pointer の指す値を取り除く(配列要素は位置がずれないよう null に置換)。
fn remove_pointer(value: &mut Value, pointer: &str) {
    let Some((parent, last)) = pointer.rsplit_once('/') else {
        return;
    };
    let key = last.replace("~1", "/").replace("~0", "~");
    match value.pointer_mut(parent) {
        Some(Value::Object(map)) => {
            map.remove(&key);
        }
        Some(Value::Array(items)) => {
            if let Some(item) = key.parse::<usize>().ok().and_then(|i| items.get_mut(i)) {
                *item = Value::Null;
            }
        }
        _ => {}
    }
}

/// 深い等価。数値は JS と同様に値で比較する(1 と 1.0 は同値)。
fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(l, r)| json_eq(l, r))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, l)| y.get(k).is_some_and(|r| json_eq(l, r)))
        }
        _ => a == b,
    }
}

#[test]
fn parity_node_route_goldens_match_rust_dispatch() {
    let mut restored = restore_node_fixture();
    let goldens = restored.manifest["routeGoldens"]
        .as_array()
        .expect("routeGoldens")
        .clone();
    assert!(goldens.len() >= 3);

    for golden in goldens {
        let path = golden["path"].as_str().expect("path");
        let res = dispatch(&mut restored.conn, &restored.ctx, "GET", path, None);
        assert_eq!(golden["status"], res.status, "{path}: {}", res.body);
        let mut expected = golden["body"].clone();
        let mut actual = res.body;
        for pointer in golden["ignore"].as_array().expect("ignore") {
            let pointer = pointer.as_str().expect("pointer");
            remove_pointer(&mut expected, pointer);
            remove_pointer(&mut actual, pointer);
        }
        assert!(
            json_eq(&expected, &actual),
            "{path}\nexpected: {expected}\nactual:   {actual}"
        );
    }
}
