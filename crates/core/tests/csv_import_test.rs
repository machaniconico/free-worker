//! Wave 10-3 (R3) 受け入れテスト: 汎用 CSV 取込(列マッピング・ステージング確定・バッチ取消)。
//! 合成データのみ。実装より先に固定したもので、期待値は SPEC §4 を正とする。
//! 実装の内部 API は呼ばず、`dispatch` 経由のブラックボックスと rusqlite の直接確認で検証する。

use std::fs;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use free_worker_core::db::{bootstrap, MIGRATION_COUNT};
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use rusqlite::{ffi, params, Connection, ErrorCode, Params};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

// ---------------------------------------------------------------- 共通フィクスチャ

const SALES_HEADER: &str = "注文番号,注文日,金額,手数料,入金日,通貨\n";

const S1: &str = "注文番号,注文日,金額,手数料,入金日,通貨\n\
A-1001,2026-11-03,\"3,300\",330,2026-11-20,JPY\n\
A-1002,2026/11/05,¥1100,110,2026-11-20,JPY\n\
A-1003,2026-11-07,5500,0,,JPY\n";

const EXP_HEADER: &str = "日付,支払先,金額,摘要\n";

const E1: &str = "日付,支払先,金額,摘要\n\
2026-11-02,さくらサーバー,\"1,100\",サーバー代\n\
2026/11/10,文具店,550円,ノート\n";

// CP932 のバイト列は Python の cp932 コーデックで生成・確認した(encoding_rs は使わない)。
// 「髙」は IBM 拡張の FB FC を使う。
/// `日付,支払先,金額,摘要`
const CP932_HEADER: &[u8] = b"\x93\xfa\x95t,\x8ex\x95\xa5\x90\xe6,\x8b\xe0\x8az,\x93E\x97v\n";
/// `2026-11-02,髙島屋①,"1,100",サーバー代`
const CP932_IBM_EXT_ROW: &[u8] =
    b"2026-11-02,\xfb\xfc\x93\x87\x89\xae\x87@,\"1,100\",\x83T\x81[\x83o\x81[\x91\xe3\n";
/// `2026/11/10,ｱｲｳ商店,550円,ノート`
const CP932_HALF_KANA_ROW: &[u8] =
    b"2026/11/10,\xb1\xb2\xb3\x8f\xa4\x93X,550\x89~,\x83m\x81[\x83g\n";
/// `2026-11-02,ソフト表示,1100,テスト`(ソ = 83 5C、表 = 95 5C)
const CP932_TRAILING_5C_ROW: &[u8] =
    b"2026-11-02,\x83\x5c\x83t\x83g\x95\x5c\x8e\xa6,1100,\x83e\x83X\x83g\n";
/// `2026-11-02,文具店,"\1,100",ノート`(円記号は 5C)
const CP932_YEN_ROW: &[u8] = b"2026-11-02,\x95\xb6\x8b\xef\x93X,\"\x5c1,100\",\x83m\x81[\x83g\n";

fn p_sales() -> Value {
    json!({
        "name": "BOOTH 売上",
        "target": "sales",
        "sourceKey": "booth",
        "mapping": {
            "externalTxnId": {"column": "注文番号"},
            "orderedAt": {"column": "注文日"},
            "grossAmount": {"column": "金額"},
            "feeAmount": {"column": "手数料"},
            "paidOn": {"column": "入金日"},
            "currency": {"column": "通貨"}
        },
        "defaults": {"channel": "BOOTH", "paymentMethod": "platform"}
    })
}

fn p_exp() -> Value {
    json!({
        "name": "銀行 経費",
        "target": "expenses",
        "sourceKey": "bank",
        "mapping": {
            "spentAt": {"column": "日付"},
            "amount": {"column": "金額"},
            "vendor": {"column": "支払先"},
            "purpose": {"column": "摘要"}
        },
        "defaults": {"category": "通信費", "invoiceStatus": "non_qualified", "taxRateBps": 1000}
    })
}

fn sales_csv(rows: &[&str]) -> String {
    let mut text = SALES_HEADER.to_string();
    for row in rows {
        text.push_str(row);
        text.push('\n');
    }
    text
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------------------------------------------------------------- 共通ヘルパー

struct Env {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize data dir");
        let db_file = data_dir.join("free-worker.sqlite");
        let conn = bootstrap(&db_file, true).expect("bootstrap");
        let ctx = RouterContext { data_dir, db_file };
        Self {
            _tmp: tmp,
            ctx,
            conn,
        }
    }

    fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> ApiResponse {
        dispatch(&mut self.conn, &self.ctx, method, path, body)
    }

    fn expect(&mut self, method: &str, path: &str, body: Option<Value>, status: u16) -> Value {
        let r = self.call(method, path, body);
        assert_eq!(r.status, status, "{method} {path}: {}", r.body);
        r.body
    }

    fn expect_error(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        status: u16,
        code: &str,
    ) -> Value {
        let body = self.expect(method, path, body, status);
        assert_eq!(body["error"], code, "{method} {path}: {body}");
        body
    }

    fn profile(&mut self, input: Value) -> i64 {
        self.expect("POST", "/api/imports/profiles", Some(input), 201)["id"]
            .as_i64()
            .expect("profile id")
    }

    fn preview(&mut self, profile_id: i64, content: &[u8]) -> Value {
        let body = preview_body(profile_id, &STANDARD.encode(content));
        self.expect("POST", "/api/imports/preview", Some(body), 201)
    }

    /// preview がファイル単位で拒否され、バッチが 1 件も増えないこと。
    fn reject_file(&mut self, profile_id: i64, content: &[u8], code: &str) {
        let before = self.count("import_batches");
        let body = preview_body(profile_id, &STANDARD.encode(content));
        self.expect_error("POST", "/api/imports/preview", Some(body), 400, code);
        assert_eq!(self.count("import_batches"), before, "{code}");
    }

    fn confirm(&mut self, preview: &Value) -> ApiResponse {
        let path = batch_path(preview, "confirm");
        let body = json!({"confirm": true, "previewDigest": preview["batch"]["previewDigest"]});
        self.call("POST", &path, Some(body))
    }

    fn confirm_ok(&mut self, preview: &Value) -> Value {
        let r = self.confirm(preview);
        assert_eq!(r.status, 200, "confirm: {}", r.body);
        r.body
    }

    /// プロファイル作成 → preview → confirm。
    fn import(&mut self, profile: Value, content: &str) -> Value {
        let profile_id = self.profile(profile);
        let preview = self.preview(profile_id, content.as_bytes());
        self.confirm_ok(&preview);
        preview
    }

    fn revert(&mut self, preview: &Value) -> ApiResponse {
        let path = batch_path(preview, "revert");
        let body = json!({"confirm": true, "reason": "誤取込", "skipFullBackup": true});
        self.call("POST", &path, Some(body))
    }

    fn batch(&mut self, preview: &Value) -> Value {
        let path = format!("/api/imports/batches/{}", batch_id(preview));
        self.expect("GET", &path, None, 200)
    }

    fn scalar<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl Params) -> T {
        self.conn
            .query_row(sql, p, |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn column<T: rusqlite::types::FromSql>(&self, sql: &str) -> Vec<T> {
        self.conn
            .prepare(sql)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn pairs(&self, sql: &str) -> Vec<(i64, i64)> {
        self.conn
            .prepare(sql)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn count(&self, table: &str) -> i64 {
        self.scalar(&format!("SELECT COUNT(*) FROM {table}"), [])
    }

    fn audits(&self, entity_type: &str, action: &str) -> i64 {
        self.scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type = ?1 AND action = ?2",
            params![entity_type, action],
        )
    }

    fn order_id(&self, order_no: &str) -> i64 {
        self.scalar("SELECT id FROM orders WHERE order_no = ?1", [order_no])
    }

    /// (orders, payment_records, expenses) の件数。
    fn business_counts(&self) -> (i64, i64, i64) {
        (
            self.count("orders"),
            self.count("payment_records"),
            self.count("expenses"),
        )
    }
}

fn preview_body(profile_id: i64, content_base64: &str) -> Value {
    json!({"profileId": profile_id, "fileName": "synthetic.csv", "contentBase64": content_base64})
}

fn batch_id(preview: &Value) -> i64 {
    preview["batch"]["id"].as_i64().expect("batch id")
}

fn batch_path(preview: &Value, action: &str) -> String {
    format!("/api/imports/batches/{}/{action}", batch_id(preview))
}

fn row(preview: &Value, row_no: i64) -> &Value {
    preview["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["rowNo"] == row_no)
        .unwrap_or_else(|| panic!("rowNo {row_no} がない: {preview}"))
}

fn assert_ready(preview: &Value, row_no: i64) {
    let r = row(preview, row_no);
    assert_eq!(r["status"], "ready", "rowNo {row_no}: {r}");
}

fn assert_row_error(preview: &Value, row_no: i64, code: &str) {
    let r = row(preview, row_no);
    assert_eq!(r["status"], "error", "rowNo {row_no}: {r}");
    assert!(
        r["errors"]
            .as_array()
            .expect("errors")
            .iter()
            .any(|e| e["code"] == code),
        "rowNo {row_no} に {code} がない: {r}"
    );
}

fn assert_duplicate(preview: &Value, row_no: i64, reason: &str) {
    let r = row(preview, row_no);
    assert_eq!(r["status"], "duplicate", "rowNo {row_no}: {r}");
    assert_eq!(r["duplicateReason"], reason, "rowNo {row_no}: {r}");
}

fn count_of(preview: &Value, status: &str) -> i64 {
    preview["batch"]["counts"][status]
        .as_i64()
        .unwrap_or_else(|| panic!("counts.{status} がない: {preview}"))
}

// ---------------------------------------------------------------- A. マイグレーション・スキーマ

fn insert_batch(conn: &Connection, sha: &str, status: &str, ack: i64) -> rusqlite::Result<i64> {
    let confirmed_at = (status == "confirmed").then_some("2026-12-18 00:00:00");
    conn.execute(
        "INSERT INTO import_batches (profile_snapshot_json, target, source_key, file_name,
             file_sha256, file_size_bytes, detected_encoding, duplicate_file_ack, status,
             preview_digest, row_count, confirmed_at)
         VALUES ('{}', 'sales', 'booth', 'synthetic.csv', ?1, 1, 'utf-8', ?2, ?3, ?4, 1, ?5)",
        params![sha, ack, status, "d".repeat(64), confirmed_at],
    )?;
    Ok(conn.last_insert_rowid())
}

fn insert_link(
    conn: &Connection,
    batch_id: i64,
    row_no: i64,
    status: &str,
    dedupe_key: &str,
    order_id: Option<i64>,
    amounts: (i64, i64),
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO import_row_links (batch_id, row_no, row_status, dedupe_key, order_id,
             gross_amount, fee_amount)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![batch_id, row_no, status, dedupe_key, order_id, amounts.0, amounts.1],
    )
}

fn assert_constraint<T: std::fmt::Debug>(result: rusqlite::Result<T>, what: &str) {
    match result {
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation => {}
        other => panic!("{what}: 制約違反になるべき: {other:?}"),
    }
}

fn assert_unique_violation<T: std::fmt::Debug>(result: rusqlite::Result<T>, what: &str) {
    match result {
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.extended_code == ffi::SQLITE_CONSTRAINT_UNIQUE => {}
        other => panic!("{what}: UNIQUE 違反になるべき: {other:?}"),
    }
}

#[test]
fn migration_0018_creates_import_tables() {
    let mut env = Env::new();
    for table in ["import_profiles", "import_batches", "import_row_links"] {
        let n: i64 = env.scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
        );
        assert_eq!(n, 1, "{table}");
    }
    let applied: i64 = env.scalar(
        "SELECT COUNT(*) FROM schema_migrations WHERE name = '0018_csv_import.sql'",
        [],
    );
    assert_eq!(applied, 1);
    let health = env.expect("GET", "/api/health", None, 200);
    assert_eq!(health["migrations"], MIGRATION_COUNT);
    assert!(MIGRATION_COUNT >= 18);
}

#[test]
fn migration_0018_lives_only_in_crates_core() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(manifest.join("migrations/0018_csv_import.sql").is_file());
    let legacy: Vec<PathBuf> = fs::read_dir(manifest.join("../../packages/core/migrations"))
        .expect("legacy migrations dir")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    assert_eq!(legacy.len(), 16, "{legacy:?}");
    for path in legacy {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            !name.starts_with("0017") && !name.starts_with("0018"),
            "{name}"
        );
    }
}

#[test]
fn schema_rejects_invalid_status_and_fee_over_gross() {
    let env = Env::new();
    let conn = &env.conn;
    let batch = insert_batch(conn, &"a".repeat(64), "staged", 0).expect("valid batch");
    insert_link(conn, batch, 1, "ready", "k1", None, (200, 100)).expect("valid link");
    insert_link(conn, batch, 2, "imported", "k2", Some(1), (200, 100)).expect("valid imported");

    assert_constraint(insert_batch(conn, &"b".repeat(64), "bogus", 0), "status");
    assert_constraint(
        insert_link(conn, batch, 3, "ready", "k3", None, (100, 200)),
        "fee > gross",
    );
    assert_constraint(
        insert_link(conn, batch, 4, "imported", "k4", None, (100, 0)),
        "imported without entity",
    );
}

#[test]
fn schema_dedupe_key_unique_only_when_imported() {
    let env = Env::new();
    let conn = &env.conn;
    let batch = insert_batch(conn, &"a".repeat(64), "staged", 0).expect("valid batch");
    insert_link(conn, batch, 1, "ready", "same", None, (100, 0)).expect("ready");
    insert_link(conn, batch, 2, "duplicate", "same", None, (100, 0)).expect("duplicate");
    insert_link(conn, batch, 3, "imported", "same", Some(1), (100, 0)).expect("first imported");
    assert_unique_violation(
        insert_link(conn, batch, 4, "imported", "same", Some(2), (100, 0)),
        "second imported",
    );
}

#[test]
fn schema_one_unacked_confirmed_batch_per_file() {
    let env = Env::new();
    let conn = &env.conn;
    let sha = "c".repeat(64);
    insert_batch(conn, &sha, "confirmed", 0).expect("first confirmed");
    assert_unique_violation(
        insert_batch(conn, &sha, "confirmed", 0),
        "second unacked confirmed",
    );
    insert_batch(conn, &sha, "confirmed", 1).expect("acked duplicate");
}

// ---------------------------------------------------------------- B. プロファイル CRUD

#[test]
fn profile_crud_roundtrip_and_audit() {
    let mut env = Env::new();
    let id = env.profile(p_sales());
    let path = format!("/api/imports/profiles/{id}");
    assert_eq!(env.expect("GET", &path, None, 200)["name"], "BOOTH 売上");
    let mut renamed = p_sales();
    renamed["name"] = json!("BOOTH 売上 改");
    env.expect("PUT", &path, Some(renamed), 200);
    assert_eq!(env.expect("GET", &path, None, 200)["name"], "BOOTH 売上 改");
    env.expect("DELETE", &path, None, 204);
    env.expect("GET", &path, None, 404);
    for action in ["create", "update", "delete"] {
        assert_eq!(env.audits("import_profile", action), 1, "{action}");
    }
}

#[test]
fn profile_rejects_invalid_definitions() {
    fn remove(v: &mut Value, parent: &str, key: &str) {
        v[parent].as_object_mut().unwrap().remove(key);
    }
    let cases: Vec<(&str, Value)> = vec![
        ("orderedAt 欠落", {
            let mut v = p_sales();
            remove(&mut v, "mapping", "orderedAt");
            v
        }),
        ("target payroll", {
            let mut v = p_sales();
            v["target"] = json!("payroll");
            v
        }),
        ("sourceKey 不正", {
            let mut v = p_sales();
            v["sourceKey"] = json!("Booth!");
            v
        }),
        ("未知フィールド", {
            let mut v = p_sales();
            v["mapping"]["buyerEmail"] = json!({"column": "メール"});
            v
        }),
        ("channel 欠落", {
            let mut v = p_sales();
            remove(&mut v, "defaults", "channel");
            v
        }),
        ("invoiceStatus 欠落", {
            let mut v = p_exp();
            remove(&mut v, "defaults", "invoiceStatus");
            v
        }),
        ("taxRateBps 500", {
            let mut v = p_exp();
            v["defaults"]["taxRateBps"] = json!(500);
            v
        }),
        ("headerRow 0", {
            let mut v = p_sales();
            v["headerRow"] = json!(0);
            v
        }),
    ];
    let mut env = Env::new();
    for (what, input) in cases {
        let r = env.call("POST", "/api/imports/profiles", Some(input));
        assert_eq!(r.status, 400, "{what}: {}", r.body);
        assert_eq!(r.body["error"], "invalid_import_profile", "{what}");
    }
    assert_eq!(env.count("import_profiles"), 0);
}

#[test]
fn profile_name_must_be_unique() {
    let mut env = Env::new();
    env.profile(p_sales());
    env.expect_error(
        "POST",
        "/api/imports/profiles",
        Some(p_sales()),
        409,
        "import_profile_name_taken",
    );
    assert_eq!(env.count("import_profiles"), 1);
}

#[test]
fn profile_edit_after_staging_does_not_change_batch() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    let mut edited = p_sales();
    edited["defaults"]["channel"] = json!("X");
    env.expect(
        "PUT",
        &format!("/api/imports/profiles/{profile_id}"),
        Some(edited),
        200,
    );
    env.confirm_ok(&preview);
    assert_eq!(
        env.column::<String>("SELECT channel FROM orders"),
        vec!["BOOTH"; 3]
    );
}

// ---------------------------------------------------------------- C. 文字コード

#[test]
fn preview_decodes_utf8_without_bom() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    assert_eq!(preview["batch"]["detectedEncoding"], "utf-8");
    assert_eq!(preview["batch"]["hadBom"], false);
    assert_eq!(count_of(&preview, "ready"), 3);
}

#[test]
fn preview_decodes_utf8_with_bom() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let bytes = [b"\xef\xbb\xbf".as_slice(), S1.as_bytes()].concat();
    let preview = env.preview(profile_id, &bytes);
    assert_eq!(preview["batch"]["detectedEncoding"], "utf-8");
    assert_eq!(preview["batch"]["hadBom"], true);
    assert_eq!(count_of(&preview, "ready"), 3);
    assert_eq!(preview["batch"]["fileSha256"], sha256_hex(&bytes));
}

#[test]
fn preview_decodes_cp932_auto() {
    let mut env = Env::new();
    let profile_id = env.profile(p_exp());
    let bytes = [CP932_HEADER, CP932_IBM_EXT_ROW, CP932_HALF_KANA_ROW].concat();
    let preview = env.preview(profile_id, &bytes);
    assert_eq!(preview["batch"]["detectedEncoding"], "cp932");
    assert_eq!(count_of(&preview, "ready"), 2);
    assert_eq!(row(&preview, 2)["normalized"]["vendor"], "髙島屋①");
    assert_eq!(row(&preview, 3)["normalized"]["vendor"], "ｱｲｳ商店");
}

#[test]
fn preview_cp932_trailing_backslash_bytes_keep_columns() {
    let mut env = Env::new();
    let profile_id = env.profile(p_exp());
    let bytes = [CP932_HEADER, CP932_TRAILING_5C_ROW].concat();
    let preview = env.preview(profile_id, &bytes);
    assert_eq!(count_of(&preview, "ready"), 1);
    assert_ready(&preview, 2);
    assert_eq!(row(&preview, 2)["normalized"]["vendor"], "ソフト表示");
    assert_eq!(row(&preview, 2)["grossAmount"], 1100);
}

#[test]
fn preview_cp932_yen_byte_parses_amount() {
    let mut env = Env::new();
    let profile_id = env.profile(p_exp());
    let bytes = [CP932_HEADER, CP932_YEN_ROW].concat();
    let preview = env.preview(profile_id, &bytes);
    assert_eq!(preview["batch"]["detectedEncoding"], "cp932");
    assert_ready(&preview, 2);
    assert_eq!(row(&preview, 2)["grossAmount"], 1100);
}

#[test]
fn preview_utf8_backslash_amount_is_rejected() {
    let mut env = Env::new();
    let profile_id = env.profile(p_exp());
    let text = format!("{EXP_HEADER}2026-11-02,文具店,\\1100,ノート\n");
    let preview = env.preview(profile_id, text.as_bytes());
    assert_eq!(preview["batch"]["detectedEncoding"], "utf-8");
    assert_row_error(&preview, 2, "invalid_amount");
}

#[test]
fn preview_rejects_undecodable_bytes() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    env.reject_file(
        profile_id,
        &[0x93, 0xFA, 0x2C, 0xFF, 0xFF, 0x0A, 0x31, 0x2C, 0x32, 0x0A],
        "undecodable_encoding",
    );
    assert_eq!(env.count("import_batches"), 0);
}

#[test]
fn preview_explicit_utf8_rejects_cp932_bytes() {
    let mut env = Env::new();
    let profile_id = env.profile(p_exp());
    let bytes = [CP932_HEADER, CP932_HALF_KANA_ROW].concat();
    let mut body = preview_body(profile_id, &STANDARD.encode(bytes));
    body["encoding"] = json!("utf-8");
    env.expect_error(
        "POST",
        "/api/imports/preview",
        Some(body),
        400,
        "undecodable_encoding",
    );
    assert_eq!(env.count("import_batches"), 0);
}

#[test]
fn preview_rejects_utf16_bom() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    env.reject_file(
        profile_id,
        &[0xFF, 0xFE, 0x61, 0x00],
        "unsupported_encoding",
    );
}

#[test]
fn preview_rejects_bad_base64_empty_and_oversize() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    env.expect_error(
        "POST",
        "/api/imports/preview",
        Some(preview_body(profile_id, "@@@")),
        400,
        "invalid_base64",
    );
    env.reject_file(profile_id, b"", "empty_csv");
    env.reject_file(profile_id, SALES_HEADER.as_bytes(), "empty_csv");
    let mut oversize = SALES_HEADER.as_bytes().to_vec();
    oversize.resize(10_485_761, b'a');
    env.reject_file(profile_id, &oversize, "file_too_large");
    assert_eq!(env.count("import_batches"), 0);
}

// ---------------------------------------------------------------- D. 行検証

/// 1 要素 = 1 行。指定した列以外は正常値。
fn preview_sales_cells(cells: &[&str], make_row: impl Fn(usize, &str) -> String) -> Value {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let mut text = SALES_HEADER.to_string();
    for (i, cell) in cells.iter().enumerate() {
        text.push_str(&make_row(i, cell));
        text.push('\n');
    }
    env.preview(profile_id, text.as_bytes())
}

fn amount_row(i: usize, amount: &str) -> String {
    format!("B-{i},2026-11-03,\"{amount}\",,,JPY")
}

#[test]
fn amount_cells_accept_integer_yen_forms() {
    let cases = [
        ("1000", 1000),
        ("1,000", 1000),
        ("1,234,567", 1_234_567),
        ("¥1,000", 1000),
        ("￥1000", 1000),
        ("1000円", 1000),
        ("１，０００", 1000),
        ("　1000　", 1000),
    ];
    let cells: Vec<&str> = cases.iter().map(|c| c.0).collect();
    let preview = preview_sales_cells(&cells, amount_row);
    for (i, (cell, expected)) in cases.iter().enumerate() {
        let row_no = i as i64 + 2;
        assert_ready(&preview, row_no);
        assert_eq!(row(&preview, row_no)["grossAmount"], *expected, "{cell:?}");
    }
}

#[test]
fn amount_cells_reject_decimal_and_garbage() {
    let cases = [
        ("1000.00", "decimal_amount"),
        ("1,000.5", "decimal_amount"),
        ("10.5", "decimal_amount"),
        ("$10", "invalid_amount"),
        ("USD 100", "invalid_amount"),
        ("1e3", "invalid_amount"),
        ("1,00", "invalid_amount"),
        ("(1000)", "invalid_amount"),
        ("+1000", "invalid_amount"),
        ("abc", "invalid_amount"),
        ("", "missing_amount"),
        ("0", "amount_not_positive"),
        ("-500", "amount_not_positive"),
    ];
    let cells: Vec<&str> = cases.iter().map(|c| c.0).collect();
    let preview = preview_sales_cells(&cells, amount_row);
    for (i, (cell, code)) in cases.iter().enumerate() {
        let row_no = i as i64 + 2;
        assert_row_error(&preview, row_no, code);
        let errors = row(&preview, row_no)["errors"].as_array().unwrap();
        assert!(
            errors
                .iter()
                .any(|e| e["code"] == *code && e["field"] == "grossAmount"),
            "{cell:?}: {errors:?}"
        );
    }
}

#[test]
fn amount_over_i64_is_row_error() {
    let preview = preview_sales_cells(&["9223372036854775808", "9223372036854775807"], amount_row);
    assert_row_error(&preview, 2, "amount_out_of_range");
    assert_ready(&preview, 3);
    assert_eq!(row(&preview, 3)["grossAmount"], i64::MAX);
}

#[test]
fn currency_column_rejects_non_jpy() {
    let preview = preview_sales_cells(&["USD", "jpy", "", "円"], |i, currency| {
        format!("C-{i},2026-11-03,1000,,,{currency}")
    });
    assert_row_error(&preview, 2, "foreign_currency");
    for row_no in 3..=5 {
        assert_ready(&preview, row_no);
    }
}

#[test]
fn date_cells_normalize_or_reject() {
    let accepted = [
        ("2026-11-03", "2026-11-03"),
        ("2026/11/3", "2026-11-03"),
        ("2026/1/5", "2026-01-05"),
        ("2026年11月3日", "2026-11-03"),
        ("2026-11-03 14:22:10", "2026-11-03"),
        ("2026-11-03T14:22:10+09:00", "2026-11-03"),
    ];
    let rejected = ["11/03/2026", "20261103", "2026-02-30", "令和8年11月3日", ""];
    let cells: Vec<&str> = accepted.iter().map(|c| c.0).chain(rejected).collect();
    let preview = preview_sales_cells(&cells, |i, date| format!("D-{i},{date},1000,,,JPY"));
    for (i, (cell, expected)) in accepted.iter().enumerate() {
        let row_no = i as i64 + 2;
        assert_ready(&preview, row_no);
        assert_eq!(row(&preview, row_no)["occurredOn"], *expected, "{cell:?}");
    }
    for i in 0..rejected.len() {
        assert_row_error(&preview, (accepted.len() + i) as i64 + 2, "invalid_date");
    }
}

#[test]
fn ragged_row_is_row_error_not_file_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&[
        "R-1,2026-11-03,1000,0,,JPY",
        "R-2,2026-11-03,1000,0,",
        "R-3,2026-11-03,1000,0,,JPY",
    ]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_ready(&preview, 2);
    assert_row_error(&preview, 3, "column_count_mismatch");
    assert_ready(&preview, 4);
}

#[test]
fn unterminated_quote_is_file_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = format!("{SALES_HEADER}\"abc");
    env.reject_file(profile_id, text.as_bytes(), "invalid_csv");
    assert_eq!(env.count("import_batches"), 0);
}

#[test]
fn missing_or_ambiguous_mapped_column_is_file_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    env.reject_file(
        profile_id,
        "注文番号,注文日,金額,入金日,通貨\nA-1,2026-11-03,1000,,JPY\n".as_bytes(),
        "missing_column",
    );
    env.reject_file(
        profile_id,
        "注文番号,注文日,金額,金額,手数料,入金日,通貨\nA-1,2026-11-03,1000,1000,0,,JPY\n"
            .as_bytes(),
        "ambiguous_column",
    );
    assert_eq!(env.count("import_batches"), 0);
}

#[test]
fn header_row_offset_skips_preamble() {
    let mut env = Env::new();
    let mut profile = p_sales();
    profile["headerRow"] = json!(3);
    let profile_id = env.profile(profile);
    let text = format!("売上レポート\n対象期間 2026-11\n{S1}");
    let preview = env.preview(profile_id, text.as_bytes());
    assert_eq!(count_of(&preview, "ready"), 3);
    assert_eq!(preview["rows"][0]["rowNo"], 4);
}

#[test]
fn missing_external_id_cell_is_row_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&[",2026-11-03,1000,0,,JPY"]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_row_error(&preview, 2, "missing_external_id");
}

// ---------------------------------------------------------------- E. 総額と手数料の分離

#[test]
fn preview_totals_separate_gross_fee_net() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    assert_eq!(
        preview["batch"]["totals"],
        json!({"gross": 9900, "fee": 440, "net": 9460})
    );
}

#[test]
fn sales_confirm_stores_gross_on_order_and_fee_on_payment() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let id = batch_id(&preview);

    assert_eq!(
        env.column::<String>("SELECT order_no FROM orders ORDER BY order_no"),
        ["booth:A-1001", "booth:A-1002", "booth:A-1003"]
    );
    assert_eq!(
        env.column::<i64>("SELECT subtotal_tax_included FROM orders ORDER BY order_no"),
        [3300, 1100, 5500]
    );
    assert_eq!(
        env.column::<String>("SELECT payment_status FROM orders ORDER BY order_no"),
        ["paid", "paid", "pending"]
    );
    assert_eq!(
        env.column::<String>("SELECT channel FROM orders"),
        vec!["BOOTH"; 3]
    );
    assert_eq!(
        env.pairs("SELECT amount, fee_amount FROM payment_records ORDER BY amount DESC"),
        [(2970, 330), (990, 110)]
    );
    assert_eq!(
        env.column::<String>("SELECT method FROM payment_records"),
        vec!["platform"; 2]
    );
    assert_eq!(
        env.column::<String>("SELECT note FROM payment_records ORDER BY amount DESC"),
        [
            format!("CSV取込 batch={id} row=2"),
            format!("CSV取込 batch={id} row=3"),
        ]
    );
    assert_eq!(
        env.pairs(
            "SELECT e.amount_tax_included, p.fee_amount
             FROM payment_records p JOIN expenses e ON e.id = p.fee_expense_id
             WHERE e.category = '支払手数料' ORDER BY e.amount_tax_included DESC"
        ),
        [(330, 330), (110, 110)]
    );
    assert_eq!(env.count("expenses"), 2);
    assert_eq!(
        env.pairs("SELECT gross_amount, fee_amount FROM import_row_links ORDER BY row_no"),
        [(3300, 330), (1100, 110), (5500, 0)]
    );
}

#[test]
fn sales_net_column_must_match() {
    let mut env = Env::new();
    let mut profile = p_sales();
    profile["mapping"]["netAmount"] = json!({"column": "受取額"});
    let profile_id = env.profile(profile);
    let text = "注文番号,注文日,金額,手数料,入金日,通貨,受取額\n\
                N-1,2026-11-03,3300,330,2026-11-20,JPY,3000\n\
                N-2,2026-11-03,3300,330,2026-11-20,JPY,2970\n";
    let preview = env.preview(profile_id, text.as_bytes());
    assert_row_error(&preview, 2, "amount_mismatch");
    assert_ready(&preview, 3);
}

#[test]
fn sales_fee_boundaries() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&[
        "F-1,2026-11-03,100,200,2026-11-20,JPY",
        "F-2,2026-11-03,330,330,2026-11-20,JPY",
        "F-3,2026-11-03,1000,-10,2026-11-20,JPY",
    ]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_row_error(&preview, 2, "fee_exceeds_gross");
    assert_row_error(&preview, 3, "net_not_positive");
    assert_row_error(&preview, 4, "negative_fee");
}

#[test]
fn sales_fee_without_paid_on_is_row_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&["F-1,2026-11-03,3300,330,,JPY"]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_row_error(&preview, 2, "fee_requires_paid_on");
}

#[test]
fn sales_paid_before_ordered_is_row_error() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&["F-1,2026-11-10,1000,0,2026-11-01,JPY"]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_row_error(&preview, 2, "paid_before_ordered");
}

#[test]
fn expenses_confirm_uses_explicit_tax_defaults() {
    let mut env = Env::new();
    env.import(p_exp(), E1);
    assert_eq!(
        env.column::<i64>("SELECT amount_tax_included FROM expenses ORDER BY spent_at"),
        [1100, 550]
    );
    assert_eq!(
        env.column::<String>("SELECT category FROM expenses"),
        vec!["通信費"; 2]
    );
    assert_eq!(
        env.column::<String>("SELECT invoice_status FROM expenses"),
        vec!["non_qualified"; 2]
    );
    assert_eq!(
        env.column::<i64>("SELECT tax_rate_bps FROM expenses"),
        [1000, 1000]
    );
    assert_eq!(
        env.column::<Option<i64>>("SELECT tax_amount FROM expenses"),
        [None, None]
    );
    assert_eq!(env.count("orders"), 0);
}

// ---------------------------------------------------------------- F. プレビューから人間確定まで

#[test]
fn preview_writes_no_business_rows() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    assert_eq!(env.business_counts(), (0, 0, 0));
    assert_eq!(preview["batch"]["status"], "staged");
    assert_eq!(env.count("import_row_links"), 3);
}

#[test]
fn preview_ignores_confirm_flag() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let mut body = preview_body(profile_id, &STANDARD.encode(S1));
    body["confirm"] = json!(true);
    env.expect_error(
        "POST",
        "/api/imports/preview",
        Some(body),
        400,
        "invalid_payload",
    );
    assert_eq!(env.count("import_batches"), 0);
    assert_eq!(env.business_counts(), (0, 0, 0));
}

#[test]
fn no_one_shot_import_route() {
    let mut env = Env::new();
    // 取込ルート自体が存在しないだけで通らないようにする。
    env.expect("GET", "/api/imports/batches", None, 200);
    env.expect("POST", "/api/imports/confirm", Some(json!({})), 404);
    env.expect("POST", "/api/imports", Some(json!({})), 404);
}

#[test]
fn confirm_requires_literal_true_and_digest() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    let digest = preview["batch"]["previewDigest"].clone();
    let path = batch_path(&preview, "confirm");
    for body in [
        json!({"previewDigest": digest}),
        json!({"confirm": "true", "previewDigest": digest}),
        json!({"confirm": false, "previewDigest": digest}),
        json!({"confirm": true}),
    ] {
        let r = env.call("POST", &path, Some(body.clone()));
        assert_eq!(r.status, 400, "{body}: {}", r.body);
        assert_eq!(r.body["error"], "import_confirmation_required", "{body}");
    }
    assert_eq!(env.count("orders"), 0);
}

#[test]
fn confirm_with_wrong_digest_is_stale() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    env.expect_error(
        "POST",
        &batch_path(&preview, "confirm"),
        Some(json!({"confirm": true, "previewDigest": "0".repeat(64)})),
        409,
        "preview_stale",
    );
    assert_eq!(env.count("orders"), 0);
    assert_eq!(env.batch(&preview)["status"], "staged");
}

#[test]
fn confirm_with_error_rows_requires_skip_flag() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = format!("{S1}A-1004,2026-11-08,abc,0,,JPY\n");
    let preview = env.preview(profile_id, text.as_bytes());
    let r = env.confirm(&preview);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "batch_has_errors");
    assert_eq!(env.business_counts(), (0, 0, 0));

    let batch = env.expect(
        "POST",
        &batch_path(&preview, "confirm"),
        Some(json!({
            "confirm": true,
            "previewDigest": preview["batch"]["previewDigest"],
            "skipErrorRows": true
        })),
        200,
    );
    assert_eq!(batch["counts"]["imported"], 3);
    assert_eq!(batch["counts"]["skipped"], 1);
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn confirm_is_atomic_on_midway_failure() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    env.conn
        .execute_batch(
            "CREATE TRIGGER synthetic_abort BEFORE INSERT ON orders
             WHEN NEW.order_no = 'booth:A-1003'
             BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )
        .expect("create trigger");
    let r = env.confirm(&preview);
    assert!(r.status >= 400, "{}: {}", r.status, r.body);
    assert_eq!(env.business_counts(), (0, 0, 0));
    assert_eq!(env.batch(&preview)["status"], "staged");
    assert_eq!(env.audits("import_batch", "confirm"), 0);
}

#[test]
fn confirm_twice_is_rejected() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let r = env.confirm(&preview);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "batch_not_staged");
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn discard_purges_rows_and_blocks_confirm() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    let batch = env.expect(
        "POST",
        &batch_path(&preview, "discard"),
        Some(json!({})),
        200,
    );
    assert_eq!(batch["status"], "discarded");
    let links: i64 = env.scalar(
        "SELECT COUNT(*) FROM import_row_links WHERE batch_id = ?1",
        [batch_id(&preview)],
    );
    assert_eq!(links, 0);
    let r = env.confirm(&preview);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "batch_not_staged");
    assert_eq!(env.business_counts(), (0, 0, 0));
    assert_eq!(env.audits("import_batch", "discard"), 1);
}

#[test]
fn confirm_with_zero_ready_rows_is_rejected() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&["Z-1,2026-11-03,abc,0,,JPY", "Z-2,bad-date,1000,0,,JPY"]);
    let preview = env.preview(profile_id, text.as_bytes());
    env.expect_error(
        "POST",
        &batch_path(&preview, "confirm"),
        Some(json!({
            "confirm": true,
            "previewDigest": preview["batch"]["previewDigest"],
            "skipErrorRows": true
        })),
        409,
        "nothing_to_import",
    );
    assert_eq!(env.business_counts(), (0, 0, 0));
}

// ---------------------------------------------------------------- G. 二重取込の防止

#[test]
fn duplicate_file_is_rejected_after_confirm() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    env.confirm_ok(&first);
    let body = env.expect_error(
        "POST",
        "/api/imports/preview",
        Some(preview_body(profile_id, &STANDARD.encode(S1))),
        409,
        "duplicate_file",
    );
    assert_eq!(body["existingBatchId"], batch_id(&first));
    assert_eq!(env.count("import_batches"), 1);
}

#[test]
fn duplicate_file_is_rejected_while_staged() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    let body = env.expect_error(
        "POST",
        "/api/imports/preview",
        Some(preview_body(profile_id, &STANDARD.encode(S1))),
        409,
        "duplicate_file",
    );
    assert_eq!(body["existingBatchId"], batch_id(&first));
    assert_eq!(body["existingStatus"], "staged");
}

#[test]
fn duplicate_file_with_ack_marks_rows_duplicate() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    env.confirm_ok(&first);
    let mut body = preview_body(profile_id, &STANDARD.encode(S1));
    body["allowDuplicateFile"] = json!(true);
    let second = env.expect("POST", "/api/imports/preview", Some(body), 201);
    assert_eq!(count_of(&second, "duplicate"), 3);
    assert_eq!(count_of(&second, "ready"), 0);
    assert_eq!(second["batch"]["duplicateFileAck"], true);
    let r = env.confirm(&second);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "nothing_to_import");
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn external_id_dedupes_across_files() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    env.confirm_ok(&first);
    let text = sales_csv(&[
        "A-1002,2026-11-05,1100,110,2026-11-20,JPY",
        "A-2001,2026-11-12,2200,0,,JPY",
    ]);
    let second = env.preview(profile_id, text.as_bytes());
    assert_eq!(count_of(&second, "duplicate"), 1);
    assert_eq!(count_of(&second, "ready"), 1);
    assert_duplicate(&second, 2, "imported_row");
    assert_ready(&second, 3);
    env.confirm_ok(&second);
    assert_eq!(env.count("orders"), 4);
}

#[test]
fn external_id_repeated_in_file_is_flagged() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let text = sales_csv(&[
        "A-1001,2026-11-03,1000,0,,JPY",
        "A-1001,2026-11-04,2000,0,,JPY",
    ]);
    let preview = env.preview(profile_id, text.as_bytes());
    assert_ready(&preview, 2);
    assert_duplicate(&preview, 3, "in_file");
}

#[test]
fn dedupe_is_scoped_by_source_key() {
    let mut env = Env::new();
    env.import(p_sales(), S1);
    let mut stripe = p_sales();
    stripe["name"] = json!("Stripe 売上");
    stripe["sourceKey"] = json!("stripe");
    let stripe_id = env.profile(stripe);
    // 末尾改行を落とした、1 バイト違いの同内容。
    let preview = env.preview(stripe_id, S1.trim_end().as_bytes());
    assert_eq!(count_of(&preview, "ready"), 3);
}

#[test]
fn rows_without_external_id_use_content_fingerprint() {
    let mut env = Env::new();
    let mut profile = p_sales();
    profile["mapping"]
        .as_object_mut()
        .unwrap()
        .remove("externalTxnId");
    let profile_id = env.profile(profile);
    let same = ",2026-11-03,1000,0,,JPY";
    let first = env.preview(profile_id, sales_csv(&[same, same]).as_bytes());
    assert_eq!(count_of(&first, "ready"), 2);
    env.confirm_ok(&first);
    assert_eq!(env.count("orders"), 2);

    let text = sales_csv(&[same, same, ",2026-11-09,2000,0,,JPY"]);
    let second = env.preview(profile_id, text.as_bytes());
    assert_eq!(count_of(&second, "duplicate"), 2);
    assert_eq!(count_of(&second, "ready"), 1);
    assert_ready(&second, 4);
}

#[test]
fn existing_order_no_is_never_overwritten() {
    let mut env = Env::new();
    env.expect(
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "booth:A-1001",
            "orderedAt": "2026-10-01",
            "channel": "direct",
            "subtotalTaxIncluded": 1
        })),
        201,
    );
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    assert_duplicate(&preview, 2, "existing_order_no");
    env.confirm_ok(&preview);
    let subtotal: i64 = env.scalar(
        "SELECT subtotal_tax_included FROM orders WHERE order_no = 'booth:A-1001'",
        [],
    );
    assert_eq!(subtotal, 1);
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn confirm_detects_stale_preview_then_refresh_recovers() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    let text = sales_csv(&[
        "A-1001,2026-11-03,3300,330,2026-11-20,JPY",
        "A-3001,2026-11-15,700,0,,JPY",
    ]);
    let second = env.preview(profile_id, text.as_bytes());
    env.confirm_ok(&first);

    let r = env.confirm(&second);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "preview_stale");

    let refreshed = env.expect(
        "POST",
        &batch_path(&second, "refresh"),
        Some(json!({})),
        200,
    );
    assert_duplicate(&refreshed, 2, "imported_row");
    assert_ne!(
        refreshed["batch"]["previewDigest"],
        second["batch"]["previewDigest"]
    );
    env.confirm_ok(&refreshed);
    let n: i64 = env.scalar(
        "SELECT COUNT(*) FROM orders WHERE order_no = 'booth:A-1001'",
        [],
    );
    assert_eq!(n, 1);
}

// ---------------------------------------------------------------- H. 監査・安全性

/// JSON 内のどこかに `keys` のいずれかで `expected` を持つ項目があるか。
fn has_entry(value: &Value, keys: &[&str], expected: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            (keys.contains(&k.as_str()) && v == expected) || has_entry(v, keys, expected)
        }),
        Value::Array(items) => items.iter().any(|v| has_entry(v, keys, expected)),
        _ => false,
    }
}

#[test]
fn stage_and_confirm_write_batch_audits() {
    let mut env = Env::new();
    env.import(p_sales(), S1);
    assert_eq!(env.audits("import_batch", "stage"), 1);
    assert_eq!(env.audits("import_batch", "confirm"), 1);
    let after: String = env.scalar(
        "SELECT after_json FROM audit_logs
         WHERE entity_type = 'import_batch' AND action = 'confirm'",
        [],
    );
    let after: Value = serde_json::from_str(&after).expect("after_json");
    assert!(
        has_entry(&after, &["fileSha256"], &json!(sha256_hex(S1.as_bytes()))),
        "{after}"
    );
    assert!(
        has_entry(&after, &["imported", "importedCount"], &json!(3)),
        "{after}"
    );
    assert_eq!(env.audits("order", "create"), 3);
}

#[test]
fn batch_audit_excludes_raw_content() {
    let mut env = Env::new();
    env.import(p_sales(), S1);
    let logs = env.column::<String>(
        "SELECT COALESCE(before_json, '') || COALESCE(after_json, '')
         FROM audit_logs WHERE entity_type = 'import_batch'",
    );
    assert_eq!(logs.len(), 2);
    let base64 = STANDARD.encode(S1);
    for log in logs {
        assert!(!log.contains(&base64), "{log}");
        assert!(!log.contains("A-1001"), "{log}");
    }
}

#[test]
fn sql_metacharacters_are_stored_verbatim() {
    const EXTERNAL_ID: &str = "x'); DROP TABLE orders;--";
    const VENDOR: &str = "Robert'); DROP TABLE expenses;--";
    let mut env = Env::new();
    let sales = sales_csv(&[&format!("{EXTERNAL_ID},2026-11-03,1000,0,,JPY")]);
    env.import(p_sales(), &sales);
    let expenses = format!("{EXP_HEADER}2026-11-02,{VENDOR},1100,メモ\n");
    env.import(p_exp(), &expenses);

    assert_eq!(
        env.column::<String>("SELECT order_no FROM orders"),
        [format!("booth:{EXTERNAL_ID}")]
    );
    assert_eq!(
        env.column::<String>(
            "SELECT external_txn_id FROM import_row_links WHERE external_txn_id IS NOT NULL"
        ),
        [EXTERNAL_ID]
    );
    assert_eq!(
        env.column::<String>("SELECT vendor FROM expenses"),
        [VENDOR]
    );
}

#[test]
fn formula_like_text_is_raw_in_db_and_guarded_on_export() {
    let mut env = Env::new();
    let text = format!("{EXP_HEADER}2026-11-02,\"=HYPERLINK(\"\"x\"\")\",1100,メモ\n");
    env.import(p_exp(), &text);
    assert_eq!(
        env.column::<String>("SELECT vendor FROM expenses"),
        ["=HYPERLINK(\"x\")"]
    );
    let body = env.expect("GET", "/api/expenses/export", None, 200);
    let csv = body.as_str().expect("csv text");
    assert!(csv.contains("'=HYPERLINK("), "{csv}");
    assert!(!csv.contains(",=HYPERLINK("), "{csv}");
    assert!(!csv.contains(",\"=HYPERLINK("), "{csv}");
}

/// `signature` で始まる関数の、宣言から対応する閉じ括弧までを切り出す。
fn function_source<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} がない"));
    let mut depth = 0;
    for (i, c) in source[start..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=start + i];
                }
            }
            _ => {}
        }
    }
    panic!("{signature} の終端がない");
}

#[test]
fn import_sources_contain_no_float_types() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |path: &str| {
        fs::read_to_string(manifest.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    let money = read("src/util/money.rs");
    for (what, source) in [
        ("csv_import.rs", read("src/services/csv_import.rs")),
        ("encoding.rs", read("src/util/encoding.rs")),
        (
            "parse_yen_cell",
            function_source(&money, "fn parse_yen_cell").to_string(),
        ),
    ] {
        for float in ["f64", "f32"] {
            assert!(!source.contains(float), "{what} に {float} がある");
        }
    }
}

// ---------------------------------------------------------------- I. バッチ取消

#[test]
fn revert_requires_confirm_reason_and_backup_choice() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let path = batch_path(&preview, "revert");
    for (body, code) in [
        (
            json!({"reason": "誤取込", "skipFullBackup": true}),
            "revert_confirmation_required",
        ),
        (
            json!({"confirm": true, "reason": "", "skipFullBackup": true}),
            "revert_reason_required",
        ),
        (
            json!({"confirm": true, "reason": "誤取込"}),
            "revert_backup_choice_required",
        ),
    ] {
        env.expect_error("POST", &path, Some(body), 400, code);
    }
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn revert_removes_all_imported_entities_with_preimages() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let r = env.revert(&preview);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["deletedOrders"], 3);
    assert_eq!(r.body["deletedPayments"], 2);
    assert_eq!(r.body["alreadyMissingCount"], 0);

    assert_eq!(env.business_counts(), (0, 0, 0));
    assert_eq!(
        env.column::<String>("SELECT row_status FROM import_row_links"),
        vec!["reverted"; 3]
    );
    let batch = env.batch(&preview);
    assert_eq!(batch["status"], "reverted");
    assert_eq!(batch["revertReason"], "誤取込");
    for (entity, expected) in [
        ("order", 3),
        ("payment_record", 2),
        ("expense", 2),
        ("import_batch", 1),
    ] {
        let n: i64 = env.scalar(
            "SELECT COUNT(*) FROM app_settings WHERE key LIKE ?1",
            [format!("row_backup:{entity}:%")],
        );
        assert_eq!(n, expected, "row_backup:{entity}");
    }
    assert_eq!(env.audits("import_batch", "revert"), 1);
    assert_eq!(env.audits("order", "delete"), 3);
}

#[test]
fn revert_with_passphrase_creates_full_backup_first() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let id = batch_id(&preview);
    let body = env.expect(
        "POST",
        &batch_path(&preview, "revert"),
        Some(json!({"confirm": true, "reason": "誤取込", "passphrase": "correct horse battery"})),
        200,
    );
    let note = format!("%pre_import_revert:batch={id}%");
    let rows: i64 = env.scalar(
        "SELECT COUNT(*) FROM backup_history WHERE note LIKE ?1",
        [&note],
    );
    assert_eq!(rows, 1);
    let kind: String = env.scalar(
        "SELECT kind FROM backup_history WHERE note LIKE ?1",
        [&note],
    );
    assert_eq!(kind, "auto");
    let file: String = env.scalar(
        "SELECT file_path FROM backup_history WHERE note LIKE ?1",
        [&note],
    );
    let sha: String = env.scalar(
        "SELECT sha256 FROM backup_history WHERE note LIKE ?1",
        [&note],
    );
    assert!(Path::new(&file).is_file(), "{file}");
    assert_eq!(body["backupSha256"], sha);
    assert_eq!(env.batch(&preview)["revertBackupSha256"], sha);
}

#[test]
fn revert_backup_failure_aborts_without_changes() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    env.expect(
        "POST",
        &batch_path(&preview, "revert"),
        Some(json!({"confirm": true, "reason": "誤取込", "passphrase": "short"})),
        400,
    );
    assert_eq!(env.business_counts(), (3, 2, 2));
    assert_eq!(env.batch(&preview)["status"], "confirmed");
    assert_eq!(env.audits("import_batch", "revert"), 0);
}

fn assert_blocked(response: &ApiResponse, reason: &str) {
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(response.body["error"], "batch_revert_blocked");
    assert_eq!(
        response.body["blockers"][0]["reason"], reason,
        "{}",
        response.body
    );
}

#[test]
fn revert_blocked_when_order_modified() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let order = env.order_id("booth:A-1003");
    env.expect(
        "PUT",
        &format!("/api/sales/{order}"),
        Some(json!({"channel": "手動変更"})),
        200,
    );
    let r = env.revert(&preview);
    assert_blocked(&r, "modified");
    assert_eq!(env.business_counts(), (3, 2, 2));
    assert_eq!(env.batch(&preview)["status"], "confirmed");
}

#[test]
fn revert_blocked_when_foreign_payment_added() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let order = env.order_id("booth:A-1003");
    env.expect(
        "POST",
        "/api/payments",
        Some(json!({"orderId": order, "paidOn": "2026-11-25", "amount": 5500})),
        201,
    );
    let r = env.revert(&preview);
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["error"], "batch_revert_blocked");
    assert_eq!(env.business_counts(), (3, 3, 2));
    assert_eq!(env.batch(&preview)["status"], "confirmed");
}

#[test]
fn revert_blocked_when_expense_referenced() {
    let mut env = Env::new();
    let preview = env.import(p_exp(), E1);
    let order = env.expect(
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "MANUAL-1",
            "orderedAt": "2026-11-01",
            "channel": "direct",
            "subtotalTaxIncluded": 1000
        })),
        201,
    )["id"]
        .clone();
    let payment = env.expect(
        "POST",
        "/api/payments",
        Some(json!({"orderId": order, "paidOn": "2026-11-25", "amount": 1000})),
        201,
    )["id"]
        .as_i64()
        .expect("payment id");
    let updated = env
        .conn
        .execute(
            "UPDATE payment_records SET fee_expense_id =
                 (SELECT id FROM expenses WHERE amount_tax_included = 1100)
             WHERE id = ?1",
            [payment],
        )
        .expect("link fee expense");
    assert_eq!(updated, 1);
    let r = env.revert(&preview);
    assert_blocked(&r, "referenced");
    assert_eq!(env.count("expenses"), 2);
    assert_eq!(env.batch(&preview)["status"], "confirmed");
}

#[test]
fn revert_tolerates_manually_deleted_entity() {
    let mut env = Env::new();
    let preview = env.import(p_sales(), S1);
    let order = env.order_id("booth:A-1003");
    env.expect("DELETE", &format!("/api/sales/{order}"), None, 204);
    let r = env.revert(&preview);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["alreadyMissingCount"], 1);
    assert_eq!(env.count("orders"), 0);
}

#[test]
fn revert_rejects_non_confirmed_batches() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let preview = env.preview(profile_id, S1.as_bytes());
    let r = env.revert(&preview);
    assert_eq!(r.status, 409, "staged: {}", r.body);
    assert_eq!(r.body["error"], "batch_not_confirmed");

    env.confirm_ok(&preview);
    let r = env.revert(&preview);
    assert_eq!(r.status, 200, "{}", r.body);
    let r = env.revert(&preview);
    assert_eq!(r.status, 409, "reverted: {}", r.body);
    assert_eq!(r.body["error"], "batch_not_confirmed");
}

#[test]
fn revert_does_not_touch_unrelated_rows() {
    let mut env = Env::new();
    env.expect(
        "POST",
        "/api/sales",
        Some(json!({
            "orderNo": "MANUAL-1",
            "orderedAt": "2026-11-01",
            "channel": "direct",
            "subtotalTaxIncluded": 1000
        })),
        201,
    );
    env.import(p_exp(), E1);
    let sales = env.import(p_sales(), S1);
    let r = env.revert(&sales);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        env.column::<String>("SELECT order_no FROM orders"),
        ["MANUAL-1"]
    );
    assert_eq!(
        env.column::<i64>("SELECT amount_tax_included FROM expenses ORDER BY spent_at"),
        [1100, 550]
    );
}

#[test]
fn reverted_batch_allows_reimport() {
    let mut env = Env::new();
    let profile_id = env.profile(p_sales());
    let first = env.preview(profile_id, S1.as_bytes());
    env.confirm_ok(&first);
    let r = env.revert(&first);
    assert_eq!(r.status, 200, "{}", r.body);

    let second = env.preview(profile_id, S1.as_bytes());
    assert_eq!(count_of(&second, "ready"), 3);
    env.confirm_ok(&second);
    assert_eq!(env.count("orders"), 3);
}

#[test]
fn batch_list_and_rows_pagination() {
    let mut env = Env::new();
    let sales = env.import(p_sales(), S1);
    let exp_profile = env.profile(p_exp());
    let staged = env.preview(exp_profile, E1.as_bytes());

    let ids = |list: &Value| -> Vec<i64> {
        list.as_array()
            .expect("batch list")
            .iter()
            .map(|b| b["id"].as_i64().expect("id"))
            .collect()
    };
    let all = env.expect("GET", "/api/imports/batches", None, 200);
    assert_eq!(ids(&all), [batch_id(&staged), batch_id(&sales)]);
    let confirmed = env.expect("GET", "/api/imports/batches?status=confirmed", None, 200);
    assert_eq!(ids(&confirmed), [batch_id(&sales)]);

    let page = env.expect(
        "GET",
        &format!(
            "/api/imports/batches/{}/rows?offset=2&limit=2",
            batch_id(&sales)
        ),
        None,
        200,
    );
    assert_eq!(page["total"], 3);
    let rows = page["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "{page}");
    assert_eq!(rows[0]["rowNo"], 4);
}
