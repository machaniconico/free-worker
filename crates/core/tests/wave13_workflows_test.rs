//! Wave 13 (R3) 受け入れテスト: 外注支払→経費提案 / 督促フォロー / 固定資産昇格 / 固定費見込み /
//! 月次締め既定ポリシー / 可視化用読み取り API。
//! SPEC `w13_s6_fable.md` §3 の #1〜#45 を、実装より先に固定したもの。合成データのみ。
//! すべて `dispatch` 経由のブラックボックス。agenda 系は today=2026-12-18 / soonDays=14 で固定する。
//!
//! 監査件数は bootstrap(&path, true) の初期シードで最初から複数行あるため、必ず「操作前からの増分」で検証する。
//!
//! ── ハーネス適合点(既存 API の入力形・スキーマ名に依存する箇所は「アダプタ」節に集約) ──
//! `env()` / `call()` / `prepare_body()` / `VENDOR_PATH` / `ORDER_PATH` / `mk_vendor()` / `mk_order()` /
//! `make_paid()` / `insert_generic()` / `set_blue_filer()` / `seed_staged_work()` / `audit_cols()` /
//! `deleted_backup_total()` 以外のテスト本体は、HTTP ステータスと JSON にだけ依存する。
//! 動的 SQL は「スキーマ(pragma)から得た識別子」だけを push_str で連結し、値は常にバインドする。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use free_worker_core::db::{bootstrap, open_db, MIGRATION_COUNT};
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;

// ================================================================ アダプタ

type Resp = (u16, Value);

const PASSPHRASE: &str = "synthetic-passphrase-2026";
const BACKUP_CREATE: &str = "/api/backup";
const BACKUP_RESTORE: &str = "/api/backup/restore";
const OVERRIDE_REASON: &str = "請求漏れ修正";
/// 外注先 / 外注注文の既存ルート(router.rs: `vendors` / `subcontract-orders`。作成は 201 + `id`、削除は 204)。
const VENDOR_PATH: &str = "/api/vendors";
const ORDER_PATH: &str = "/api/subcontract-orders";
/// 既存 `GET /api/agenda`(クエリ today / soonDays。応答は `alerts` と同内容の `items`)。
const AGENDA_PATH: &str = "/api/agenda?today=2026-12-18&soonDays=14";

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn seq() -> u64 {
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

struct Env {
    _tmp: TempDir,
    data_dir: PathBuf,
    ctx: RouterContext,
}

fn db_path(dir: &Path) -> PathBuf {
    dir.join("free-worker.sqlite")
}

fn env() -> Env {
    let tmp = TempDir::new().unwrap();
    let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize data dir");
    drop(bootstrap(&db_path(&data_dir), true).expect("bootstrap"));
    let ctx = RouterContext { data_dir: data_dir.clone(), db_file: db_path(&data_dir) };
    Env { _tmp: tmp, data_dir, ctx }
}

fn conn(e: &Env) -> Connection {
    open_db(&db_path(&e.data_dir)).expect("open_db")
}

/// 既存の `POST /api/backup/restore` は `filePath` / `passphrase` / `confirmOverwrite:true` だけを受ける。
/// 直前に作成した最新のバックアップ履歴の `file_path` を補う(wave12 と同じ補正)。
fn prepare_body(conn: &mut Connection, path: &str, mut body: Value) -> Value {
    let route = path.split('?').next().unwrap_or(path);
    if route == BACKUP_RESTORE && body.is_object() && body.get("filePath").is_none() {
        let latest: Option<String> = conn
            .query_row("SELECT file_path FROM backup_history ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .ok();
        let pass = body.get("passphrase").cloned().unwrap_or(Value::Null);
        body = json!({"filePath": latest, "passphrase": pass, "confirmOverwrite": true});
    }
    body
}

fn call(e: &Env, method: &str, path: &str, body: Value) -> Resp {
    let mut c = open_db(&e.ctx.db_file).expect("open_db");
    let body = prepare_body(&mut c, path, body);
    let body = if body.is_null() { None } else { Some(body) };
    let r: ApiResponse = dispatch(&mut c, &e.ctx, method, path, body);
    (r.status, r.body)
}

fn get(e: &Env, path: &str) -> Resp {
    call(e, "GET", path, Value::Null)
}

fn id_of(v: &Value) -> i64 {
    for k in ["id", "orderId", "quoteId"] {
        if let Some(n) = v.get(k).and_then(Value::as_i64) {
            return n;
        }
    }
    panic!("id が応答に無い: {v}");
}

fn created(r: Resp) -> i64 {
    assert_eq!(r.0, 201, "作成は 201 のはず: {}", r.1);
    id_of(&r.1)
}

fn code_of(v: &Value) -> String {
    for p in [v.get("error").and_then(|x| x.get("code")), v.get("code"), v.get("error")] {
        if let Some(s) = p.and_then(Value::as_str) {
            return s.to_string();
        }
    }
    String::new()
}

fn expect(r: &Resp, status: u16, code: &str) {
    assert_eq!(r.0, status, "status 不一致(期待 {status} / {code}): {}", r.1);
    assert_eq!(code_of(&r.1), code, "error code 不一致: {}", r.1);
}

fn ok200(r: Resp) -> Value {
    assert_eq!(r.0, 200, "200 のはず: {}", r.1);
    r.1
}

fn find_key<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(k) {
                return Some(x);
            }
            m.values().find_map(|x| find_key(x, k))
        }
        Value::Array(a) => a.iter().find_map(|x| find_key(x, k)),
        _ => None,
    }
}

fn collect_with_key<'a>(v: &'a Value, k: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            if m.contains_key(k) {
                out.push(v);
            }
            for x in m.values() {
                collect_with_key(x, k, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_with_key(x, k, out);
            }
        }
        _ => {}
    }
}

fn status_of(v: &Value) -> String {
    find_key(v, "status").and_then(Value::as_str).unwrap_or("").to_string()
}

// ---------------------------------------------------------------- SQL ヘルパ(静的 SQL のみ)

fn count(c: &Connection, sql: &'static str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn count_id(c: &Connection, sql: &'static str, id: i64) -> i64 {
    c.query_row(sql, params![id], |r| r.get(0)).unwrap()
}

fn expense_count(c: &Connection) -> i64 {
    count(c, "SELECT COUNT(*) FROM expenses")
}

fn audit_total(c: &Connection) -> i64 {
    count(c, "SELECT COUNT(*) FROM audit_logs")
}

fn row_dump(c: &Connection, sql: &'static str, id: i64) -> Vec<String> {
    let mut st = c.prepare(sql).unwrap();
    let n = st.column_count();
    st.query_row(params![id], |r| {
        let mut out = vec![];
        for i in 0..n {
            let s = match r.get_ref(i)? {
                ValueRef::Null => "NULL".to_string(),
                ValueRef::Integer(x) => x.to_string(),
                ValueRef::Real(x) => x.to_string(),
                ValueRef::Text(t) => String::from_utf8_lossy(t).to_string(),
                ValueRef::Blob(b) => b.len().to_string(),
            };
            out.push(s);
        }
        Ok(out)
    })
    .unwrap()
}

fn expense_dump(c: &Connection, id: i64) -> Vec<String> {
    row_dump(c, "SELECT * FROM expenses WHERE id=?1", id)
}

/// audit_logs の entity 列 / action 列の名前をスキーマから決める。
fn audit_cols(c: &Connection) -> (String, String) {
    let mut st = c.prepare("SELECT name FROM pragma_table_info('audit_logs')").unwrap();
    let names: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    let pick = |cands: &[&str]| -> String {
        for k in cands {
            if names.iter().any(|n| n == k) {
                return (*k).to_string();
            }
        }
        panic!("adapter: audit_logs に {cands:?} のいずれの列も無い: {names:?}");
    };
    (pick(&["entity", "entity_type", "table_name", "target_type", "resource"]), pick(&["action", "operation"]))
}

fn audit_count(c: &Connection, entity: &str, action: &str) -> i64 {
    let (ec, ac) = audit_cols(c);
    let mut sql = String::from("SELECT COUNT(*) FROM audit_logs WHERE ");
    sql.push_str(&ec);
    sql.push_str(" = ?1 AND ");
    sql.push_str(&ac);
    sql.push_str(" = ?2");
    c.query_row(&sql, params![entity, action], |r| r.get(0)).unwrap()
}

fn audit_entity_count(c: &Connection, entity: &str) -> i64 {
    let (ec, _) = audit_cols(c);
    let mut sql = String::from("SELECT COUNT(*) FROM audit_logs WHERE ");
    sql.push_str(&ec);
    sql.push_str(" = ?1");
    c.query_row(&sql, params![entity], |r| r.get(0)).unwrap()
}

fn audit_action_count(c: &Connection, action: &str) -> i64 {
    let (_, ac) = audit_cols(c);
    let mut sql = String::from("SELECT COUNT(*) FROM audit_logs WHERE ");
    sql.push_str(&ac);
    sql.push_str(" = ?1");
    c.query_row(&sql, params![action], |r| r.get(0)).unwrap()
}

/// 「取り消し可能な削除」用のバックアップ行の総数(`backup_deleted_row` の書込先 `app_settings` の `row_backup:%`)。
fn deleted_backup_total(c: &Connection) -> i64 {
    c.query_row(
        "SELECT COUNT(*) FROM app_settings WHERE key LIKE 'row_backup:%'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

// ---------------------------------------------------------------- 汎用行挿入(既存スキーマ名に合わせるための補助)

struct ColInfo {
    name: String,
    ty: String,
    notnull: bool,
    has_default: bool,
    pk: i64,
}

fn cols_of(c: &Connection, table: &str) -> Vec<ColInfo> {
    let mut st = c
        .prepare("SELECT name, type, \"notnull\", dflt_value IS NOT NULL, pk FROM pragma_table_info(?1)")
        .unwrap();
    st.query_map([table], |r| {
        Ok(ColInfo {
            name: r.get(0)?,
            ty: r.get::<_, String>(1)?.to_uppercase(),
            notnull: r.get::<_, i64>(2)? != 0,
            has_default: r.get::<_, i64>(3)? != 0,
            pk: r.get(4)?,
        })
    })
    .unwrap()
    .map(|x| x.unwrap())
    .collect()
}

fn fk_list(c: &Connection, table: &str) -> Vec<(String, String)> {
    let mut st = c.prepare("SELECT \"from\", \"table\" FROM pragma_foreign_key_list(?1)").unwrap();
    st.query_map([table], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .map(|x| x.unwrap())
        .collect()
}

fn int(n: i64) -> SqlValue {
    SqlValue::Integer(n)
}

fn txt(s: &str) -> SqlValue {
    SqlValue::Text(s.to_string())
}

/// CREATE TABLE 文の `col IN ('a', 'b')` から先頭のリテラルを取る。
fn check_enum_first(sql: &str, col: &str) -> Option<String> {
    let mut needle = String::from(col);
    needle.push_str(" IN (");
    let i = sql.find(&needle)?;
    let rest = &sql[i + needle.len()..];
    let a = rest.find('\'')?;
    let rest = &rest[a + 1..];
    let b = rest.find('\'')?;
    Some(rest[..b].to_string())
}

fn placeholder(table_sql: &str, col: &ColInfo) -> SqlValue {
    if let Some(s) = check_enum_first(table_sql, &col.name) {
        return SqlValue::Text(s);
    }
    if col.ty.contains("INT") {
        return SqlValue::Integer(1);
    }
    if col.ty.contains("REAL") || col.ty.contains("FLOA") || col.ty.contains("DOUB") {
        return SqlValue::Real(1.0);
    }
    if col.ty.contains("BLOB") {
        return SqlValue::Blob(vec![1]);
    }
    let n = col.name.as_str();
    if n.ends_with("_on") || n.contains("date") {
        return txt("2026-08-15");
    }
    if n == "month" || n.ends_with("_month") {
        return txt("2026-08");
    }
    if n.ends_with("_at") {
        return txt("2026-08-15T00:00:00Z");
    }
    SqlValue::Text(format!("synthetic-{}", seq()))
}

fn has_col(c: &Connection, table: &str, col: &str) -> bool {
    cols_of(c, table).iter().any(|x| x.name == col)
}

/// NOT NULL かつ既定値なしの列を、型 / CHECK(IN) / 外部キーから推測して埋めて 1 行挿入する。`over` が優先。
fn insert_generic(c: &Connection, table: &str, over: &[(&str, SqlValue)]) -> i64 {
    insert_generic_depth(c, table, over, 0)
}

fn insert_generic_depth(c: &Connection, table: &str, over: &[(&str, SqlValue)], depth: u8) -> i64 {
    assert!(depth < 4, "adapter: 外部キー連鎖が深すぎる: {table}");
    let cols = cols_of(c, table);
    assert!(!cols.is_empty(), "adapter: テーブル {table} が存在しない");
    for (k, _) in over {
        assert!(cols.iter().any(|x| x.name == *k), "adapter: {table}.{k} 列が存在しない");
    }
    let create_sql: String =
        c.query_row("SELECT sql FROM sqlite_master WHERE name=?1", [table], |r| r.get(0)).unwrap();
    let fks = fk_list(c, table);
    let mut names: Vec<String> = vec![];
    let mut vals: Vec<SqlValue> = vec![];
    for col in &cols {
        if let Some((_, v)) = over.iter().find(|(k, _)| *k == col.name) {
            names.push(col.name.clone());
            vals.push(v.clone());
            continue;
        }
        if col.pk > 0 && col.ty.contains("INT") {
            continue;
        }
        if !col.notnull || col.has_default {
            continue;
        }
        if let Some((_, parent)) = fks.iter().find(|(f, _)| *f == col.name) {
            let mut sql = String::from("SELECT rowid FROM ");
            sql.push_str(parent);
            sql.push_str(" LIMIT 1");
            let existing: Option<i64> = c.query_row(&sql, [], |r| r.get(0)).ok();
            let pid = match existing {
                Some(p) => p,
                None => insert_generic_depth(c, parent, &[], depth + 1),
            };
            names.push(col.name.clone());
            vals.push(int(pid));
            continue;
        }
        names.push(col.name.clone());
        vals.push(placeholder(&create_sql, col));
    }
    let mut sql = String::from("INSERT INTO ");
    sql.push_str(table);
    if names.is_empty() {
        sql.push_str(" DEFAULT VALUES");
    } else {
        sql.push_str(" (");
        sql.push_str(&names.join(","));
        sql.push_str(") VALUES (");
        let marks: Vec<&str> = names.iter().map(|_| "?").collect();
        sql.push_str(&marks.join(","));
        sql.push(')');
    }
    c.execute(&sql, params_from_iter(vals.iter())).unwrap_or_else(|er| panic!("adapter: {table} への挿入に失敗: {er}"));
    c.last_insert_rowid()
}

fn add_payment(c: &Connection, amount: i64, paid_on: &str, order_id: Option<i64>) -> i64 {
    let mut over = vec![("amount", int(amount)), ("paid_on", txt(paid_on))];
    if let Some(o) = order_id {
        over.push(("order_id", int(o)));
    }
    insert_generic(c, "payment_records", &over)
}

/// 青色申告者フラグの切替(スキーマ上の「blue」を含む列、無ければ filing_type 系の列)。
fn set_blue_filer(c: &Connection, blue: bool) {
    // business_profiles が 0 行なら先に 1 行作る(UPDATE が 0 件で空振りしないように)
    let profiles: i64 = c.query_row("SELECT COUNT(*) FROM business_profiles", [], |r| r.get(0)).unwrap();
    if profiles == 0 {
        insert_generic(c, "business_profiles", &[("trade_name", txt("合成テスト事業"))]);
    }
    let mut st = c.prepare("SELECT name FROM sqlite_master WHERE type='table'").unwrap();
    let tables: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
    for pass in 0..2 {
        for t in &tables {
            for col in cols_of(c, t) {
                let lname = col.name.to_lowercase();
                let hit = if pass == 0 {
                    lname.contains("blue")
                } else {
                    lname == "filing_type" || lname == "return_type" || lname == "tax_filing_type"
                };
                if !hit {
                    continue;
                }
                let val = if col.ty.contains("INT") {
                    int(if blue { 1 } else { 0 })
                } else {
                    txt(if blue { "blue" } else { "white" })
                };
                let mut sql = String::from("UPDATE ");
                sql.push_str(t);
                sql.push_str(" SET ");
                sql.push_str(&col.name);
                sql.push_str(" = ?1");
                let n = c.execute(&sql, params![val]).unwrap_or(0);
                if n > 0 {
                    return;
                }
            }
        }
    }
    panic!("adapter: 青色申告者フラグの列が見つからない");
}

/// 「staged 消込あり」の状態を作る(staged 系テーブルをスキーマから探して 1 行入れる)。月は 2026-08。
fn seed_staged_work(c: &Connection) {
    // 0020 の消込ヘッダ `reconciliations`(status='staged')を、2026-08 の銀行明細にひも付けて 1 行入れる
    let hex64 = "fedcba9876543210".repeat(4);
    let bank_tx = insert_generic(
        c,
        "bank_transactions",
        &[
            ("booked_on", txt("2026-08-10")),
            ("direction", txt("in")),
            ("amount", int(1000)),
            ("source_file_sha256", txt(&hex64)),
            ("dedupe_key", txt(&hex64)),
        ],
    );
    insert_generic(
        c,
        "reconciliations",
        &[("bank_transaction_id", int(bank_tx)), ("status", txt("staged")), ("stage_digest", txt(&hex64))],
    );
}

// ---------------------------------------------------------------- 日付(外部 crate なし)

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn add_days(s: &str, n: i64) -> String {
    let y: i64 = s[0..4].parse().unwrap();
    let m: i64 = s[5..7].parse().unwrap();
    let d: i64 = s[8..10].parse().unwrap();
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) + n);
    format!("{y:04}-{m:02}-{d:02}")
}

// ---------------------------------------------------------------- 経費 / 売上 / 締め

fn exp_body(date: &str, amount: i64, vendor: &str) -> Value {
    json!({"spentAt": date, "amountTaxIncluded": amount, "category": "消耗品費",
           "purpose": "合成テスト経費", "vendor": vendor})
}

fn mk_exp(e: &Env, date: &str, amount: i64, vendor: &str) -> i64 {
    created(call(e, "POST", "/api/expenses", exp_body(date, amount, vendor)))
}

fn ar_order_body(ordered_at: &str, amount: i64) -> (Value, String) {
    let no = format!("W13-O-{}", seq());
    (
        json!({"orderNo": no, "orderedAt": ordered_at, "channel": "direct",
               "subtotalTaxIncluded": amount, "items": []}),
        no,
    )
}

fn mk_order_at(e: &Env, ordered_at: &str, amount: i64) -> (i64, String) {
    let (b, no) = ar_order_body(ordered_at, amount);
    (created(call(e, "POST", "/api/sales", b)), no)
}

fn mk_ar_order(e: &Env) -> (i64, String) {
    mk_order_at(e, "2024-03-01", 1100)
}

fn closing_override() -> Value {
    json!({"confirm": true, "reason": OVERRIDE_REASON})
}

fn close_period(e: &Env, key: &str, body: Value) -> Resp {
    let mut path = String::from("/api/closing/periods/");
    path.push_str(key);
    path.push_str("/close");
    call(e, "POST", &path, body)
}

fn hard_lock_month(e: &Env, ym: &str) {
    let r = close_period(e, ym, json!({"confirm": true, "mode": "hard"}));
    assert_eq!(r.0, 200, "月次ハードロック失敗: {}", r.1);
}

fn hard_lock_year(e: &Env, year: i64) {
    let r = close_period(e, &year.to_string(), json!({"confirm": true, "mode": "hard"}));
    assert_eq!(r.0, 200, "年次ロック失敗: {}", r.1);
}

fn soft_close_month(e: &Env, ym: &str) {
    let r = close_period(e, ym, json!({"confirm": true, "mode": "soft"}));
    assert_eq!(r.0, 200, "仮締め失敗: {}", r.1);
}

fn set_policy(e: &Env, mode: &str) -> Resp {
    call(e, "PUT", "/api/settings/closing-policy", json!({"monthDefaultMode": mode}))
}

// ---------------------------------------------------------------- 外注 / 提案

struct Sc {
    vendor: i64,
    order: i64,
    no: String,
}

fn mk_vendor(e: &Env, name: &str) -> i64 {
    created(call(e, "POST", VENDOR_PATH, json!({"name": name})))
}

fn vendor_named(e: &Env, name: &str) -> i64 {
    let existing: Option<i64> =
        conn(e).query_row("SELECT id FROM vendors WHERE name=?1", params![name], |r| r.get(0)).ok();
    match existing {
        Some(id) => id,
        None => mk_vendor(e, name),
    }
}

fn mk_order(e: &Env, vendor: i64) -> (i64, String) {
    let no = format!("SC-{:04}", seq());
    // 既存 `POST /api/subcontract-orders` は orderNo / vendorId / title / orderedOn / dueDate / grossAmount を
    // 必須とする(subcontracts_test.rs の order_json と同形)。
    let id = created(call(
        e,
        "POST",
        ORDER_PATH,
        json!({"orderNo": no, "title": "LPデザイン", "vendorId": vendor,
               "orderedOn": "2026-01-01", "dueDate": "2026-03-01",
               "grossAmount": 110000, "taxAmount": 10000}),
    ));
    (id, no)
}

/// 既存 `PUT /api/subcontract-orders/{id}`(部分更新)で支払済みにする。netPayable は gross - withholdingTax と
/// 一致しないと 400 になるため、必ず整合する値を送る。
fn make_paid(e: &Env, id: i64, gross: i64, tax: i64, wh: i64, paid_on: &str) {
    let r = call(
        e,
        "PUT",
        &format!("{ORDER_PATH}/{id}"),
        json!({"status": "paid", "paidOn": paid_on, "grossAmount": gross, "taxAmount": tax,
               "withholdingTax": wh, "netPayable": gross - wh}),
    );
    assert_eq!(r.0, 200, "adapter: 外注注文の支払済み化に失敗: {}", r.1);
}

fn paid_order(e: &Env, vendor_name: &str, gross: i64, tax: i64, wh: i64, paid_on: &str) -> Sc {
    let vendor = vendor_named(e, vendor_name);
    let (order, no) = mk_order(e, vendor);
    make_paid(e, order, gross, tax, wh, paid_on);
    Sc { vendor, order, no }
}

fn std_paid(e: &Env) -> Sc {
    paid_order(e, "山田デザイン", 110000, 10000, 10210, "2026-11-30")
}

fn set_invoice_reg(e: &Env, vendor: i64, reg: Option<&str>) {
    conn(e).execute("UPDATE vendors SET invoice_reg_no=?1 WHERE id=?2", params![reg, vendor]).unwrap();
}

fn link_expense_sql(e: &Env, order: i64, expense: Option<i64>, origin: Option<&str>) {
    conn(e)
        .execute(
            "UPDATE subcontractor_orders SET expense_id=?1, expense_link_origin=?2 WHERE id=?3",
            params![expense, origin, order],
        )
        .unwrap();
}

fn order_expense_id(e: &Env, order: i64) -> Option<i64> {
    conn(e).query_row("SELECT expense_id FROM subcontractor_orders WHERE id=?1", params![order], |r| r.get(0)).unwrap()
}

fn order_origin(c: &Connection, order: i64) -> Option<String> {
    c.query_row("SELECT expense_link_origin FROM subcontractor_orders WHERE id=?1", params![order], |r| r.get(0))
        .unwrap()
}

fn prop_url(id: i64) -> String {
    format!("/api/subcontract-orders/{id}/expense-proposal")
}

fn conf_url(id: i64) -> String {
    format!("/api/subcontract-orders/{id}/expense-proposal/confirm")
}

fn preview(e: &Env, id: i64) -> Value {
    ok200(get(e, &prop_url(id)))
}

fn dig(v: &Value) -> String {
    v["previewDigest"].as_str().expect("previewDigest").to_string()
}

fn confirm(e: &Env, id: i64, body: Value) -> Resp {
    call(e, "POST", &conf_url(id), body)
}

fn create_body(digest: &str, ack: Option<bool>) -> Value {
    let mut b = json!({"confirm": true, "previewDigest": digest, "resolution": "create"});
    if let Some(a) = ack {
        b["acknowledgeDuplicates"] = json!(a);
    }
    b
}

fn candidates(v: &Value) -> Vec<Value> {
    v["duplicateCandidates"].as_array().cloned().unwrap_or_default()
}

fn cand_ids(v: &Value) -> Vec<i64> {
    candidates(v).iter().map(|c| c["expenseId"].as_i64().unwrap()).collect()
}

fn cand_by<'a>(list: &'a [Value], id: i64) -> &'a Value {
    list.iter().find(|c| c["expenseId"].as_i64() == Some(id)).expect("候補に含まれるはず")
}

// ---------------------------------------------------------------- 督促 / 固定費 / 固定資産

fn fu_body(order: i64, contacted: &str, next: Option<&str>) -> Value {
    let mut b = json!({"orderId": order, "contactedOn": contacted, "channel": "email"});
    if let Some(n) = next {
        b["nextFollowUpOn"] = json!(n);
    }
    b
}

fn mk_fu(e: &Env, order: i64, contacted: &str, next: Option<&str>) -> i64 {
    created(call(e, "POST", "/api/ar-followups", fu_body(order, contacted, next)))
}

fn fu_list(e: &Env, order: i64) -> Value {
    ok200(get(e, &format!("/api/ar-followups?orderId={order}")))
}

fn alerts_of(v: &Value) -> Vec<Value> {
    if let Some(a) = v.as_array() {
        return a.clone();
    }
    for k in ["alerts", "items", "data"] {
        if let Some(a) = v.get(k).and_then(Value::as_array) {
            return a.clone();
        }
    }
    let mut all = vec![];
    collect_with_key(v, "kind", &mut all);
    all.into_iter().cloned().collect()
}

fn followup_alerts(e: &Env) -> Vec<Value> {
    let v = ok200(get(e, AGENDA_PATH));
    alerts_of(&v).into_iter().filter(|a| a["kind"].as_str() == Some("ar_followup_due")).collect()
}

fn ref_order(a: &Value) -> Option<i64> {
    let r = &a["ref"]["orderId"];
    r.as_i64().or_else(|| r.as_str().and_then(|s| s.parse().ok()))
}

fn alerts_for(list: &[Value], order: i64) -> Vec<Value> {
    list.iter().filter(|a| ref_order(a) == Some(order)).cloned().collect()
}

fn fc_ok() -> Value {
    json!({"name": "家賃", "category": "地代家賃", "amount": 80000, "dayOfMonth": 25, "startMonth": "2026-12"})
}

fn mk_fc(e: &Env, body: Value) -> i64 {
    created(call(e, "POST", "/api/cashflow/fixed-costs", body))
}

fn cash_summary(e: &Env, as_of: &str, months: i64) -> Value {
    ok200(get(e, &format!("/api/cashflow/summary?asOf={as_of}&months={months}&cashOnHand=5000000")))
}

fn fixed_entries(v: &Value) -> Vec<Value> {
    let mut all = vec![];
    collect_with_key(v, "source", &mut all);
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for o in all {
        if o["source"].as_str() == Some("fixed_cost") {
            let key = (o["expectedDate"].as_str().unwrap_or("").to_string(), o["referenceId"].as_i64().unwrap_or(-1));
            if seen.insert(key) {
                out.push(o.clone());
            }
        }
    }
    out.sort_by(|a, b| a["expectedDate"].as_str().cmp(&b["expectedDate"].as_str()));
    out
}

fn fixed_dates(v: &Value) -> Vec<String> {
    fixed_entries(v).iter().map(|o| o["expectedDate"].as_str().unwrap().to_string()).collect()
}

fn month_row(v: &Value, ym: &str) -> Value {
    let mut all = vec![];
    collect_with_key(v, "month", &mut all);
    all.into_iter()
        .find(|o| o["month"].as_str() == Some(ym) && o.get("outflow").is_some())
        .cloned()
        .expect("月次行が無い")
}

fn asset_body(code: &str, method: &str, date: &str, cost: i64) -> Value {
    let mut b = json!({"assetCode": code, "name": "合成資産", "category": "器具備品", "assetKind": "tangible",
                       "method": method, "acquisitionDate": date, "inServiceDate": date,
                       "costTaxIncluded": cost, "businessUseRatioBps": 10000});
    if method == "straight_line" {
        b["usefulLifeYears"] = json!(5);
    }
    b
}

fn promo_url(id: i64) -> String {
    format!("/api/expenses/{id}/asset-promotion")
}

fn promote(e: &Env, id: i64, method: &str, code: &str) -> Resp {
    call(e, "POST", &promo_url(id), json!({"method": method, "assetCode": code, "name": "合成資産"}))
}

fn promo_candidates(e: &Env, year: i64) -> Value {
    ok200(get(e, &format!("/api/fixed-assets/promotion-candidates?year={year}")))
}

fn cand_of<'a>(v: &'a Value, expense_id: i64) -> Option<&'a Value> {
    v["candidates"].as_array().expect("candidates").iter().find(|c| c["expenseId"].as_i64() == Some(expense_id))
}

fn option_of<'a>(cand: &'a Value, method: &str) -> &'a Value {
    cand["options"].as_array().expect("options").iter().find(|o| o["method"].as_str() == Some(method)).expect("option")
}

fn seed_blue_usage(e: &Env, amounts: &[i64]) {
    for (i, a) in amounts.iter().enumerate() {
        let code = format!("W13-BLUE-{}-{}", seq(), i);
        let r = call(e, "POST", "/api/fixed-assets", asset_body(&code, "blue_small_asset", "2026-04-10", *a));
        assert_eq!(r.0, 201, "青色少額資産の準備に失敗: {}", r.1);
    }
}

fn strip_followup(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut o = serde_json::Map::new();
            for (k, x) in m {
                if k == "lastContactedOn" || k == "nextFollowUpOn" || k == "followupCount" {
                    continue;
                }
                o.insert(k.clone(), strip_followup(x));
            }
            Value::Object(o)
        }
        Value::Array(a) => Value::Array(a.iter().map(strip_followup).collect()),
        other => other.clone(),
    }
}

fn aging_entry<'a>(v: &'a Value, id: i64, no: &str) -> &'a Value {
    v["orders"]
        .as_array()
        .expect("aging.orders")
        .iter()
        .find(|o| o["orderId"].as_i64() == Some(id) || o["id"].as_i64() == Some(id) || o["orderNo"].as_str() == Some(no))
        .expect("aging に注文が無い")
}

fn downgrade_to_0021(c: &Connection) {
    c.execute_batch(
        "DROP INDEX IF EXISTS idx_subcontractor_orders_expense; \
         DROP TABLE IF EXISTS ar_followups; \
         DROP TABLE IF EXISTS cashflow_fixed_costs; \
         ALTER TABLE subcontractor_orders DROP COLUMN expense_link_origin;",
    )
    .expect("0021 相当へ戻せない(0022 が未適用?)");
}

fn apply_0022(c: &Connection) {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations/0022_wave13_workflows.sql");
    let sql = fs::read_to_string(&p).expect("0022_wave13_workflows.sql が無い");
    c.execute_batch(&sql).expect("0022 の適用に失敗");
}

fn table_exists(c: &Connection, name: &str) -> bool {
    let n: i64 = c
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1", params![name], |r| r.get(0))
        .unwrap();
    n == 1
}

// ================================================================ マイグレーション

#[test]
fn w13_migration_count_22_and_backfills_manual_origin() {
    assert_eq!(MIGRATION_COUNT, 24);
    let e = env();
    let v = mk_vendor(&e, "山田デザイン");
    let (linked, _) = mk_order(&e, v);
    let (unlinked, _) = mk_order(&e, v);
    let x = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let c = conn(&e);
    assert!(table_exists(&c, "ar_followups") && table_exists(&c, "cashflow_fixed_costs"));
    downgrade_to_0021(&c);
    assert!(!table_exists(&c, "ar_followups") && !table_exists(&c, "cashflow_fixed_costs"));
    c.execute("UPDATE subcontractor_orders SET expense_id=?1 WHERE id=?2", params![x, linked]).unwrap();
    apply_0022(&c);
    assert_eq!(order_origin(&c, linked).as_deref(), Some("manual"));
    assert_eq!(order_origin(&c, unlinked), None);
    assert!(table_exists(&c, "ar_followups"));
    assert!(table_exists(&c, "cashflow_fixed_costs"));
}

#[test]
fn w13_migration_succeeds_with_legacy_duplicate_expense_links() {
    let e = env();
    let v = mk_vendor(&e, "山田デザイン");
    let (o1, _) = mk_order(&e, v);
    let (o2, _) = mk_order(&e, v);
    let x = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let c = conn(&e);
    downgrade_to_0021(&c);
    c.execute("UPDATE subcontractor_orders SET expense_id=?1 WHERE id IN (?2, ?3)", params![x, o1, o2]).unwrap();
    apply_0022(&c); // UNIQUE を張っていれば、ここで失敗する
    for o in [o1, o2] {
        let eid: Option<i64> =
            c.query_row("SELECT expense_id FROM subcontractor_orders WHERE id=?1", params![o], |r| r.get(0)).unwrap();
        assert_eq!(eid, Some(x), "既存の重複リンクは温存される");
    }
}

#[test]
fn w13_backup_restore_roundtrip_preserves_followups_and_fixed_costs() {
    let e = env();
    let (ord, _) = mk_ar_order(&e);
    let fu = mk_fu(&e, ord, "2026-12-01", Some("2026-12-10"));
    let fc = mk_fc(&e, fc_ok());
    let sc = std_paid(&e);
    let d = dig(&preview(&e, sc.order));
    let r = confirm(&e, sc.order, create_body(&d, None));
    assert_eq!(r.0, 201, "{}", r.1);
    assert_eq!(r.1["origin"], "proposal_created");

    let snap = |e: &Env| -> Value {
        json!({"followups": fu_list(e, ord),
               "fixedCosts": ok200(get(e, "/api/cashflow/fixed-costs")),
               "order": ok200(get(e, &format!("{ORDER_PATH}/{}", sc.order)))})
    };
    let before = snap(&e);

    let b = call(&e, "POST", BACKUP_CREATE, json!({"passphrase": PASSPHRASE}));
    assert!(b.0 < 300, "バックアップ作成失敗: {} {}", b.0, b.1);

    assert_eq!(call(&e, "DELETE", &format!("/api/ar-followups/{fu}"), Value::Null).0, 200);
    assert_eq!(call(&e, "DELETE", &format!("/api/cashflow/fixed-costs/{fc}"), Value::Null).0, 200);
    let r = call(&e, "PUT", &format!("{ORDER_PATH}/{}", sc.order), json!({"expenseId": null}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_ne!(snap(&e), before, "変更が反映されている前提");

    let r = call(&e, "POST", BACKUP_RESTORE, json!({"passphrase": PASSPHRASE}));
    assert_eq!(r.0, 200, "復元失敗: {}", r.1);
    assert_eq!(snap(&e), before, "督促・固定費・提案リンクが復元後も全件一致する");
}

// ================================================================ [A] 外注支払 → 経費提案

#[test]
fn w13_a_preview_rejects_unpaid_cancelled_and_linked() {
    let e = env();
    let v = vendor_named(&e, "山田デザイン");
    let (ordered, _) = mk_order(&e, v);
    expect(&get(&e, &prop_url(ordered)), 409, "subcontract_not_paid");

    let (cancelled, _) = mk_order(&e, v);
    conn(&e).execute("UPDATE subcontractor_orders SET status='cancelled' WHERE id=?1", params![cancelled]).unwrap();
    expect(&get(&e, &prop_url(cancelled)), 409, "subcontract_not_paid");

    let linked = paid_order(&e, "山田デザイン", 110000, 10000, 10210, "2026-11-30");
    let x = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    link_expense_sql(&e, linked.order, Some(x), Some("manual"));
    expect(&get(&e, &prop_url(linked.order)), 409, "expense_already_linked");

    assert_eq!(get(&e, &prop_url(999_999)).0, 404);
}

#[test]
fn w13_a_preview_draft_is_gross_on_paid_on_and_has_no_side_effect() {
    let e = env();
    let sc = std_paid(&e);
    set_invoice_reg(&e, sc.vendor, Some("T1234567890123"));
    let (ex0, au0) = {
        let c = conn(&e);
        (expense_count(&c), audit_total(&c))
    };
    let p1 = preview(&e, sc.order);
    let p2 = preview(&e, sc.order);
    {
        let c = conn(&e);
        assert_eq!(expense_count(&c), ex0, "GET は経費を作らない");
        assert_eq!(audit_total(&c), au0, "GET は audit を書かない");
    }
    let d = &p1["draft"];
    assert_eq!(d["amountTaxIncluded"], 110000, "源泉控除前の gross");
    assert_eq!(d["spentAt"], "2026-11-30", "paid_on");
    assert_eq!(p1["netPayable"], 99790);
    assert_eq!(p1["withholdingTax"], 10210);
    assert_eq!(d["vendor"], "山田デザイン");
    assert_eq!(d["category"], "外注費");
    assert_eq!(d["taxRateBps"], 1000);
    assert_eq!(d["invoiceStatus"], "qualified");
    assert_eq!(d["supplierInvoiceNo"], "T1234567890123");
    assert!(d["purpose"].as_str().unwrap().starts_with(&sc.no), "purpose は「{{order_no}} {{title}}」");
    let digest = dig(&p1);
    assert_eq!(digest.len(), 64);
    assert!(digest.chars().all(|ch| ch.is_ascii_hexdigit()));
    assert_eq!(digest, dig(&p2), "同じ状態の GET で digest は同値");
}

#[test]
fn w13_a_duplicate_candidates_amount_and_window_boundaries() {
    let e = env();
    let sc = std_paid(&e);
    let gross_plus3 = mk_exp(&e, "2026-12-03", 110000, "テスト商店");
    let net_minus3 = mk_exp(&e, "2026-11-27", 99790, "テスト商店");
    let _out_plus4 = mk_exp(&e, "2026-12-04", 110000, "テスト商店");
    let _out_minus4 = mk_exp(&e, "2026-11-26", 110000, "テスト商店");
    let _off_amount = mk_exp(&e, "2026-11-30", 109999, "テスト商店");
    let p = preview(&e, sc.order);
    let list = candidates(&p);
    let mut ids = cand_ids(&p);
    ids.sort();
    assert_eq!(ids, vec![gross_plus3, net_minus3], "±3 日・gross/net 一致のみ");
    let a = cand_by(&list, gross_plus3);
    assert_eq!(a["matchedAmount"], "gross");
    assert_eq!(a["dayDiff"], 3);
    let b = cand_by(&list, net_minus3);
    assert_eq!(b["matchedAmount"], "net");
    assert_eq!(b["dayDiff"], -3);
}

#[test]
fn w13_a_duplicate_candidates_csv_source_and_excludes_linked_elsewhere() {
    let e = env();
    let sc = std_paid(&e);
    let a = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let b = mk_exp(&e, "2026-11-30", 110000, "山田デザイン");
    let cx = mk_exp(&e, "2026-11-30", 110000, "別商店");
    let batch = {
        let c = conn(&e);
        let hex64 = "0123456789abcdef".repeat(4);
        let batch = insert_generic(
            &c,
            "import_batches",
            &[("file_sha256", txt(&hex64)), ("preview_digest", txt(&hex64))],
        );
        insert_generic(
            &c,
            "import_row_links",
            &[("expense_id", int(a)), ("row_status", txt("imported")), ("batch_id", int(batch))],
        );
        batch
    };
    let other = paid_order(&e, "山田デザイン", 50000, 5000, 0, "2026-11-20");
    link_expense_sql(&e, other.order, Some(cx), Some("manual"));

    let p = preview(&e, sc.order);
    let list = candidates(&p);
    let mut ids = cand_ids(&p);
    ids.sort();
    assert_eq!(ids, vec![a, b], "別注文にリンク済みの経費は候補に出ない");
    assert_eq!(list[0]["expenseId"].as_i64(), Some(b), "vendorMatch=true が先頭");
    assert_eq!(list[0]["vendorMatch"], true);
    let ca = cand_by(&list, a);
    assert_eq!(ca["source"], "csv_import");
    assert_eq!(ca["importBatchId"].as_i64(), Some(batch));
    assert_eq!(ca["vendorMatch"], false);
    let cb = cand_by(&list, b);
    assert_eq!(cb["source"], "manual");
    assert!(cb["importBatchId"].is_null());
}

#[test]
fn w13_a_confirm_requires_confirm_true_and_duplicate_ack() {
    let e = env();
    let sc = std_paid(&e);
    let _cand = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let d = dig(&preview(&e, sc.order));
    let ex0 = expense_count(&conn(&e));
    let r = confirm(&e, sc.order, json!({"confirm": false, "previewDigest": d, "resolution": "create"}));
    expect(&r, 400, "confirmation_required");
    let r = confirm(&e, sc.order, create_body(&d, None));
    expect(&r, 409, "duplicate_candidates_unacknowledged");
    let r = confirm(&e, sc.order, create_body(&d, Some(false)));
    expect(&r, 409, "duplicate_candidates_unacknowledged");
    assert_eq!(expense_count(&conn(&e)), ex0, "どちらも経費は増えない");
    assert_eq!(order_expense_id(&e, sc.order), None);
}

#[test]
fn w13_a_confirm_create_links_expense_and_writes_audit() {
    let e = env();
    let sc = std_paid(&e);
    let d = dig(&preview(&e, sc.order));
    let (ex0, a_exp, a_link) = {
        let c = conn(&e);
        (expense_count(&c), audit_count(&c, "expense", "create"), audit_count(&c, "subcontractor_orders", "link_expense"))
    };
    let r = confirm(&e, sc.order, create_body(&d, None));
    assert_eq!(r.0, 201, "{}", r.1);
    assert_eq!(r.1["origin"], "proposal_created");
    let exp_id = r.1["expense"]["id"].as_i64().expect("expense.id");
    assert_eq!(r.1["order"]["expenseId"].as_i64(), Some(exp_id));
    assert_eq!(r.1["expense"]["amountTaxIncluded"], 110000);
    assert_eq!(r.1["warnings"], json!([]));
    let c = conn(&e);
    assert_eq!(expense_count(&c), ex0 + 1);
    assert_eq!(audit_count(&c, "expense", "create"), a_exp + 1);
    assert_eq!(audit_count(&c, "subcontractor_orders", "link_expense"), a_link + 1);
    assert_eq!(order_origin(&c, sc.order).as_deref(), Some("proposal_created"));
}

#[test]
fn w13_a_confirm_twice_is_conflict_without_second_expense() {
    let e = env();
    let sc = std_paid(&e);
    let d = dig(&preview(&e, sc.order));
    let body = create_body(&d, None);
    let r = confirm(&e, sc.order, body.clone());
    assert_eq!(r.0, 201, "{}", r.1);
    let ex1 = expense_count(&conn(&e));
    let r = confirm(&e, sc.order, body);
    expect(&r, 409, "expense_already_linked");
    assert_eq!(expense_count(&conn(&e)), ex1, "2 件目の経費は作られない");
}

#[test]
fn w13_a_confirm_stale_digest_returns_preview_stale() {
    let e = env();
    let sc = std_paid(&e);
    let d = dig(&preview(&e, sc.order));
    let _new_candidate = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let r = confirm(&e, sc.order, create_body(&d, Some(true)));
    expect(&r, 409, "preview_stale");
    assert_eq!(order_expense_id(&e, sc.order), None, "リンクされない");
}

#[test]
fn w13_a_link_existing_requires_candidate_and_warns_on_net() {
    let e = env();
    let sc = std_paid(&e);
    let x = mk_exp(&e, "2026-11-30", 99790, "テスト商店");
    let y = mk_exp(&e, "2026-06-01", 50000, "テスト商店");
    let d = dig(&preview(&e, sc.order));
    let (ex0, dump0) = {
        let c = conn(&e);
        (expense_count(&c), expense_dump(&c, x))
    };
    let r = confirm(
        &e,
        sc.order,
        json!({"confirm": true, "previewDigest": d, "resolution": "link_existing", "expenseId": y}),
    );
    expect(&r, 400, "expense_not_candidate");
    let r = confirm(
        &e,
        sc.order,
        json!({"confirm": true, "previewDigest": d, "resolution": "link_existing", "expenseId": x}),
    );
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(r.1["origin"], "proposal_linked");
    assert_eq!(r.1["warnings"], json!(["linked_amount_is_net"]));
    assert_eq!(r.1["order"]["expenseId"].as_i64(), Some(x));
    let c = conn(&e);
    assert_eq!(expense_count(&c), ex0, "経費は増えない");
    assert_eq!(expense_dump(&c, x), dump0, "既存経費の行は変更されない");
    assert_eq!(order_origin(&c, sc.order).as_deref(), Some("proposal_linked"));
}

#[test]
fn w13_a_confirm_in_hard_locked_month_is_rejected_and_rolled_back() {
    let e = env();
    let sc = std_paid(&e);
    let d = dig(&preview(&e, sc.order));
    hard_lock_month(&e, "2026-11");
    let (ex0, au0) = {
        let c = conn(&e);
        (expense_count(&c), audit_count(&c, "subcontractor_orders", "link_expense"))
    };
    let r = confirm(&e, sc.order, create_body(&d, None));
    expect(&r, 409, "period_locked");
    let c = conn(&e);
    assert_eq!(expense_count(&c), ex0, "経費は残らない");
    assert_eq!(audit_count(&c, "subcontractor_orders", "link_expense"), au0, "リンク audit も残らない");
    drop(c);
    assert_eq!(order_expense_id(&e, sc.order), None);
}

#[test]
fn w13_a_confirm_in_soft_closed_month_needs_closing_override() {
    let e = env();
    let sc = std_paid(&e);
    let sc2 = paid_order(&e, "山田デザイン", 110000, 10000, 10210, "2026-11-29");
    let d = dig(&preview(&e, sc.order));
    soft_close_month(&e, "2026-11");
    let r = confirm(&e, sc.order, create_body(&d, None));
    expect(&r, 409, "period_soft_closed");
    assert_eq!(find_key(&r.1, "overrideRequired"), Some(&json!(true)), "{}", r.1);
    assert_eq!(order_expense_id(&e, sc.order), None);

    let ov0 = audit_action_count(&conn(&e), "override");
    let mut b = create_body(&d, None);
    b["closingOverride"] = closing_override();
    let r = confirm(&e, sc.order, b);
    assert_eq!(r.0, 201, "{}", r.1);
    assert!(audit_action_count(&conn(&e), "override") > ov0, "override audit が追加される");

    // 期間が reopened なので、2 件目は override 無しで通る
    let d2 = dig(&preview(&e, sc2.order));
    let r = confirm(&e, sc2.order, create_body(&d2, None));
    assert_eq!(r.0, 201, "reopened 後は override 不要: {}", r.1);
}

#[test]
fn w13_a_put_expense_link_uniqueness_and_origin_transitions() {
    let e = env();
    let v = vendor_named(&e, "山田デザイン");
    let (o1, _) = mk_order(&e, v);
    let (o2, _) = mk_order(&e, v);
    let e1 = mk_exp(&e, "2026-11-30", 110000, "テスト商店");
    let e2 = mk_exp(&e, "2026-11-30", 120000, "テスト商店");
    link_expense_sql(&e, o1, Some(e1), Some("proposal_created"));
    let put = |id: i64, body: Value| call(&e, "PUT", &format!("{ORDER_PATH}/{id}"), body);

    expect(&put(o2, json!({"expenseId": e1})), 409, "expense_already_linked");
    assert_eq!(order_expense_id(&e, o2), None);

    let r = put(o2, json!({"expenseId": e2}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(r.1["expenseLinkOrigin"], "manual");

    let r = put(o2, json!({"title": "改題"}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(r.1["expenseLinkOrigin"], "manual", "expenseId を含まない PUT は origin 不変");
    let r = put(o1, json!({"title": "改題"}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(r.1["expenseLinkOrigin"], "proposal_created", "origin 不変");

    let r = put(o1, json!({"expenseId": null}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert!(r.1["expenseId"].is_null());
    assert!(r.1["expenseLinkOrigin"].is_null(), "expenseId が null なら origin も null");
    let c = conn(&e);
    assert_eq!(count_id(&c, "SELECT COUNT(*) FROM expenses WHERE id=?1", e1), 1, "経費は削除されない");
    assert_eq!(order_origin(&c, o1), None);
}

// ================================================================ [B] 督促フォロー

#[test]
fn w13_b_create_rejects_unknown_order_enum_and_unknown_field() {
    let e = env();
    let (o, _) = mk_ar_order(&e);
    let post = |b: Value| call(&e, "POST", "/api/ar-followups", b);
    assert_eq!(post(fu_body(999_999, "2026-12-01", None)).0, 404, "注文なし");
    let mut b = fu_body(o, "2026-12-01", None);
    b["channel"] = json!("fax");
    expect(&post(b), 400, "invalid_channel");
    let mut b = fu_body(o, "2026-12-01", None);
    b["outcome"] = json!("x");
    expect(&post(b), 400, "invalid_outcome");
    let mut b = fu_body(o, "2026-12-01", None);
    b["unknownKey"] = json!(1);
    expect(&post(b), 400, "invalid_payload");
    expect(&post(fu_body(o, "2026-02-30", None)), 400, "invalid_contacted_on");
    assert_eq!(fu_list(&e, o)["items"], json!([]), "失敗した作成は何も残さない");
}

#[test]
fn w13_b_next_follow_up_and_note_length_boundaries() {
    let e = env();
    let (o, _) = mk_ar_order(&e);
    let post = |b: Value| call(&e, "POST", "/api/ar-followups", b);
    assert_eq!(post(fu_body(o, "2026-12-05", Some("2026-12-05"))).0, 201, "next == contactedOn は可");
    expect(&post(fu_body(o, "2026-12-05", Some("2026-12-04"))), 400, "invalid_next_follow_up");
    let mut b = fu_body(o, "2026-12-05", None);
    b["note"] = json!("あ".repeat(1000));
    assert_eq!(post(b).0, 201, "note 1000 文字は可");
    let mut b = fu_body(o, "2026-12-05", None);
    b["note"] = json!("あ".repeat(1001));
    expect(&post(b), 400, "note_too_long");
}

#[test]
fn w13_b_current_follows_latest_contact_record() {
    let e = env();
    let (o, _) = mk_ar_order(&e);
    let r1 = mk_fu(&e, o, "2026-12-01", Some("2026-12-10"));
    let r2 = mk_fu(&e, o, "2026-12-05", None);
    let v = fu_list(&e, o);
    assert!(v["current"]["nextFollowUpOn"].is_null(), "最新記録の next(null)が現在値");
    assert_eq!(v["current"]["lastContactedOn"], "2026-12-05");
    assert_eq!(v["current"]["followupId"].as_i64(), Some(r2));
    let ids: Vec<i64> = v["items"].as_array().unwrap().iter().map(|x| x["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![r2, r1], "contactedOn 降順");
    assert_eq!(call(&e, "DELETE", &format!("/api/ar-followups/{r2}"), Value::Null).0, 200);
    let v = fu_list(&e, o);
    assert_eq!(v["current"]["followupId"].as_i64(), Some(r1));
    assert_eq!(v["current"]["nextFollowUpOn"], "2026-12-10");
}

#[test]
fn w13_b_agenda_severity_boundaries() {
    let e = env();
    let cases: [(&str, Option<&str>); 4] = [
        ("2026-12-17", Some("overdue")),
        ("2026-12-18", Some("due_soon")),
        ("2027-01-01", Some("due_soon")),
        ("2027-01-02", None),
    ];
    let mut orders = vec![];
    for (next, _) in cases.iter() {
        let (o, no) = mk_ar_order(&e);
        mk_fu(&e, o, "2026-12-01", Some(*next));
        orders.push((o, no));
    }
    let list = followup_alerts(&e);
    for (i, (next, sev)) in cases.iter().enumerate() {
        let (o, no) = &orders[i];
        let mine = alerts_for(&list, *o);
        match sev {
            Some(s) => {
                assert_eq!(mine.len(), 1, "1 注文 1 件: next={next} {list:?}");
                assert_eq!(mine[0]["severity"].as_str(), Some(*s), "next={next}");
                assert_eq!(mine[0]["dueDate"].as_str(), Some(*next));
                assert_eq!(mine[0]["kind"], "ar_followup_due");
                let title = mine[0]["title"].as_str().unwrap();
                assert!(title.starts_with("入金フォロー: ") && title.contains(no.as_str()), "title={title}");
            }
            None => assert!(mine.is_empty(), "+15 日先はアラートなし: {mine:?}"),
        }
    }
}

#[test]
fn w13_b_agenda_suppressed_when_fully_paid_or_next_cleared() {
    let e = env();
    let (paid, _) = mk_ar_order(&e);
    mk_fu(&e, paid, "2026-11-20", Some("2026-12-01"));
    let (cleared, _) = mk_ar_order(&e);
    let fu = mk_fu(&e, cleared, "2026-11-20", Some("2026-12-01"));
    let list = followup_alerts(&e);
    assert_eq!(alerts_for(&list, paid).len(), 1, "入金前は期日超過のアラートがある");
    assert_eq!(alerts_for(&list, cleared).len(), 1);

    add_payment(&conn(&e), 1100, "2026-12-10", Some(paid));
    let r = call(&e, "PUT", &format!("/api/ar-followups/{fu}"), json!({"nextFollowUpOn": null}));
    assert_eq!(r.0, 200, "{}", r.1);

    let list = followup_alerts(&e);
    assert!(alerts_for(&list, paid).is_empty(), "全額入金で消える");
    assert!(alerts_for(&list, cleared).is_empty(), "next を null にすると消える");
}

#[test]
fn w13_b_aging_orders_expose_followup_fields() {
    let e = env();
    let (a, ano) = mk_ar_order(&e);
    let (b, bno) = mk_ar_order(&e);
    let path = "/api/sales/aging?asOf=2026-12-18";
    let before = ok200(get(&e, path));
    mk_fu(&e, a, "2026-12-01", Some("2026-12-10"));
    mk_fu(&e, a, "2026-12-05", Some("2026-12-20"));
    let after = ok200(get(&e, path));
    assert_eq!(strip_followup(&before), strip_followup(&after), "buckets / total 等の既存部分は不変");

    let cur = fu_list(&e, a)["current"].clone();
    let ea = aging_entry(&after, a, &ano);
    assert_eq!(ea["followupCount"], 2);
    assert_eq!(ea["lastContactedOn"], cur["lastContactedOn"]);
    assert_eq!(ea["nextFollowUpOn"], cur["nextFollowUpOn"]);
    assert_eq!(ea["lastContactedOn"], "2026-12-05");
    assert_eq!(ea["nextFollowUpOn"], "2026-12-20");
    let eb = aging_entry(&after, b, &bno);
    assert_eq!(eb["followupCount"], 0);
    assert!(eb["lastContactedOn"].is_null());
    assert!(eb["nextFollowUpOn"].is_null());
}

// ================================================================ [C] 固定資産昇格

#[test]
fn w13_c_candidates_threshold_99999_excluded_100000_included() {
    let e = env();
    let low = mk_exp(&e, "2026-05-10", 99_999, "テスト商店");
    let high = mk_exp(&e, "2026-05-11", 100_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    assert!(cand_of(&v, low).is_none(), "99,999 は候補外");
    let c = cand_of(&v, high).expect("100,000 は候補");
    assert_eq!(c["band"], "lump_sum");
    let single = ok200(get(&e, &promo_url(low)));
    assert!(single["candidate"].is_null());
    assert_eq!(single["excludedReason"], "below_threshold");
    let single = ok200(get(&e, &promo_url(high)));
    assert!(single["excludedReason"].is_null());
    assert_eq!(single["candidate"]["band"], "lump_sum");
}

#[test]
fn w13_c_band_boundaries_and_term_switch_on_2026_04_01() {
    let e = env();
    let a = mk_exp(&e, "2026-05-01", 199_999, "テスト商店");
    let b = mk_exp(&e, "2026-05-02", 200_000, "テスト商店");
    let c = mk_exp(&e, "2026-03-31", 299_999, "テスト商店");
    let d = mk_exp(&e, "2026-03-31", 300_000, "テスト商店");
    let f = mk_exp(&e, "2026-04-01", 399_999, "テスト商店");
    let g = mk_exp(&e, "2026-04-01", 400_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    let band = |id: i64| cand_of(&v, id).expect("候補")["band"].as_str().unwrap().to_string();
    assert_eq!(band(a), "lump_sum");
    assert_eq!(option_of(cand_of(&v, a).unwrap(), "lump_sum_3y")["available"], true);
    assert_eq!(band(b), "small_asset");
    let ob = option_of(cand_of(&v, b).unwrap(), "lump_sum_3y");
    assert_eq!(ob["available"], false);
    assert_eq!(ob["unavailableReason"], "cost_out_of_range");
    assert_eq!(band(c), "small_asset");
    assert_eq!(cand_of(&v, c).unwrap()["appliedSmallAssetTerm"]["exclusiveMaxCostYen"], 300_000);
    assert_eq!(band(d), "ordinary", "2026-03-31 の 300,000 は上限未満ではない");
    assert_eq!(band(f), "small_asset");
    assert_eq!(cand_of(&v, f).unwrap()["appliedSmallAssetTerm"]["exclusiveMaxCostYen"], 400_000);
    assert_eq!(band(g), "ordinary", "2026-04-01 の 400,000 は上限未満ではない");
}

#[test]
fn w13_c_blue_option_reasons_not_blue_filer_and_annual_cap() {
    // 非青色
    let e = env();
    set_blue_filer(&conn(&e), false);
    let x = mk_exp(&e, "2026-06-01", 250_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    assert_eq!(v["blueSmallAsset"]["blueFiler"], false);
    let c = cand_of(&v, x).unwrap();
    let o = option_of(c, "blue_small_asset");
    assert_eq!(o["available"], false);
    assert_eq!(o["unavailableReason"], "not_blue_filer");
    assert_ne!(c["defaultMethod"], "blue_small_asset");

    // 青色: 使用済 2,750,000 + 250,000 → 可(残額ちょうど)
    let e = env();
    set_blue_filer(&conn(&e), true);
    seed_blue_usage(&e, &[343_750; 8]);
    let x = mk_exp(&e, "2026-06-01", 250_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    assert_eq!(v["blueSmallAsset"]["blueFiler"], true);
    assert_eq!(v["blueSmallAsset"]["annualCapYen"], 3_000_000);
    assert_eq!(v["blueSmallAsset"]["usedYen"], 2_750_000);
    assert_eq!(v["blueSmallAsset"]["remainingYen"], 250_000);
    let c = cand_of(&v, x).unwrap();
    assert_eq!(option_of(c, "blue_small_asset")["available"], true);
    assert_eq!(c["defaultMethod"], "blue_small_asset");

    // 使用済 2,750,001 → 年間上限超過
    let e = env();
    set_blue_filer(&conn(&e), true);
    let mut amounts = vec![343_750; 7];
    amounts.push(343_751);
    seed_blue_usage(&e, &amounts);
    let x = mk_exp(&e, "2026-06-01", 250_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    assert_eq!(v["blueSmallAsset"]["usedYen"], 2_750_001);
    let o = option_of(cand_of(&v, x).unwrap(), "blue_small_asset");
    assert_eq!(o["available"], false);
    assert_eq!(o["unavailableReason"], "annual_cap_exceeded");
}

#[test]
fn w13_c_response_carries_source_s18_checked_on_thresholds_disclaimer() {
    let e = env();
    let x = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let v = promo_candidates(&e, 2026);
    let single = ok200(get(&e, &promo_url(x)));
    for m in [&v, &single] {
        let ids: Vec<&str> = m["sourceIds"].as_array().expect("sourceIds").iter().filter_map(Value::as_str).collect();
        assert!(ids.contains(&"S18"), "{ids:?}");
        let checked = m["sourcesCheckedOn"].as_str().expect("sourcesCheckedOn");
        assert!(checked.len() >= 10 && checked.chars().next().unwrap().is_ascii_digit(), "{checked}");
        assert_eq!(m["thresholds"]["immediateExpenseExclusiveMaxYen"], 100_000);
        assert_eq!(m["thresholds"]["lumpSumExclusiveMaxYen"], 200_000);
        assert!(m["disclaimer"].as_str().unwrap().contains("最終判断"));
    }
}

#[test]
fn w13_c_candidates_exclude_capitalized_and_otherwise_linked() {
    let e = env();
    let capitalized = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let sub_linked = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let fee_linked = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let control = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let r = promote(&e, capitalized, "lump_sum_3y", "W13-A-LINKED");
    assert_eq!(r.0, 201, "{}", r.1);
    let sc = paid_order(&e, "山田デザイン", 110000, 10000, 10210, "2026-11-30");
    link_expense_sql(&e, sc.order, Some(sub_linked), Some("manual"));
    {
        let c = conn(&e);
        insert_generic(&c, "payment_records", &[("fee_expense_id", int(fee_linked))]);
    }
    let v = promo_candidates(&e, 2026);
    assert!(cand_of(&v, capitalized).is_none());
    assert!(cand_of(&v, sub_linked).is_none());
    assert!(cand_of(&v, fee_linked).is_none());
    assert!(cand_of(&v, control).is_some(), "無関係な経費は候補のまま");
    assert_eq!(ok200(get(&e, &promo_url(capitalized)))["excludedReason"], "already_capitalized");
    assert_eq!(ok200(get(&e, &promo_url(sub_linked)))["excludedReason"], "linked_to_other_record");
    assert_eq!(ok200(get(&e, &promo_url(fee_linked)))["excludedReason"], "linked_to_other_record");
}

#[test]
fn w13_c_promote_creates_asset_from_expense_fields() {
    let e = env();
    let x = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    let (dump0, a0) = {
        let c = conn(&e);
        (expense_dump(&c, x), audit_count(&c, "fixed_assets", "create"))
    };
    let r = promote(&e, x, "lump_sum_3y", "W13-A-27");
    assert_eq!(r.0, 201, "{}", r.1);
    assert_eq!(r.1["costTaxIncluded"], 150_000);
    assert_eq!(r.1["acquisitionDate"], "2026-05-10");
    assert_eq!(r.1["inServiceDate"], "2026-05-10");
    assert_eq!(r.1["acquisitionDate"], r.1["inServiceDate"]);
    assert_eq!(r.1["expenseId"].as_i64(), Some(x));
    let c = conn(&e);
    assert_eq!(audit_count(&c, "fixed_assets", "create"), a0 + 1);
    assert_eq!(expense_dump(&c, x), dump0, "経費行は不変");
}

#[test]
fn w13_c_promote_rejects_duplicate_below_threshold_and_immediate() {
    let e = env();
    let x = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    assert_eq!(promote(&e, x, "lump_sum_3y", "W13-A-28A").0, 201);
    let r = promote(&e, x, "lump_sum_3y", "W13-A-28B");
    expect(&r, 409, "expense_already_capitalized");
    assert_eq!(count_id(&conn(&e), "SELECT COUNT(*) FROM fixed_assets WHERE expense_id=?1", x), 1);

    let low = mk_exp(&e, "2026-05-10", 99_999, "テスト商店");
    expect(&promote(&e, low, "lump_sum_3y", "W13-A-28C"), 400, "below_asset_threshold");

    let y = mk_exp(&e, "2026-05-11", 150_000, "テスト商店");
    expect(&promote(&e, y, "immediate_expense", "W13-A-28D"), 400, "invalid_promotion_method");
    expect(&promote(&e, y, "unknown_method", "W13-A-28E"), 400, "invalid_promotion_method");
    assert_eq!(count_id(&conn(&e), "SELECT COUNT(*) FROM fixed_assets WHERE expense_id=?1", y), 0);
}

#[test]
fn w13_c_promote_validation_parity_with_post_fixed_assets() {
    let e = env();
    // 250,000 を一括償却資産で: 同等の POST /api/fixed-assets と同じ status / code
    let x = mk_exp(&e, "2026-05-10", 250_000, "テスト商店");
    let promoted = promote(&e, x, "lump_sum_3y", "W13-A-29A");
    let direct = call(&e, "POST", "/api/fixed-assets", asset_body("W13-A-29A2", "lump_sum_3y", "2026-05-10", 250_000));
    assert!(direct.0 >= 400, "前提: 直接作成も検証で拒否される: {}", direct.1);
    assert_eq!(promoted.0, direct.0, "{} / {}", promoted.1, direct.1);
    assert_eq!(code_of(&promoted.1), code_of(&direct.1));

    // straight_line を耐用年数なしで
    let y = mk_exp(&e, "2026-05-11", 250_000, "テスト商店");
    let promoted = promote(&e, y, "straight_line", "W13-A-29B");
    let mut body = asset_body("W13-A-29B2", "straight_line", "2026-05-11", 250_000);
    body.as_object_mut().unwrap().remove("usefulLifeYears");
    let direct = call(&e, "POST", "/api/fixed-assets", body);
    assert!(direct.0 >= 400, "{}", direct.1);
    assert_eq!(promoted.0, direct.0, "{} / {}", promoted.1, direct.1);
    assert_eq!(code_of(&promoted.1), code_of(&direct.1));

    // 重複 assetCode
    assert_eq!(call(&e, "POST", "/api/fixed-assets", asset_body("W13-DUP", "straight_line", "2026-05-12", 150_000)).0, 201);
    let z = mk_exp(&e, "2026-05-12", 150_000, "テスト商店");
    let r = call(
        &e,
        "POST",
        &promo_url(z),
        json!({"method": "straight_line", "assetCode": "W13-DUP", "name": "合成資産", "usefulLifeYears": 5}),
    );
    expect(&r, 409, "asset_code_exists");
}

#[test]
fn w13_c_promote_in_hard_locked_period_returns_period_locked() {
    let e = env();
    let x = mk_exp(&e, "2026-05-10", 150_000, "テスト商店");
    hard_lock_month(&e, "2026-05");
    let r = promote(&e, x, "lump_sum_3y", "W13-A-30");
    expect(&r, 409, "period_locked");
    assert_eq!(count_id(&conn(&e), "SELECT COUNT(*) FROM fixed_assets WHERE expense_id=?1", x), 0);
}

// ================================================================ [D] 固定費見込み

#[test]
fn w13_d_validation_bounds() {
    let e = env();
    let post = |b: Value| call(&e, "POST", "/api/cashflow/fixed-costs", b);
    let with = |k: &str, v: Value| {
        let mut b = fc_ok();
        b[k] = v;
        b
    };
    expect(&post(with("amount", json!(0))), 400, "invalid_amount");
    assert_eq!(post(with("amount", json!(1))).0, 201);
    assert_eq!(post(with("amount", json!(999_999_999_999i64))).0, 201);
    expect(&post(with("amount", json!(1_000_000_000_000i64))), 400, "invalid_amount");
    expect(&post(with("dayOfMonth", json!(0))), 400, "invalid_day_of_month");
    expect(&post(with("dayOfMonth", json!(32))), 400, "invalid_day_of_month");
    assert_eq!(post(with("dayOfMonth", json!(1))).0, 201);
    assert_eq!(post(with("dayOfMonth", json!(31))).0, 201);
    expect(&post(with("endMonth", json!("2026-11"))), 400, "invalid_month_range");
    assert_eq!(post(with("endMonth", json!("2026-12"))).0, 201, "同月は可");
    expect(&post(with("startMonth", json!("2026-13"))), 400, "invalid_month");
    expect(&post(with("name", json!(""))), 400, "invalid_name");
    expect(&post(with("name", json!("あ".repeat(101)))), 400, "invalid_name");
    expect(&post(with("category", json!(""))), 400, "invalid_category");
    expect(&post(with("cashAccountId", json!(999_999))), 400, "invalid_cash_account");
    expect(&post(with("note", json!("あ".repeat(1001)))), 400, "note_too_long");
}

#[test]
fn w13_d_day_31_clamps_to_month_end() {
    let e = env();
    let mut b = fc_ok();
    b["dayOfMonth"] = json!(31);
    mk_fc(&e, b);
    let v = cash_summary(&e, "2027-01-01", 4);
    assert_eq!(fixed_dates(&v), vec!["2027-01-31", "2027-02-28", "2027-03-31", "2027-04-30"]);
}

#[test]
fn w13_d_forecast_as_of_boundary() {
    let e = env();
    let mut b = fc_ok();
    b["dayOfMonth"] = json!(15);
    mk_fc(&e, b);
    let v = cash_summary(&e, "2026-12-15", 3);
    let dates = fixed_dates(&v);
    assert_eq!(dates.first().map(String::as_str), Some("2026-12-15"), "asOf 当日は含む: {dates:?}");
    let v = cash_summary(&e, "2026-12-16", 3);
    let dates = fixed_dates(&v);
    assert!(!dates.iter().any(|d| d.starts_with("2026-12")), "asOf より前の発生分は捨てる: {dates:?}");
    assert_eq!(dates.first().map(String::as_str), Some("2027-01-15"));
}

#[test]
fn w13_d_forecast_respects_start_end_and_inactive() {
    let e = env();
    let mut b = fc_ok();
    b["dayOfMonth"] = json!(10);
    b["startMonth"] = json!("2027-02");
    b["endMonth"] = json!("2027-03");
    let id = mk_fc(&e, b);
    let v = cash_summary(&e, "2027-01-01", 6);
    assert_eq!(fixed_dates(&v), vec!["2027-02-10", "2027-03-10"], "start/end の 2 か月のみ");
    let r = call(&e, "PUT", &format!("/api/cashflow/fixed-costs/{id}"), json!({"isActive": false}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert!(fixed_entries(&cash_summary(&e, "2027-01-01", 6)).is_empty(), "非アクティブは entry 0 件");

    let mut b = fc_ok();
    b["isActive"] = json!(false);
    mk_fc(&e, b);
    assert!(fixed_entries(&cash_summary(&e, "2027-01-01", 6)).is_empty());
}

#[test]
fn w13_d_summary_outflow_and_balance_reflect_fixed_cost() {
    let e = env();
    let before = cash_summary(&e, "2027-01-01", 3);
    let mut b = fc_ok();
    b["amount"] = json!(80_000);
    b["dayOfMonth"] = json!(20);
    b["startMonth"] = json!("2027-01");
    let id = mk_fc(&e, b);
    let after = cash_summary(&e, "2027-01-01", 3);

    let num = |v: &Value, ym: &str, k: &str| -> i64 {
        month_row(v, ym)[k].as_i64().unwrap_or_else(|| panic!("{ym}.{k} が数値でない: {}", month_row(v, ym)))
    };
    assert_eq!(num(&after, "2027-01", "outflow"), num(&before, "2027-01", "outflow") + 80_000);
    assert_eq!(num(&after, "2027-01", "closingBalance"), num(&before, "2027-01", "closingBalance") - 80_000);
    assert_eq!(num(&after, "2027-02", "outflow"), num(&before, "2027-02", "outflow") + 80_000);
    assert_eq!(num(&after, "2027-02", "closingBalance"), num(&before, "2027-02", "closingBalance") - 160_000, "以降の月は累積");
    let entries = fixed_entries(&after);
    assert_eq!(entries.len(), 3);
    for en in &entries {
        assert_eq!(en["source"], "fixed_cost");
        assert_eq!(en["direction"], "outflow");
        assert_eq!(en["referenceId"].as_i64(), Some(id));
        assert_eq!(en["amount"], 80_000);
    }
}

// ================================================================ [E] 月次締めの既定ポリシー

#[test]
fn w13_e_default_policy_is_soft_when_unset() {
    let e = env();
    let v = ok200(get(&e, "/api/settings/closing-policy"));
    assert_eq!(v, json!({"monthDefaultMode": "soft", "yearDefaultMode": "hard"}));
    let r = close_period(&e, "2026-10", json!({"confirm": true}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(status_of(&r.1), "soft_closed", "{}", r.1);
    assert_eq!(r.1["appliedMode"], "soft");
    assert_eq!(r.1["modeSource"], "default_policy");
}

#[test]
fn w13_e_put_validates_and_audits_only_on_change() {
    let e = env();
    let a0 = audit_total(&conn(&e));
    expect(&call(&e, "PUT", "/api/settings/closing-policy", json!({"monthDefaultMode": "strict"})), 400, "invalid_payload");
    expect(
        &call(&e, "PUT", "/api/settings/closing-policy", json!({"monthDefaultMode": "soft", "yearDefaultMode": "soft"})),
        400,
        "invalid_payload",
    );
    expect(&call(&e, "PUT", "/api/settings/closing-policy", json!({"unknown": 1})), 400, "invalid_payload");
    assert_eq!(audit_total(&conn(&e)), a0, "拒否された PUT は audit を書かない");

    let r = set_policy(&e, "hard");
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(r.1, json!({"monthDefaultMode": "hard", "yearDefaultMode": "hard"}));
    assert_eq!(audit_total(&conn(&e)), a0 + 1, "soft → hard で +1");
    assert_eq!(audit_entity_count(&conn(&e), "app_setting") >= 1, true);
    let a1 = audit_total(&conn(&e));
    assert_eq!(set_policy(&e, "hard").0, 200);
    assert_eq!(audit_total(&conn(&e)), a1, "hard → hard は +0");
}

#[test]
fn w13_e_month_close_without_mode_uses_hard_policy() {
    let e = env();
    let x = mk_exp(&e, "2026-10-05", 5000, "テスト商店");
    assert_eq!(set_policy(&e, "hard").0, 200);
    let r = close_period(&e, "2026-10", json!({"confirm": true}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(status_of(&r.1), "hard_locked", "{}", r.1);
    assert_eq!(r.1["appliedMode"], "hard");
    assert_eq!(r.1["modeSource"], "default_policy");
    let mut b = exp_body("2026-10-05", 6000, "テスト商店");
    b["closingOverride"] = closing_override();
    let r = call(&e, "PUT", &format!("/api/expenses/{x}"), b);
    expect(&r, 409, "period_locked");
}

#[test]
fn w13_e_explicit_mode_wins_and_year_default_stays_hard() {
    let e = env();
    assert_eq!(set_policy(&e, "hard").0, 200);
    let r = close_period(&e, "2026-09", json!({"confirm": true, "mode": "soft"}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(status_of(&r.1), "soft_closed", "{}", r.1);
    assert_eq!(r.1["modeSource"], "explicit");
    assert_eq!(r.1["appliedMode"], "soft");

    assert_eq!(set_policy(&e, "soft").0, 200);
    let r = close_period(&e, "2025", json!({"confirm": true}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(status_of(&r.1), "hard_locked", "年次の既定は hard 固定: {}", r.1);
    assert_eq!(r.1["appliedMode"], "hard");
    assert_eq!(r.1["modeSource"], "default_policy");
}

#[test]
fn w13_e_hard_policy_with_staged_work_returns_409() {
    let e = env();
    seed_staged_work(&conn(&e));
    assert_eq!(set_policy(&e, "hard").0, 200);
    let r = close_period(&e, "2026-08", json!({"confirm": true}));
    expect(&r, 409, "period_has_staged_work");
    assert_eq!(set_policy(&e, "soft").0, 200);
    let r = close_period(&e, "2026-08", json!({"confirm": true}));
    assert_eq!(r.0, 200, "同じ状態でも soft なら成功する: {}", r.1);
    assert_eq!(status_of(&r.1), "soft_closed", "{}", r.1);
    let w = find_key(&r.1, "warnings").and_then(Value::as_array).cloned().unwrap_or_default();
    assert!(!w.is_empty(), "staged 作業が残る旨の warnings がある: {}", r.1);
}

// ================================================================ [F] 可視化用の読み取り専用 API

#[test]
fn w13_f_trend_zero_fills_and_matches_existing_summaries() {
    let e = env();
    let (_o1, _) = mk_order_at(&e, "2026-05-10", 11_000);
    let (_o2, _) = mk_order_at(&e, "2026-09-05", 22_000);
    mk_exp(&e, "2026-05-12", 3_300, "テスト商店");
    mk_exp(&e, "2026-09-03", 4_400, "テスト商店");
    let v = ok200(get(&e, "/api/metrics/monthly-trend?to=2026-12&months=12&asOf=2026-12-18"));
    let months = v["months"].as_array().expect("months");
    assert_eq!(months.len(), 12);
    assert_eq!(v["from"], "2026-01");
    assert_eq!(v["to"], "2026-12");
    let labels: Vec<&str> = months.iter().map(|m| m["month"].as_str().unwrap()).collect();
    let mut sorted = labels.clone();
    sorted.sort();
    assert_eq!(labels, sorted, "昇順");
    let keys = ["salesTaxIncluded", "refundAmount", "expenseTaxIncluded", "expenseCount", "orderCount", "net"];
    for m in months {
        let ym = m["month"].as_str().unwrap();
        if ym != "2026-05" && ym != "2026-09" {
            for k in keys {
                assert_eq!(m[k], 0, "空月 {ym} の {k} は 0");
            }
        }
        assert_eq!(
            m["net"].as_i64().unwrap(),
            m["salesTaxIncluded"].as_i64().unwrap() - m["expenseTaxIncluded"].as_i64().unwrap(),
            "net = 売上 − 経費"
        );
    }
    let may = months.iter().find(|m| m["month"] == "2026-05").unwrap();
    assert_eq!(may["salesTaxIncluded"], 11_000);
    assert_eq!(may["orderCount"], 1);
    assert_eq!(may["expenseTaxIncluded"], 3_300);
    assert_eq!(may["expenseCount"], 1);
    assert_eq!(may["net"], 7_700);
    let sep = months.iter().find(|m| m["month"] == "2026-09").unwrap();
    assert_eq!(sep["salesTaxIncluded"], 22_000);
    assert_eq!(sep["expenseTaxIncluded"], 4_400);

    // 既存の月次サマリと同値(キーがあるものだけ照合)
    let ss = ok200(get(&e, "/api/sales/summary?month=2026-05&asOf=2026-12-18"));
    for k in ["salesTaxIncluded", "refundAmount", "orderCount"] {
        if let Some(x) = ss.get(k) {
            assert_eq!(x, &may[k], "sales/summary.{k}");
        }
    }
    let es = ok200(get(&e, "/api/expenses/summary?month=2026-05"));
    for k in ["expenseTaxIncluded", "expenseCount"] {
        if let Some(x) = es.get(k) {
            assert_eq!(x, &may[k], "expenses/summary.{k}");
        }
    }
    for k in keys {
        let sum: i64 = months.iter().map(|m| m[k].as_i64().unwrap()).sum();
        assert_eq!(v["totals"][k].as_i64(), Some(sum), "totals.{k}");
    }
}

#[test]
fn w13_f_trend_months_bounds() {
    let e = env();
    for bad in [0, 37] {
        let r = get(&e, &format!("/api/metrics/monthly-trend?to=2026-12&months={bad}&asOf=2026-12-18"));
        expect(&r, 400, "invalid_months");
    }
    for ok in [1usize, 36] {
        let v = ok200(get(&e, &format!("/api/metrics/monthly-trend?to=2026-12&months={ok}&asOf=2026-12-18")));
        assert_eq!(v["months"].as_array().unwrap().len(), ok);
    }
    expect(&get(&e, "/api/metrics/monthly-trend?to=2026-13&months=3&asOf=2026-12-18"), 400, "invalid_month");
    expect(&get(&e, "/api/metrics/monthly-trend?to=2026-12&months=3&asOf=2026-02-30"), 400, "invalid_asof");
}

#[test]
fn w13_f_history_respects_as_of_and_marks_partial_month() {
    let e = env();
    let (ord, _) = mk_ar_order(&e);
    {
        let c = conn(&e);
        add_payment(&c, 1000, "2026-12-18", Some(ord));
        add_payment(&c, 2000, "2026-12-19", Some(ord));
        add_payment(&c, 300, "2026-11-30", Some(ord));
    }
    mk_exp(&e, "2026-12-10", 500, "テスト商店");
    mk_exp(&e, "2026-12-19", 700, "テスト商店");
    mk_exp(&e, "2026-11-15", 200, "テスト商店");
    let v = ok200(get(&e, "/api/cashflow/history?asOf=2026-12-18&months=3"));
    assert_eq!(v["basis"], "book_records");
    assert_eq!(v["asOf"], "2026-12-18");
    assert_eq!(v["from"], "2026-10");
    assert_eq!(v["to"], "2026-12");
    assert!(v["warnings"].as_array().unwrap().iter().any(|w| w == "book_basis_estimate"));
    let months = v["months"].as_array().unwrap();
    assert_eq!(months.len(), 3);
    let m = |ym: &str| months.iter().find(|x| x["month"] == ym).expect("month").clone();
    let dec = m("2026-12");
    assert_eq!(dec["inflow"], 1000, "12-18 の入金は含み 12-19 は除外");
    assert_eq!(dec["outflow"], 500, "12-19 の経費は除外");
    assert_eq!(dec["net"], 500);
    assert_eq!(dec["partial"], true);
    let nov = m("2026-11");
    assert_eq!((nov["inflow"].as_i64(), nov["outflow"].as_i64(), nov["net"].as_i64()), (Some(300), Some(200), Some(100)));
    assert_eq!(nov["partial"], false);
    let oct = m("2026-10");
    assert_eq!(oct["partial"], false);
    assert_eq!(oct["net"], 0);
    assert_eq!(v["totals"]["inflow"], 1300);
    assert_eq!(v["totals"]["outflow"], 700);
    assert_eq!(v["totals"]["net"], 600);
    assert!(v.get("safetyBufferAmount").is_some());
    let text = v.to_string().to_lowercase();
    for banned in ["balance", "closing", "cashonhand"] {
        assert!(!text.contains(banned), "残高系のフィールドは返さない: {banned}");
    }
}

#[test]
fn w13_f_history_counts_unlinked_subcontract_net_not_linked_one() {
    let e = env();
    let sc = std_paid(&e);
    let path = "/api/cashflow/history?asOf=2026-12-18&months=3";
    let nov = |v: &Value| -> i64 {
        v["months"].as_array().unwrap().iter().find(|x| x["month"] == "2026-11").unwrap()["outflow"].as_i64().unwrap()
    };
    let v = ok200(get(&e, path));
    assert_eq!(nov(&v), 99_790, "未リンクの paid 外注は net_payable を outflow に計上");
    let d = dig(&preview(&e, sc.order));
    let r = confirm(&e, sc.order, create_body(&d, None));
    assert_eq!(r.0, 201, "{}", r.1);
    let v = ok200(get(&e, path));
    assert_eq!(nov(&v), 110_000, "リンク後は経費 110,000 のみ(外注 net は二重計上しない)");
}

// ================================================================ 横断

#[test]
fn w13_x_non_accounting_crud_audits_and_ignores_period_lock() {
    let e = env();
    let (ord, _) = mk_ar_order(&e);
    let sc = std_paid(&e);
    let promo_exp = mk_exp(&e, "2025-12-05", 150_000, "テスト商店");
    let fc0 = mk_fc(&e, fc_ok());
    // 2026 年は 2026-12-19 時点で未終了のため、終了済みの 2025 年をロックする
    hard_lock_year(&e, 2025);
    // 統制: 会計レコードはロックで拒否される
    expect(&call(&e, "POST", "/api/expenses", exp_body("2025-12-05", 1000, "テスト商店")), 409, "period_locked");

    // --- 督促
    let au = |entity: &str, action: &str| audit_count(&conn(&e), entity, action);
    let bk = || deleted_backup_total(&conn(&e));
    let c0 = au("ar_followups", "create");
    let fu = mk_fu(&e, ord, "2026-12-05", Some("2026-12-20"));
    assert_eq!(au("ar_followups", "create"), c0 + 1);
    let u0 = au("ar_followups", "update");
    let r = call(&e, "PUT", &format!("/api/ar-followups/{fu}"), json!({"note": "電話した"}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(au("ar_followups", "update"), u0 + 1);
    let (d0, b0) = (au("ar_followups", "delete"), bk());
    assert_eq!(call(&e, "DELETE", &format!("/api/ar-followups/{fu}"), Value::Null).0, 200);
    assert_eq!(au("ar_followups", "delete"), d0 + 1);
    assert!(bk() > b0, "DELETE の前に削除バックアップ行が作られる");

    // --- 固定費
    let c0 = au("cashflow_fixed_costs", "create");
    let fc = mk_fc(&e, fc_ok());
    assert_eq!(au("cashflow_fixed_costs", "create"), c0 + 1);
    let u0 = au("cashflow_fixed_costs", "update");
    let r = call(&e, "PUT", &format!("/api/cashflow/fixed-costs/{fc}"), json!({"amount": 90_000}));
    assert_eq!(r.0, 200, "{}", r.1);
    assert_eq!(au("cashflow_fixed_costs", "update"), u0 + 1);
    let (d0, b0) = (au("cashflow_fixed_costs", "delete"), bk());
    assert_eq!(call(&e, "DELETE", &format!("/api/cashflow/fixed-costs/{fc}"), Value::Null).0, 200);
    assert_eq!(au("cashflow_fixed_costs", "delete"), d0 + 1);
    assert!(bk() > b0);

    // --- 新設 GET は audit 0 行
    let a0 = audit_total(&conn(&e));
    let paths = vec![
        prop_url(sc.order),
        format!("/api/ar-followups?orderId={ord}"),
        "/api/fixed-assets/promotion-candidates?year=2026".to_string(),
        promo_url(promo_exp),
        "/api/cashflow/fixed-costs".to_string(),
        format!("/api/cashflow/fixed-costs/{fc0}"),
        "/api/settings/closing-policy".to_string(),
        "/api/metrics/monthly-trend?to=2026-12&months=3&asOf=2026-12-18".to_string(),
        "/api/cashflow/history?asOf=2026-12-18&months=3".to_string(),
    ];
    for p in &paths {
        let r = get(&e, p);
        assert_eq!(r.0, 200, "GET {p}: {}", r.1);
    }
    assert_eq!(audit_total(&conn(&e)), a0, "GET は audit を書かない");
}
