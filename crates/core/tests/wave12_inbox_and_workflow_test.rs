//! Wave 12 (R3) 受け入れテスト: 証憑インボックス / 冪等保存 / 下書き / 削除待ち / 税率スナップショット / Agenda。
//! SPEC `w12_s6_fable.md` §3 の T01〜T55 を、実装より先に固定したもの。合成データのみ。
//! 実装の内部 API は SPEC §1.3 の公開シグネチャ(services 直呼び)と `dispatch` 経由のブラックボックスだけを使う。
//!
//! 既定判断(SPEC どおり): 下書き(form_drafts)と冪等キー(idempotency_keys)は監査・期間ガードの対象外。
//! 監査失敗は `audit_logs` に `BEFORE INSERT … RAISE(ABORT)` トリガを張って再現し、応答コードは 400 以上だけ検証する。
//!
//! ── ハーネス適合点(既存 API の入力形に依存する箇所はすべてここの「アダプタ」節に集約) ──
//! `env()` / `open_conn()` / `call()` / `*_body()` / `close_*()` / `reconcile_order()` / `BACKUP_*`
//! 以外のテスト本体は、これらの戻り値(HTTP ステータスと JSON)にだけ依存する。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Barrier;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use free_worker_core::db::{bootstrap, migrate, open_db, MIGRATION_COUNT};
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use free_worker_core::services::attachment_inbox::{import_files, DropTokenStore};
use free_worker_core::services::inbox_extract::extract_candidates;
use free_worker_core::services::pending_deletions::{cancel, commit_due, register, WINDOW_MS};
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, ErrorCode};
use serde_json::{json, Value};
use tempfile::TempDir;

// ================================================================ アダプタ(既存ハーネス・既存 API 形)

const PASSPHRASE: &str = "synthetic-passphrase-2026";
const BACKUP_CREATE: &str = "/api/backup";
const BACKUP_RESTORE: &str = "/api/backup/restore";
const OVERRIDE_REASON: &str = "請求漏れ修正";
const TODAY: &str = "2024-03-01";
const ACTOR: &str = "tester";

struct Env {
    _tmp: TempDir,
    _src: TempDir,
    data_dir: PathBuf,
    src_dir: PathBuf,
    ctx: RouterContext,
}

/// 採番(注文番号・見積番号・SKU・請求書番号・口座名)。テスト内の一意制約を避けるための連番。
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn seq() -> u64 {
    SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn db_path(dir: &Path) -> PathBuf {
    dir.join("free-worker.sqlite")
}

/// 既に初期化済みの DB を開く(マイグレーション・シードは `env()` の 1 回だけ)。
fn open_conn(dir: &Path) -> Connection {
    open_db(&db_path(dir)).expect("open_db")
}

fn new_ctx(dir: &Path) -> RouterContext {
    RouterContext { data_dir: dir.to_path_buf(), db_file: db_path(dir) }
}

fn env() -> Env {
    let tmp = TempDir::new().unwrap();
    let src = TempDir::new().unwrap();
    let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize data dir");
    drop(bootstrap(&db_path(&data_dir), true).expect("bootstrap"));
    let ctx = new_ctx(&data_dir);
    Env { src_dir: src.path().to_path_buf(), _src: src, _tmp: tmp, data_dir, ctx }
}

fn conn(e: &Env) -> Connection {
    open_conn(&e.data_dir)
}

/// 既存 API の入力形に合わせる補正(テスト本体の呼び出しは変えない)。
/// - 復元: 既存の `POST /api/backup/restore` は `filePath` / `passphrase` / `confirmOverwrite:true` だけを受ける。
///   直前に作成した最新のバックアップ履歴の `file_path` を補う。
/// - 定期請求: 既存の入力は `productId` が必須。専用の基底商品を 1 件だけ用意して補う。
fn prepare_body(ctx: &RouterContext, conn: &mut Connection, method: &str, path: &str, mut body: Value) -> Value {
    let route = path.split('?').next().unwrap_or(path);
    if route == BACKUP_RESTORE && body.is_object() && body.get("filePath").is_none() {
        let latest: Option<String> = conn
            .query_row("SELECT file_path FROM backup_history ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .ok();
        let pass = body.get("passphrase").cloned().unwrap_or(Value::Null);
        body = json!({"filePath": latest, "passphrase": pass, "confirmOverwrite": true});
    }
    if route == "/api/recurring-billings" && method.eq_ignore_ascii_case("POST")
        && body.is_object() && body.get("productId").is_none()
    {
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM products WHERE sku='W12-RECURRING-BASE'", [], |r| r.get(0))
            .ok();
        let pid = existing.unwrap_or_else(|| {
            let r = dispatch(conn, ctx, "POST", "/api/products", Some(json!({
                "sku": "W12-RECURRING-BASE", "title": "定期請求用商品",
                "productType": "template", "priceTaxIncluded": 1100})));
            assert_eq!(r.status, 201, "定期請求用の基底商品の作成に失敗: {}", r.body);
            id_of(&r.body)
        });
        body["productId"] = json!(pid);
    }
    body
}

/// 1 呼び出しごとに接続を開く(`dispatch` は `&mut Connection` を取るため。並行テストでも接続を共有しない)。
fn call_ctx(ctx: &RouterContext, method: &str, path: &str, body: Value) -> (u16, Value) {
    let mut c = open_db(&ctx.db_file).expect("open_db");
    let body = prepare_body(ctx, &mut c, method, path, body);
    let body = if body.is_null() { None } else { Some(body) };
    let r: ApiResponse = dispatch(&mut c, ctx, method, path, body);
    (r.status, r.body)
}

fn call(e: &Env, method: &str, path: &str, body: Value) -> (u16, Value) {
    call_ctx(&e.ctx, method, path, body)
}

fn expense_body(date: &str, amount: i64) -> Value {
    json!({"spentAt": date, "amountTaxIncluded": amount, "category": "消耗品費",
           "purpose": "合成テスト経費", "vendor": "テスト商店"})
}

fn deduction_body(paid_on: &str) -> Value {
    json!({"fiscalYear": 2024, "deductionType": "other", "label": "合成控除",
           "paidAmount": 10000, "paidOn": paid_on})
}

fn item_json(product_id: Option<i64>, qty: i64, price: Option<i64>, bps: Option<Option<i64>>) -> Value {
    let mut m = json!({"quantity": qty, "description": "合成明細"});
    if let Some(p) = product_id {
        m["productId"] = json!(p);
    }
    if let Some(p) = price {
        m["unitPriceTaxIncluded"] = json!(p);
    }
    if let Some(b) = bps {
        m["taxRateBps"] = json!(b);
    }
    m
}

/// 既存の `CreateOrderInput` に合わせる。`orderNo` / `invoiceNo` は連番で一意にする。
/// 既存の明細は `productId` 必須なので、商品を持たない明細は明細に載せず `subtotalTaxIncluded`
/// (数量 × 単価の合計)へ畳む。商品付き明細は SPEC どおり単価・税率を省略できる形のまま渡す。
fn order_body(items: Vec<Value>, with_invoice: bool) -> Value {
    let mut subtotal = 0i64;
    let mut kept = vec![];
    for it in items {
        let qty = it["quantity"].as_i64().unwrap_or(1);
        let price = it.get("unitPriceTaxIncluded").and_then(Value::as_i64);
        if let Some(p) = price {
            subtotal += qty * p;
        }
        if it.get("productId").is_some() {
            kept.push(it);
        }
    }
    let mut b = json!({"orderNo": format!("W12-O-{}", seq()), "orderedAt": "2024-03-01",
                       "channel": "direct", "subtotalTaxIncluded": subtotal, "items": kept});
    if with_invoice {
        b["invoice"] = json!({"invoiceNo": format!("W12-I-{}", seq()), "issuedAt": "2024-03-01"});
    }
    b
}

fn simple_order(with_invoice: bool) -> Value {
    order_body(vec![item_json(None, 1, Some(1100), None)], with_invoice)
}

fn quote_body(items: Vec<Value>) -> Value {
    json!({"quoteNo": format!("W12-Q-{}", seq()), "issuedAt": "2024-03-01", "items": items})
}

fn product_body(name: &str, price: i64, bps: Option<i64>) -> Value {
    let mut b = json!({"sku": format!("W12-P-{}", seq()), "title": name,
                       "productType": "template", "priceTaxIncluded": price});
    if let Some(v) = bps {
        b["taxRateBps"] = json!(v);
    }
    b
}

fn recurring_body(plan: &str, next: &str, interval: &str, status: &str) -> Value {
    // `productId` は必須だが、本関数は純粋関数なので `prepare_body` が基底商品を補う。
    json!({"planName": plan, "status": status, "billingPeriod": interval,
           "amountTaxIncluded": 1100, "startDate": next, "nextBillingDate": next})
}

/// 既存の `period_guard::extract` は `{confirm:true, reason}` の 2 キーだけを受ける。
fn closing_override() -> Value {
    json!({"confirm": true, "reason": OVERRIDE_REASON})
}

fn hard_lock_year(e: &Env, year: i64) {
    let (s, b) = call(e, "POST", &format!("/api/closing/periods/{year}/close"),
        json!({"confirm": true, "mode": "hard"}));
    assert_eq!(s, 200, "年次ロック失敗: {s} {b}");
}

fn soft_close_month(e: &Env, ym: &str) {
    let (s, b) = call(e, "POST", &format!("/api/closing/periods/{ym}/close"),
        json!({"confirm": true, "mode": "soft"}));
    assert_eq!(s, 200, "仮締め失敗: {s} {b}");
}

fn id_of(v: &Value) -> i64 {
    for k in ["id", "orderId", "quoteId"] {
        if let Some(n) = v.get(k).and_then(Value::as_i64) {
            return n;
        }
    }
    panic!("id が応答に無い: {v}");
}

fn created(r: (u16, Value)) -> i64 {
    assert_eq!(r.0, 201, "作成は 201 のはず: {}", r.1);
    id_of(&r.1)
}

fn create_expense(e: &Env, date: &str, amount: i64) -> i64 {
    created(call(e, "POST", "/api/expenses", expense_body(date, amount)))
}

fn create_product(e: &Env, name: &str, price: i64, bps: Option<i64>) -> i64 {
    created(call(e, "POST", "/api/products", product_body(name, price, bps)))
}

fn create_order(e: &Env, with_invoice: bool) -> i64 {
    created(call(e, "POST", "/api/sales", simple_order(with_invoice)))
}

/// 領収書の発行は `POST /api/print/receipt/{orderId}`。発行には消込済みの入金が要るので、
/// 未消込なら先に `reconcile_order` する。既存 API は 1 注文 1 領収書(再発行は既存を返す)だが、
/// テストは同一注文に複数の領収書行を要るため、2 件目以降は発行済み行を複製して別 id を作る。
fn create_receipt(e: &Env, order_id: i64) -> i64 {
    let c = conn(e);
    let existing: Option<i64> = c
        .query_row("SELECT id FROM issued_documents WHERE order_id=?1 AND doc_type='receipt' ORDER BY id LIMIT 1",
            [order_id], |r| r.get(0))
        .ok();
    if let Some(src) = existing {
        c.execute(
            "INSERT INTO issued_documents (doc_type, doc_no, issued_on, counterparty_name, amount_tax_included, \
                 tax_amount, delivery_channel, payment_method, stamp_duty_required, stamp_duty_checked, \
                 stamp_duty_amount, order_id, invoice_id, status, snapshot_json) \
             SELECT doc_type, doc_no || '-D' || (SELECT COUNT(*) + 1 FROM issued_documents), issued_on, \
                 counterparty_name, amount_tax_included, tax_amount, delivery_channel, payment_method, \
                 stamp_duty_required, stamp_duty_checked, stamp_duty_amount, order_id, invoice_id, status, \
                 snapshot_json FROM issued_documents WHERE id=?1",
            [src],
        ).expect("領収書行の複製");
        return c.last_insert_rowid();
    }
    let amount: i64 = c
        .query_row("SELECT subtotal_tax_included FROM orders WHERE id=?1", [order_id], |r| r.get(0))
        .expect("order amount");
    drop(c);
    reconcile_order(e, order_id, amount);
    let (s, b) = call(e, "POST", &format!("/api/print/receipt/{order_id}"), json!({"issuedOn": "2024-03-10"}));
    assert_eq!(s, 201, "領収書の発行失敗: {b}");
    conn(e)
        .query_row("SELECT id FROM issued_documents WHERE order_id=?1 AND doc_type='receipt' ORDER BY id LIMIT 1",
            [order_id], |r| r.get(0))
        .expect("issued receipt id")
}

/// 口座作成 → CSV 取込 → 消込のステージ → 確定。既存の `/api/bank/...` の入力形(wave11 と同じ)。
fn reconcile_order(e: &Env, order_id: i64, amount: i64) {
    let n = seq();
    let profile = json!({"headerRow": 1, "encoding": "auto", "columns": {
        "bookedOn": "日付", "description": "摘要", "deposit": "入金", "withdrawal": "出金", "balance": "残高"}});
    let (s, b) = call(e, "POST", "/api/bank/accounts",
        json!({"name": format!("W12口座{n}"), "csvProfile": profile}));
    assert_eq!(s, 201, "口座作成失敗: {b}");
    let account = id_of(&b);
    let csv = format!("日付,摘要,入金,出金,残高\n2024-03-05,テスト入金{n},{amount},,\n");
    let (s, b) = call(e, "POST", &format!("/api/bank/accounts/{account}/import"),
        json!({"fileName": "synthetic-bank.csv", "contentBase64": STANDARD.encode(csv)}));
    assert_eq!(s, 201, "銀行取込失敗: {s} {b}");
    let (s, list) = call(e, "GET", &format!("/api/bank/transactions?accountId={account}&limit=500"), Value::Null);
    assert_eq!(s, 200, "{list}");
    let tx = list["items"][0]["id"].as_i64().expect("bank tx id");
    let (s, staged) = call(e, "POST", "/api/bank/reconciliations",
        json!({"bankTransactionId": tx,
               "lines": [{"kind": "receipt", "orderId": order_id, "amount": amount}]}));
    assert_eq!(s, 201, "消込ステージ失敗: {s} {staged}");
    let (id, digest) = (staged["id"].as_i64().expect("reconciliation id"),
        staged["digest"].as_str().expect("digest").to_string());
    let (s, b) = call(e, "POST", "/api/bank/reconciliations/confirm",
        json!({"confirm": true, "items": [{"id": id, "digest": digest}]}));
    assert_eq!(s, 200, "消込確定失敗: {s} {b}");
}

// ================================================================ 共通ユーティリティ

fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn audits(c: &Connection, action: &str, etype: &str) -> i64 {
    c.query_row("SELECT COUNT(*) FROM audit_logs WHERE action=?1 AND entity_type=?2",
        params![action, etype], |r| r.get(0)).unwrap()
}

fn audit_total(c: &Connection) -> i64 {
    count(c, "SELECT COUNT(*) FROM audit_logs")
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
}

fn assert_err_code<T, E: std::fmt::Debug>(r: Result<T, E>, code: &str) {
    match r {
        Ok(_) => panic!("エラー {code} のはずが成功した"),
        Err(e) => assert!(norm(&format!("{e:?}")).contains(&norm(code)), "期待 {code} / 実際 {e:?}"),
    }
}

fn assert_api(r: &(u16, Value), status: u16, code: &str) {
    assert_eq!(r.0, status, "status: {}", r.1);
    assert_eq!(r.1["error"], code, "error: {}", r.1);
}

fn is_constraint<T>(r: rusqlite::Result<T>) -> bool {
    matches!(r, Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation)
}

fn put(e: &Env, name: &str, bytes: &[u8]) -> PathBuf {
    let p = e.src_dir.join(name);
    fs::write(&p, bytes).unwrap();
    p
}

fn import_paths(e: &Env, paths: &[PathBuf], today: &str) -> Value {
    let mut c = conn(e);
    let r = import_files(&mut c, &e.data_dir, paths, ACTOR, today).expect("import_files");
    serde_json::to_value(&r).unwrap()
}

fn import_one(e: &Env, name: &str, body: &[u8]) -> (i64, i64) {
    let p = put(e, name, body);
    let r = import_paths(e, &[p], TODAY);
    let it = &r["results"][0];
    assert_eq!(it["outcome"], "added", "{r}");
    (it["inboxId"].as_i64().unwrap(), it["attachmentId"].as_i64().unwrap())
}

fn txt(name: &str) -> Vec<u8> {
    format!("証憑テキスト {name}").into_bytes()
}

fn meta() -> Value {
    json!({"transactionDate": "2024-02-29", "amountTaxIncluded": "12800", "counterparty": "テスト商店"})
}

fn resolve(e: &Env, id: i64, req: &str, action: Value) -> (u16, Value) {
    call(e, "POST", &format!("/api/attachment-inbox/{id}/resolve"), json!({"requestId": req, "action": action}))
}

fn resolve_override(e: &Env, id: i64, req: &str, action: Value) -> (u16, Value) {
    call(e, "POST", &format!("/api/attachment-inbox/{id}/resolve"),
        json!({"requestId": req, "action": action, "closingOverride": closing_override()}))
}

fn link_expense(exp: i64) -> Value {
    json!({"type": "linkExpense", "expenseId": exp, "metadata": meta()})
}

fn inbox_status(c: &Connection, id: i64) -> String {
    c.query_row("SELECT status FROM attachment_inbox WHERE id=?1", [id], |r| r.get(0)).unwrap()
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    if let Ok(rd) = fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                out.extend(files_under(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn managed_files(e: &Env) -> Vec<PathBuf> {
    files_under(&e.data_dir.join("attachments"))
}

fn scan_cells(c: &Connection, needle: &str) -> usize {
    let tables: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    let mut hits = 0;
    for t in tables {
        let mut st = c.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = st.column_count();
        let mut rows = st.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            for i in 0..n {
                if let ValueRef::Text(b) | ValueRef::Blob(b) = row.get_ref(i).unwrap() {
                    if b.windows(needle.len()).any(|w| w == needle.as_bytes()) {
                        hits += 1;
                    }
                }
            }
        }
    }
    hits
}

fn install_audit_failure(c: &Connection) {
    c.execute_batch(
        "CREATE TRIGGER w12_fail_audit BEFORE INSERT ON audit_logs \
         BEGIN SELECT RAISE(ABORT, 'audit down'); END;",
    ).unwrap();
}

fn remove_audit_failure(c: &Connection) {
    c.execute_batch("DROP TRIGGER w12_fail_audit;").unwrap();
}

fn vals(c: &Value, key: &str) -> Vec<String> {
    c[key].as_array().unwrap().iter().map(|x| x["value"].as_str().unwrap().to_string()).collect()
}

fn cands(name: &str, bytes: &[u8]) -> Value {
    serde_json::to_value(extract_candidates(name, bytes)).unwrap()
}

fn utf16hex(s: &str) -> String {
    let mut out = String::from("<FEFF");
    for u in s.encode_utf16() {
        out.push_str(&format!("{u:04X}"));
    }
    out.push('>');
    out
}

fn zlib(d: &[u8]) -> Vec<u8> {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(d).unwrap();
    enc.finish().unwrap()
}

fn pdf_with(content: &[u8], flate: bool) -> Vec<u8> {
    let data = if flate { zlib(content) } else { content.to_vec() };
    let filter = if flate { "/Filter /FlateDecode " } else { "" };
    let mut out = b"%PDF-1.4\n1 0 obj\n".to_vec();
    out.extend(format!("<< {filter}/Length {} >>\nstream\n", data.len()).as_bytes());
    out.extend(&data);
    out.extend(b"\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n");
    out
}

fn sjis(s: &str) -> Vec<u8> {
    encoding_rs::SHIFT_JIS.encode(s).0.into_owned()
}

// ================================================================ T01〜T04 マイグレーション

#[test]
fn migrate_registers_0021_as_21st_and_second_run_is_noop() {
    assert!(MIGRATION_COUNT >= 21, "MIGRATION_COUNT={MIGRATION_COUNT}");
    let mut c = Connection::open_in_memory().unwrap();
    let first = serde_json::to_value(migrate(&mut c).expect("migrate")).unwrap();
    let applied = first["applied"].as_array().unwrap();
    assert_eq!(applied.len() as i64, MIGRATION_COUNT, "{first}");
    assert!(applied.iter().any(|v| v.as_str().unwrap().starts_with("0021_attachment_inbox")), "{first}");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM schema_migrations"), MIGRATION_COUNT);
    assert_eq!(
        count(&c, "SELECT COUNT(*) FROM schema_migrations WHERE name LIKE '0021_attachment_inbox%'"),
        1
    );
    let second = serde_json::to_value(migrate(&mut c).expect("migrate again")).unwrap();
    assert!(second["applied"].as_array().unwrap().is_empty(), "{second}");
    for t in ["attachment_inbox", "form_drafts", "idempotency_keys", "pending_deletions"] {
        assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM sqlite_master WHERE name='{t}'")), 1, "{t}");
    }
}

#[test]
fn migration_0021_adds_nullable_columns_defaulting_to_null() {
    let e = env();
    let pid = create_product(&e, "既定商品", 1100, None);
    let oid = created(call(&e, "POST", "/api/sales", order_body(vec![item_json(Some(pid), 1, None, None)], false)));
    let qid = created(call(&e, "POST", "/api/quotes", quote_body(vec![item_json(Some(pid), 1, None, None)])));
    let c = conn(&e);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM products WHERE tax_rate_bps IS NULL"), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM order_items WHERE order_id={oid} AND tax_rate_bps IS NULL")), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM quote_items WHERE quote_id={qid} AND tax_rate_bps IS NULL")), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM orders WHERE id={oid} AND category IS NULL AND expected_payment_method IS NULL")), 1);
}

#[test]
fn tax_rate_bps_check_accepts_null_0_800_1000_and_rejects_others_on_three_tables() {
    let e = env();
    let pid = create_product(&e, "制約商品", 1100, None);
    created(call(&e, "POST", "/api/sales", order_body(vec![item_json(Some(pid), 1, None, None)], false)));
    created(call(&e, "POST", "/api/quotes", quote_body(vec![item_json(Some(pid), 1, None, None)])));
    let c = conn(&e);
    for table in ["products", "order_items", "quote_items"] {
        for ok in [None, Some(0i64), Some(800), Some(1000)] {
            let r = c.execute(&format!("UPDATE {table} SET tax_rate_bps=?1"), params![ok]);
            assert!(r.is_ok(), "{table} {ok:?} は受理: {r:?}");
        }
        for bad in [-1i64, 500, 10000] {
            let r = c.execute(&format!("UPDATE {table} SET tax_rate_bps=?1"), params![bad]);
            assert!(is_constraint(r), "{table} {bad} は制約違反");
        }
    }
}

#[test]
fn new_tables_reject_invalid_states_and_duplicates() {
    let e = env();
    let (_, a1) = import_one(&e, "one.txt", &txt("one"));
    let (_, a2) = import_one(&e, "two.txt", &txt("two"));
    let c = conn(&e);
    // attachment_id 重複
    assert!(is_constraint(c.execute("INSERT INTO attachment_inbox(attachment_id) VALUES (?1)", [a1])));
    // pending なのに resolved_at あり
    c.execute("DELETE FROM attachment_inbox WHERE attachment_id=?1", [a2]).unwrap();
    assert!(is_constraint(c.execute(
        "INSERT INTO attachment_inbox(attachment_id,status,resolved_at) VALUES (?1,'pending','2024-01-01')", [a2])));
    // filed なのに resolved_action なし
    assert!(is_constraint(c.execute(
        "INSERT INTO attachment_inbox(attachment_id,status,resolved_at) VALUES (?1,'filed','2024-01-01')", [a2])));
    // 同一対象の pending 2 件
    let fp = "a".repeat(64);
    let ins = "INSERT INTO pending_deletions(entity_type,entity_id,entity_fingerprint,status,requested_at_ms,due_at_ms) \
               VALUES ('expense',1,?1,'pending',1000,11000)";
    c.execute(ins, [&fp]).unwrap();
    assert!(is_constraint(c.execute(ins, [&fp])));
    // due <= requested
    assert!(is_constraint(c.execute(
        "INSERT INTO pending_deletions(entity_type,entity_id,entity_fingerprint,status,requested_at_ms,due_at_ms) \
         VALUES ('order',2,?1,'pending',1000,1000)", [&fp])));
    // form_drafts スロット重複
    let d = "INSERT INTO form_drafts(form_type,target_id,payload_json) VALUES ('expense',0,'{}')";
    c.execute(d, []).unwrap();
    assert!(is_constraint(c.execute(d, [])));
}

// ================================================================ T05〜T14 取込

#[test]
fn import_batch_size_0_1_50_accepted_and_51_rejected_whole() {
    let e = env();
    let c0 = conn(&e);
    let base0 = audit_total(&c0); // bootstrap のシードで既に存在する監査行
    let r0 = import_paths(&e, &[], TODAY);
    assert!(r0["results"].as_array().unwrap().is_empty());
    assert_eq!(count(&c0, "SELECT COUNT(*) FROM attachments"), 0);
    assert_eq!(audit_total(&c0) - base0, 0);

    let one = put(&e, "b1.txt", &txt("b1"));
    assert_eq!(import_paths(&e, &[one], TODAY)["added"], 1);

    let e2 = env();
    let paths: Vec<PathBuf> = (0..50).map(|i| put(&e2, &format!("f{i:02}.txt"), &txt(&format!("f{i}")))).collect();
    let r = import_paths(&e2, &paths, TODAY);
    let res = r["results"].as_array().unwrap();
    assert_eq!(res.len(), 50);
    for (i, it) in res.iter().enumerate() {
        assert_eq!(it["index"], i as i64);
        assert_eq!(it["outcome"], "added", "{it}");
        assert_eq!(it["filename"], format!("f{i:02}.txt"));
    }

    let e3 = env();
    let paths: Vec<PathBuf> = (0..51).map(|i| put(&e3, &format!("g{i:02}.txt"), &txt(&format!("g{i}")))).collect();
    let mut c3 = conn(&e3);
    let base3 = audit_total(&c3);
    assert_err_code(import_files(&mut c3, &e3.data_dir, &paths, ACTOR, TODAY), "batch_too_large");
    assert_eq!(count(&c3, "SELECT COUNT(*) FROM attachments"), 0);
    assert_eq!(count(&c3, "SELECT COUNT(*) FROM attachment_inbox"), 0);
    assert_eq!(audit_total(&c3) - base3, 0);
    assert!(managed_files(&e3).is_empty());
}

#[test]
fn import_one_file_creates_pending_item_with_null_metadata_and_two_audits() {
    let e = env();
    let base = audit_total(&conn(&e)); // bootstrap のシードで既に存在する監査行
    let (inbox, att) = import_one(&e, "a.txt", &txt("a"));
    let c = conn(&e);
    assert_eq!(inbox_status(&c, inbox), "pending");
    let (d, a, cp, cat): (Option<String>, Option<i64>, Option<String>, String) = c
        .query_row(
            "SELECT transaction_date, amount_tax_included, counterparty, doc_category FROM attachments WHERE id=?1",
            [att], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap();
    assert!(d.is_none() && a.is_none() && cp.is_none());
    assert_eq!(cat, "other");
    assert_eq!(audits(&c, "create", "attachment"), 1);
    assert_eq!(audits(&c, "create", "attachment_inbox"), 1);
    assert_eq!(audit_total(&c) - base, 2);
}

#[test]
fn import_size_boundaries_0b_and_50mib_plus_1_rejected_1b_and_50mib_added() {
    let e = env();
    const MIB50: usize = 50 * 1024 * 1024;
    let p0 = put(&e, "zero.png", b"");
    let p1 = put(&e, "one.png", b"a");
    let p2 = put(&e, "max.png", &vec![b'b'; MIB50]);
    let p3 = put(&e, "over.png", &vec![b'c'; MIB50 + 1]);
    let r = import_paths(&e, &[p0, p1, p2, p3], TODAY);
    let res = &r["results"];
    assert_eq!(res[0]["outcome"], "rejected");
    assert_eq!(res[0]["reason"], "empty_file");
    assert_eq!(res[1]["outcome"], "added");
    assert_eq!(res[2]["outcome"], "added");
    assert_eq!(res[3]["outcome"], "rejected");
    assert_eq!(res[3]["reason"], "file_too_large");
}

#[test]
fn import_same_sha_renamed_or_other_month_converges_and_same_name_other_content_is_separate() {
    let e = env();
    let body = txt("same-content");
    let a = put(&e, "a.txt", &body);
    let first = import_paths(&e, &[a], "2024-03-10");
    let b = put(&e, "renamed.txt", &body);
    let second = import_paths(&e, &[b], "2024-04-05");
    assert_eq!(second["results"][0]["outcome"], "duplicate", "{second}");
    assert_eq!(second["results"][0]["attachmentId"], first["results"][0]["attachmentId"]);
    let c = conn(&e);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachments"), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachment_inbox"), 1);
    // 同名別内容は別行
    let other = put(&e, "a.txt", &txt("different-content"));
    let third = import_paths(&e, &[other], "2024-04-06");
    assert_eq!(third["results"][0]["outcome"], "added", "{third}");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachments"), 2);
}

#[test]
fn import_same_content_twice_in_one_batch_is_added_then_duplicate() {
    let e = env();
    let body = txt("twice");
    let p1 = put(&e, "x1.txt", &body);
    let p2 = put(&e, "x2.txt", &body);
    let r = import_paths(&e, &[p1, p2], TODAY);
    assert_eq!(r["results"][0]["outcome"], "added");
    let d = &r["results"][1];
    assert_eq!(d["outcome"], "duplicate", "{r}");
    assert_eq!(d["attachmentId"], r["results"][0]["attachmentId"]);
    assert_eq!(d["inboxId"], r["results"][0]["inboxId"]);
    assert_eq!(d["status"], "pending");
    assert_eq!(d["deleted"], false);
    assert_eq!(d["reopened"], false);
}

#[test]
fn import_concurrent_same_content_from_two_connections_yields_one_row() {
    let e = env();
    let p = put(&e, "race.txt", &txt("race"));
    let barrier = Barrier::new(2);
    let outcomes: Vec<String> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let mut c = open_conn(&e.data_dir);
                    barrier.wait();
                    let r = import_files(&mut c, &e.data_dir, &[p.clone()], ACTOR, TODAY).expect("import");
                    serde_json::to_value(&r).unwrap()["results"][0]["outcome"].as_str().unwrap().to_string()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut sorted = outcomes.clone();
    sorted.sort();
    assert_eq!(sorted, vec!["added", "duplicate"], "{outcomes:?}");
    let c = conn(&e);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachments"), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachment_inbox"), 1);
}

#[test]
fn import_duplicate_of_skipped_reopens_and_of_deleted_reports_deleted_unchanged() {
    let e = env();
    let body = txt("dup-state");
    let (inbox, att) = import_one(&e, "d.txt", &body);
    assert_eq!(resolve(&e, inbox, "req-skip-0001", json!({"type": "skip"})).0, 200);
    assert_eq!(inbox_status(&conn(&e), inbox), "skipped");

    let again = import_paths(&e, &[put(&e, "d2.txt", &body)], TODAY);
    let it = &again["results"][0];
    assert_eq!(it["outcome"], "duplicate", "{again}");
    assert_eq!(it["reopened"], true);
    assert_eq!(inbox_status(&conn(&e), inbox), "pending");
    assert_eq!(audits(&conn(&e), "reopen", "attachment_inbox"), 1);

    assert_eq!(resolve(&e, inbox, "req-skip-0002", json!({"type": "skip"})).0, 200);
    let (s, _) = call(&e, "DELETE", &format!("/api/attachments/{att}"), Value::Null);
    assert!(s < 300);
    let last = import_paths(&e, &[put(&e, "d3.txt", &body)], TODAY);
    let it = &last["results"][0];
    assert_eq!(it["outcome"], "duplicate", "{last}");
    assert_eq!(it["deleted"], true);
    assert_eq!(it["reopened"], false);
    assert_eq!(inbox_status(&conn(&e), inbox), "skipped");
}

#[test]
fn import_rejects_directory_symlink_unc_and_unsupported_extension_per_file() {
    let e = env();
    let dir = e.src_dir.join("adir");
    fs::create_dir(&dir).unwrap();
    let real = put(&e, "real.txt", &txt("real"));
    let link = e.src_dir.join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let exe = put(&e, "tool.exe", b"MZ-synthetic");
    let good = put(&e, "good.txt", &txt("good"));
    let paths = vec![
        dir,
        link,
        PathBuf::from("\\\\server\\share\\a.txt"),
        PathBuf::from("//server/share/b.txt"),
        exe,
        good,
    ];
    let r = import_paths(&e, &paths, TODAY);
    let res = &r["results"];
    assert_eq!(res[0]["reason"], "not_a_file", "{r}");
    assert_eq!(res[1]["reason"], "symlink_rejected", "{r}");
    assert_eq!(res[2]["reason"], "network_path_rejected", "{r}");
    assert_eq!(res[3]["reason"], "network_path_rejected", "{r}");
    assert_eq!(res[4]["reason"], "unsupported_type", "{r}");
    for i in 0..5 {
        assert_eq!(res[i]["outcome"], "rejected");
    }
    assert_eq!(res[5]["outcome"], "added");
    assert_eq!(r["rejected"], 5);
    assert_eq!(r["added"], 1);
}

#[test]
fn import_rolls_back_row_and_managed_file_when_audit_insert_fails() {
    let e = env();
    let p = put(&e, "fail.txt", &txt("fail"));
    let mut c = conn(&e);
    install_audit_failure(&c);
    let _ = import_files(&mut c, &e.data_dir, &[p], ACTOR, TODAY);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachments"), 0);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachment_inbox"), 0);
    assert!(managed_files(&e).is_empty(), "孤児ファイル: {:?}", managed_files(&e));
}

#[test]
fn drop_token_is_single_use_and_expires_at_60000ms() {
    let e = env();
    let p = put(&e, "drop.txt", &txt("drop"));
    let store = DropTokenStore::new();
    let t = store.issue(&[p.clone()], 1_000);
    assert_eq!(t.len(), 32);
    assert!(t.chars().all(|c| c.is_ascii_hexdigit()));
    let paths = store.take(&t, 1_000 + 59_999).expect("59,999ms は有効");
    assert_eq!(paths, vec![p.clone()]);
    assert_err_code(store.take(&t, 1_000 + 59_999), "invalid_drop_token");

    let t2 = store.issue(&[p.clone()], 1_000);
    assert_err_code(store.take(&t2, 1_000 + 60_000), "invalid_drop_token");
    assert_err_code(store.take("00000000000000000000000000000000", 2_000), "invalid_drop_token");
    // 失効後は再利用もできない
    assert_err_code(store.take(&t2, 1_001), "invalid_drop_token");
}

// ================================================================ T15〜T23 抽出

#[test]
fn extract_date_accepts_2024_02_29_and_rejects_2025_02_29() {
    let name_ok = cands("receipt_2024-02-29.pdf", b"%PDF-1.4\n");
    assert_eq!(vals(&name_ok, "dates"), vec!["2024-02-29"]);
    let name_ng = cands("receipt_2025-02-29.pdf", b"%PDF-1.4\n");
    assert!(vals(&name_ng, "dates").is_empty(), "{name_ng}");
    let body_ok = cands("m.txt", "発行日 2024-02-29".as_bytes());
    assert_eq!(vals(&body_ok, "dates"), vec!["2024-02-29"]);
    let body_ng = cands("m.txt", "発行日 2025-02-29".as_bytes());
    assert!(vals(&body_ng, "dates").is_empty(), "{body_ng}");
}

#[test]
fn extract_amount_accepts_fullwidth_grouped_and_zero_yen() {
    let c = cands("m.txt", "合計 １２，８００円".as_bytes());
    assert_eq!(vals(&c, "amounts"), vec!["12800"]);
    let z = cands("m.txt", "請求 ¥0".as_bytes());
    assert_eq!(vals(&z, "amounts"), vec!["0"]);
    let yen = cands("m.txt", "お支払金額 ¥12,800".as_bytes());
    assert_eq!(vals(&yen, "amounts"), vec!["12800"]);
}

#[test]
fn extract_amount_rejects_decimal_negative_and_i64_overflow() {
    for body in ["1,234.5円", "-500円", "▲500円", "9223372036854775808円"] {
        let c = cands("m.txt", body.as_bytes());
        assert!(vals(&c, "amounts").is_empty(), "{body} は候補なしのはず: {c}");
    }
}

#[test]
fn extract_pdf_flate_and_raw_streams_read_tj_and_tj_array_inside_bt_et_only() {
    let content = format!(
        "BT {} Tj ET\n{} Tj\nBT [{} 10 {}] TJ ET\n{} Tj\n",
        utf16hex("2024-01-15"),
        utf16hex("2023-05-05"),
        utf16hex("¥1,"),
        utf16hex("200"),
        utf16hex("¥9,999"),
    );
    for flate in [false, true] {
        let c = cands("doc.pdf", &pdf_with(content.as_bytes(), flate));
        assert_eq!(c["textLayer"], "ok", "flate={flate} {c}");
        assert_eq!(vals(&c, "dates"), vec!["2024-01-15"], "flate={flate}");
        let amounts = vals(&c, "amounts");
        assert!(amounts.contains(&"1200".to_string()), "flate={flate} {amounts:?}");
        assert!(!amounts.contains(&"9999".to_string()), "BT 外は候補にならない");
    }
}

#[test]
fn extract_pdf_inflate_bomb_is_capped_and_marks_truncated() {
    let mut raw = format!("BT {} Tj ET\n", utf16hex("2024-03-01")).into_bytes();
    raw.extend(vec![0u8; 64 * 1024 * 1024]);
    let pdf = pdf_with(&raw, true);
    assert!(pdf.len() < 1024 * 1024, "圧縮後は小さい");
    let c = cands("bomb.pdf", &pdf);
    assert_eq!(c["truncated"], true, "{c}");
    assert!(vals(&c, "dates").contains(&"2024-03-01".to_string()), "取得済み候補は残る: {c}");
}

#[test]
fn extract_encrypted_or_corrupt_pdf_keeps_filename_candidates_without_error() {
    let enc = b"%PDF-1.4\n1 0 obj\n<< /Encrypt 2 0 R >>\nendobj\n".to_vec();
    let c = cands("請求_2024-02-29_800円.pdf", &enc);
    assert_eq!(c["textLayer"], "encrypted", "{c}");
    assert_eq!(vals(&c, "dates"), vec!["2024-02-29"]);
    assert_eq!(vals(&c, "amounts"), vec!["800"]);
    assert_eq!(c["dates"][0]["source"], "filename");

    let bad = b"%PDF-1.4\n1 0 obj\n<< /Filter /FlateDecode /Length 8 >>\nstream\n\x00\x01garbage\nendstream\nendobj\n".to_vec();
    let c = cands("請求_2024-02-29_800円.pdf", &bad);
    assert_eq!(c["textLayer"], "error", "{c}");
    assert_eq!(vals(&c, "dates"), vec!["2024-02-29"]);
    assert_eq!(vals(&c, "amounts"), vec!["800"]);
}

#[test]
fn extract_txt_and_csv_decode_utf8_and_shift_jis() {
    let text = "合計 12,800円\n発行日 2024-03-01\n";
    let u = cands("m.txt", text.as_bytes());
    let s = cands("m.txt", &sjis(text));
    assert_eq!(vals(&u, "dates"), vec!["2024-03-01"]);
    assert_eq!(vals(&u, "amounts"), vec!["12800"]);
    assert_eq!(vals(&s, "dates"), vals(&u, "dates"));
    assert_eq!(vals(&s, "amounts"), vals(&u, "amounts"));

    let csv = "日付,金額\n2024-03-01,\"¥12,800\"\n";
    let cu = cands("m.csv", csv.as_bytes());
    let cs = cands("m.csv", &sjis(csv));
    assert_eq!(vals(&cu, "dates"), vec!["2024-03-01"]);
    assert_eq!(vals(&cu, "amounts"), vec!["12800"]);
    assert_eq!(vals(&cs, "dates"), vals(&cu, "dates"));
    assert_eq!(vals(&cs, "amounts"), vals(&cu, "amounts"));
}

#[test]
fn extract_caps_at_ten_each_deduplicated_and_images_use_filename_only() {
    let mut body = String::new();
    for d in 1..=11 {
        body.push_str(&format!("2024-01-{d:02}\n"));
    }
    body.push_str("2024-01-01\n"); // 重複
    for n in 1..=11 {
        body.push_str(&format!("¥{}\n", 100 + n));
    }
    body.push_str("¥101\n"); // 重複
    let c = cands("x_2023-12-31_999円.txt", body.as_bytes());
    let dates = vals(&c, "dates");
    let amounts = vals(&c, "amounts");
    assert_eq!(dates.len(), 10, "{dates:?}");
    assert_eq!(amounts.len(), 10, "{amounts:?}");
    assert_eq!(dates[0], "2023-12-31");
    assert_eq!(c["dates"][0]["source"], "filename");
    assert_eq!(amounts[0], "999");
    let mut uniq = dates.clone();
    uniq.sort();
    uniq.dedup();
    assert_eq!(uniq.len(), dates.len(), "重複排除");

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend("2030-01-01 ¥777円".as_bytes());
    let img = cands("pic_2024-05-05_700円.png", &png);
    assert_eq!(vals(&img, "dates"), vec!["2024-05-05"]);
    assert_eq!(vals(&img, "amounts"), vec!["700"]);
}

#[test]
fn extracted_text_marker_is_never_persisted_in_db_or_audit() {
    let e = env();
    let marker = "ZZMARKER_9f3a1c7e";
    let body = format!("合計 ¥5,000円 2024-03-01 {marker}");
    let (inbox, _) = import_one(&e, "marker.txt", body.as_bytes());
    assert_eq!(call(&e, "GET", &format!("/api/attachment-inbox/{inbox}"), Value::Null).0, 200);
    let (s, pv) = call(&e, "GET", &format!("/api/attachment-inbox/{inbox}/preview"), Value::Null);
    assert_eq!(s, 200);
    assert!(pv["text"].as_str().unwrap().contains(marker), "プレビューには本文が出る");
    assert_eq!(scan_cells(&conn(&e), marker), 0, "本文は DB のどこにも保存されない");
}

// ================================================================ T24〜T27 API

#[test]
fn inbox_list_filters_status_paginates_by_cursor_and_bounds_limit() {
    let e = env();
    let ids: Vec<i64> = (0..5).map(|i| import_one(&e, &format!("l{i}.txt"), &txt(&format!("l{i}"))).0).collect();
    for lim in [1, 100] {
        assert_eq!(call(&e, "GET", &format!("/api/attachment-inbox?limit={lim}"), Value::Null).0, 200);
    }
    for lim in [0, 101] {
        assert_api(&call(&e, "GET", &format!("/api/attachment-inbox?limit={lim}"), Value::Null), 400, "invalid_limit");
    }
    assert_api(&call(&e, "GET", "/api/attachment-inbox?status=bogus", Value::Null), 400, "invalid_status");
    assert_api(&call(&e, "GET", "/api/attachment-inbox?cursor=abc", Value::Null), 400, "invalid_cursor");

    let mut seen = vec![];
    let mut cursor: Option<i64> = None;
    for _ in 0..10 {
        let path = match cursor {
            Some(c) => format!("/api/attachment-inbox?limit=2&cursor={c}"),
            None => "/api/attachment-inbox?limit=2".to_string(),
        };
        let (s, b) = call(&e, "GET", &path, Value::Null);
        assert_eq!(s, 200);
        seen.extend(b["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()));
        match b["nextCursor"].as_i64() {
            Some(n) => cursor = Some(n),
            None => break,
        }
    }
    assert_eq!(seen, ids, "id 昇順・重複なし");

    assert_eq!(resolve(&e, ids[0], "req-skip-9001", json!({"type": "skip"})).0, 200);
    let (_, sk) = call(&e, "GET", "/api/attachment-inbox?status=skipped", Value::Null);
    assert_eq!(sk["items"].as_array().unwrap().len(), 1);
    assert_eq!(sk["counts"]["pending"], 4);
    assert_eq!(sk["counts"]["skipped"], 1);
    assert_eq!(sk["counts"]["filed"], 0);
}

#[test]
fn pending_and_skipped_are_hidden_from_attachment_list_csv_and_search_but_filed_appear() {
    let e = env();
    let (_pending, _) = import_one(&e, "pendingdoc.txt", &txt("pendingdoc"));
    let (skipped, _) = import_one(&e, "skippeddoc.txt", &txt("skippeddoc"));
    let (filed, _) = import_one(&e, "fileddoc.txt", &txt("fileddoc"));
    assert_eq!(resolve(&e, skipped, "req-skip-7001", json!({"type": "skip"})).0, 200);
    let exp = create_expense(&e, "2024-02-29", 12800);
    assert_eq!(resolve(&e, filed, "req-file-7001", link_expense(exp)).0, 200);

    let (_, list) = call(&e, "GET", "/api/attachments", Value::Null);
    let (_, csv) = call(&e, "GET", "/api/attachments/export", Value::Null);
    for (label, body) in [("list", list.to_string()), ("csv", csv.to_string())] {
        assert!(!body.contains("pendingdoc"), "{label}: pending は除外");
        assert!(!body.contains("skippeddoc"), "{label}: skipped は除外");
        assert!(body.contains("fileddoc"), "{label}: filed は出る");
    }
    for (word, expect) in [("pendingdoc", false), ("skippeddoc", false), ("fileddoc", true)] {
        let (_, found) = call(&e, "GET", &format!("/api/search?q={word}"), Value::Null);
        assert_eq!(found.to_string().contains(word), expect, "search {word}: {found}");
    }
}

#[test]
fn backup_v2_includes_pending_inbox_file_and_rows() {
    let e = env();
    let (inbox, _) = import_one(&e, "backup.txt", &txt("backup"));
    let before = managed_files(&e);
    assert!(!before.is_empty(), "管理ファイルがある");
    let (s, b) = call(&e, "POST", BACKUP_CREATE, json!({"passphrase": PASSPHRASE}));
    assert!(s < 300, "{s} {b}");
    // 破壊してから復元し、未仕分け証憑のファイルと行が戻ることを確認する
    for f in &before {
        fs::remove_file(f).unwrap();
    }
    conn(&e).execute("DELETE FROM attachment_inbox WHERE id=?1", [inbox]).unwrap();
    let mut restore = json!({"passphrase": PASSPHRASE});
    for k in ["dataBase64", "archiveBase64", "data"] {
        if let Some(v) = b.get(k) {
            restore[k] = v.clone();
        }
    }
    let (s, r) = call(&e, "POST", BACKUP_RESTORE, restore);
    assert!(s < 300, "{s} {r}");
    let c = open_conn(&e.data_dir);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM attachment_inbox WHERE status='pending'"), 1);
    for f in &before {
        assert!(f.exists(), "復元後にファイルがある: {f:?}");
    }
}

#[test]
fn preview_pages_text_by_4000_chars_rejects_bad_page_and_unverified_file() {
    let e = env();
    let (inbox, _) = import_one(&e, "long.txt", "a".repeat(9000).as_bytes());
    let get = |page: &str| call(&e, "GET", &format!("/api/attachment-inbox/{inbox}/preview?page={page}"), Value::Null);
    let (s, p1) = get("1");
    assert_eq!(s, 200);
    assert_eq!(p1["kind"], "text");
    assert_eq!(p1["pageCount"], 3);
    assert_eq!(p1["text"].as_str().unwrap().chars().count(), 4000);
    let (_, p3) = get("3");
    assert_eq!(p3["text"].as_str().unwrap().chars().count(), 1000);
    assert_api(&get("4"), 400, "invalid_page");
    assert_api(&get("0"), 400, "invalid_page");

    let (img_inbox, _) = import_one(&e, "pic.png", b"\x89PNG\r\n\x1a\nxxxx");
    let (s, pv) = call(&e, "GET", &format!("/api/attachment-inbox/{img_inbox}/preview"), Value::Null);
    assert_eq!(s, 200);
    assert_eq!(pv["kind"], "image");
    assert_eq!(pv["tooLarge"], false);
    assert!(STANDARD.decode(pv["dataBase64"].as_str().unwrap()).is_ok());

    // 管理ファイルを同サイズで改ざん → attachment_unverified
    let target = managed_files(&e)
        .into_iter()
        .find(|p| fs::metadata(p).unwrap().len() == 9000)
        .expect("long.txt の管理ファイル");
    fs::write(&target, "b".repeat(9000)).unwrap();
    assert_api(&get("1"), 409, "attachment_unverified");
}

// ================================================================ T28〜T39 resolve

#[test]
fn resolve_link_expense_updates_metadata_link_status_and_writes_three_audits() {
    let e = env();
    let (inbox, att) = import_one(&e, "r.txt", &txt("r"));
    let exp = create_expense(&e, "2024-02-29", 12800);
    let before = audit_total(&conn(&e));
    let (s, b) = resolve(&e, inbox, "req-link-0001", link_expense(exp));
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["item"]["status"], "filed");
    assert_eq!(b["item"]["resolvedAction"], "linkExpense");
    assert_eq!(b["target"]["entityType"], "expense");
    assert_eq!(b["target"]["entityId"], exp);
    let c = conn(&e);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={exp} AND attachment_id={att}")), 1);
    let (d, a, cp): (String, i64, String) = c
        .query_row("SELECT transaction_date, amount_tax_included, counterparty FROM attachments WHERE id=?1",
            [att], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((d.as_str(), a, cp.as_str()), ("2024-02-29", 12800, "テスト商店"));
    assert_eq!(inbox_status(&c, inbox), "filed");
    assert_eq!(audit_total(&c) - before, 3);
    assert_eq!(audits(&c, "update", "expense"), 1);
    assert_eq!(audits(&c, "resolve", "attachment_inbox"), 1);
    assert_eq!(audits(&c, "update", "attachment"), 1);
}

#[test]
fn resolve_create_expense_creates_linked_expense_and_rejects_embedded_attachment_id() {
    let e = env();
    let (inbox, att) = import_one(&e, "c.txt", &txt("c"));
    let action = json!({"type": "createExpense", "expense": expense_body("2024-02-29", 12800), "metadata": meta()});
    let (s, b) = resolve(&e, inbox, "req-create-0001", action);
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["target"]["entityType"], "expense");
    let exp = b["target"]["entityId"].as_i64().unwrap();
    let c = conn(&e);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={exp} AND attachment_id={att}")), 1);
    assert_eq!(audits(&c, "create", "expense"), 1);

    let (inbox2, _) = import_one(&e, "c2.txt", &txt("c2"));
    let mut bad = expense_body("2024-02-29", 100);
    bad["attachmentId"] = json!(att);
    let before = count(&c, "SELECT COUNT(*) FROM expenses");
    let r = resolve(&e, inbox2, "req-create-0002",
        json!({"type": "createExpense", "expense": bad, "metadata": meta()}));
    assert_api(&r, 400, "invalid_action");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM expenses"), before);
    assert_eq!(inbox_status(&c, inbox2), "pending");
}

#[test]
fn resolve_link_deduction_binds_deduction_attachment() {
    let e = env();
    let (inbox, att) = import_one(&e, "ded.txt", &txt("ded"));
    let ded = created(call(&e, "POST", "/api/tax-reserve/deductions", deduction_body("2024-03-01")));
    let (s, b) = resolve(&e, inbox, "req-ded-0001",
        json!({"type": "linkDeduction", "deductionId": ded, "metadata": meta()}));
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["target"]["entityType"], "deduction");
    let c = conn(&e);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM deduction_records WHERE id={ded} AND attachment_id={att}")), 1);
    assert_eq!(inbox_status(&c, inbox), "filed");
}

#[test]
fn resolve_link_invoice_binds_invoice_and_returns_409_without_invoice_row() {
    let e = env();
    let (inbox, att) = import_one(&e, "inv.txt", &txt("inv"));
    let no_invoice = create_order(&e, false);
    let r = resolve(&e, inbox, "req-inv-0001",
        json!({"type": "linkInvoice", "orderId": no_invoice, "metadata": meta()}));
    assert_api(&r, 409, "invoice_not_issued");
    assert_eq!(inbox_status(&conn(&e), inbox), "pending");

    let with_invoice = create_order(&e, true);
    let (s, b) = resolve(&e, inbox, "req-inv-0002",
        json!({"type": "linkInvoice", "orderId": with_invoice, "metadata": meta()}));
    assert_eq!(s, 200, "{b}");
    let c = conn(&e);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM invoices WHERE order_id={with_invoice} AND attachment_id={att}")), 1);
}

#[test]
fn resolve_link_receipt_accepts_issued_receipt_only() {
    let e = env();
    let order = create_order(&e, false);
    let doc = create_receipt(&e, order);
    let c = conn(&e);
    let act = |id: i64| json!({"type": "linkReceipt", "issuedDocumentId": id, "metadata": meta()});

    let (inbox, att) = import_one(&e, "rc.txt", &txt("rc"));
    // 他の doc_type(issued_documents は 1 注文 1 領収書の UNIQUE 制約があるため、別の消込済み注文で正規発行する)
    let other_order = create_order(&e, false);
    let other = create_receipt(&e, other_order);
    c.execute("UPDATE issued_documents SET doc_type='delivery_note' WHERE id=?1", [other]).unwrap();
    assert_api(&resolve(&e, inbox, "req-rc-0001", act(other)), 409, "receipt_not_issued");
    // voided / draft
    for (i, st) in ["voided", "draft"].iter().enumerate() {
        let d_order = create_order(&e, false);
        let d = create_receipt(&e, d_order);
        c.execute("UPDATE issued_documents SET status=?1 WHERE id=?2", params![st, d]).unwrap();
        assert_api(&resolve(&e, inbox, &format!("req-rc-010{i}"), act(d)), 409, "receipt_not_issued");
    }
    assert_eq!(inbox_status(&c, inbox), "pending");
    // issued receipt は成功
    let (s, b) = resolve(&e, inbox, "req-rc-0200", act(doc));
    assert_eq!(s, 200, "{b}");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM issued_documents WHERE id={doc} AND attachment_id={att}")), 1);
}

#[test]
fn resolve_never_overwrites_existing_other_attachment() {
    let e = env();
    let (a_inbox, a_att) = import_one(&e, "first.txt", &txt("first"));
    let exp = create_expense(&e, "2024-02-29", 12800);
    assert_eq!(resolve(&e, a_inbox, "req-ow-0001", link_expense(exp)).0, 200);

    let (b_inbox, b_att) = import_one(&e, "second.txt", &txt("second"));
    let c = conn(&e);
    let before = audit_total(&c);
    assert_api(&resolve(&e, b_inbox, "req-ow-0002", link_expense(exp)), 409, "attachment_link_conflict");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={exp} AND attachment_id={a_att}")), 1);
    assert_eq!(inbox_status(&c, b_inbox), "pending");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM attachments WHERE id={b_att} AND transaction_date IS NULL")), 1);
    assert_eq!(audit_total(&c), before);
}

#[test]
fn resolve_same_request_id_replays_and_different_action_returns_409() {
    let e = env();
    let (inbox, _) = import_one(&e, "rp.txt", &txt("rp"));
    let exp = create_expense(&e, "2024-02-29", 12800);
    let first = resolve(&e, inbox, "req-replay-01", link_expense(exp));
    assert_eq!(first.0, 200);
    let audit_after_first = audit_total(&conn(&e));
    let second = resolve(&e, inbox, "req-replay-01", link_expense(exp));
    assert_eq!(second.0, first.0);
    assert_eq!(second.1, first.1, "保存済み body をそのまま返す");
    assert_eq!(audit_total(&conn(&e)), audit_after_first, "再送で監査が増えない");

    assert_api(&resolve(&e, inbox, "req-replay-01", json!({"type": "skip"})), 409, "idempotency_key_reused");
    assert_eq!(audit_total(&conn(&e)), audit_after_first, "別 action の 409 で監査が増えない");
    // 別ファイルの取込自体で監査が 2 件(attachment + inbox)増えるので、取込後を基準点にする
    let (other, _) = import_one(&e, "rp2.txt", &txt("rp2"));
    let audit_after_import = audit_total(&conn(&e));
    assert_eq!(audit_after_import - audit_after_first, 2, "取込は attachment + inbox の 2 件");
    assert_api(&resolve(&e, other, "req-replay-01", link_expense(exp)), 409, "idempotency_key_reused");
    assert_eq!(audit_total(&conn(&e)), audit_after_import, "別 inbox への流用 409 で監査が増えない");
}

#[test]
fn resolve_skip_then_reopen_round_trips_and_wrong_state_returns_409() {
    let e = env();
    let (inbox, _) = import_one(&e, "sk.txt", &txt("sk"));
    let exp = create_expense(&e, "2024-02-29", 12800);
    assert_api(&resolve(&e, inbox, "req-st-0001", json!({"type": "reopen"})), 409, "inbox_not_skipped");
    let (s, b) = resolve(&e, inbox, "req-st-0002", json!({"type": "skip"}));
    assert_eq!(s, 200);
    assert_eq!(b["item"]["status"], "skipped");
    assert_api(&resolve(&e, inbox, "req-st-0003", json!({"type": "skip"})), 409, "inbox_not_pending");
    assert_api(&resolve(&e, inbox, "req-st-0004", link_expense(exp)), 409, "inbox_not_pending");
    let (s, b) = resolve(&e, inbox, "req-st-0005", json!({"type": "reopen"}));
    assert_eq!(s, 200);
    assert_eq!(b["item"]["status"], "pending");
    assert_api(&resolve(&e, inbox, "req-st-0006", json!({"type": "reopen"})), 409, "inbox_not_skipped");
    let c = conn(&e);
    assert_eq!(audits(&c, "skip", "attachment_inbox"), 1);
    assert_eq!(audits(&c, "reopen", "attachment_inbox"), 1);
}

#[test]
fn resolve_respects_hard_lock_and_soft_close_override() {
    let e = env();
    let locked_exp = create_expense(&e, "2025-06-01", 1000);
    let soft_exp = create_expense(&e, "2026-10-15", 2000);
    hard_lock_year(&e, 2025);
    soft_close_month(&e, "2026-10");

    let (inbox, att) = import_one(&e, "lock.txt", &txt("lock"));
    assert_api(&resolve(&e, inbox, "req-lk-0001", link_expense(locked_exp)), 409, "period_locked");
    assert_api(&resolve(&e, inbox, "req-lk-0002", link_expense(soft_exp)), 409, "period_soft_closed");
    let c = conn(&e);
    assert_eq!(inbox_status(&c, inbox), "pending");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={soft_exp} AND attachment_id IS NULL")), 1);

    let (s, b) = resolve_override(&e, inbox, "req-lk-0003", link_expense(soft_exp));
    assert_eq!(s, 200, "{b}");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={soft_exp} AND attachment_id={att}")), 1);
}

#[test]
fn resolve_rolls_back_all_changes_and_idempotency_row_when_audit_fails() {
    let e = env();
    let (inbox, att) = import_one(&e, "rb.txt", &txt("rb"));
    let exp = create_expense(&e, "2024-02-29", 12800);
    let c = conn(&e);
    install_audit_failure(&c);
    let (s, _) = resolve(&e, inbox, "req-rb-0001", link_expense(exp));
    assert!(s >= 400, "監査失敗は 400 以上: {s}");
    assert_eq!(inbox_status(&c, inbox), "pending");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM expenses WHERE id={exp} AND attachment_id IS NULL")), 1);
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM attachments WHERE id={att} AND transaction_date IS NULL AND counterparty IS NULL")), 1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM idempotency_keys WHERE scope='attachment_inbox.resolve'"), 0);
}

#[test]
fn order_update_without_invoice_attachment_id_key_preserves_link_and_null_clears() {
    let e = env();
    let order = create_order(&e, true);
    let (inbox, att) = import_one(&e, "keep.txt", &txt("keep"));
    let (s, b) = resolve(&e, inbox, "req-keep-0001",
        json!({"type": "linkInvoice", "orderId": order, "metadata": meta()}));
    assert_eq!(s, 200, "{b}");
    let linked = |c: &Connection| count(c, &format!("SELECT COUNT(*) FROM invoices WHERE order_id={order} AND attachment_id={att}"));
    assert_eq!(linked(&conn(&e)), 1);

    // キー欠落 → 保持
    let keep = simple_order(true);
    let (s, b) = call(&e, "PUT", &format!("/api/sales/{order}"), keep);
    assert!(s < 300, "{s} {b}");
    assert_eq!(linked(&conn(&e)), 1, "キー欠落は既存値を保持");

    // 明示 null → 解除
    let mut clear = simple_order(true);
    clear["invoice"]["attachmentId"] = Value::Null;
    let (s, b) = call(&e, "PUT", &format!("/api/sales/{order}"), clear);
    assert!(s < 300, "{s} {b}");
    assert_eq!(count(&conn(&e), &format!("SELECT COUNT(*) FROM invoices WHERE order_id={order} AND attachment_id IS NULL")), 1);
}

#[test]
fn unfiled_attachment_cannot_be_edited_or_linked_via_regular_apis() {
    let e = env();
    let (_, att) = import_one(&e, "unfiled.txt", &txt("unfiled"));
    let existing = create_expense(&e, "2024-02-29", 500);

    let (s, b) = call(&e, "PUT", &format!("/api/attachments/{att}"),
        json!({"transactionDate": "2024-02-29", "amountTaxIncluded": 12800, "counterparty": "テスト商店"}));
    assert_eq!((s, &b["error"]), (409, &json!("attachment_unfiled")), "{b}");

    let mut exp = expense_body("2024-02-29", 100);
    exp["attachmentId"] = json!(att);
    assert_api(&call(&e, "POST", "/api/expenses", exp.clone()), 409, "attachment_unfiled");
    assert_api(&call(&e, "PUT", &format!("/api/expenses/{existing}"), exp), 409, "attachment_unfiled");

    let mut ded = deduction_body("2024-03-01");
    ded["attachmentId"] = json!(att);
    assert_api(&call(&e, "POST", "/api/tax-reserve/deductions", ded), 409, "attachment_unfiled");

    let mut sale = simple_order(true);
    sale["invoice"]["attachmentId"] = json!(att);
    assert_api(&call(&e, "POST", "/api/sales", sale), 409, "attachment_unfiled");
}

// ================================================================ T40〜T45 冪等・下書き

#[test]
fn create_expense_same_key_and_body_creates_one_row_and_replays_201() {
    let e = env();
    let mut a = expense_body("2024-03-01", 3300);
    a["idempotencyKey"] = json!("key-expense-0001");
    let first = call(&e, "POST", "/api/expenses", a);
    assert_eq!(first.0, 201, "{}", first.1);
    let c = conn(&e);
    let audit_after = audit_total(&c);

    // キー順だけ違う同値 body
    let reordered: Value = serde_json::from_str(
        r#"{"idempotencyKey":"key-expense-0001","vendor":"テスト商店","purpose":"合成テスト経費",
            "category":"消耗品費","amountTaxIncluded":3300,"spentAt":"2024-03-01"}"#,
    ).unwrap();
    let replay = call(&e, "POST", "/api/expenses", reordered);
    assert_eq!(replay.0, 201);
    assert_eq!(replay.1, first.1);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM expenses"), 1);
    assert_eq!(audits(&c, "create", "expense"), 1);
    assert_eq!(audit_total(&c), audit_after);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM idempotency_keys WHERE scope='expense.create'"), 1);
}

#[test]
fn create_order_and_quote_key_reuse_with_different_body_returns_409_and_length_7_129_rejected() {
    let e = env();
    let mut o1 = simple_order(false);
    o1["idempotencyKey"] = json!("key-order-00001");
    assert_eq!(call(&e, "POST", "/api/sales", o1).0, 201);
    let mut o2 = order_body(vec![item_json(None, 2, Some(2200), None)], false);
    o2["idempotencyKey"] = json!("key-order-00001");
    assert_api(&call(&e, "POST", "/api/sales", o2), 409, "idempotency_key_reused");

    let mut q1 = quote_body(vec![item_json(None, 1, Some(1100), None)]);
    q1["idempotencyKey"] = json!("key-quote-00001");
    assert_eq!(call(&e, "POST", "/api/quotes", q1).0, 201);
    let mut q2 = quote_body(vec![item_json(None, 3, Some(3300), None)]);
    q2["idempotencyKey"] = json!("key-quote-00001");
    assert_api(&call(&e, "POST", "/api/quotes", q2), 409, "idempotency_key_reused");

    let with_key = |k: &str| {
        let mut b = expense_body("2024-03-01", 100);
        b["idempotencyKey"] = json!(k);
        call(&e, "POST", "/api/expenses", b)
    };
    assert_api(&with_key(&"k".repeat(7)), 400, "invalid_idempotency_key");
    assert_api(&with_key(&"k".repeat(129)), 400, "invalid_idempotency_key");
    assert_api(&with_key("bad key!!!"), 400, "invalid_idempotency_key");
    assert_eq!(with_key(&"k".repeat(8)).0, 201);
    assert_eq!(with_key(&"m".repeat(128)).0, 201);
}

#[test]
fn idempotency_key_not_recorded_on_validation_or_period_failure() {
    let e = env();
    let key = "key-validate-01";
    let mut bad = json!({"description": "必須項目なし"});
    bad["idempotencyKey"] = json!(key);
    let (s, _) = call(&e, "POST", "/api/expenses", bad);
    assert_eq!(s, 400);
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM idempotency_keys"), 0);
    let mut good = expense_body("2024-03-01", 500);
    good["idempotencyKey"] = json!(key);
    assert_eq!(call(&e, "POST", "/api/expenses", good).0, 201);

    hard_lock_year(&e, 2025);
    let key2 = "key-period-0001";
    let mut locked = expense_body("2025-06-01", 500);
    locked["idempotencyKey"] = json!(key2);
    assert_api(&call(&e, "POST", "/api/expenses", locked), 409, "period_locked");
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM idempotency_keys"), 1);
    let mut ok = expense_body("2027-01-01", 500);
    ok["idempotencyKey"] = json!(key2);
    assert_eq!(call(&e, "POST", "/api/expenses", ok).0, 201);
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM idempotency_keys"), 2);
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM expenses"), 2);
}

#[test]
fn draft_put_creates_v1_increments_and_stale_base_version_conflicts() {
    let e = env();
    let url = "/api/drafts/expense/new";
    let (s, d) = call(&e, "PUT", url, json!({"payload": {"a": 1}, "baseVersion": null}));
    assert_eq!(s, 201, "{d}");
    assert_eq!(d["version"], 1);
    let (s, d) = call(&e, "PUT", url, json!({"payload": {"a": 2}, "baseVersion": 1}));
    assert_eq!(s, 200, "{d}");
    assert_eq!(d["version"], 2);
    let stale = call(&e, "PUT", url, json!({"payload": {"a": 3}, "baseVersion": 1}));
    assert_api(&stale, 409, "draft_version_conflict");
    assert_eq!(stale.1["currentVersion"], 2);
    // 行があるのに baseVersion なし → 競合
    assert_api(&call(&e, "PUT", url, json!({"payload": {"a": 4}})), 409, "draft_version_conflict");
    // 行が無いのに baseVersion 指定 → currentVersion は null
    let none = call(&e, "PUT", "/api/drafts/quote/new", json!({"payload": {}, "baseVersion": 5}));
    assert_api(&none, 409, "draft_version_conflict");
    assert!(none.1["currentVersion"].is_null());
    let (s, got) = call(&e, "GET", url, Value::Null);
    assert_eq!(s, 200);
    assert_eq!(got["payload"], json!({"a": 2}));
    assert_eq!(got["version"], 2);
}

#[test]
fn draft_payload_65536_bytes_ok_65537_rejected_non_object_rejected() {
    let e = env();
    let ok = json!({"s": "x".repeat(65528)});
    assert_eq!(serde_json::to_string(&ok).unwrap().len(), 65536);
    let (s, d) = call(&e, "PUT", "/api/drafts/order/new", json!({"payload": ok, "baseVersion": null}));
    assert!(s == 200 || s == 201, "{s} {d}");
    let big = json!({"s": "x".repeat(65529)});
    assert_eq!(serde_json::to_string(&big).unwrap().len(), 65537);
    assert_api(&call(&e, "PUT", "/api/drafts/quote/new", json!({"payload": big, "baseVersion": null})),
        400, "draft_too_large");
    for bad in [json!([1, 2]), json!("str"), json!(5), Value::Null] {
        assert_api(&call(&e, "PUT", "/api/drafts/quote/new", json!({"payload": bad, "baseVersion": null})),
            400, "invalid_draft");
    }
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM form_drafts WHERE form_type='quote'"), 0);
}

#[test]
fn draft_new_and_target_slots_are_independent_and_delete_is_idempotent() {
    let e = env();
    assert_eq!(call(&e, "PUT", "/api/drafts/expense/new", json!({"payload": {"k": "new"}, "baseVersion": null})).0, 201);
    assert_eq!(call(&e, "PUT", "/api/drafts/expense/12", json!({"payload": {"k": "12"}, "baseVersion": null})).0, 201);
    assert_eq!(count(&conn(&e), "SELECT COUNT(*) FROM form_drafts"), 2);
    assert_eq!(call(&e, "GET", "/api/drafts/expense/new", Value::Null).1["payload"], json!({"k": "new"}));
    assert_eq!(call(&e, "GET", "/api/drafts/expense/12", Value::Null).1["payload"], json!({"k": "12"}));
    let (_, list) = call(&e, "GET", "/api/drafts?formType=expense", Value::Null);
    assert_eq!(list["items"].as_array().unwrap().len(), 2);

    assert_eq!(call(&e, "DELETE", "/api/drafts/expense/new", Value::Null).0, 204);
    assert_eq!(call(&e, "DELETE", "/api/drafts/expense/new", Value::Null).0, 204);
    assert_eq!(call(&e, "DELETE", "/api/drafts/expense/99", Value::Null).0, 204);
    assert_eq!(call(&e, "GET", "/api/drafts/expense/new", Value::Null).0, 404);
    assert_eq!(call(&e, "GET", "/api/drafts/expense/12", Value::Null).0, 200);
    assert_eq!(call(&e, "GET", "/api/drafts/bogus/new", Value::Null).0, 400);
    assert_eq!(call(&e, "GET", "/api/drafts/expense/abc", Value::Null).0, 400);
    assert_eq!(call(&e, "GET", "/api/drafts/expense/0", Value::Null).0, 400);
    // 下書きは監査対象外
    assert_eq!(audits(&conn(&e), "create", "form_draft"), 0);
}

// ================================================================ T46〜T52 削除待ち

fn pd_status(c: &Connection, id: i64) -> String {
    c.query_row("SELECT status FROM pending_deletions WHERE id=?1", [id], |r| r.get(0)).unwrap()
}

fn expense_exists(c: &Connection, id: i64) -> bool {
    count(c, &format!("SELECT COUNT(*) FROM expenses WHERE id={id}")) == 1
}

fn register_expense(e: &Env, id: i64, now: i64) -> i64 {
    let mut c = conn(e);
    let pd = register(&mut c, "expense", id, ACTOR, now).expect("register");
    serde_json::to_value(&pd).unwrap()["id"].as_i64().unwrap()
}

#[test]
fn register_sets_due_10000ms_later_keeps_row_and_rejects_second_pending() {
    assert_eq!(WINDOW_MS, 10_000);
    let e = env();
    let exp = create_expense(&e, "2026-11-10", 1000);
    let pd = register_expense(&e, exp, 5_000);
    let c = conn(&e);
    let (due, req, st): (i64, i64, String) = c
        .query_row("SELECT due_at_ms, requested_at_ms, status FROM pending_deletions WHERE id=?1", [pd],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!((req, due, st.as_str()), (5_000, 15_000, "pending"));
    assert!(expense_exists(&c, exp), "登録時は対象行を変更しない");
    let mut c2 = conn(&e);
    assert_err_code(register(&mut c2, "expense", exp, ACTOR, 6_000), "deletion_already_pending");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM pending_deletions"), 1);
}

#[test]
fn cancel_at_9999ms_succeeds_and_at_10000ms_returns_window_expired() {
    let e = env();
    let e1 = create_expense(&e, "2026-11-10", 1000);
    let e2 = create_expense(&e, "2026-11-11", 2000);
    let pd1 = register_expense(&e, e1, 5_000);
    let pd2 = register_expense(&e, e2, 5_000);
    let mut c = conn(&e);
    cancel(&mut c, pd1, ACTOR, 14_999).expect("9,999ms 後は取消可");
    assert_eq!(pd_status(&c, pd1), "cancelled");
    assert_err_code(cancel(&mut c, pd2, ACTOR, 15_000), "deletion_window_expired");
    assert_eq!(pd_status(&c, pd2), "pending");
    let _ = commit_due(&mut c, ACTOR, 15_000);
    assert!(expense_exists(&c, e1), "取消後は commit_due しても行が残る");
    assert_eq!(pd_status(&c, pd1), "cancelled");
}

#[test]
fn commit_due_at_9999ms_is_noop_and_at_10000ms_deletes_with_backup_and_audits() {
    let e = env();
    let exp = create_expense(&e, "2026-11-10", 1000);
    let pd = register_expense(&e, exp, 5_000);
    let mut c = conn(&e);
    let early = serde_json::to_value(commit_due(&mut c, ACTOR, 14_999).unwrap()).unwrap();
    assert!(early["committed"].as_array().unwrap().is_empty(), "{early}");
    assert!(expense_exists(&c, exp));

    let due = serde_json::to_value(commit_due(&mut c, ACTOR, 15_000).unwrap()).unwrap();
    assert_eq!(due["committed"], json!([pd]), "{due}");
    assert!(!expense_exists(&c, exp));
    assert_eq!(pd_status(&c, pd), "committed");
    assert_eq!(audits(&c, "delete", "expense"), 1);
    assert_eq!(audits(&c, "commit", "pending_deletion"), 1);
    assert!(scan_cells(&c, "row_backup:") >= 1, "既存 backup_deleted_row が実行された");
}

#[test]
fn commit_due_twice_and_from_two_connections_deletes_exactly_once() {
    let e = env();
    let exp = create_expense(&e, "2026-11-10", 1000);
    let pd = register_expense(&e, exp, 5_000);
    let barrier = Barrier::new(2);
    let committed: Vec<Value> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let mut c = open_conn(&e.data_dir);
                    barrier.wait();
                    let r = commit_due(&mut c, ACTOR, 15_000).expect("commit_due");
                    serde_json::to_value(&r).unwrap()["committed"].clone()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let total: usize = committed.iter().map(|v| v.as_array().unwrap().len()).sum();
    assert_eq!(total, 1, "{committed:?}");
    let mut c = conn(&e);
    let again = serde_json::to_value(commit_due(&mut c, ACTOR, 20_000).unwrap()).unwrap();
    assert!(again["committed"].as_array().unwrap().is_empty());
    assert_eq!(audits(&c, "delete", "expense"), 1);
    assert_eq!(audits(&c, "commit", "pending_deletion"), 1);
    assert_eq!(pd_status(&c, pd), "committed");
}

#[test]
fn commit_fails_with_target_changed_or_period_code_and_leaves_entity() {
    let e = env();
    let changed = create_expense(&e, "2026-11-10", 1000);
    let soft = create_expense(&e, "2026-10-15", 2000);
    let hard = create_expense(&e, "2025-06-01", 3000);
    let pd_changed = register_expense(&e, changed, 5_000);
    let pd_soft = register_expense(&e, soft, 5_000);
    let pd_hard = register_expense(&e, hard, 5_000);

    // 待機中の編集 / 締め
    let (s, b) = call(&e, "PUT", &format!("/api/expenses/{changed}"), expense_body("2026-11-10", 9999));
    assert!(s < 300, "{s} {b}");
    soft_close_month(&e, "2026-10");
    hard_lock_year(&e, 2025);

    let mut c = conn(&e);
    let r = serde_json::to_value(commit_due(&mut c, ACTOR, 15_000).unwrap()).unwrap();
    assert!(r["committed"].as_array().unwrap().is_empty(), "{r}");
    let code = |id: i64| -> String {
        c.query_row("SELECT failure_code FROM pending_deletions WHERE id=?1", [id], |x| x.get(0)).unwrap()
    };
    assert_eq!(code(pd_changed), "target_changed");
    assert_eq!(code(pd_soft), "period_soft_closed");
    assert_eq!(code(pd_hard), "period_locked");
    for pd in [pd_changed, pd_soft, pd_hard] {
        assert_eq!(pd_status(&c, pd), "failed");
    }
    for id in [changed, soft, hard] {
        assert!(expense_exists(&c, id), "失敗時は対象に触れない");
    }
    assert_eq!(audits(&c, "fail", "pending_deletion"), 3);
    assert_eq!(audits(&c, "delete", "expense"), 0);
}

#[test]
fn register_rejects_closed_period_without_touching_closure_and_reconciled_order() {
    let e = env();
    let locked = create_expense(&e, "2025-06-01", 1000);
    let soft = create_expense(&e, "2026-10-15", 2000);
    hard_lock_year(&e, 2025);
    soft_close_month(&e, "2026-10");
    let order = create_order(&e, false);
    reconcile_order(&e, order, 1100);

    let closures = |c: &Connection| -> String {
        let mut st = c.prepare("SELECT * FROM period_closures ORDER BY 1").unwrap();
        let n = st.column_count();
        let rows: Vec<String> = st
            .query_map([], |r| {
                let mut s = String::new();
                for i in 0..n {
                    s.push_str(&format!("{:?}|", r.get_ref(i)?));
                }
                Ok(s)
            })
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        rows.join("\n")
    };
    let snapshot = closures(&conn(&e));

    let post = |entity: &str, id: i64, ov: bool| {
        let mut body = json!({"entityType": entity, "entityId": id});
        if ov {
            body["closingOverride"] = closing_override();
        }
        call(&e, "POST", "/api/pending-deletions", body)
    };
    assert_api(&post("expense", locked, false), 409, "period_locked");
    assert_api(&post("expense", locked, true), 409, "period_locked");
    assert_api(&post("expense", soft, false), 409, "period_soft_closed");
    assert_api(&post("expense", soft, true), 409, "period_soft_closed");
    assert_api(&post("order", order, false), 409, "order_has_reconciled_payment");
    assert_api(&post("bogus", 1, false), 400, "invalid_entity_type");
    assert_eq!(post("expense", 999_999, false).0, 404);

    let c = conn(&e);
    assert_eq!(closures(&c), snapshot, "period_closures に副作用なし");
    assert_eq!(count(&c, "SELECT COUNT(*) FROM pending_deletions"), 0);
}

#[test]
fn commit_rolls_back_and_stays_pending_when_audit_fails_then_succeeds_on_retry() {
    let e = env();
    let exp = create_expense(&e, "2026-11-10", 1000);
    let pd = register_expense(&e, exp, 5_000);
    let mut c = conn(&e);
    install_audit_failure(&c);
    let _ = commit_due(&mut c, ACTOR, 15_000);
    assert!(expense_exists(&c, exp), "ロールバックされ対象が残る");
    assert_eq!(pd_status(&c, pd), "pending");
    assert_eq!(count(&c, &format!("SELECT COUNT(*) FROM pending_deletions WHERE id={pd} AND resolved_at_ms IS NULL")), 1);

    remove_audit_failure(&c);
    let r = serde_json::to_value(commit_due(&mut c, ACTOR, 16_000).unwrap()).unwrap();
    assert_eq!(r["committed"], json!([pd]), "{r}");
    assert!(!expense_exists(&c, exp));
    assert_eq!(pd_status(&c, pd), "committed");
}

// ================================================================ T53〜T55 税率・Agenda

fn item_rates(c: &Connection, table: &str, fk: &str, id: i64) -> Vec<Option<i64>> {
    let mut st = c.prepare(&format!("SELECT tax_rate_bps FROM {table} WHERE {fk}=?1 ORDER BY id")).unwrap();
    st.query_map([id], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
}

fn api_unit_price(e: &Env, path: &str, idx: usize) -> i64 {
    let (_, b) = call(e, "GET", path, Value::Null);
    b["items"][idx]["unitPriceTaxIncluded"].as_i64().unwrap_or_else(|| panic!("単価なし: {b}"))
}

#[test]
fn item_price_and_rate_completed_from_product_explicit_zero_wins_and_unset_stays_null() {
    let e = env();
    let p800 = create_product(&e, "八パー商品", 1100, Some(800));
    let p1000 = create_product(&e, "十パー商品", 2200, Some(1000));
    let punset = create_product(&e, "未設定商品", 3300, None);

    // 商品の不正値
    assert_api(&call(&e, "POST", "/api/products", product_body("不正", 100, Some(500))), 400, "invalid_tax_rate_bps");
    assert_api(&call(&e, "PUT", &format!("/api/products/{p800}"), product_body("八パー商品", 1100, Some(500))),
        400, "invalid_tax_rate_bps");

    let items = vec![
        item_json(Some(p800), 1, None, None),               // 単価・税率とも商品から補完
        item_json(Some(p1000), 1, None, Some(Some(0))),     // 明示 0 が勝つ
        item_json(Some(p800), 1, None, Some(Some(1000))),   // 明示値が勝つ
        item_json(Some(punset), 1, None, None),             // 商品も未設定 → NULL
        item_json(Some(p800), 1, Some(500), None),          // 単価明示 + 税率補完
        item_json(Some(p1000), 1, None, Some(None)),        // 明示 null は補完扱い
    ];
    let expected = vec![Some(800), Some(0), Some(1000), None, Some(800), Some(1000)];
    let prices = [1100, 2200, 1100, 3300, 500, 2200];

    let order = created(call(&e, "POST", "/api/sales", order_body(items.clone(), false)));
    let quote = created(call(&e, "POST", "/api/quotes", quote_body(items)));
    let c = conn(&e);
    assert_eq!(item_rates(&c, "order_items", "order_id", order), expected);
    assert_eq!(item_rates(&c, "quote_items", "quote_id", quote), expected);
    for (i, p) in prices.iter().enumerate() {
        assert_eq!(api_unit_price(&e, &format!("/api/sales/{order}"), i), *p, "売上 #{i}");
        assert_eq!(api_unit_price(&e, &format!("/api/quotes/{quote}"), i), *p, "見積 #{i}");
    }
    // 見積は productId も単価も無ければ 400
    assert_api(&call(&e, "POST", "/api/quotes", quote_body(vec![item_json(None, 1, None, None)])),
        400, "unit_price_required");
}

#[test]
fn saved_item_rate_survives_product_revision_and_quote_convert_copies_without_recompletion() {
    let e = env();
    let p = create_product(&e, "改定商品", 1100, Some(800));
    let pn = create_product(&e, "未設定改定", 3300, None);
    let order = created(call(&e, "POST", "/api/sales", order_body(vec![item_json(Some(p), 1, None, None)], false)));
    let quote = created(call(&e, "POST", "/api/quotes",
        quote_body(vec![item_json(Some(p), 1, None, None), item_json(Some(pn), 1, None, None)])));

    // 商品を改定(800→1000)・未設定商品にも税率を付ける
    let (s, b) = call(&e, "PUT", &format!("/api/products/{p}"), product_body("改定商品", 1100, Some(1000)));
    assert!(s < 300, "{s} {b}");
    let (s, b) = call(&e, "PUT", &format!("/api/products/{pn}"), product_body("未設定改定", 3300, Some(800)));
    assert!(s < 300, "{s} {b}");
    let c = conn(&e);
    assert_eq!(item_rates(&c, "order_items", "order_id", order), vec![Some(800)], "保存済み明細は不変");
    assert_eq!(item_rates(&c, "quote_items", "quote_id", quote), vec![Some(800), None]);

    let (s, conv) = call(&e, "POST", &format!("/api/quotes/{quote}/convert"), json!({}));
    assert!(s < 300, "{s} {conv}");
    let new_order = id_of(&conv);
    assert_eq!(item_rates(&c, "order_items", "order_id", new_order), vec![Some(800), None],
        "変換は写すだけ。NULL を商品から再補完しない");
}

#[test]
fn agenda_and_recurring_run_boundaries() {
    // ---- Agenda の境界
    let e = env();
    let today = "2024-06-15";
    let mk = |plan: &str, next: &str, status: &str| {
        created(call(&e, "POST", "/api/recurring-billings", recurring_body(plan, next, "monthly", status)))
    };
    let y = mk("昨日プラン", "2024-06-14", "active");
    let t = mk("今日プラン", "2024-06-15", "active");
    let _tm = mk("明日プラン", "2024-06-16", "active");
    let _p = mk("停止プラン", "2024-06-01", "paused");
    let _d = mk("終了プラン", "2024-06-01", "ended");
    let (s, ag) = call(&e, "GET", &format!("/api/agenda?asOf={today}"), Value::Null);
    assert_eq!(s, 200, "{ag}");
    let rb: Vec<&Value> = ag["items"].as_array().unwrap().iter().filter(|i| i["kind"] == "recurring_billing").collect();
    assert_eq!(rb.len(), 2, "{ag}");
    let by_ref = |id: i64| rb.iter().find(|i| i["ref"]["recurringBillingId"] == id).copied().expect("アラート");
    assert_eq!(by_ref(y)["severity"], "overdue");
    assert_eq!(by_ref(t)["severity"], "due_soon");
    assert_eq!(by_ref(t)["title"], "定期請求の生成待ち: 今日プラン");
    assert_eq!(by_ref(t)["dueDate"], "2024-06-15");

    // ---- 月末クランプ(1/31 開始の月次)
    let e = env();
    let id = created(call(&e, "POST", "/api/recurring-billings",
        recurring_body("月末プラン", "2024-01-31", "monthly", "active")));
    let (s, r) = call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-03-29"}));
    assert!(s < 300, "{s} {r}");
    let nos = order_nos(&conn(&e), id);
    assert_eq!(nos, vec![format!("RB-{id}-2024-01-31"), format!("RB-{id}-2024-02-29"), format!("RB-{id}-2024-03-29")]);

    // ---- 閏日(2/29 開始の年次)
    let e = env();
    let id = created(call(&e, "POST", "/api/recurring-billings",
        recurring_body("閏日プラン", "2024-02-29", "yearly", "active")));
    let (s, r) = call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2025-02-28"}));
    assert!(s < 300, "{s} {r}");
    assert_eq!(order_nos(&conn(&e), id).len(), 2);

    // ---- 36 回上限(37 回分が溜まった契約)
    let e = env();
    let id = created(call(&e, "POST", "/api/recurring-billings",
        recurring_body("溜まりプラン", "2021-01-01", "monthly", "active")));
    call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-01-01"}));
    assert_eq!(order_nos(&conn(&e), id).len(), 36, "1 回目は 36 件");
    call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-01-01"}));
    let nos = order_nos(&conn(&e), id);
    assert_eq!(nos.len(), 37, "再実行で 37 件目");
    let mut uniq = nos.clone();
    uniq.dedup();
    assert_eq!(uniq.len(), 37, "重複なし");

    // ---- 同時実行
    let e = env();
    for i in 0..3 {
        created(call(&e, "POST", "/api/recurring-billings",
            recurring_body(&format!("並行{i}"), "2024-01-10", "monthly", "active")));
    }
    let ctx2 = new_ctx(&e.data_dir);
    let barrier = Barrier::new(2);
    std::thread::scope(|s| {
        let a = s.spawn(|| {
            barrier.wait();
            call_ctx(&e.ctx, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-03-20"}))
        });
        let b = s.spawn(|| {
            barrier.wait();
            call_ctx(&ctx2, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-03-20"}))
        });
        a.join().unwrap();
        b.join().unwrap();
    });
    call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2024-03-20"}));
    let c = conn(&e);
    assert_eq!(
        count(&c, "SELECT COUNT(*) FROM orders WHERE order_no LIKE 'RB-%'"),
        count(&c, "SELECT COUNT(DISTINCT order_no) FROM orders WHERE order_no LIKE 'RB-%'"),
        "order_no は一意"
    );
    assert_eq!(count(&c, "SELECT COUNT(*) FROM orders WHERE order_no LIKE 'RB-%'"), 9, "3 契約 × 3 か月");

    // ---- 部分失敗(片方が hard lock) → 他方は生成され、再実行で重複しない
    let e = env();
    let a = created(call(&e, "POST", "/api/recurring-billings",
        recurring_body("ロック側", "2025-12-01", "monthly", "active")));
    let b = created(call(&e, "POST", "/api/recurring-billings",
        recurring_body("通常側", "2026-01-10", "monthly", "active")));
    hard_lock_year(&e, 2025);
    call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2026-01-20"}));
    let c = conn(&e);
    assert_eq!(order_nos(&c, a).len(), 0, "ロック側は生成されない");
    assert_eq!(order_nos(&c, b).len(), 1, "通常側は生成される");
    call(&e, "POST", "/api/recurring-billings/run", json!({"asOf": "2026-01-20"}));
    assert_eq!(order_nos(&c, b).len(), 1, "再実行で重複しない");
    assert_eq!(order_nos(&c, a).len(), 0);
}

fn order_nos(c: &Connection, billing_id: i64) -> Vec<String> {
    let mut st = c
        .prepare("SELECT order_no FROM orders WHERE order_no LIKE ?1 ORDER BY order_no")
        .unwrap();
    st.query_map([format!("RB-{billing_id}-%")], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect()
}
