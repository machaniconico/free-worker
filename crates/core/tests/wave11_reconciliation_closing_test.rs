//! Wave 11 (R3) 受け入れテスト: 銀行消込・期間締めガード・仕訳差分出力。
//! 合成データのみ。実装より先に固定したもので、期待値は SPEC §2〜§3 を正とする。
//! 実装の内部 API は呼ばず、`dispatch` 経由のブラックボックスと rusqlite の直接確認で検証する。
//!
//! 固定期間: 仮締め月は 2026-10、開いている月は 2026-11、年次ロックは 2025。
//! 「DB 不変」は、対象テーブルの件数と `audit_logs` の件数が操作前後で一致することを指す。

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

const BANK_HEADER: &str = "日付,摘要,入金,出金,残高\n";
const PASSPHRASE: &str = "synthetic-passphrase-2026";
const OVERRIDE_REASON: &str = "請求漏れ修正";

/// 「DB 不変」の対象。帳簿テーブル・消込・締め・出力と監査ログ。
const WATCHED_TABLES: &[&str] = &[
    "orders",
    "expenses",
    "payment_records",
    "order_receivable_events",
    "subcontractor_orders",
    "payroll_payments",
    "fixed_assets",
    "accounting_account_mappings",
    "quotes",
    "bank_transactions",
    "reconciliations",
    "payment_allocations",
    "period_closures",
    "export_batches",
    "export_batch_items",
    "audit_logs",
];

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn bank_csv(rows: &[&str]) -> String {
    let mut text = BANK_HEADER.to_string();
    for row in rows {
        text.push_str(row);
        text.push('\n');
    }
    text
}

fn bank_profile() -> Value {
    json!({
        "headerRow": 1,
        "encoding": "auto",
        "columns": {
            "bookedOn": "日付",
            "description": "摘要",
            "deposit": "入金",
            "withdrawal": "出金",
            "balance": "残高"
        }
    })
}

fn line(kind: &str, order_id: i64, amount: i64) -> Value {
    json!({"kind": kind, "orderId": order_id, "amount": amount})
}

fn receipt(order_id: i64, amount: i64) -> Value {
    line("receipt", order_id, amount)
}

fn closing_override() -> Value {
    json!({"confirm": true, "reason": OVERRIDE_REASON})
}

fn with_override(mut body: Value) -> Value {
    body["closingOverride"] = closing_override();
    body
}

/// 応答 `lines` を (kind, orderId, amount) の整列済み列にする。
fn line_tuples(lines: &Value) -> Vec<(String, i64, i64)> {
    let mut out: Vec<_> = lines
        .as_array()
        .unwrap_or_else(|| panic!("lines が配列でない: {lines}"))
        .iter()
        .map(|l| {
            (
                l["kind"].as_str().expect("kind").to_string(),
                l["orderId"].as_i64().expect("orderId"),
                l["amount"].as_i64().expect("amount"),
            )
        })
        .collect();
    out.sort();
    out
}

fn reasons(candidate: &Value) -> Vec<String> {
    let mut out: Vec<_> = candidate["reasons"]
        .as_array()
        .unwrap_or_else(|| panic!("reasons がない: {candidate}"))
        .iter()
        .map(|r| r.as_str().expect("reason").to_string())
        .collect();
    out.sort();
    out
}

fn has_period(body: &Value, kind: &str, key: &str) -> bool {
    body["periods"]
        .as_array()
        .is_some_and(|p| p.iter().any(|x| x["kind"] == kind && x["key"] == key))
}

// ---------------------------------------------------------------- 共通ヘルパー

struct Env {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
}

/// SPEC §3 の共通フィクスチャ。O4/O5 を含む 5 注文。
struct Fix {
    c1: i64,
    o1: i64,
    o2: i64,
    o3: i64,
    o4: i64,
    o5: i64,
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

    /// エラー応答であり、かつ DB 不変であること。
    fn reject(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        status: u16,
        code: &str,
    ) -> Value {
        let before = self.snapshot();
        let out = self.expect_error(method, path, body, status, code);
        assert_eq!(self.snapshot(), before, "{method} {path}: DB が変化した");
        out
    }

    fn get(&mut self, path: &str) -> Value {
        self.expect("GET", path, None, 200)
    }

    fn scalar<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl Params) -> T {
        self.conn
            .query_row(sql, p, |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn column<T: rusqlite::types::FromSql>(&self, sql: &str, p: impl Params) -> Vec<T> {
        self.conn
            .prepare(sql)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .query_map(p, |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn count(&self, table: &str) -> i64 {
        self.scalar(&format!("SELECT COUNT(*) FROM {table}"), [])
    }

    fn snapshot(&self) -> Vec<(&'static str, i64)> {
        // 未実装(テーブルなし)でも panic せず、-1 として後続の主張で失敗させる。
        WATCHED_TABLES
            .iter()
            .map(|t| {
                let n = self
                    .conn
                    .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                    .unwrap_or(-1);
                (*t, n)
            })
            .collect()
    }

    fn audit_count(&self, entity: &str, action: &str) -> i64 {
        self.scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type=?1 AND action=?2",
            params![entity, action],
        )
    }

    // ------------------------------------------------------------ 帳簿フィクスチャ

    fn customer(&mut self, name: &str) -> i64 {
        self.expect(
            "POST",
            "/api/customers",
            Some(json!({"displayName": name})),
            201,
        )["id"]
            .as_i64()
            .expect("customer id")
    }

    fn order_body(no: &str, date: &str, customer: Option<i64>, total: i64) -> Value {
        json!({
            "orderNo": no,
            "orderedAt": date,
            "customerId": customer,
            "channel": "direct",
            "subtotalTaxIncluded": total
        })
    }

    fn order(&mut self, no: &str, date: &str, customer: Option<i64>, total: i64) -> i64 {
        let body = Self::order_body(no, date, customer, total);
        self.expect("POST", "/api/sales", Some(body), 201)["id"]
            .as_i64()
            .expect("order id")
    }

    fn taxed_order(
        &mut self,
        no: &str,
        date: &str,
        customer: i64,
        total: i64,
        tax: i64,
        withholding: Option<i64>,
    ) -> i64 {
        let mut body = Self::order_body(no, date, Some(customer), total);
        body["taxAmount"] = json!(tax);
        if let Some(w) = withholding {
            body["withholdingTax"] = json!(w);
        }
        self.expect("POST", "/api/sales", Some(body), 201)["id"]
            .as_i64()
            .expect("order id")
    }

    fn c1(&mut self) -> i64 {
        self.customer("山田商店")
    }

    fn o1(&mut self, c1: i64) -> i64 {
        self.taxed_order("R-1001", "2026-10-05", c1, 33_000, 3_000, None)
    }

    fn o2(&mut self, c2: i64) -> i64 {
        self.order("R-1002", "2026-10-10", Some(c2), 33_000)
    }

    fn o3(&mut self, c1: i64) -> i64 {
        self.taxed_order("R-1003", "2026-10-12", c1, 110_000, 10_000, Some(10_210))
    }

    fn fix(&mut self) -> Fix {
        let c1 = self.c1();
        let c2 = self.customer("田中花子");
        let c3 = self.customer("ABC商事");
        let o1 = self.o1(c1);
        let o2 = self.o2(c2);
        let o3 = self.o3(c1);
        let o4 = self.order("R-1004", "2026-11-01", Some(c3), 11_000);
        let o5 = self.order("R-1005", "2026-11-02", Some(c3), 22_000);
        Fix {
            c1,
            o1,
            o2,
            o3,
            o4,
            o5,
        }
    }

    fn expense_body(date: &str, amount: i64) -> Value {
        json!({
            "spentAt": date,
            "vendor": "さくら文具",
            "category": "通信費",
            "amountTaxIncluded": amount
        })
    }

    fn expense(&mut self, date: &str, amount: i64) -> i64 {
        let body = Self::expense_body(date, amount);
        self.expect("POST", "/api/expenses", Some(body), 201)["id"]
            .as_i64()
            .expect("expense id")
    }

    fn pay(&mut self, order_id: i64, date: &str, amount: i64) -> i64 {
        let body = json!({"orderId": order_id, "paidOn": date, "amount": amount});
        self.expect("POST", "/api/payments", Some(body), 201)["id"]
            .as_i64()
            .expect("payment id")
    }

    fn payment_summary(&mut self, order_id: i64) -> Value {
        self.get(&format!("/api/payments?orderId={order_id}"))["summary"].clone()
    }

    fn unpaid(&mut self, order_id: i64) -> i64 {
        self.payment_summary(order_id)["unpaidAmount"]
            .as_i64()
            .expect("unpaidAmount")
    }

    // ------------------------------------------------------------ 銀行

    fn account(&mut self, name: &str) -> i64 {
        let body = json!({"name": name, "csvProfile": bank_profile()});
        self.expect("POST", "/api/bank/accounts", Some(body), 201)["id"]
            .as_i64()
            .expect("account id")
    }

    fn import_body(content: &[u8]) -> Value {
        json!({"fileName": "synthetic-bank.csv", "contentBase64": STANDARD.encode(content)})
    }

    fn import_path(account: i64) -> String {
        format!("/api/bank/accounts/{account}/import")
    }

    fn import(&mut self, account: i64, content: &[u8]) -> Value {
        let body = Self::import_body(content);
        self.expect("POST", &Self::import_path(account), Some(body), 201)
    }

    /// 1 ファイルとして取り込み、明細 id を行順で返す。
    fn txns(&mut self, account: i64, rows: &[&str]) -> Vec<i64> {
        let text = bank_csv(rows);
        let result = self.import(account, text.as_bytes());
        assert_eq!(result["inserted"], rows.len(), "{result}");
        self.column(
            "SELECT id FROM bank_transactions WHERE source_file_sha256=?1 ORDER BY source_row_no",
            [sha256_hex(text.as_bytes())],
        )
    }

    fn deposit(&mut self, account: i64, date: &str, desc: &str, amount: i64) -> i64 {
        self.txns(account, &[&format!("{date},{desc},{amount},,")])[0]
    }

    fn withdrawal(&mut self, account: i64, date: &str, desc: &str, amount: i64) -> i64 {
        self.txns(account, &[&format!("{date},{desc},,{amount},")])[0]
    }

    fn txn_item(&mut self, account: i64, txn: i64) -> Value {
        let list = self.get(&format!(
            "/api/bank/transactions?accountId={account}&limit=500"
        ));
        list["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items がない: {list}"))
            .iter()
            .find(|i| i["id"] == txn)
            .unwrap_or_else(|| panic!("明細 {txn} がない: {list}"))
            .clone()
    }

    fn match_status(&mut self, account: i64, txn: i64) -> String {
        self.txn_item(account, txn)["matchStatus"]
            .as_str()
            .expect("matchStatus")
            .to_string()
    }

    fn exclude(&mut self, txn: i64) {
        self.expect(
            "POST",
            &format!("/api/bank/transactions/{txn}/exclude"),
            Some(json!({"reason": "owner_transfer"})),
            200,
        );
    }

    fn candidates(&mut self, txn: i64) -> Value {
        self.get(&format!("/api/bank/transactions/{txn}/candidates"))
    }

    /// 最上位候補。`candidates` が空なら失敗。
    fn top(&mut self, txn: i64) -> Value {
        let body = self.candidates(txn);
        body["candidates"]
            .as_array()
            .and_then(|c| c.first())
            .unwrap_or_else(|| panic!("候補がない: {body}"))
            .clone()
    }

    fn rule(&mut self, body: Value) -> i64 {
        self.expect("POST", "/api/bank/rules", Some(body), 201)["id"]
            .as_i64()
            .expect("rule id")
    }

    fn customer_rule(&mut self, pattern: &str, customer: i64) -> i64 {
        self.rule(json!({
            "name": format!("顧客 {pattern}"),
            "pattern": pattern,
            "action": "customer",
            "customerId": customer
        }))
    }

    // ------------------------------------------------------------ 消込

    fn stage_call(&mut self, txn: i64, lines: &[Value]) -> ApiResponse {
        let body = json!({"bankTransactionId": txn, "lines": lines});
        self.call("POST", "/api/bank/reconciliations", Some(body))
    }

    fn stage(&mut self, txn: i64, lines: &[Value]) -> (i64, String) {
        let r = self.stage_call(txn, lines);
        assert_eq!(r.status, 201, "stage: {}", r.body);
        (
            r.body["id"].as_i64().expect("reconciliation id"),
            r.body["digest"].as_str().expect("digest").to_string(),
        )
    }

    fn confirm_body(items: &[(i64, &str)]) -> Value {
        let items: Vec<_> = items
            .iter()
            .map(|(id, digest)| json!({"id": id, "digest": digest}))
            .collect();
        json!({"confirm": true, "items": items})
    }

    fn confirm_call(&mut self, body: Value) -> ApiResponse {
        self.call("POST", "/api/bank/reconciliations/confirm", Some(body))
    }

    /// ステージして確定し、(消込 id, 入金 id 群) を返す。
    fn settle(&mut self, txn: i64, lines: &[Value]) -> (i64, Vec<i64>) {
        let (id, digest) = self.stage(txn, lines);
        let r = self.confirm_call(Self::confirm_body(&[(id, &digest)]));
        assert_eq!(r.status, 200, "confirm: {}", r.body);
        assert_eq!(r.body["confirmed"][0]["id"], id, "{}", r.body);
        let payments = r.body["confirmed"][0]["paymentIds"]
            .as_array()
            .expect("paymentIds")
            .iter()
            .map(|v| v.as_i64().expect("payment id"))
            .collect();
        (id, payments)
    }

    /// 確定が 409 `reconciliation_confirm_failed` で DB 不変であること。
    fn confirm_fails(&mut self, body: Value, code: &str) -> Value {
        let before = self.snapshot();
        let r = self.confirm_call(body);
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(
            r.body["error"], "reconciliation_confirm_failed",
            "{}",
            r.body
        );
        assert_eq!(r.body["failures"][0]["code"], code, "{}", r.body);
        assert_eq!(self.snapshot(), before, "{code}: DB が変化した");
        r.body
    }

    fn void_path(id: i64) -> String {
        format!("/api/bank/reconciliations/{id}/void")
    }

    fn void(&mut self, id: i64) {
        self.expect(
            "POST",
            &Self::void_path(id),
            Some(json!({"confirm": true, "reason": "誤消込"})),
            200,
        );
    }

    fn recon_status(&self, id: i64) -> String {
        self.scalar("SELECT status FROM reconciliations WHERE id=?1", [id])
    }

    // ------------------------------------------------------------ 締め

    fn close_path(key: &str) -> String {
        format!("/api/closing/periods/{key}/close")
    }

    fn reopen_path(key: &str) -> String {
        format!("/api/closing/periods/{key}/reopen")
    }

    fn close(&mut self, key: &str, mode: &str) -> Value {
        self.expect(
            "POST",
            &Self::close_path(key),
            Some(json!({"confirm": true, "mode": mode})),
            200,
        )
    }

    fn soft(&mut self, key: &str) {
        self.close(key, "soft");
    }

    fn lock(&mut self, key: &str) {
        self.close(key, "hard");
    }

    fn closure_status(&self, kind: &str, key: &str) -> String {
        self.scalar(
            "SELECT status FROM period_closures WHERE period_kind=?1 AND period_key=?2",
            params![kind, key],
        )
    }

    fn reopen_trigger(&self, kind: &str, key: &str) -> String {
        self.scalar(
            "SELECT reopen_trigger FROM period_closures WHERE period_kind=?1 AND period_key=?2",
            params![kind, key],
        )
    }

    fn override_audits(&self) -> i64 {
        self.audit_count("period_closure", "override")
    }

    /// 409 `period_soft_closed`、`overrideRequired`、対象期間、DB 不変。
    fn soft_blocked(&mut self, method: &str, path: &str, body: Value, month: &str) -> Value {
        let out = self.reject(method, path, Some(body), 409, "period_soft_closed");
        assert_eq!(out["overrideRequired"], true, "{out}");
        assert!(has_period(&out, "month", month), "{out}");
        out
    }

    /// 409 `period_locked`、対象年、DB 不変。
    fn hard_blocked(&mut self, method: &str, path: &str, body: Option<Value>) -> Value {
        let out = self.reject(method, path, body, 409, "period_locked");
        assert!(has_period(&out, "year", "2025"), "{out}");
        out
    }

    // ------------------------------------------------------------ 仕訳差分

    fn diff(&mut self, format: &str, from: &str, to: &str) -> Value {
        self.get(&format!(
            "/api/accounting-export/diff?format={format}&from={from}&to={to}"
        ))
    }

    fn batch_body(&mut self, format: &str, from: &str, to: &str, mode: &str) -> Value {
        let digest = self.diff(format, from, to)["digest"]
            .as_str()
            .expect("digest")
            .to_string();
        json!({"format": format, "from": from, "to": to, "mode": mode, "digest": digest, "confirm": true})
    }

    fn batch(&mut self, format: &str, from: &str, to: &str, mode: &str) -> Value {
        let body = self.batch_body(format, from, to, mode);
        self.expect("POST", "/api/accounting-export/batches", Some(body), 201)
    }

    fn oct_diff(&mut self) -> Value {
        self.diff("standard_journal", "2026-10-01", "2026-10-31")
    }

    fn oct_batch(&mut self, mode: &str) -> Value {
        self.batch("standard_journal", "2026-10-01", "2026-10-31", mode)
    }

    /// 10 月の売上 2 件と経費 1 件。
    fn export_fixture(&mut self) -> (i64, i64, i64) {
        let s1 = self.order("R-E1", "2026-10-05", None, 33_000);
        let s2 = self.order("R-E2", "2026-10-20", None, 11_000);
        let e = self.expense("2026-10-10", 1_100);
        (s1, s2, e)
    }
}

fn assert_summary(diff: &Value, unexported: i64, changed: i64, removed: i64, exported: i64) {
    assert_eq!(
        diff["summary"],
        json!({"unexported": unexported, "changed": changed, "removed": removed, "exported": exported}),
        "{diff}"
    );
}

/// 指定状態の仕訳の `journalKey` を整列して返す。
fn keys_with(diff: &Value, status: &str) -> Vec<String> {
    let mut out: Vec<_> = diff["journals"]
        .as_array()
        .unwrap_or_else(|| panic!("journals がない: {diff}"))
        .iter()
        .filter(|j| j["status"] == status)
        .map(|j| j["journalKey"].as_str().expect("journalKey").to_string())
        .collect();
    out.sort();
    out
}

fn assert_constraint(result: rusqlite::Result<usize>, label: &str) {
    match result {
        Err(rusqlite::Error::SqliteFailure(
            ffi::Error {
                code: ErrorCode::ConstraintViolation,
                ..
            },
            _,
        )) => {}
        other => panic!("{label}: 制約違反になるべき: {other:?}"),
    }
}

fn core_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

// ================================================================ 3.1 マイグレーションと不変条件

#[test]
fn migration_0020_applied_and_node_migrations_frozen() {
    let mut env = Env::new();
    let applied: i64 = env.scalar(
        "SELECT COUNT(*) FROM schema_migrations WHERE name LIKE '0020%'",
        [],
    );
    assert_eq!(applied, 1);
    // 将来の Wave 12 以降と競合しないよう下限のみ固定する。
    let expected: i64 = MIGRATION_COUNT;
    assert!(expected >= 20, "MIGRATION_COUNT={expected}");
    assert_eq!(env.get("/api/health")["migrations"], expected);

    let node = fs::read_dir(core_path("../../packages/core/migrations"))
        .expect("node migrations")
        .filter(|e| {
            e.as_ref()
                .expect("entry")
                .path()
                .extension()
                .is_some_and(|x| x == "sql")
        })
        .count();
    assert_eq!(node, 16);

    for table in [
        "bank_accounts",
        "bank_transactions",
        "reconciliations",
        "payment_allocations",
        "classification_rules",
        "period_closures",
        "export_batches",
        "export_batch_items",
    ] {
        let found: i64 = env.scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [table],
        );
        assert_eq!(found, 1, "{table}");
    }
}

#[test]
fn schema_constraints_are_last_line_of_defence() {
    let env = Env::new();
    let c = &env.conn;
    c.execute(
        "INSERT INTO bank_accounts(id,name) VALUES(1,'合成口座')",
        [],
    )
    .expect("account");
    let insert_tx = |id: i64, amount: i64| {
        c.execute(
            "INSERT INTO bank_transactions(id,bank_account_id,booked_on,direction,amount,description,
               description_norm,source_file_sha256,source_file_name,source_row_no,dedupe_key)
             VALUES(?1,1,'2026-10-31','in',?2,'x','X',?3,'a.csv',?1,?4)",
            params![id, amount, "a".repeat(64), format!("{id:064}")],
        )
    };
    insert_tx(1, 1).expect("valid transaction");
    assert_constraint(insert_tx(2, 0), "金額 0 の明細");

    let insert_recon = || {
        c.execute(
            "INSERT INTO reconciliations(bank_transaction_id,stage_digest) VALUES(1,?1)",
            ["b".repeat(64)],
        )
    };
    insert_recon().expect("first active reconciliation");
    assert_constraint(insert_recon(), "同一明細に有効な消込 2 件");

    let insert_batch = |credit: i64| {
        c.execute(
            "INSERT INTO export_batches(format,period_from,period_to,mode,journal_count,debit_total,
               credit_total,filename,csv_sha256,csv_text)
             VALUES('freee','2026-10-01','2026-10-31','full',1,100,?1,'a.csv',?2,'')",
            params![credit, "c".repeat(64)],
        )
    };
    insert_batch(100).expect("balanced batch");
    assert_constraint(insert_batch(99), "debit≠credit のバッチ");

    let insert_closure = || {
        c.execute(
            "INSERT INTO period_closures(period_kind,period_key,status,closed_at)
             VALUES('month','2026-10','soft_closed',CURRENT_TIMESTAMP)",
            [],
        )
    };
    insert_closure().expect("first closure");
    assert_constraint(insert_closure(), "(kind,key) 重複の締め行");
}

#[test]
fn new_modules_have_no_float_or_network() {
    for file in [
        "src/services/bank_reconciliation.rs",
        "src/services/classification_rules.rs",
        "src/services/period_guard.rs",
        "src/services/export_batches.rs",
        "src/util/bank_text.rs",
    ] {
        let text = fs::read_to_string(core_path(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        for banned in ["f64", "f32", "std::net", "TcpStream", "reqwest", "ureq"] {
            assert!(!text.contains(banned), "{file} に {banned} がある");
        }
    }
}

#[test]
fn ledger_mutation_sites_call_period_guard() {
    // SPEC の `accounting_mappings` の実テーブル名は `accounting_account_mappings`。両方を走査する。
    const TABLES: &[&str] = &[
        "ORDERS",
        "EXPENSES",
        "PAYMENT_RECORDS",
        "ORDER_RECEIVABLE_EVENTS",
        "SUBCONTRACTOR_ORDERS",
        "PAYROLL_PAYMENTS",
        "FIXED_ASSETS",
        "ACCOUNTING_MAPPINGS",
        "ACCOUNTING_ACCOUNT_MAPPINGS",
    ];
    const VERBS: &[&str] = &[
        "INSERT INTO",
        "INSERT OR IGNORE INTO",
        "INSERT OR REPLACE INTO",
        "REPLACE INTO",
        "UPDATE",
        "DELETE FROM",
    ];
    let mut files = Vec::new();
    rust_sources(&core_path("src"), &mut files);
    let mut mutating = 0;
    let mut unguarded = Vec::new();
    for path in files {
        let text = fs::read_to_string(&path).expect("source");
        let flat = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase();
        let mutates = VERBS.iter().any(|verb| {
            TABLES.iter().any(|table| {
                let needle = format!("{verb} {table}");
                flat.match_indices(&needle).any(|(at, _)| {
                    !flat[at + needle.len()..]
                        .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                })
            })
        });
        if mutates {
            mutating += 1;
            if !text.contains("period_guard::") {
                unguarded.push(path);
            }
        }
    }
    assert!(mutating > 0, "走査が何も検出していない");
    unguarded.sort();
    assert!(unguarded.is_empty(), "period_guard 未参照: {unguarded:?}");
}

// ================================================================ 3.2 (A) 銀行明細・候補・ルール

#[test]
fn bank_account_crud_and_audit() {
    let mut env = Env::new();
    let id = env.account("合成口座");
    let path = format!("/api/bank/accounts/{id}");
    assert_eq!(env.get(&path)["name"], "合成口座");

    let mut body = json!({
        "name": "事業用口座", "bankName": "合成銀行", "branchName": "本店",
        "accountType": "ordinary", "accountLast4": "1234", "csvProfile": bank_profile()
    });
    env.expect("PUT", &path, Some(body.clone()), 200);
    let stored: String = env.scalar("SELECT account_last4 FROM bank_accounts WHERE id=?1", [id]);
    assert_eq!(stored, "1234");

    body["archived"] = json!(true);
    env.expect("PUT", &path, Some(body), 200);
    let archived: bool = env.scalar(
        "SELECT archived_at IS NOT NULL FROM bank_accounts WHERE id=?1",
        [id],
    );
    assert!(archived);

    env.expect("DELETE", &path, None, 204);
    assert_eq!(env.count("bank_accounts"), 0);
    for action in ["create", "update", "delete"] {
        let n: i64 = env.scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type LIKE '%bank_account%' AND action=?1",
            [action],
        );
        assert!(n >= 1, "{action} の監査ログがない");
    }
}

#[test]
fn bank_account_rejects_non_last4() {
    let mut env = Env::new();
    for bad in ["1234567", "12a4"] {
        let body = json!({"name": "合成口座", "accountLast4": bad, "csvProfile": bank_profile()});
        env.expect_error(
            "POST",
            "/api/bank/accounts",
            Some(body),
            400,
            "invalid_payload",
        );
    }
    assert_eq!(env.count("bank_accounts"), 0);
}

#[test]
fn bank_account_with_transactions_cannot_be_deleted() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    env.deposit(account, "2026-10-31", "ﾌﾘｺﾐ", 33_000);
    env.reject(
        "DELETE",
        &format!("/api/bank/accounts/{account}"),
        None,
        409,
        "bank_account_in_use",
    );
    assert_eq!(env.count("bank_accounts"), 1);
}

#[test]
fn bank_import_inserts_rows_without_touching_ledger() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let account = env.account("合成口座");
    let text = bank_csv(&[
        "2026-10-31,ﾔﾏﾀﾞ ﾌﾘｺﾐ,33000,,133000",
        "2026-10-31,ﾃｽｳﾘﾖｳ,,440,132560",
        "2026-11-05,ﾀﾅｶ ﾌﾘｺﾐ,32560,,165120",
    ]);
    let result = env.import(account, text.as_bytes());
    assert_eq!(result["inserted"], 3, "{result}");
    assert_eq!(result["duplicates"], 0, "{result}");
    assert_eq!(result["sourceFileSha256"], sha256_hex(text.as_bytes()));

    let directions: Vec<String> = env.column(
        "SELECT direction FROM bank_transactions ORDER BY source_row_no",
        [],
    );
    assert_eq!(directions, ["in", "out", "in"]);
    let amounts: Vec<i64> = env.column(
        "SELECT amount FROM bank_transactions ORDER BY source_row_no",
        [],
    );
    assert_eq!(amounts, [33_000, 440, 32_560]);
    let raw: Vec<String> = env.column(
        "SELECT description FROM bank_transactions ORDER BY source_row_no",
        [],
    );
    assert_eq!(raw[0], "ﾔﾏﾀﾞ ﾌﾘｺﾐ");

    assert_eq!(env.count("reconciliations"), 0);
    assert_eq!(env.count("payment_records"), 0);
    assert_eq!(env.unpaid(o1), 33_000);
    let audits: i64 = env.scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE action='bank_import' OR entity_type='bank_import'",
        [],
    );
    assert_eq!(audits, 1);
}

#[test]
fn bank_import_cp932_and_slash_dates() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    // `日付,摘要,入金,出金,残高` と `2026/10/31,ﾔﾏﾀﾞ ﾌﾘｺﾐ,"33,000",,`
    let mut bytes =
        b"\x93\xfa\x95t,\x93E\x97v,\x93\xfc\x8b\xe0,\x8fo\x8b\xe0,\x8ec\x8d\x82\n".to_vec();
    bytes.extend_from_slice(b"2026/10/31,\xd4\xcf\xc0\xde \xcc\xd8\xba\xd0,\"33,000\",,\n");
    let result = env.import(account, &bytes);
    assert_eq!(result["inserted"], 1, "{result}");
    let day: String = env.scalar("SELECT booked_on FROM bank_transactions", []);
    let amount: i64 = env.scalar("SELECT amount FROM bank_transactions", []);
    let desc: String = env.scalar("SELECT description FROM bank_transactions", []);
    assert_eq!(
        (day.as_str(), amount, desc.as_str()),
        ("2026-10-31", 33_000, "ﾔﾏﾀﾞ ﾌﾘｺﾐ")
    );
}

#[test]
fn bank_import_duplicate_file_and_row_dedupe() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    let rows = [
        "2026-10-29,A,1000,,",
        "2026-10-30,B,2000,,",
        "2026-10-31,C,,300,",
    ];
    let text = bank_csv(&rows);
    env.import(account, text.as_bytes());

    let path = Env::import_path(account);
    env.reject(
        "POST",
        &path,
        Some(Env::import_body(text.as_bytes())),
        409,
        "duplicate_file",
    );

    let mut again = Env::import_body(text.as_bytes());
    again["allowDuplicateFile"] = json!(true);
    let result = env.expect("POST", &path, Some(again), 201);
    assert_eq!(
        (&result["inserted"], &result["duplicates"]),
        (&json!(0), &json!(3))
    );

    let overlap = bank_csv(&[rows[0], rows[1], rows[2], "2026-11-01,D,4000,,"]);
    let result = env.import(account, overlap.as_bytes());
    assert_eq!(
        (&result["inserted"], &result["duplicates"]),
        (&json!(1), &json!(3))
    );
    assert_eq!(env.count("bank_transactions"), 4);
}

#[test]
fn bank_import_identical_same_day_rows_kept() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    let first = bank_csv(&[
        "2026-10-31,ﾌﾘｺﾐ,5000,,105000",
        "2026-10-31,ﾌﾘｺﾐ,5000,,110000",
    ]);
    assert_eq!(env.import(account, first.as_bytes())["inserted"], 2);
    // 残高は重複判定に含めない。
    let second = bank_csv(&["2026-10-31,ﾌﾘｺﾐ,5000,,", "2026-10-31,ﾌﾘｺﾐ,5000,,"]);
    let result = env.import(account, second.as_bytes());
    assert_eq!(
        (&result["inserted"], &result["duplicates"]),
        (&json!(0), &json!(2))
    );
    assert_eq!(env.count("bank_transactions"), 2);
}

#[test]
fn bank_import_errors_are_all_or_nothing() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    let text = bank_csv(&[
        "2026-10-31,正常,1000,,",
        "2026-13-01,日付不正,1000,,",
        "2026-10-31,金額不正,abc,,",
        "2026-10-31,金額ゼロ,0,,",
        "2026-10-31,両方あり,100,100,",
        "2026-10-31,両方空,,,",
    ]);
    let body = env.reject(
        "POST",
        &Env::import_path(account),
        Some(Env::import_body(text.as_bytes())),
        400,
        "bank_csv_has_errors",
    );
    let errors = body["errors"].as_array().expect("errors");
    for e in errors {
        assert!(e["field"].is_string() && e["code"].is_string(), "{e}");
    }
    let mut rows: Vec<i64> = errors
        .iter()
        .map(|e| e["rowNo"].as_i64().expect("rowNo"))
        .collect();
    rows.sort();
    rows.dedup();
    // 正常行(先頭データ行)の直後から 5 行。行番号の起点はデータ行/物理行のどちらでもよい。
    assert!(
        rows == [2, 3, 4, 5, 6] || rows == [3, 4, 5, 6, 7],
        "rowNo={rows:?}: {body}"
    );
    assert_eq!(env.count("bank_transactions"), 0);
}

#[test]
fn bank_import_dry_run_writes_nothing() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    let text = bank_csv(&["2026-10-31,A,1000,,"]);
    let mut body = Env::import_body(text.as_bytes());
    body["dryRun"] = json!(true);
    let before = env.snapshot();
    let r = env.call("POST", &Env::import_path(account), Some(body));
    assert!(matches!(r.status, 200 | 201), "{}", r.body);
    assert_eq!(
        r.body["rows"].as_array().map(Vec::len),
        Some(1),
        "{}",
        r.body
    );
    assert_eq!(env.snapshot(), before);
}

#[test]
fn bank_import_rejects_oversize_and_bad_base64() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    let path = Env::import_path(account);
    let big = vec![b'a'; 10 * 1024 * 1024 + 1];
    env.reject(
        "POST",
        &path,
        Some(Env::import_body(&big)),
        400,
        "file_too_large",
    );
    env.reject(
        "POST",
        &path,
        Some(json!({"fileName": "a.csv", "contentBase64": "!!!not-base64!!!"})),
        400,
        "invalid_base64",
    );
}

#[test]
fn bank_import_treats_hostile_text_as_data() {
    let mut env = Env::new();
    let c1 = env.c1();
    env.o1(c1);
    let account = env.account("合成口座");
    let hostile = ["'); DROP TABLE orders;--", "=cmd|' /C calc'!A0"];
    env.txns(
        account,
        &[
            &format!("2026-10-31,{},1000,,", hostile[0]),
            &format!("2026-10-31,{},2000,,", hostile[1]),
        ],
    );
    let stored: Vec<String> = env.column(
        "SELECT description FROM bank_transactions ORDER BY source_row_no",
        [],
    );
    assert_eq!(stored, hostile);
    assert_eq!(env.count("orders"), 1);
}

#[test]
fn bank_discard_file_all_or_nothing() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let account = env.account("合成口座");
    let path = format!("/api/bank/accounts/{account}/discard-file");

    let free = bank_csv(&["2026-10-30,A,1000,,", "2026-10-30,B,2000,,"]);
    env.import(account, free.as_bytes());
    let used = env.txns(account, &["2026-10-31,C,33000,,", "2026-10-31,D,4000,,"]);
    env.stage(used[0], &[receipt(o1, 33_000)]);
    let used_sha: String = env.scalar(
        "SELECT source_file_sha256 FROM bank_transactions WHERE id=?1",
        [used[0]],
    );

    let backups = |env: &Env| -> i64 {
        env.scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type='row_backup'",
            [],
        )
    };
    let backups_before = backups(&env);
    let audits_before = env.count("audit_logs");
    let r = env.call(
        "POST",
        &path,
        Some(json!({"sourceFileSha256": sha256_hex(free.as_bytes()), "confirm": true})),
    );
    assert!(matches!(r.status, 200 | 204), "{}", r.body);
    assert_eq!(env.count("bank_transactions"), 2);
    assert!(backups(&env) > backups_before, "row_backup がない");
    assert!(env.count("audit_logs") > audits_before);

    env.reject(
        "POST",
        &path,
        Some(json!({"sourceFileSha256": used_sha, "confirm": true})),
        409,
        "bank_transaction_in_use",
    );
    assert_eq!(env.count("bank_transactions"), 2);
}

#[test]
fn bank_transaction_exclude_include() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let exclude = format!("/api/bank/transactions/{txn}/exclude");
    let include = format!("/api/bank/transactions/{txn}/include");

    env.expect("POST", &exclude, Some(json!({"reason": "other"})), 400);
    assert_eq!(env.match_status(account, txn), "unmatched");
    env.exclude(txn);
    assert_eq!(env.match_status(account, txn), "excluded");
    env.expect(
        "POST",
        &include,
        Some(json!({"reason": "owner_transfer"})),
        200,
    );
    assert_eq!(env.match_status(account, txn), "unmatched");

    env.stage(txn, &[receipt(o1, 33_000)]);
    assert_eq!(env.match_status(account, txn), "staged");
    env.reject(
        "POST",
        &exclude,
        Some(json!({"reason": "owner_transfer"})),
        409,
        "bank_transaction_in_use",
    );
}

#[test]
fn candidates_exact_amount_scores_70() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "ｶ)ﾔﾏﾀﾞｼﾖｳﾃﾝ", 33_000);
    let top = env.top(txn);
    assert_eq!(top["rank"], 1, "{top}");
    assert_eq!(top["score"], 70, "{top}");
    assert_eq!(top["band"], "medium", "{top}");
    assert_eq!(reasons(&top), ["amount_exact", "date_within_45"]);
    assert_eq!(
        line_tuples(&top["lines"]),
        [("receipt".to_string(), o1, 33_000)]
    );
}

#[test]
fn candidates_rule_customer_hit_adds_30_with_kana_normalization() {
    let mut env = Env::new();
    let c1 = env.c1();
    env.o1(c1);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "ｶ)ﾔﾏﾀﾞｼﾖｳﾃﾝ", 33_000);
    for pattern in ["ﾔﾏﾀﾞ", "ヤマダ"] {
        let rule = env.customer_rule(pattern, c1);
        let top = env.top(txn);
        assert_eq!(top["score"], 100, "{pattern}: {top}");
        assert_eq!(top["band"], "high", "{pattern}: {top}");
        assert!(
            reasons(&top).contains(&"rule_customer".to_string()),
            "{top}"
        );
        env.expect("DELETE", &format!("/api/bank/rules/{rule}"), None, 204);
    }
}

#[test]
fn candidates_transfer_fee_boundary_880_vs_881() {
    let mut env = Env::new();
    let c2 = env.customer("田中花子");
    let o2 = env.o2(c2);
    let account = env.account("合成口座");
    let ids = env.txns(
        account,
        &["2026-10-31,ﾌﾘｺﾐ,32120,,", "2026-10-31,ﾌﾘｺﾐ,32119,,"],
    );
    let top = env.top(ids[0]);
    assert_eq!(top["score"], 55, "{top}");
    assert!(
        reasons(&top).contains(&"amount_transfer_fee".to_string()),
        "{top}"
    );
    assert_eq!(
        line_tuples(&top["lines"]),
        [
            ("receipt".to_string(), o2, 32_120),
            ("transfer_fee".to_string(), o2, 880)
        ]
    );
    assert_eq!(env.candidates(ids[1])["candidates"], json!([]));
}

#[test]
fn candidates_withholding_difference_line() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o3 = env.o3(c1);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "ﾌﾘｺﾐ", 99_790);
    let top = env.top(txn);
    assert_eq!(top["score"], 65, "{top}");
    assert!(
        reasons(&top).contains(&"amount_withholding".to_string()),
        "{top}"
    );
    assert_eq!(
        line_tuples(&top["lines"]),
        [
            ("receipt".to_string(), o3, 99_790),
            ("withholding".to_string(), o3, 10_210)
        ]
    );
}

#[test]
fn candidates_multi_order_same_customer() {
    let mut env = Env::new();
    let c3 = env.customer("ABC商事");
    let o4 = env.order("R-1004", "2026-11-01", Some(c3), 11_000);
    let o5 = env.order("R-1005", "2026-11-02", Some(c3), 22_000);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-11-20", "ﾌﾘｺﾐ", 33_000);
    let body = env.candidates(txn);
    assert_eq!(
        body["candidates"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    let top = &body["candidates"][0];
    assert_eq!(top["orders"].as_array().map(Vec::len), Some(2), "{top}");
    assert_eq!(top["score"], 65, "{top}");
    assert_eq!(
        line_tuples(&top["lines"]),
        [
            ("receipt".to_string(), o4, 11_000),
            ("receipt".to_string(), o5, 22_000)
        ]
    );
}

#[test]
fn candidates_order_no_and_name_components() {
    let mut env = Env::new();
    let c1 = env.c1();
    env.o1(c1);
    let c3 = env.customer("ABC商事");
    env.order("R-3001", "2026-10-20", Some(c3), 44_000);
    let account = env.account("合成口座");

    let by_no = env.deposit(account, "2026-10-31", "R-1001 ﾌﾘｺﾐ", 33_000);
    let top = env.top(by_no);
    assert_eq!(top["score"], 95, "{top}");
    assert!(
        reasons(&top).contains(&"order_no_in_description".to_string()),
        "{top}"
    );

    let by_name = env.deposit(account, "2026-10-31", "ＡＢＣ商事", 44_000);
    let top = env.top(by_name);
    assert_eq!(top["score"], 90, "{top}");
    assert!(
        reasons(&top).contains(&"name_in_description".to_string()),
        "{top}"
    );
}

#[test]
fn candidates_exclude_ineligible_orders() {
    let mut env = Env::new();
    let c1 = env.c1();
    let mut manual = Env::order_body("X-PAID", "2026-10-01", Some(c1), 10_000);
    manual["paymentStatus"] = json!("paid");
    env.expect("POST", "/api/sales", Some(manual), 201);
    let cancelled = env.order("X-CANCEL", "2026-10-01", Some(c1), 20_000);
    env.expect(
        "PATCH",
        &format!("/api/sales/{cancelled}/payment"),
        Some(json!({"status": "cancelled", "effectiveOn": "2026-10-02"})),
        200,
    );
    let refunded = env.order("X-REFUND", "2026-10-01", Some(c1), 30_000);
    env.expect(
        "PATCH",
        &format!("/api/sales/{refunded}/refund"),
        Some(json!({"status": "refunded", "effectiveOn": "2026-10-02"})),
        200,
    );
    env.order("X-FUTURE", "2026-11-05", Some(c1), 40_000);
    let control = env.order("X-OK", "2026-10-01", Some(c1), 50_000);
    let settled = env.order("X-SETTLED", "2026-10-01", Some(c1), 60_000);
    env.pay(settled, "2026-10-02", 60_000);

    let account = env.account("合成口座");
    for amount in [10_000, 20_000, 30_000, 40_000, 60_000] {
        let txn = env.deposit(account, "2026-10-31", "ﾌﾘｺﾐ", amount);
        assert_eq!(env.candidates(txn)["candidates"], json!([]), "{amount}");
    }
    let ok = env.deposit(account, "2026-10-31", "ﾌﾘｺﾐ", 50_000);
    assert_eq!(env.top(ok)["lines"][0]["orderId"], control);

    let out = env.withdrawal(account, "2026-10-31", "ﾃｽｳﾘﾖｳ", 440);
    env.expect_error(
        "GET",
        &format!("/api/bank/transactions/{out}/candidates"),
        None,
        400,
        "not_deposit",
    );
}

#[test]
fn candidates_are_read_only_and_deterministic() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    env.customer_rule("ﾔﾏﾀﾞ", f.c1);
    let txn = env.deposit(account, "2026-11-20", "ﾔﾏﾀﾞ ﾌﾘｺﾐ", 33_000);
    let before = env.snapshot();
    let first = env.candidates(txn);
    let second = env.candidates(txn);
    assert_eq!(first, second);
    assert_eq!(env.snapshot(), before);
}

#[test]
fn candidates_flag_possible_duplicate_payment() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let payment = env.pay(o1, "2026-10-30", 33_000);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "ﾌﾘｺﾐ", 33_000);
    let body = env.candidates(txn);
    let ids: Vec<i64> = body["possibleDuplicates"]
        .as_array()
        .unwrap_or_else(|| panic!("possibleDuplicates がない: {body}"))
        .iter()
        // 要素の形は SPEC 未指定のため、id そのもの・`id`・`paymentId` を許す。
        .filter_map(|d| {
            d.as_i64()
                .or_else(|| d["id"].as_i64())
                .or_else(|| d["paymentId"].as_i64())
        })
        .collect();
    assert_eq!(ids, [payment], "{body}");
}

#[test]
fn rules_crud_validation() {
    let mut env = Env::new();
    let c1 = env.c1();
    let invalid = [
        json!({"name": "短い", "pattern": "ア", "action": "customer", "customerId": c1}),
        json!({"name": "未知", "pattern": "ヤマダ", "action": "auto_confirm", "customerId": c1}),
        json!({"name": "顧客なし", "pattern": "ヤマダ", "action": "customer"}),
        json!({"name": "理由なし", "pattern": "ヤマダ", "action": "exclude"}),
        json!({"name": "範囲", "pattern": "ヤマダ", "action": "customer", "customerId": c1,
               "amountMin": 100, "amountMax": 50}),
        json!({"name": "自動", "pattern": "ヤマダ", "action": "customer", "customerId": c1,
               "autoConfirm": true}),
    ];
    for body in invalid {
        env.reject(
            "POST",
            "/api/bank/rules",
            Some(body),
            400,
            "invalid_classification_rule",
        );
    }

    let id = env.customer_rule("ヤマダ", c1);
    let path = format!("/api/bank/rules/{id}");
    assert_eq!(env.get(&path)["pattern"], "ヤマダ");
    env.get("/api/bank/rules");
    env.expect(
        "PUT",
        &path,
        Some(json!({"name": "更新", "pattern": "タナカ", "action": "customer", "customerId": c1})),
        200,
    );
    assert_eq!(env.get(&path)["pattern"], "タナカ");
    env.expect("DELETE", &path, None, 204);
    assert_eq!(env.count("classification_rules"), 0);
}

#[test]
fn rules_priority_scope_and_disabled() {
    let mut env = Env::new();
    let c1 = env.c1();
    let c2 = env.customer("田中花子");
    let account = env.account("合成口座");
    let other = env.account("別口座");
    let base = |name: &str, priority: i64| {
        json!({"name": name, "priority": priority, "pattern": "ヤマダ",
               "action": "customer", "customerId": c2})
    };
    env.rule(base("後順位", 20));
    let mut winner = base("採用", 10);
    winner["customerId"] = json!(c1);
    let winner = env.rule(winner);
    for (name, priority, key, value) in [
        ("無効", 1, "enabled", json!(false)),
        ("別口座", 2, "bankAccountId", json!(other)),
        ("逆方向", 3, "direction", json!("out")),
        ("金額範囲外", 4, "amountMin", json!(100_000)),
    ] {
        let mut body = base(name, priority);
        body[key] = value;
        env.rule(body);
    }
    let txn = env.deposit(account, "2026-10-31", "ﾔﾏﾀﾞ", 33_000);
    let item = env.txn_item(account, txn);
    assert_eq!(item["suggestion"]["ruleId"], winner, "{item}");
    assert_eq!(item["suggestion"]["action"], "customer", "{item}");
    assert_eq!(item["suggestion"]["customerId"], c1, "{item}");
}

#[test]
fn rules_match_literally_without_wildcards() {
    let mut env = Env::new();
    let c1 = env.c1();
    let account = env.account("合成口座");
    let percent = env.customer_rule("100%", c1);
    env.customer_rule("A_B", c1);
    let ids = env.txns(
        account,
        &[
            "2026-10-31,1000,1000,,",
            "2026-10-31,AXB,2000,,",
            "2026-10-31,100%OFF,3000,,",
        ],
    );
    for id in &ids[..2] {
        let item = env.txn_item(account, *id);
        assert!(item["suggestion"].is_null(), "{item}");
    }
    let item = env.txn_item(account, ids[2]);
    assert_eq!(item["suggestion"]["ruleId"], percent, "{item}");
}

#[test]
fn rules_exclude_suggestion_never_mutates() {
    let mut env = Env::new();
    let account = env.account("合成口座");
    env.rule(
        json!({"name": "利息", "pattern": "リソク", "action": "exclude",
                    "excludeReason": "interest"}),
    );
    let txn = env.deposit(account, "2026-10-31", "ﾘｿｸ", 12);
    let before = env.snapshot();
    let item = env.txn_item(account, txn);
    env.candidates(txn);
    assert_eq!(item["suggestion"]["action"], "exclude", "{item}");
    assert_eq!(item["suggestion"]["excludeReason"], "interest", "{item}");
    assert_eq!(item["matchStatus"], "unmatched", "{item}");
    let excluded: bool = env.scalar(
        "SELECT excluded_at IS NOT NULL FROM bank_transactions WHERE id=?1",
        [txn],
    );
    assert!(!excluded);
    assert_eq!(env.snapshot(), before);
}

// ================================================================ 3.3 (A) ステージング・確定・取消

#[test]
fn stage_creates_staged_only() {
    let mut env = Env::new();
    let c1 = env.c1();
    let o1 = env.o1(c1);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let r = env.stage_call(txn, &[receipt(o1, 33_000)]);
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["status"], "staged", "{}", r.body);
    let digest = r.body["digest"].as_str().expect("digest");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(env.count("payment_records"), 0);
    assert_eq!(env.unpaid(o1), 33_000);
}

#[test]
fn stage_validates_lines() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let t33000 = env.deposit(account, "2026-10-31", "A", 33_000);
    let t30000 = env.deposit(account, "2026-10-31", "B", 30_000);
    let t11000 = env.deposit(account, "2026-10-31", "C", 11_000);
    let t33500 = env.deposit(account, "2026-10-31", "D", 33_500);
    let out = env.withdrawal(account, "2026-10-31", "E", 33_000);
    let excluded = env.deposit(account, "2026-10-31", "F", 33_000);
    env.exclude(excluded);

    let cases: Vec<(&str, i64, Vec<Value>, u16, &str)> = vec![
        (
            "合計不一致",
            t33000,
            vec![receipt(f.o1, 32_000)],
            400,
            "allocation_sum_mismatch",
        ),
        (
            "手数料だけの注文",
            t33000,
            vec![receipt(f.o1, 33_000), line("transfer_fee", f.o2, 440)],
            400,
            "allocation_without_receipt",
        ),
        (
            "未対応の kind",
            t33000,
            vec![receipt(f.o1, 33_000), line("platform_fee", f.o1, 100)],
            400,
            "unsupported_allocation_kind",
        ),
        (
            "金額 0",
            t33000,
            vec![receipt(f.o1, 33_000), line("transfer_fee", f.o1, 0)],
            400,
            "invalid_payload",
        ),
        (
            "負の金額",
            t30000,
            vec![receipt(f.o1, 30_100), receipt(f.o2, -100)],
            400,
            "invalid_payload",
        ),
        (
            "(kind, order) 重複",
            t33000,
            vec![receipt(f.o1, 16_500), receipt(f.o1, 16_500)],
            400,
            "invalid_payload",
        ),
        (
            "受注日より前の入金",
            t11000,
            vec![receipt(f.o4, 11_000)],
            400,
            "allocation_before_order_date",
        ),
        (
            "未収超過",
            t33500,
            vec![receipt(f.o1, 33_500)],
            409,
            "allocation_exceeds_outstanding",
        ),
        (
            "手数料込みで未収超過",
            t33000,
            vec![receipt(f.o1, 33_000), line("transfer_fee", f.o1, 1)],
            409,
            "allocation_exceeds_outstanding",
        ),
        (
            "出金明細",
            out,
            vec![receipt(f.o1, 33_000)],
            400,
            "not_deposit",
        ),
        (
            "除外済み",
            excluded,
            vec![receipt(f.o1, 33_000)],
            409,
            "bank_transaction_excluded",
        ),
    ];
    for (label, txn, lines, status, code) in cases {
        let before = env.snapshot();
        let r = env.stage_call(txn, &lines);
        assert_eq!(r.status, status, "{label}: {}", r.body);
        assert_eq!(r.body["error"], code, "{label}: {}", r.body);
        assert_eq!(env.snapshot(), before, "{label}: DB が変化した");
    }

    let before = env.snapshot();
    let r = env.stage_call(t33000, &[receipt(999_999, 33_000)]);
    assert_eq!(r.status, 404, "存在しない注文: {}", r.body);
    assert_eq!(env.snapshot(), before);
}

#[test]
fn stage_rejects_second_active_for_same_transaction() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    env.stage(txn, &[receipt(f.o1, 33_000)]);
    env.reject(
        "POST",
        "/api/bank/reconciliations",
        Some(json!({"bankTransactionId": txn, "lines": [receipt(f.o2, 33_000)]})),
        409,
        "bank_transaction_in_use",
    );
}

#[test]
fn stage_suggested_stages_unique_top_only() {
    let mut env = Env::new();
    let c1 = env.c1();
    let c2 = env.customer("田中花子");
    let c3 = env.customer("ABC商事");
    env.o1(c1);
    env.order("R-2001", "2026-10-08", Some(c2), 44_000);
    env.order("R-2002", "2026-10-09", Some(c2), 44_000);
    env.order("R-2003", "2026-10-15", Some(c3), 55_000);
    let pre = env.order("R-2004", "2026-10-16", Some(c3), 12_000);
    env.customer_rule("ﾔﾏﾀﾞ", c1);
    env.customer_rule("ﾀﾅｶ", c2);

    let account = env.account("合成口座");
    let ids = env.txns(
        account,
        &[
            "2026-10-31,ﾔﾏﾀﾞ,33000,,",
            "2026-10-31,ﾀﾅｶ,44000,,",
            "2026-10-31,ﾌﾘｺﾐ,55000,,",
            "2026-10-31,ｽﾃｰｼﾞ,12000,,",
            "2026-10-31,ｼﾞﾖｶﾞｲ,66000,,",
            "2026-10-31,ｼﾕﾂｷﾝ,,33000,",
        ],
    );
    env.stage(ids[3], &[receipt(pre, 12_000)]);
    env.exclude(ids[4]);

    let body = env.expect(
        "POST",
        "/api/bank/reconciliations/stage-suggested",
        Some(json!({"transactionIds": ids})),
        200,
    );
    assert_eq!(body["staged"].as_array().map(Vec::len), Some(1), "{body}");
    let mut skipped: Vec<(i64, String)> = body["skipped"]
        .as_array()
        .expect("skipped")
        .iter()
        .map(|s| {
            (
                s["transactionId"].as_i64().expect("transactionId"),
                s["code"].as_str().expect("code").to_string(),
            )
        })
        .collect();
    skipped.sort();
    let expected: Vec<(i64, String)> = [
        (ids[1], "ambiguous_top"),
        (ids[2], "below_min_score"),
        (ids[3], "already_active"),
        (ids[4], "excluded"),
        (ids[5], "not_deposit"),
    ]
    .into_iter()
    .map(|(i, c)| (i, c.to_string()))
    .collect();
    assert_eq!(skipped, expected, "{body}");
    let suggested: Vec<i64> = env.column(
        "SELECT bank_transaction_id FROM reconciliations WHERE origin='suggested' AND status='staged'",
        [],
    );
    assert_eq!(suggested, [ids[0]]);
    assert_eq!(env.count("payment_records"), 0);
}

#[test]
fn confirm_requires_confirm_flag_and_digest() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, digest) = env.stage(txn, &[receipt(f.o1, 33_000)]);
    for body in [
        json!({"items": [{"id": id, "digest": digest}]}),
        json!({"confirm": false, "items": [{"id": id, "digest": digest}]}),
        json!({"confirm": true, "items": [{"id": id}]}),
    ] {
        env.reject(
            "POST",
            "/api/bank/reconciliations/confirm",
            Some(body),
            400,
            "reconciliation_confirmation_required",
        );
    }
    assert_eq!(env.recon_status(id), "staged");
}

#[test]
fn confirm_single_exact_creates_payment_and_marks_paid() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, payments) = env.settle(txn, &[receipt(f.o1, 33_000)]);
    assert_eq!(payments.len(), 1);
    assert_eq!(env.count("payment_records"), 1);
    let row: (String, i64, i64, i64) = env
        .conn
        .query_row(
            "SELECT paid_on,amount,fee_amount,withholding_applied FROM payment_records WHERE id=?1",
            [payments[0]],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("payment");
    assert_eq!(row, ("2026-10-31".to_string(), 33_000, 0, 0));
    assert_eq!(
        env.get(&format!("/api/sales/{}", f.o1))["paymentStatus"],
        "paid"
    );
    assert_eq!(env.unpaid(f.o1), 0);
    assert_eq!(env.match_status(account, txn), "reconciled");
    let linked: i64 = env.scalar(
        "SELECT payment_id FROM payment_allocations WHERE reconciliation_id=?1",
        [id],
    );
    assert_eq!(linked, payments[0]);
    assert_eq!(env.recon_status(id), "confirmed");
}

#[test]
fn confirm_with_transfer_fee_creates_fee_expense() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 32_560);
    let (_, payments) = env.settle(
        txn,
        &[receipt(f.o2, 32_560), line("transfer_fee", f.o2, 440)],
    );
    let (amount, fee, expense): (i64, i64, i64) = env
        .conn
        .query_row(
            "SELECT amount,fee_amount,fee_expense_id FROM payment_records WHERE id=?1",
            [payments[0]],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("payment");
    assert_eq!((amount, fee), (32_560, 440));
    let row: (String, i64, String) = env
        .conn
        .query_row(
            "SELECT category,amount_tax_included,spent_at FROM expenses WHERE id=?1",
            [expense],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("fee expense");
    assert_eq!(row, ("支払手数料".to_string(), 440, "2026-10".to_string()));
    assert_eq!(env.unpaid(f.o2), 0);
}

#[test]
fn confirm_with_withholding_settles_order() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 99_790);
    let (_, payments) = env.settle(
        txn,
        &[receipt(f.o3, 99_790), line("withholding", f.o3, 10_210)],
    );
    let applied: i64 = env.scalar(
        "SELECT withholding_applied FROM payment_records WHERE id=?1",
        [payments[0]],
    );
    assert_eq!(applied, 10_210);
    let summary = env.payment_summary(f.o3);
    assert_eq!(summary["unpaidAmount"], 0, "{summary}");
    assert_eq!(summary["withholdingTotal"], 10_210, "{summary}");
}

#[test]
fn confirm_one_deposit_to_n_orders() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-11-20", "A", 33_000);
    let (_, payments) = env.settle(txn, &[receipt(f.o4, 11_000), receipt(f.o5, 22_000)]);
    assert_eq!(payments.len(), 2);
    for (order, amount) in [(f.o4, 11_000), (f.o5, 22_000)] {
        let row: (i64, String) = env
            .conn
            .query_row(
                "SELECT amount,paid_on FROM payment_records WHERE order_id=?1",
                [order],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("payment");
        assert_eq!(row, (amount, "2026-11-20".to_string()));
        assert_eq!(
            env.get(&format!("/api/sales/{order}"))["paymentStatus"],
            "paid"
        );
    }
}

#[test]
fn confirm_bulk_is_all_or_nothing() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let ids = env.txns(account, &["2026-10-31,A,33000,,", "2026-10-31,B,33000,,"]);
    let (first, d1) = env.stage(ids[0], &[receipt(f.o1, 33_000)]);
    let (second, _) = env.stage(ids[1], &[receipt(f.o2, 33_000)]);
    let tampered = "0".repeat(64);
    let body = Env::confirm_body(&[(first, &d1), (second, &tampered)]);
    let out = env.confirm_fails(body, "reconciliation_stale");
    assert_eq!(out["failures"][0]["id"], second, "{out}");
    assert_eq!(env.count("payment_records"), 0);
    assert_eq!(env.recon_status(first), "staged");
    assert_eq!(env.recon_status(second), "staged");
}

#[test]
fn confirm_stale_after_outstanding_changes() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 30_000);
    let (id, digest) = env.stage(txn, &[receipt(f.o1, 30_000)]);
    env.pay(f.o1, "2026-10-20", 1_000);
    env.confirm_fails(Env::confirm_body(&[(id, &digest)]), "reconciliation_stale");
    assert_eq!(env.count("payment_records"), 1);
}

#[test]
fn confirm_twice_is_conflict() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, digest) = env.stage(txn, &[receipt(f.o1, 33_000)]);
    let body = Env::confirm_body(&[(id, &digest)]);
    let r = env.confirm_call(body.clone());
    assert_eq!(r.status, 200, "{}", r.body);
    env.confirm_fails(body, "reconciliation_not_staged");
    assert_eq!(env.count("payment_records"), 1);
}

#[test]
fn confirm_allow_overpayment_records_overpaid() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_500);
    env.reject(
        "POST",
        "/api/bank/reconciliations",
        Some(json!({"bankTransactionId": txn, "lines": [receipt(f.o1, 33_500)]})),
        409,
        "allocation_exceeds_outstanding",
    );
    let mut allowed = receipt(f.o1, 33_500);
    allowed["allowOverpayment"] = json!(true);
    env.settle(txn, &[allowed]);
    assert_eq!(env.payment_summary(f.o1)["overpaidAmount"], 500);
}

#[test]
fn update_and_discard_staged() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, digest) = env.stage(txn, &[receipt(f.o1, 33_000)]);
    let path = format!("/api/bank/reconciliations/{id}");
    let discard = format!("{path}/discard");
    let updated = env.expect(
        "PUT",
        &path,
        Some(json!({"lines": [receipt(f.o2, 33_000)]})),
        200,
    );
    assert_ne!(updated["digest"], digest.as_str(), "{updated}");
    let orders: Vec<i64> = env.column(
        "SELECT order_id FROM payment_allocations WHERE reconciliation_id=?1",
        [id],
    );
    assert_eq!(orders, [f.o2]);

    env.expect("POST", &discard, Some(json!({})), 200);
    assert_eq!(env.recon_status(id), "discarded");
    assert_eq!(env.match_status(account, txn), "unmatched");

    let (confirmed, _) = env.settle(txn, &[receipt(f.o1, 33_000)]);
    let path = format!("/api/bank/reconciliations/{confirmed}");
    let before = env.snapshot();
    env.expect(
        "PUT",
        &path,
        Some(json!({"lines": [receipt(f.o2, 33_000)]})),
        409,
    );
    env.expect("POST", &format!("{path}/discard"), Some(json!({})), 409);
    assert_eq!(env.snapshot(), before);
    assert_eq!(env.recon_status(confirmed), "confirmed");
}

#[test]
fn void_removes_payments_and_restores_unmatched() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 32_560);
    let lines = [receipt(f.o2, 32_560), line("transfer_fee", f.o2, 440)];
    let (id, _) = env.settle(txn, &lines);
    assert_eq!(env.count("expenses"), 1);

    let path = Env::void_path(id);
    env.reject(
        "POST",
        &path,
        Some(json!({"reason": "誤消込"})),
        400,
        "void_confirmation_required",
    );
    env.reject(
        "POST",
        &path,
        Some(json!({"confirm": true})),
        400,
        "reason_required",
    );
    let backups_before = env.audit_count("row_backup", "create");
    env.void(id);
    assert_eq!(env.count("payment_records"), 0);
    assert_eq!(env.count("expenses"), 0);
    assert!(env.audit_count("row_backup", "create") > backups_before);
    assert_eq!(env.unpaid(f.o2), 33_000);
    assert_eq!(env.recon_status(id), "voided");
    assert_eq!(env.match_status(account, txn), "unmatched");
    env.stage(txn, &lines);
}

#[test]
fn reconciled_payment_cannot_be_deleted_directly() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, payments) = env.settle(txn, &[receipt(f.o1, 33_000)]);
    let payment = format!("/api/payments/{}", payments[0]);
    let order = format!("/api/sales/{}", f.o1);
    env.reject("DELETE", &payment, None, 409, "payment_reconciled");
    env.reject("DELETE", &order, None, 409, "order_has_reconciled_payment");
    env.void(id);
    env.expect("DELETE", &payment, None, 404);
    env.expect("DELETE", &order, None, 204);
}

#[test]
fn csv_revert_blocked_by_reconciled_order() {
    let mut env = Env::new();
    let profile = env.expect("POST", "/api/imports/profiles", Some(sales_profile()), 201)["id"]
        .as_i64()
        .expect("profile id");
    let csv = "注文番号,注文日,金額,手数料,入金日,通貨\nA-2001,2026-10-05,33000,0,,JPY\n";
    let preview = env.preview_import(profile, csv);
    let batch = preview["batch"]["id"].as_i64().expect("batch id");
    env.expect(
        "POST",
        &format!("/api/imports/batches/{batch}/confirm"),
        Some(json!({"confirm": true, "previewDigest": preview["batch"]["previewDigest"]})),
        200,
    );
    let order: i64 = env.scalar("SELECT id FROM orders WHERE order_no='booth:A-2001'", []);
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    env.settle(txn, &[receipt(order, 33_000)]);

    let body = env.expect_error(
        "POST",
        &format!("/api/imports/batches/{batch}/revert"),
        Some(json!({"confirm": true, "reason": "誤取込", "skipFullBackup": true})),
        409,
        "batch_revert_blocked",
    );
    assert!(
        body["blockers"]
            .as_array()
            .expect("blockers")
            .iter()
            .any(|b| b["reason"] == "reconciled"),
        "{body}"
    );
    assert_eq!(env.count("orders"), 1);
    assert_eq!(env.count("payment_records"), 1);
}

#[test]
fn reconciliation_audit_trail() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, _) = env.settle(txn, &[receipt(f.o1, 33_000)]);
    env.void(id);
    for action in ["stage", "confirm", "void"] {
        assert!(env.audit_count("reconciliation", action) >= 1, "{action}");
    }
    for action in ["create", "delete"] {
        assert!(env.audit_count("payment_record", action) >= 1, "{action}");
    }
}

#[test]
fn journal_export_reflects_reconciled_payment() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 32_560);
    env.settle(
        txn,
        &[receipt(f.o2, 32_560), line("transfer_fee", f.o2, 440)],
    );
    let export = env.get("/api/accounting-export?year=2026");
    let journal = export["journals"]
        .as_array()
        .expect("journals")
        .iter()
        .find(|j| j["source"] == "payment")
        .unwrap_or_else(|| panic!("入金仕訳がない: {export}"));
    let rows = |side: &str| -> Vec<(String, i64)> {
        let mut out: Vec<_> = journal[side]
            .as_array()
            .expect("lines")
            .iter()
            .map(|l| {
                (
                    l["accountName"].as_str().expect("accountName").to_string(),
                    l["amount"].as_i64().expect("amount"),
                )
            })
            .filter(|(_, amount)| *amount != 0)
            .collect();
        out.sort_by_key(|(_, amount)| *amount);
        out
    };
    assert_eq!(
        rows("debit"),
        [
            ("支払手数料".to_string(), 440),
            ("普通預金".to_string(), 32_560)
        ]
    );
    assert_eq!(rows("credit"), [("売掛金".to_string(), 33_000)]);
}

// ================================================================ 3.4 (B) 締め状態

#[test]
fn close_month_defaults_to_soft() {
    let mut env = Env::new();
    env.expect(
        "POST",
        &Env::close_path("2026-10"),
        Some(json!({"confirm": true})),
        200,
    );
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
    let audits: i64 = env.scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE entity_type='period_closure'",
        [],
    );
    assert!(audits >= 1);
}

#[test]
fn close_year_defaults_to_hard_with_filed_on() {
    let mut env = Env::new();
    env.expect(
        "POST",
        &Env::close_path("2025"),
        Some(json!({"confirm": true, "filedOn": "2026-03-10"})),
        200,
    );
    assert_eq!(env.closure_status("year", "2025"), "hard_locked");
    let filed: String = env.scalar(
        "SELECT filed_on FROM period_closures WHERE period_kind='year' AND period_key='2025'",
        [],
    );
    assert_eq!(filed, "2026-03-10");
}

#[test]
fn close_requires_confirm_and_valid_key() {
    let mut env = Env::new();
    env.reject(
        "POST",
        &Env::close_path("2026-10"),
        Some(json!({})),
        400,
        "closing_confirmation_required",
    );
    for key in ["2026-13", "26-10", "2026-1", "abcd"] {
        env.reject(
            "POST",
            &Env::close_path(key),
            Some(json!({"confirm": true})),
            400,
            "invalid_period",
        );
    }
}

#[test]
fn close_rejects_unended_period() {
    let mut env = Env::new();
    for key in ["2999-12", "2999"] {
        env.reject(
            "POST",
            &Env::close_path(key),
            Some(json!({"confirm": true})),
            400,
            "period_not_ended",
        );
    }
}

#[test]
fn close_transitions_follow_state_machine() {
    let mut env = Env::new();
    let close = |mode: &str| Some(json!({"confirm": true, "mode": mode}));
    let reopen = || Some(json!({"confirm": true, "reason": "訂正"}));

    env.soft("2024-01");
    env.reject(
        "POST",
        &Env::close_path("2024-01"),
        close("soft"),
        409,
        "period_already_closed",
    );

    env.soft("2024-02");
    env.lock("2024-02");
    assert_eq!(env.closure_status("month", "2024-02"), "hard_locked");
    env.reject(
        "POST",
        &Env::close_path("2024-02"),
        close("soft"),
        409,
        "period_locked",
    );
    env.reject(
        "POST",
        &Env::close_path("2024-02"),
        close("hard"),
        409,
        "period_already_closed",
    );

    env.reject(
        "POST",
        &Env::reopen_path("2024-03"),
        reopen(),
        409,
        "period_not_closed",
    );

    env.soft("2024-04");
    env.expect("POST", &Env::reopen_path("2024-04"), reopen(), 200);
    env.reject(
        "POST",
        &Env::reopen_path("2024-04"),
        reopen(),
        409,
        "period_not_closed",
    );
}

#[test]
fn hard_close_blocked_by_staged_reconciliation() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    env.stage(txn, &[receipt(f.o1, 33_000)]);
    env.reject(
        "POST",
        &Env::close_path("2026-10"),
        Some(json!({"confirm": true, "mode": "hard"})),
        409,
        "period_has_staged_work",
    );
    let body = env.close("2026-10", "soft");
    assert!(
        body["warnings"].as_array().is_some_and(|w| !w.is_empty()),
        "{body}"
    );
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
}

#[test]
fn month_ops_rejected_under_hard_locked_year() {
    let mut env = Env::new();
    env.lock("2025");
    env.reject(
        "POST",
        &Env::close_path("2025-06"),
        Some(json!({"confirm": true})),
        409,
        "period_locked",
    );
    env.reject(
        "POST",
        &Env::reopen_path("2025-06"),
        Some(json!({"confirm": true, "reason": "訂正"})),
        409,
        "period_locked",
    );
}

#[test]
fn periods_list_reports_effective_status_and_counts() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let ids = env.txns(
        account,
        &[
            "2026-10-31,A,33000,,",
            "2026-10-31,B,2000,,",
            "2026-10-31,C,,300,",
            "2026-10-31,D,4000,,",
            "2026-11-05,E,5000,,",
        ],
    );
    env.stage(ids[0], &[receipt(f.o1, 33_000)]);
    env.exclude(ids[3]);
    env.lock("2025");
    env.soft("2026-10");

    let y2025 = env.get("/api/closing/periods?year=2025");
    assert_eq!(y2025["year"]["status"], "hard_locked", "{y2025}");
    let months = y2025["months"].as_array().expect("months");
    assert_eq!(months.len(), 12);
    for m in months {
        assert_eq!(m["effectiveStatus"], "hard_locked", "{m}");
    }

    let y2026 = env.get("/api/closing/periods?year=2026");
    let months = y2026["months"].as_array().expect("months");
    assert_eq!(months.len(), 12);
    for (index, m) in months.iter().enumerate() {
        assert_eq!(m["key"], format!("2026-{:02}", index + 1), "{m}");
        let expected = if index == 9 { "soft_closed" } else { "open" };
        assert_eq!(m["effectiveStatus"], expected, "{m}");
    }
    assert_eq!(
        months[9]["counts"],
        json!({"stagedReconciliations": 1, "unmatchedDeposits": 1, "unmatchedWithdrawals": 1}),
        "{y2026}"
    );
    assert_eq!(
        months[10]["counts"],
        json!({"stagedReconciliations": 0, "unmatchedDeposits": 1, "unmatchedWithdrawals": 0}),
        "{y2026}"
    );
}

#[test]
fn reopen_soft_requires_single_line_reason() {
    let mut env = Env::new();
    env.soft("2026-10");
    let path = Env::reopen_path("2026-10");
    for reason in [
        String::new(),
        "あ".repeat(201),
        "一行目\n二行目".to_string(),
    ] {
        env.reject(
            "POST",
            &path,
            Some(json!({"confirm": true, "reason": reason})),
            400,
            "reason_required",
        );
    }
    env.expect(
        "POST",
        &path,
        Some(json!({"confirm": true, "reason": "あ".repeat(200)})),
        200,
    );
    assert_eq!(env.closure_status("month", "2026-10"), "reopened");
    assert_eq!(env.reopen_trigger("month", "2026-10"), "manual");
}

#[test]
fn unlock_filed_year_requires_backup_and_reason() {
    let mut env = Env::new();
    env.lock("2025");
    let path = Env::reopen_path("2025");
    env.reject(
        "POST",
        &path,
        Some(json!({"confirm": true, "reason": "修正申告"})),
        400,
        "unlock_backup_required",
    );
    assert_eq!(env.closure_status("year", "2025"), "hard_locked");

    env.expect(
        "POST",
        &path,
        Some(json!({"confirm": true, "reason": "修正申告", "passphrase": PASSPHRASE})),
        200,
    );
    assert_eq!(env.closure_status("year", "2025"), "reopened");
    let sha: String = env.scalar(
        "SELECT unlock_backup_sha256 FROM period_closures WHERE period_kind='year' AND period_key='2025'",
        [],
    );
    assert_eq!(sha.len(), 64);
    let files = fs::read_dir(env.ctx.data_dir.join("backups"))
        .expect("backups dir")
        .count();
    assert!(files >= 1);
    let noted: i64 = env.scalar(
        "SELECT COUNT(*) FROM backup_history WHERE note='pre_year_unlock:2025' AND kind='auto'",
        [],
    );
    assert_eq!(noted, 1);
}

#[test]
fn unlock_year_backup_failure_keeps_lock() {
    let mut env = Env::new();
    env.lock("2025");
    let backups = env.ctx.data_dir.join("backups");
    if backups.is_dir() {
        fs::remove_dir_all(&backups).expect("remove backups dir");
    }
    fs::write(&backups, b"not a directory").expect("block backups dir");
    let before = env.snapshot();
    let r = env.call(
        "POST",
        &Env::reopen_path("2025"),
        Some(json!({"confirm": true, "reason": "修正申告", "passphrase": PASSPHRASE})),
    );
    assert!(r.status >= 400, "{}", r.body);
    assert_eq!(env.closure_status("year", "2025"), "hard_locked");
    assert_eq!(env.snapshot(), before);
}

#[test]
fn unlock_month_hard_needs_reason_only() {
    let mut env = Env::new();
    env.lock("2026-10");
    env.expect(
        "POST",
        &Env::reopen_path("2026-10"),
        Some(json!({"confirm": true, "reason": "訂正"})),
        200,
    );
    assert_eq!(env.closure_status("month", "2026-10"), "reopened");
}

// ================================================================ 3.5 (B) 単一書込ガード

#[test]
fn guard_soft_closed_write_requires_override() {
    let mut env = Env::new();
    env.soft("2026-10");
    let body = Env::order_body("G-1", "2026-10-20", None, 1_000);
    let out = env.soft_blocked("POST", "/api/sales", body, "2026-10");
    assert_eq!(
        out["periods"],
        json!([{"kind": "month", "key": "2026-10", "status": "soft_closed"}]),
        "{out}"
    );
}

#[test]
fn guard_override_reopens_and_audits_reason() {
    let mut env = Env::new();
    env.soft("2026-10");
    let body = with_override(Env::order_body("G-1", "2026-10-20", None, 1_000));
    env.expect("POST", "/api/sales", Some(body), 201);
    assert_eq!(env.closure_status("month", "2026-10"), "reopened");
    assert_eq!(env.reopen_trigger("month", "2026-10"), "override");
    let after: Vec<String> = env.column(
        "SELECT after_json FROM audit_logs
         WHERE entity_type='period_closure' AND action='override' AND entity_id='month:2026-10'",
        [],
    );
    assert_eq!(after.len(), 1);
    assert!(after[0].contains(OVERRIDE_REASON), "{after:?}");
}

#[test]
fn guard_reopened_period_writes_without_prompt_until_reclosed() {
    let mut env = Env::new();
    env.soft("2026-10");
    let first = with_override(Env::order_body("G-1", "2026-10-20", None, 1_000));
    env.expect("POST", "/api/sales", Some(first), 201);
    env.order("G-2", "2026-10-21", None, 1_000);
    env.soft("2026-10");
    let body = Env::order_body("G-3", "2026-10-22", None, 1_000);
    env.soft_blocked("POST", "/api/sales", body, "2026-10");
}

#[test]
fn guard_invalid_override_shape_is_400() {
    let mut env = Env::new();
    for bad in [
        json!({"confirm": false, "reason": "理由"}),
        json!({"reason": "理由"}),
        json!({"confirm": true, "reason": ""}),
        json!({"confirm": true, "reason": "一行目\n二行目"}),
        json!({"confirm": true, "reason": "あ".repeat(201)}),
    ] {
        let mut body = Env::order_body("G-1", "2026-10-20", None, 1_000);
        body["closingOverride"] = bad;
        env.reject(
            "POST",
            "/api/sales",
            Some(body),
            400,
            "invalid_closing_override",
        );
    }
}

#[test]
fn guard_override_cannot_bypass_hard_lock() {
    let mut env = Env::new();
    let order = env.order("H-1", "2025-06-10", None, 1_000);
    env.lock("2025");
    let create = with_override(Env::order_body("H-2", "2025-07-01", None, 1_000));
    env.hard_blocked("POST", "/api/sales", Some(create));
    env.hard_blocked(
        "PUT",
        &format!("/api/sales/{order}"),
        Some(with_override(json!({"subtotalTaxIncluded": 2_000}))),
    );
    env.hard_blocked(
        "DELETE",
        &format!("/api/sales/{order}"),
        Some(with_override(json!({}))),
    );
}

#[test]
fn guard_hard_locked_year_rejects_core_writes() {
    let mut env = Env::new();
    let paid = env.order("H-1", "2025-06-10", None, 33_000);
    let plain = env.order("H-2", "2025-07-01", None, 33_000);
    let expense = env.expense("2025-06-15", 1_100);
    let payment = env.pay(paid, "2025-06-20", 1_000);
    env.lock("2025");

    let cases: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            "/api/sales".into(),
            Some(Env::order_body("H-3", "2025-08-01", None, 1_000)),
        ),
        (
            "PUT",
            format!("/api/sales/{plain}"),
            Some(json!({"subtotalTaxIncluded": 40_000})),
        ),
        ("DELETE", format!("/api/sales/{plain}"), None),
        (
            "POST",
            "/api/expenses".into(),
            Some(Env::expense_body("2025-08-01", 500)),
        ),
        (
            "PUT",
            format!("/api/expenses/{expense}"),
            Some(json!({"amountTaxIncluded": 2_000})),
        ),
        ("DELETE", format!("/api/expenses/{expense}"), None),
        (
            "POST",
            "/api/payments".into(),
            Some(json!({"orderId": paid, "paidOn": "2025-09-01", "amount": 100})),
        ),
        ("DELETE", format!("/api/payments/{payment}"), None),
    ];
    for (method, path, body) in cases {
        env.hard_blocked(method, &path, body);
    }
}

#[test]
fn guard_date_move_out_of_closed_period() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-10-20", None, 1_000);
    env.soft("2026-10");
    let path = format!("/api/sales/{order}");
    let body = json!({"orderedAt": "2026-11-05"});
    env.soft_blocked("PUT", &path, body.clone(), "2026-10");
    env.expect("PUT", &path, Some(with_override(body)), 200);
}

#[test]
fn guard_date_move_into_closed_period() {
    let mut env = Env::new();
    let expense = env.expense("2026-11-10", 1_100);
    env.soft("2026-10");
    env.soft_blocked(
        "PUT",
        &format!("/api/expenses/{expense}"),
        json!({"spentAt": "2026-10-15"}),
        "2026-10",
    );
}

#[test]
fn guard_date_move_between_two_closed_months_reopens_both() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-09-10", None, 1_000);
    env.soft("2026-09");
    env.soft("2026-10");
    env.expect(
        "PUT",
        &format!("/api/sales/{order}"),
        Some(with_override(json!({"orderedAt": "2026-10-15"}))),
        200,
    );
    assert_eq!(env.closure_status("month", "2026-09"), "reopened");
    assert_eq!(env.closure_status("month", "2026-10"), "reopened");
    assert_eq!(env.override_audits(), 2);
}

#[test]
fn guard_delete_order_checks_payment_and_event_dates() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-09-10", None, 33_000);
    env.pay(order, "2026-10-20", 1_000);
    env.soft("2026-10");
    let path = format!("/api/sales/{order}");
    let out = env.reject("DELETE", &path, None, 409, "period_soft_closed");
    assert!(has_period(&out, "month", "2026-10"), "{out}");
}

#[test]
fn guard_payment_in_closed_month_for_open_order() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-09-10", None, 33_000);
    env.soft("2026-10");
    env.soft_blocked(
        "POST",
        "/api/payments",
        json!({"orderId": order, "paidOn": "2026-10-20", "amount": 1_000}),
        "2026-10",
    );
}

#[test]
fn guard_payment_in_open_month_for_closed_order_passes() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-10-05", None, 33_000);
    env.soft("2026-10");
    env.pay(order, "2026-11-10", 1_000);
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
}

#[test]
fn guard_status_change_uses_effective_on() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-10-05", None, 33_000);
    env.soft("2026-10");
    let path = format!("/api/sales/{order}/refund");
    let body = |on: &str| json!({"status": "partial", "effectiveOn": on, "claimReduction": 1_000});
    env.soft_blocked("PATCH", &path, body("2026-10-25"), "2026-10");
    env.expect("PATCH", &path, Some(body("2026-11-05")), 200);
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
}

#[test]
fn guard_month_only_expense_date() {
    let mut env = Env::new();
    env.soft("2026-10");
    env.soft_blocked(
        "POST",
        "/api/expenses",
        Env::expense_body("2026-10", 500),
        "2026-10",
    );
}

#[test]
fn guard_exempts_attachment_delivery_and_noop_updates() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-10-05", None, 33_000);
    let expense = env.expense("2026-10-10", 1_100);
    env.conn
        .execute(
            "INSERT INTO attachments(file_path,sha256,label) VALUES('synthetic.pdf',?1,'証憑')",
            ["d".repeat(64)],
        )
        .expect("attachment");
    let attachment = env.conn.last_insert_rowid();
    env.soft("2026-10");

    let expense_path = format!("/api/expenses/{expense}");
    let order_path = format!("/api/sales/{order}");
    env.expect(
        "PUT",
        &expense_path,
        Some(json!({"attachmentId": attachment})),
        200,
    );
    env.expect(
        "PATCH",
        &format!("{order_path}/delivery"),
        Some(json!({"status": "delivered"})),
        200,
    );
    env.expect(
        "PUT",
        &order_path,
        Some(json!({"orderedAt": "2026-10-05", "subtotalTaxIncluded": 33_000})),
        200,
    );
    env.expect(
        "PUT",
        &expense_path,
        Some(json!({"spentAt": "2026-10-10", "amountTaxIncluded": 1_100})),
        200,
    );
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
    assert_eq!(env.override_audits(), 0);
}

#[test]
fn guard_legacy_csv_import_all_or_nothing() {
    let mut env = Env::new();
    env.soft("2026-10");
    let sales = json!({"csv": "orderNo,orderedAt,channel,subtotalTaxIncluded\n\
                               L-1,2026-11-10,direct,1000\nL-2,2026-10-10,direct,2000\n"});
    env.soft_blocked("POST", "/api/sales/import", sales.clone(), "2026-10");
    assert_eq!(env.count("orders"), 0);
    env.expect("POST", "/api/sales/import", Some(with_override(sales)), 200);
    assert_eq!(env.count("orders"), 2);

    env.soft("2026-10");
    let expenses = json!({"csv": "spentAt,category,amountTaxIncluded\n\
                                  2026-11-10,通信費,1000\n2026-10-10,通信費,2000\n"});
    env.soft_blocked("POST", "/api/expenses/import", expenses.clone(), "2026-10");
    assert_eq!(env.count("expenses"), 0);
    env.expect(
        "POST",
        "/api/expenses/import",
        Some(with_override(expenses)),
        200,
    );
    assert_eq!(env.count("expenses"), 2);
}

#[test]
fn guard_staged_csv_confirm_and_revert() {
    let mut env = Env::new();
    let profile = env.expect("POST", "/api/imports/profiles", Some(sales_profile()), 201)["id"]
        .as_i64()
        .expect("profile id");
    let csv = "注文番号,注文日,金額,手数料,入金日,通貨\n\
               A-3001,2026-10-10,1000,0,,JPY\nA-3002,2026-11-10,2000,0,,JPY\n";
    let preview = env.preview_import(profile, csv);
    let batch = preview["batch"]["id"].as_i64().expect("batch id");
    let confirm = json!({"confirm": true, "previewDigest": preview["batch"]["previewDigest"]});
    let confirm_path = format!("/api/imports/batches/{batch}/confirm");
    let revert_path = format!("/api/imports/batches/{batch}/revert");
    let status = |env: &Env| -> String {
        env.scalar("SELECT status FROM import_batches WHERE id=?1", [batch])
    };
    env.soft("2026-10");
    let staged = status(&env);

    env.soft_blocked("POST", &confirm_path, confirm.clone(), "2026-10");
    assert_eq!(status(&env), staged);
    assert_eq!(env.count("orders"), 0);
    env.expect("POST", &confirm_path, Some(with_override(confirm)), 200);
    assert_eq!(env.count("orders"), 2);

    env.soft("2026-10");
    let revert = json!({"confirm": true, "reason": "誤取込", "skipFullBackup": true});
    env.soft_blocked("POST", &revert_path, revert.clone(), "2026-10");
    assert_eq!(env.count("orders"), 2);
    env.expect("POST", &revert_path, Some(with_override(revert)), 200);
    assert_eq!(env.count("orders"), 0);
}

#[test]
fn guard_reconciliation_confirm_and_void() {
    let mut env = Env::new();
    let f = env.fix();
    let account = env.account("合成口座");
    let txn = env.deposit(account, "2026-10-31", "A", 33_000);
    let (id, digest) = env.stage(txn, &[receipt(f.o1, 33_000)]);
    let body = Env::confirm_body(&[(id, &digest)]);
    env.soft("2026-10");

    let out = env.confirm_fails(body.clone(), "period_soft_closed");
    assert!(has_period(&out["failures"][0], "month", "2026-10"), "{out}");
    assert_eq!(env.count("payment_records"), 0);
    let r = env.confirm_call(with_override(body));
    assert_eq!(r.status, 200, "{}", r.body);

    env.soft("2026-10");
    let void = json!({"confirm": true, "reason": "誤消込"});
    env.soft_blocked("POST", &Env::void_path(id), void.clone(), "2026-10");
    env.expect("POST", &Env::void_path(id), Some(with_override(void)), 200);
    assert_eq!(env.count("payment_records"), 0);

    let old = env.order("H-1", "2025-06-01", None, 7_000);
    let old_txn = env.deposit(account, "2025-06-30", "B", 7_000);
    env.lock("2025");
    let (old_id, old_digest) = env.stage(old_txn, &[receipt(old, 7_000)]);
    let body = with_override(Env::confirm_body(&[(old_id, &old_digest)]));
    env.confirm_fails(body, "period_locked");
}

#[test]
fn guard_peripheral_routes_matrix() {
    let mut env = Env::new();
    env.expect(
        "POST",
        "/api/profile",
        Some(json!({"tradeName": "Synthetic", "payrollEnabled": true})),
        201,
    );
    let vendor = env.expect(
        "POST",
        "/api/vendors",
        Some(json!({"name": "合成外注先"})),
        201,
    )["id"]
        .clone();
    let subcontract = env.expect(
        "POST",
        "/api/subcontract-orders",
        Some(
            json!({"orderNo": "PO-1", "vendorId": vendor, "title": "制作委託",
                    "orderedOn": "2025-02-01", "dueDate": "2025-03-01", "grossAmount": 100_000}),
        ),
        201,
    )["id"]
        .clone();
    let worker = env.expect(
        "POST",
        "/api/payroll-workers",
        Some(json!({"name": "Synthetic", "workerType": "employee", "hiredOn": "2025-01-01"})),
        201,
    )["id"]
        .clone();
    let asset = env.expect(
        "POST",
        "/api/fixed-assets",
        Some(
            json!({"assetCode": "A-0001", "name": "ノートPC", "category": "equipment",
                    "assetKind": "tangible", "acquisitionDate": "2024-04-01",
                    "inServiceDate": "2024-04-01", "method": "straight_line",
                    "costTaxIncluded": 480_000, "usefulLifeYears": 4,
                    "businessUseRatioBps": 10_000, "depreciableAssetTaxFlag": true}),
        ),
        201,
    )["id"]
        .clone();
    let expense = env.expense("2025-06-10", 1_100);
    let product = env.expect(
        "POST",
        "/api/products",
        Some(
            json!({"sku": "SKU-1", "title": "合成会員", "productType": "membership",
                    "priceTaxIncluded": 1_000}),
        ),
        201,
    )["id"]
        .clone();
    let quote = env.expect(
        "POST",
        "/api/quotes",
        Some(json!({"quoteNo": "Q-1", "issuedAt": "2025-06-01",
                    "items": [{"productId": product, "description": "制作", "quantity": 1, "unitPriceTaxIncluded": 5_000}]})),
        201,
    )["id"]
        .clone();
    env.expect(
        "POST",
        "/api/recurring-billings",
        Some(
            json!({"productId": product, "planName": "月額", "amountTaxIncluded": 1_000,
                    "billingPeriod": "monthly", "startDate": "2025-06-01",
                    "nextBillingDate": "2025-06-01"}),
        ),
        201,
    );
    env.lock("2025");

    let cases: Vec<(&str, String, Value)> = vec![
        (
            "PUT",
            format!("/api/subcontract-orders/{subcontract}"),
            json!({"status": "paid", "paidOn": "2025-02-28", "obligationConfirmedOn": "2025-02-28"}),
        ),
        (
            "POST",
            "/api/payroll-payments".into(),
            json!({"workerId": worker, "fiscalYear": 2025, "payMonth": "2025-06",
                   "paidOn": "2025-06-30", "grossPay": 80_000}),
        ),
        (
            "PUT",
            format!("/api/fixed-assets/{asset}"),
            json!({"name": "ノートPC(更新)"}),
        ),
        (
            "PUT",
            "/api/accounting-mappings/revenue?year=2025".into(),
            json!({"accountName": "営業収益", "defaultTaxCategory": "auto"}),
        ),
        (
            "PATCH",
            "/api/expenses/bulk-category".into(),
            json!({"items": [{"id": expense, "expectedCategory": "通信費"}], "category": "消耗品費"}),
        ),
        ("POST", format!("/api/quotes/{quote}/convert"), json!({})),
    ];
    for (method, path, body) in cases {
        env.hard_blocked(method, &path, Some(body));
    }

    let orders = env.count("orders");
    let result = env.expect(
        "POST",
        "/api/recurring-billings/run",
        Some(json!({"asOf": "2025-06-30"})),
        200,
    );
    assert!(
        result["errors"].as_array().is_some_and(|e| !e.is_empty()),
        "{result}"
    );
    assert_eq!(env.count("orders"), orders);
}

#[test]
fn guard_non_ledger_writes_unaffected() {
    let mut env = Env::new();
    let c1 = env.c1();
    let order = env.order("H-1", "2025-06-01", Some(c1), 7_000);
    env.lock("2025");

    let account = env.account("合成口座");
    let ids = env.txns(account, &["2025-06-30,A,7000,,", "2025-06-30,B,100,,"]);
    env.exclude(ids[1]);
    let rule = env.customer_rule("ヤマダ", c1);
    env.expect("DELETE", &format!("/api/bank/rules/{rule}"), None, 204);
    env.stage(ids[0], &[receipt(order, 7_000)]);
    env.batch("standard_journal", "2025-01-01", "2025-12-31", "diff");
}

#[test]
fn guard_failed_write_rolls_back_override_side_effects() {
    let mut env = Env::new();
    env.order("G-DUP", "2026-09-10", None, 1_000);
    env.soft("2026-10");
    let negative = with_override(Env::order_body("G-1", "2026-10-20", None, -1));
    let before = env.snapshot();
    env.expect("POST", "/api/sales", Some(negative), 400);
    assert_eq!(env.snapshot(), before);

    // ガード通過後の INSERT が失敗する経路(注文番号の重複)。
    let duplicate = with_override(Env::order_body("G-DUP", "2026-10-20", None, 1_000));
    let r = env.call("POST", "/api/sales", Some(duplicate));
    assert!(matches!(r.status, 400 | 409), "{}", r.body);
    assert_eq!(env.snapshot(), before);
    assert_eq!(env.closure_status("month", "2026-10"), "soft_closed");
    assert_eq!(env.override_audits(), 0);
}

#[test]
fn guard_unparseable_date_has_no_period() {
    let mut env = Env::new();
    let order = env.order("G-1", "2026-09-10", None, 1_000);
    env.conn
        .execute(
            "UPDATE orders SET ordered_at='unknown' WHERE id=?1",
            [order],
        )
        .expect("corrupt date");
    env.soft("2026-10");
    let path = format!("/api/sales/{order}");
    env.expect("PUT", &path, Some(json!({"channel": "BOOTH"})), 200);
    env.soft_blocked("PUT", &path, json!({"orderedAt": "2026-10-10"}), "2026-10");
}

// ================================================================ 3.6 (C) 仕訳差分

#[test]
fn export_diff_lists_everything_unexported_first() {
    let mut env = Env::new();
    env.export_fixture();
    let before = env.snapshot();
    let diff = env.oct_diff();
    assert_summary(&diff, 3, 0, 0, 0);
    assert_eq!(diff["digest"].as_str().map(str::len), Some(64), "{diff}");
    assert_eq!(env.snapshot(), before);
}

#[test]
fn export_batch_marks_exported_and_returns_csv() {
    let mut env = Env::new();
    env.export_fixture();
    let out = env.oct_batch("diff");
    let batch = &out["batch"];
    assert_eq!(batch["journalCount"], 3, "{out}");
    assert!(batch["debitTotal"].is_i64(), "{out}");
    assert_eq!(batch["debitTotal"], batch["creditTotal"], "{out}");
    let csv = out["csv"].as_str().expect("csv");
    assert_eq!(batch["csvSha256"], sha256_hex(csv.as_bytes()), "{out}");
    assert_summary(&env.oct_diff(), 0, 0, 0, 3);
}

#[test]
fn export_diff_detects_change_after_export() {
    let mut env = Env::new();
    let (_, _, expense) = env.export_fixture();
    env.oct_batch("diff");
    env.expect(
        "PUT",
        &format!("/api/expenses/{expense}"),
        Some(json!({"amountTaxIncluded": 2_200})),
        200,
    );
    let diff = env.oct_diff();
    assert_summary(&diff, 0, 1, 0, 2);
    assert_eq!(
        keys_with(&diff, "changed"),
        [format!("expense:{expense}:2026-10-10:0")]
    );
}

#[test]
fn export_diff_detects_removed_after_delete() {
    let mut env = Env::new();
    let (_, _, expense) = env.export_fixture();
    env.oct_batch("diff");
    env.expect("DELETE", &format!("/api/expenses/{expense}"), None, 204);
    assert_summary(&env.oct_diff(), 0, 0, 1, 2);
}

#[test]
fn export_diff_date_move_is_removed_plus_unexported() {
    let mut env = Env::new();
    let (s1, _, _) = env.export_fixture();
    env.oct_batch("diff");
    env.expect(
        "PUT",
        &format!("/api/sales/{s1}"),
        Some(json!({"orderedAt": "2026-10-25"})),
        200,
    );
    let diff = env.oct_diff();
    assert_summary(&diff, 1, 0, 1, 2);
    assert_eq!(
        keys_with(&diff, "removed"),
        [format!("sale:{s1}:2026-10-05:0")]
    );
    assert_eq!(
        keys_with(&diff, "unexported"),
        [format!("sale:{s1}:2026-10-25:0")]
    );
}

#[test]
fn export_diff_mapping_change_marks_changed() {
    let mut env = Env::new();
    let (s1, s2, _) = env.export_fixture();
    env.oct_batch("diff");
    env.expect(
        "PUT",
        "/api/accounting-mappings/revenue?year=2026",
        Some(json!({"accountName": "営業収益", "defaultTaxCategory": "auto"})),
        200,
    );
    let diff = env.oct_diff();
    assert_summary(&diff, 0, 2, 0, 1);
    let mut expected = vec![
        format!("sale:{s1}:2026-10-05:0"),
        format!("sale:{s2}:2026-10-20:0"),
    ];
    expected.sort();
    assert_eq!(keys_with(&diff, "changed"), expected);
}

#[test]
fn export_batch_diff_mode_contains_only_new_and_changed() {
    let mut env = Env::new();
    let (s1, _, expense) = env.export_fixture();
    env.oct_batch("diff");
    env.expect(
        "PUT",
        &format!("/api/sales/{s1}"),
        Some(json!({"subtotalTaxIncluded": 44_000})),
        200,
    );
    env.order("R-E3", "2026-10-28", None, 5_500);
    env.expect("DELETE", &format!("/api/expenses/{expense}"), None, 204);

    let out = env.oct_batch("diff");
    assert_eq!(out["batch"]["journalCount"], 2, "{out}");
    let csv = out["csv"].as_str().expect("csv");
    assert!(csv.contains("R-E1") && csv.contains("R-E3"), "{csv}");
    assert!(!csv.contains("R-E2"), "{csv}");
    let mut actions: Vec<&str> = out["manualActions"]
        .as_array()
        .expect("manualActions")
        .iter()
        .map(|a| a["kind"].as_str().expect("kind"))
        .collect();
    actions.sort();
    assert_eq!(actions, ["changed", "removed"], "{out}");

    let batch = out["batch"]["id"].as_i64().expect("batch id");
    let kinds: Vec<String> = env.column(
        "SELECT change_kind FROM export_batch_items
         WHERE batch_id=?1 AND change_kind <> 'unchanged' ORDER BY change_kind",
        [batch],
    );
    assert_eq!(kinds, ["changed", "new", "removed"]);
    assert_summary(&env.oct_diff(), 0, 0, 0, 3);
}

#[test]
fn export_batch_full_mode_includes_unchanged() {
    let mut env = Env::new();
    let (s1, _, _) = env.export_fixture();
    env.oct_batch("diff");
    env.expect(
        "PUT",
        &format!("/api/sales/{s1}"),
        Some(json!({"subtotalTaxIncluded": 44_000})),
        200,
    );
    let out = env.oct_batch("full");
    assert_eq!(out["batch"]["journalCount"], 3, "{out}");
    let batch = out["batch"]["id"].as_i64().expect("batch id");
    let unchanged: i64 = env.scalar(
        "SELECT COUNT(*) FROM export_batch_items WHERE batch_id=?1 AND change_kind='unchanged'",
        [batch],
    );
    assert_eq!(unchanged, 2);
}

#[test]
fn export_batch_requires_confirm_and_fresh_digest() {
    let mut env = Env::new();
    env.export_fixture();
    let body = env.batch_body("standard_journal", "2026-10-01", "2026-10-31", "diff");
    let mut unconfirmed = body.clone();
    unconfirmed
        .as_object_mut()
        .expect("object")
        .remove("confirm");
    env.reject(
        "POST",
        "/api/accounting-export/batches",
        Some(unconfirmed),
        400,
        "export_confirmation_required",
    );
    env.order("R-E3", "2026-10-28", None, 5_500);
    env.reject(
        "POST",
        "/api/accounting-export/batches",
        Some(body),
        409,
        "export_preview_stale",
    );
    assert_eq!(env.count("export_batches"), 0);
}

#[test]
fn export_batch_nothing_to_export() {
    let mut env = Env::new();
    env.export_fixture();
    env.oct_batch("diff");
    let body = env.batch_body("standard_journal", "2026-10-01", "2026-10-31", "diff");
    env.reject(
        "POST",
        "/api/accounting-export/batches",
        Some(body),
        409,
        "nothing_to_export",
    );
}

#[test]
fn export_batch_void_restores_unexported() {
    let mut env = Env::new();
    env.export_fixture();
    let id = env.oct_batch("diff")["batch"]["id"]
        .as_i64()
        .expect("batch id");
    let path = format!("/api/accounting-export/batches/{id}/void");
    env.reject(
        "POST",
        &path,
        Some(json!({"confirm": true})),
        400,
        "reason_required",
    );
    env.expect(
        "POST",
        &path,
        Some(json!({"confirm": true, "reason": "取込失敗"})),
        200,
    );
    assert_summary(&env.oct_diff(), 3, 0, 0, 0);
    assert!(
        env.scalar::<i64>(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type LIKE '%export%'",
            []
        ) >= 2,
        "作成と void の監査ログがない"
    );
}

#[test]
fn export_batch_csv_redownload_matches_sha() {
    let mut env = Env::new();
    env.export_fixture();
    let out = env.oct_batch("diff");
    let id = out["batch"]["id"].as_i64().expect("batch id");
    let again = env.get(&format!("/api/accounting-export/batches/{id}/csv"));
    let csv = again.as_str().expect("csv body");
    assert_eq!(csv.as_bytes(), out["csv"].as_str().expect("csv").as_bytes());
    assert_eq!(out["batch"]["csvSha256"], sha256_hex(csv.as_bytes()));

    let detail = env.get(&format!("/api/accounting-export/batches/{id}"));
    assert!(!detail.to_string().contains("csvText"), "{detail}");
    let list = env.get("/api/accounting-export/batches?format=standard_journal&year=2026");
    assert!(!list.to_string().contains("csvText"), "{list}");
}

#[test]
fn export_period_validation() {
    let mut env = Env::new();
    let path = |format: &str, from: &str, to: &str| {
        format!("/api/accounting-export/diff?format={format}&from={from}&to={to}")
    };
    for (from, to) in [("2026-10-31", "2026-10-01"), ("2026-02-30", "2026-03-31")] {
        env.expect_error("GET", &path("freee", from, to), None, 400, "invalid_period");
    }
    env.expect_error(
        "GET",
        &path("freee", "2025-12-01", "2026-01-31"),
        None,
        400,
        "export_period_cross_year",
    );
    env.expect("GET", &path("xxx", "2026-10-01", "2026-10-31"), None, 400);
}

#[test]
fn export_period_boundaries_inclusive() {
    let mut env = Env::new();
    env.order("B-0930", "2026-09-30", None, 1_000);
    let first = env.order("B-1001", "2026-10-01", None, 1_000);
    let last = env.order("B-1031", "2026-10-31", None, 1_000);
    env.order("B-1101", "2026-11-01", None, 1_000);
    let month_only = env.expense("2026-10", 500);
    let diff = env.oct_diff();
    assert_summary(&diff, 3, 0, 0, 0);
    let mut expected = vec![
        format!("expense:{month_only}:2026-10-31:0"),
        format!("sale:{first}:2026-10-01:0"),
        format!("sale:{last}:2026-10-31:0"),
    ];
    expected.sort();
    assert_eq!(keys_with(&diff, "unexported"), expected);
}

#[test]
fn export_state_is_per_format() {
    let mut env = Env::new();
    env.export_fixture();
    env.batch("freee", "2026-10-01", "2026-10-31", "diff");
    assert_summary(&env.diff("freee", "2026-10-01", "2026-10-31"), 0, 0, 0, 3);
    assert_summary(
        &env.diff("mf_cloud", "2026-10-01", "2026-10-31"),
        3,
        0,
        0,
        0,
    );
}

#[test]
fn legacy_accounting_export_route_unchanged() {
    let mut env = Env::new();
    env.export_fixture();
    let path = "/api/accounting-export?year=2026&format=freee";
    let data = env.get(path);
    let mut keys: Vec<&str> = data
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        ["columns", "filename", "format", "journals", "rows", "totals", "warnings", "year"]
    );
    assert_eq!(data["filename"], "journal_freee_2026.csv");
    assert_eq!(data["journals"].as_array().map(Vec::len), Some(3));

    let download = env.call("GET", &format!("{path}&download=true"), None);
    assert_eq!(download.status, 200);
    assert_eq!(download.content_type, "text/csv; charset=utf-8");
    let csv = download.body.as_str().expect("csv");
    let body = csv.strip_prefix('\u{feff}').expect("BOM");
    let rows = data["rows"].as_array().expect("rows").len();
    assert_eq!(body.split("\r\n").count(), rows + 1);
    assert_eq!(env.count("export_batches"), 0);
}

#[test]
fn export_batch_allowed_in_hard_locked_year() {
    let mut env = Env::new();
    env.order("H-1", "2025-06-01", None, 7_000);
    env.lock("2025");
    env.batch("standard_journal", "2025-01-01", "2025-12-31", "diff");
    assert_eq!(env.count("export_batches"), 1);
}

// ---------------------------------------------------------------- 取込フィクスチャ

fn sales_profile() -> Value {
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

impl Env {
    fn preview_import(&mut self, profile: i64, csv: &str) -> Value {
        let body = json!({
            "profileId": profile,
            "fileName": "synthetic.csv",
            "contentBase64": STANDARD.encode(csv.as_bytes())
        });
        self.expect("POST", "/api/imports/preview", Some(body), 201)
    }
}
