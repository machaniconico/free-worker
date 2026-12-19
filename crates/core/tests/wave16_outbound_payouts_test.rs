//! Wave 16 Backend（R3）独立受け入れテスト: 出金(out)消込 & プラットフォーム精算バッチ。
//!
//! 期待値は SPEC（w16_s6_fable.md）§1〜§3 と、F16 フィクスチャの整数値だけから導く。
//! 実装ソースは参照していない。`dispatch` 経由のブラックボックスと rusqlite の直接確認のみ。
//!
//! 禁止事項（SPEC §4 テスト作成）:
//! - `#[ignore]` / 空アサート / 「エラーにならないこと」だけのテストは置かない。
//! - 実装の内部関数は呼ばない。システム時刻・乱数に依存しない（日付は全て固定値）。
//! - 実在の顧客・事業者・登録番号は使わない（合成データのみ）。
//!
//! フィクスチャ接続点（既存 API のパス・キー名を SPEC から確定できないもの）:
//! `Env::include` / `Env::pay_with_fee` / `Env::issue_document` / `Env::link_sub_expense` /
//! `Env::subcontract` 系。実装と食い違う場合はそこだけを直す（受け入れ基準は緩めない）。
//!
//! 基準コミット `206d670` で採取するリテラル: `GOLDEN_INBOUND_STAGE_DIGEST`（テスト #4）。

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use free_worker_core::db::{bootstrap, MIGRATION_COUNT};
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use rusqlite::{ffi, params, Connection, ErrorCode, Params};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

// ───────────────────────── 定数 ─────────────────────────

const BANK_HEADER: &str = "日付,摘要,入金,出金,残高\n";
const OVERRIDE_REASON: &str = "請求漏れ修正";
const FEE_INVOICE_NO: &str = "T1234567890123";
const VENDOR_INVOICE_NO: &str = "T9876543210987";
const DISCLAIMER_HINT: &str = "専門家";
const I64_MAX: i64 = i64::MAX;

/// 基準コミット `206d670` 上で F16 の D1 を `receipt(R-1001, 33000)` で stage した digest。
/// テスト作成者が実装着手前に採取して固定するリテラル（SPEC §3 #4）。未採取のままではテストは失敗する。
const GOLDEN_INBOUND_STAGE_DIGEST: &str =
    "85d978e737c2acba3e0a2e1567cf22ed597835d3772a20c5d9295f94c554de8e";

/// 「DB 不変」の対象。帳簿・消込・締め・出力・ルール・監査ログ。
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
    "withdrawal_allocations",
    "platform_payout_batches",
    "platform_payout_lines",
    "classification_rules",
    "period_closures",
    "export_batches",
    "export_batch_items",
    "audit_logs",
];

// ───────────────────────── 汎用ヘルパー ─────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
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

fn closing_override() -> Value {
    json!({"confirm": true, "reason": OVERRIDE_REASON})
}

fn with_override(mut body: Value) -> Value {
    body["closingOverride"] = closing_override();
    body
}

fn receipt(order_id: i64, amount: i64) -> Value {
    json!({"kind": "receipt", "orderId": order_id, "amount": amount})
}

// 出金消込の行
fn exp_line(expense_id: i64, amount: i64) -> Value {
    json!({"kind": "expense", "expenseId": expense_id, "amount": amount})
}

fn sub_pay_line(sub_id: i64, amount: i64) -> Value {
    json!({"kind": "subcontract_payment", "subcontractOrderId": sub_id, "amount": amount})
}

fn remit_line(sub_id: i64, amount: i64) -> Value {
    json!({"kind": "tax_remittance", "subcontractOrderId": sub_id, "amount": amount})
}

fn note_line(kind: &str, amount: i64, note: &str) -> Value {
    json!({"kind": kind, "amount": amount, "note": note})
}

fn plain_line(kind: &str, amount: i64) -> Value {
    json!({"kind": kind, "amount": amount})
}

// 精算バッチの行
fn ext_ref(order_no: &str) -> String {
    order_no.rsplit(':').next().unwrap_or(order_no).to_string()
}

fn sale_by_no(order_no: &str, gross: i64) -> Value {
    json!({
        "kind": "sale", "orderNo": order_no, "grossAmount": gross,
        "withholdingAmount": 0, "externalRef": ext_ref(order_no)
    })
}

fn sale_by_id(order_id: i64, gross: i64) -> Value {
    json!({"kind": "sale", "orderId": order_id, "grossAmount": gross})
}

fn sale_wh_by_id(order_id: i64, gross: i64, wh: i64) -> Value {
    json!({"kind": "sale", "orderId": order_id, "grossAmount": gross, "withholdingAmount": wh})
}

fn refund_by_id(order_id: i64, gross: i64) -> Value {
    json!({"kind": "refund", "orderId": order_id, "grossAmount": gross})
}

fn refund_by_no(order_no: &str, gross: i64) -> Value {
    json!({"kind": "refund", "orderNo": order_no, "grossAmount": gross})
}

fn fee_json() -> Value {
    json!({
        "vendor": "合成プラットフォーム株式会社",
        "invoiceStatus": "qualified",
        "supplierInvoiceNo": FEE_INVOICE_NO,
        "taxRateBps": 1000
    })
}

/// 精算バッチの stage 本文。`totals` は (gross, fee, refund, withholding, payout)。
fn payout_json(
    ref_: &str,
    bank: Option<i64>,
    lines: Vec<Value>,
    totals: (i64, i64, i64, i64, i64),
) -> Value {
    let (gross, fee, refund, wh, payout) = totals;
    let mut b = json!({
        "platform": "booth",
        "statementRef": ref_,
        "periodStart": "2026-10-01",
        "periodEnd": "2026-10-31",
        "grossTotal": gross,
        "feeTotal": fee,
        "refundTotal": refund,
        "withholdingTotal": wh,
        "payoutAmount": payout,
        "sourceFileName": "payout-2026-10.csv",
        "note": null,
        "lines": lines
    });
    if fee > 0 {
        b["fee"] = fee_json();
    }
    if let Some(t) = bank {
        b["bankTransactionId"] = json!(t);
    }
    b
}

/// 基本精算: A-2001 + A-2002、gross 55,000 / fee 3,080 / payout 51,920。
fn base_payout(f: &F16, ref_: &str, bank: Option<i64>) -> Value {
    payout_json(
        ref_,
        bank,
        vec![sale_by_no("booth:A-2001", 33_000), sale_by_id(f.a2, 22_000)],
        (55_000, 3_080, 0, 0, 51_920),
    )
}

fn items_of(v: &Value) -> Vec<Value> {
    if let Some(a) = v.as_array() {
        return a.clone();
    }
    v["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items が配列でない: {v}"))
        .clone()
}

fn ids_of(v: &Value) -> Vec<i64> {
    v.as_array()
        .unwrap_or_else(|| panic!("配列でない: {v}"))
        .iter()
        .map(|x| x.as_i64().expect("id"))
        .collect()
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("オブジェクトでない: {v}"))
        .keys()
        .cloned()
        .collect();
    k.sort();
    k
}

fn warning_codes(body: &Value) -> Vec<String> {
    body["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("warnings が無い: {body}"))
        .iter()
        .map(|w| match w {
            Value::String(s) => s.clone(),
            other => other["code"].as_str().unwrap_or("").to_string(),
        })
        .collect()
}

fn failure_codes(body: &Value) -> Vec<String> {
    body["failures"]
        .as_array()
        .unwrap_or_else(|| panic!("failures が無い: {body}"))
        .iter()
        .map(|x| x["code"].as_str().unwrap_or("").to_string())
        .collect()
}

fn assert_abort(r: rusqlite::Result<usize>, label: &str, needle: &str) {
    match r {
        Err(rusqlite::Error::SqliteFailure(
            ffi::Error {
                code: ErrorCode::ConstraintViolation,
                ..
            },
            msg,
        )) => {
            let m = msg.unwrap_or_default();
            assert!(
                needle.is_empty() || m.contains(needle),
                "{label}: メッセージに {needle} が無い: {m}"
            );
        }
        other => panic!("{label}: 制約違反になるべき: {other:?}"),
    }
}

fn core_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn has_period(body: &Value, kind: &str, key: &str) -> bool {
    body["periods"]
        .as_array()
        .is_some_and(|p| p.iter().any(|x| x["kind"] == kind && x["key"] == key))
}

fn keys_with(diff: &Value, status: &str) -> Vec<String> {
    let mut out: Vec<String> = diff["journals"]
        .as_array()
        .unwrap_or_else(|| panic!("journals がない: {diff}"))
        .iter()
        .filter(|j| j["status"] == status)
        .map(|j| j["journalKey"].as_str().expect("journalKey").to_string())
        .collect();
    out.sort();
    out
}

fn journal_with_key<'a>(diff: &'a Value, key: &str) -> &'a Value {
    diff["journals"]
        .as_array()
        .expect("journals")
        .iter()
        .find(|j| j["journalKey"] == key)
        .unwrap_or_else(|| panic!("仕訳 {key} が無い: {diff}"))
}

/// 仕訳 1 件の金額（借方合計）。形が違う場合は接続点としてここだけ直す。
fn journal_total(j: &Value) -> i64 {
    for k in ["debitTotal", "debit", "amount", "total"] {
        if let Some(n) = j.get(k).and_then(Value::as_i64) {
            return n;
        }
    }
    if let Some(lines) = j.get("lines").and_then(Value::as_array) {
        return lines
            .iter()
            .map(|l| {
                l.get("debit")
                    .and_then(Value::as_i64)
                    .or_else(|| l.get("debitAmount").and_then(Value::as_i64))
                    .unwrap_or(0)
            })
            .sum();
    }
    panic!("仕訳の金額を取り出せない: {j}");
}

fn assert_summary(diff: &Value, unexported: i64, changed: i64, removed: i64, exported: i64) {
    assert_eq!(
        diff["summary"],
        json!({"unexported": unexported, "changed": changed, "removed": removed, "exported": exported}),
        "{diff}"
    );
}

// ───────────────────────── Env ─────────────────────────

struct Env {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
    /// 直近に作成した銀行口座 id（明細一覧の取得に使う）。
    acct: i64,
}

/// SPEC §3 共通フィクスチャ F16。
struct F16 {
    c1: i64,
    c2: i64,
    o1: i64,
    a1: i64,
    a2: i64,
    a3: i64,
    v1: i64,
    s1: i64,
    e1: i64,
    e2: i64,
    e3: i64,
    d1: i64,
    d2: i64,
    w1: i64,
    w2: i64,
    w3: i64,
    w4: i64,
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
            acct: 0,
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
        let b = self.expect(method, path, body, status);
        assert_eq!(b["error"], code, "{method} {path}: {b}");
        b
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

    fn count(&self, table: &str) -> i64 {
        self.scalar(&format!("SELECT COUNT(*) FROM {table}"), [])
    }

    /// 未実装（テーブル無し）でも panic せず -1 とし、後続の主張で失敗させる。
    fn snapshot(&self) -> Vec<(&'static str, i64)> {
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

    fn audit_like(&self, entity_like: &str) -> i64 {
        self.scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type LIKE ?1",
            [entity_like],
        )
    }

    /// テーブル全行を決定的な文字列列として取る（内容比較用）。
    fn dump(&self, table: &str) -> Vec<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
        let n = stmt.column_count();
        stmt.query_map([], |r| {
            let mut cols = Vec::with_capacity(n);
            for i in 0..n {
                let v: rusqlite::types::Value = r.get(i)?;
                cols.push(format!("{v:?}"));
            }
            Ok(cols)
        })
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
    }

    /// 1 行を `skip` 列を除いて文字列化する。
    fn row_excluding(&self, table: &str, id: i64, skip: &str) -> Vec<String> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT * FROM {table} WHERE id=?1"))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
        let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        stmt.query_row([id], |r| {
            let mut out = Vec::new();
            for (i, name) in names.iter().enumerate() {
                if name == skip {
                    continue;
                }
                let v: rusqlite::types::Value = r.get(i)?;
                out.push(format!("{v:?}"));
            }
            Ok(out)
        })
        .unwrap_or_else(|e| panic!("{table}#{id}: {e}"))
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

    fn order(
        &mut self,
        no: &str,
        date: &str,
        customer: Option<i64>,
        total: i64,
        tax: i64,
        withholding: Option<i64>,
    ) -> i64 {
        let mut body = json!({
            "orderNo": no,
            "orderedAt": date,
            "customerId": customer,
            "channel": "direct",
            "subtotalTaxIncluded": total
        });
        if tax > 0 {
            body["taxAmount"] = json!(tax);
        }
        if let Some(w) = withholding {
            body["withholdingTax"] = json!(w);
        }
        self.expect("POST", "/api/sales", Some(body), 201)["id"]
            .as_i64()
            .expect("order id")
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

    /// 自動手数料経費つきの入金（CSV 取込相当）。接続点: `feeAmount`。
    fn pay_with_fee(&mut self, order_id: i64, date: &str, amount: i64, fee: i64) -> i64 {
        let body = json!({"orderId": order_id, "paidOn": date, "amount": amount, "feeAmount": fee});
        self.expect("POST", "/api/payments", Some(body), 201)["id"]
            .as_i64()
            .expect("payment id")
    }

    fn unpaid(&mut self, order_id: i64) -> i64 {
        self.get(&format!("/api/payments?orderId={order_id}"))["summary"]["unpaidAmount"]
            .as_i64()
            .expect("unpaidAmount")
    }

    /// 注文の返金・入金状態（`updatedAt` を除く）。
    fn order_state(&mut self, order_id: i64) -> (Value, Value) {
        let summary = self.get(&format!("/api/payments?orderId={order_id}"))["summary"].clone();
        let mut order = self.get(&format!("/api/sales/{order_id}"));
        if let Value::Object(m) = &mut order {
            m.remove("updatedAt");
        }
        (summary, order)
    }

    fn vendor(&mut self, name: &str, individual: bool) -> i64 {
        self.expect(
            "POST",
            "/api/vendors",
            Some(json!({"name": name, "isIndividual": individual, "withholdingRequired": individual})),
            201,
        )["id"]
            .as_i64()
            .expect("vendor id")
    }

    fn sub_body(
        no: &str,
        vendor: i64,
        ordered_on: &str,
        gross: i64,
        wh: i64,
        status: &str,
    ) -> Value {
        json!({
            "orderNo": no,
            "vendorId": vendor,
            "title": "デザイン制作",
            "orderedOn": ordered_on,
            "dueDate": "2026-11-30",
            "grossAmount": gross,
            "withholdingTax": wh,
            "status": status
        })
    }

    /// 外注（未払い状態）。接続点。
    fn subcontract(
        &mut self,
        no: &str,
        vendor: i64,
        ordered_on: &str,
        gross: i64,
        wh: i64,
        status: &str,
    ) -> i64 {
        let mut body = Self::sub_body(no, vendor, ordered_on, gross, wh, status);
        if matches!(status, "delivered" | "accepted") {
            // delivered / accepted は納品日が必須、accepted は検収日も必須。
            // いずれも発注日以降で、検収日は納品日以降（既存の発注検証に合わせる）。
            let delivered = if ordered_on > "2026-10-20" { ordered_on } else { "2026-10-20" };
            body["deliveredOn"] = json!(delivered);
            if status == "accepted" {
                let accepted = if ordered_on > "2026-10-25" { ordered_on } else { "2026-10-25" };
                body["acceptedOn"] = json!(accepted);
            }
        }
        self.expect("POST", "/api/subcontract-orders", Some(body), 201)["id"]
            .as_i64()
            .expect("subcontract id")
    }

    /// 支払済みの外注。接続点。
    fn paid_subcontract(
        &mut self,
        no: &str,
        vendor: i64,
        ordered_on: &str,
        paid_on: &str,
        gross: i64,
        wh: i64,
    ) -> i64 {
        let mut body = Self::sub_body(no, vendor, ordered_on, gross, wh, "paid");
        body["paidOn"] = json!(paid_on);
        body["obligationConfirmedOn"] = json!(paid_on);
        body["reportableReward"] = json!(gross);
        self.expect("POST", "/api/subcontract-orders", Some(body), 201)["id"]
            .as_i64()
            .expect("subcontract id")
    }

    fn sub_row(&self, id: i64) -> (String, Option<String>, Option<String>) {
        self.conn
            .query_row(
                "SELECT status, paid_on, payment_method FROM subcontractor_orders WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("subcontract row")
    }

    fn remitted_on(&self, id: i64) -> Option<String> {
        self.scalar(
            "SELECT withholding_remitted_on FROM subcontractor_orders WHERE id=?1",
            [id],
        )
    }

    /// 発行済み書類（支払調書）の状態にする。接続点。
    /// 外注の void 阻止は `shiharai_chosho_issued` か `issued_documents.subcontractor_order_id`
    /// で判定される。外注に紐づく書類を作る既存 API が無いため、既存の外注更新 API で
    /// 発行済みフラグを立てる（支払・金額・状態は変更しないので消込保護には触れない）。
    fn issue_document(&mut self, sub_id: i64) {
        self.expect(
            "PUT",
            &format!("/api/subcontract-orders/{sub_id}"),
            Some(json!({"shiharaiChoshoIssued": true})),
            200,
        );
    }

    /// 支払後に提案経由で経費が紐づいた状態にする。接続点。
    fn link_sub_expense(&mut self, sub_id: i64, date: &str, amount: i64) -> i64 {
        let e = self.expense(date, amount);
        self.conn
            .execute(
                "UPDATE subcontractor_orders SET expense_id=?1, expense_link_origin='proposal_linked'
                 WHERE id=?2",
                params![e, sub_id],
            )
            .expect("link subcontract expense");
        e
    }

    /// F16 を組み立てる（既存 API のみ使用。基準コミットでも動く）。
    fn f16(&mut self) -> F16 {
        let c1 = self.customer("山田商店");
        let c2 = self.customer("合成プラットフォーム顧客");
        let o1 = self.order("R-1001", "2026-10-05", Some(c1), 33_000, 3_000, None);
        let a1 = self.order("booth:A-2001", "2026-10-20", Some(c2), 33_000, 0, None);
        let a2 = self.order("booth:A-2002", "2026-10-25", Some(c2), 22_000, 0, None);
        let a3 = self.order("booth:A-2003", "2026-10-28", Some(c2), 11_000, 0, None);
        let v1 = self.vendor("合成デザイン工房", true);
        let s1 = self.subcontract("W16-S1", v1, "2026-10-01", 100_000, 10_210, "accepted");
        let e1 = self
            .expect(
                "POST",
                "/api/expenses",
                Some(json!({
                    "spentAt": "2026-10-03", "vendor": "さくら文具", "category": "通信費",
                    "amountTaxIncluded": 5_500, "paymentMethod": "credit_card"
                })),
                201,
            )["id"]
            .as_i64()
            .expect("e1");
        let e2 = self.expense("2026-10-12", 3_300);
        let e3 = self.expense("2026-10-20", 1_200);
        let body = json!({"name": "合成口座", "csvProfile": bank_profile()});
        self.acct = self.expect("POST", "/api/bank/accounts", Some(body), 201)["id"]
            .as_i64()
            .expect("account id");
        let d1 = self.deposit("2026-11-05", "IN-D1", 33_000);
        let d2 = self.deposit("2026-11-20", "IN-D2", 51_920);
        let w1 = self.withdrawal("2026-11-10", "OUT-W1", 10_000);
        let w2 = self.withdrawal("2026-11-28", "OUT-W2", 89_790);
        let w3 = self.withdrawal("2026-12-10", "OUT-W3", 10_210);
        let w4 = self.withdrawal("2026-11-15", "OUT-W4", 50_000);
        F16 {
            c1,
            c2,
            o1,
            a1,
            a2,
            a3,
            v1,
            s1,
            e1,
            e2,
            e3,
            d1,
            d2,
            w1,
            w2,
            w3,
            w4,
        }
    }

    // ------------------------------------------------------------ 銀行

    fn account(&mut self, name: &str) -> i64 {
        let body = json!({"name": name, "csvProfile": bank_profile()});
        self.acct = self.expect("POST", "/api/bank/accounts", Some(body), 201)["id"]
            .as_i64()
            .expect("account id");
        self.acct
    }

    fn import_body(content: &[u8]) -> Value {
        json!({"fileName": "synthetic-bank.csv", "contentBase64": STANDARD.encode(content)})
    }

    /// 1 ファイルとして取り込み、明細 id を行順で返す。
    fn txns(&mut self, rows: &[&str]) -> Vec<i64> {
        let text = bank_csv(rows);
        let path = format!("/api/bank/accounts/{}/import", self.acct);
        let result = self.expect("POST", &path, Some(Self::import_body(text.as_bytes())), 201);
        assert_eq!(result["inserted"], rows.len(), "{result}");
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id FROM bank_transactions WHERE source_file_sha256=?1 ORDER BY source_row_no",
            )
            .expect("prepare");
        stmt.query_map([sha256_hex(text.as_bytes())], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn deposit(&mut self, date: &str, desc: &str, amount: i64) -> i64 {
        self.txns(&[&format!("{date},{desc},{amount},,")])[0]
    }

    fn withdrawal(&mut self, date: &str, desc: &str, amount: i64) -> i64 {
        self.txns(&[&format!("{date},{desc},,{amount},")])[0]
    }

    fn txn_item(&mut self, txn: i64) -> Value {
        let list = self.get(&format!(
            "/api/bank/transactions?accountId={}&limit=500",
            self.acct
        ));
        list["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items がない: {list}"))
            .iter()
            .find(|i| i["id"] == txn)
            .unwrap_or_else(|| panic!("明細 {txn} がない: {list}"))
            .clone()
    }

    fn match_status(&mut self, txn: i64) -> String {
        self.txn_item(txn)["matchStatus"]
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

    /// 除外解除。接続点。
    fn include(&mut self, txn: i64) {
        self.expect(
            "POST",
            &format!("/api/bank/transactions/{txn}/include"),
            Some(json!({"reason": "other", "note": "戻し"})),
            200,
        );
    }

    fn sha_of_txn(&self, txn: i64) -> String {
        self.scalar(
            "SELECT source_file_sha256 FROM bank_transactions WHERE id=?1",
            [txn],
        )
    }

    fn candidates(&mut self, txn: i64) -> Value {
        self.get(&format!("/api/bank/transactions/{txn}/candidates"))
    }

    // ------------------------------------------------------------ in 側消込

    fn stage(&mut self, txn: i64, lines: &[Value]) -> (i64, String) {
        let body = json!({"bankTransactionId": txn, "lines": lines});
        let r = self.call("POST", "/api/bank/reconciliations", Some(body));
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

    fn confirm_in(&mut self, id: i64, digest: &str) -> Value {
        self.expect(
            "POST",
            "/api/bank/reconciliations/confirm",
            Some(Self::confirm_body(&[(id, digest)])),
            200,
        )
    }

    /// in 側の確定が 409 `reconciliation_confirm_failed` で DB 不変であること。
    fn confirm_in_fails(&mut self, body: Value, code: &str) -> Value {
        let before = self.snapshot();
        let r = self.call("POST", "/api/bank/reconciliations/confirm", Some(body));
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(r.body["error"], "reconciliation_confirm_failed", "{}", r.body);
        assert_eq!(r.body["failures"][0]["code"], code, "{}", r.body);
        assert_eq!(self.snapshot(), before, "{code}: DB が変化した");
        r.body
    }

    fn void_body() -> Value {
        json!({"confirm": true, "reason": "誤消込"})
    }

    // ------------------------------------------------------------ out 側消込

    fn wd_stage_call(&mut self, txn: i64, lines: &[Value]) -> ApiResponse {
        let body = json!({"bankTransactionId": txn, "lines": lines});
        self.call("POST", "/api/bank/withdrawal-reconciliations", Some(body))
    }

    fn wd_stage_body(&mut self, txn: i64, lines: &[Value]) -> Value {
        let r = self.wd_stage_call(txn, lines);
        assert_eq!(r.status, 201, "wd stage: {}", r.body);
        r.body
    }

    fn wd_stage(&mut self, txn: i64, lines: &[Value]) -> (i64, String) {
        let b = self.wd_stage_body(txn, lines);
        (
            b["id"].as_i64().expect("id"),
            b["digest"].as_str().expect("digest").to_string(),
        )
    }

    fn wd_path(id: i64) -> String {
        format!("/api/bank/withdrawal-reconciliations/{id}")
    }

    fn wd_restage(&mut self, id: i64, txn: i64, lines: &[Value]) -> Value {
        let body = json!({"bankTransactionId": txn, "lines": lines});
        self.expect("PUT", &Self::wd_path(id), Some(body), 200)
    }

    fn wd_confirm_call(&mut self, body: Value) -> ApiResponse {
        self.call(
            "POST",
            "/api/bank/withdrawal-reconciliations/confirm",
            Some(body),
        )
    }

    fn wd_confirm(&mut self, id: i64, digest: &str) -> Value {
        let r = self.wd_confirm_call(Self::confirm_body(&[(id, digest)]));
        assert_eq!(r.status, 200, "wd confirm: {}", r.body);
        assert_eq!(r.body["items"][0]["status"], "confirmed", "{}", r.body);
        r.body
    }

    fn wd_settle(&mut self, txn: i64, lines: &[Value]) -> i64 {
        let (id, digest) = self.wd_stage(txn, lines);
        self.wd_confirm(id, &digest);
        id
    }

    /// 出金確定が 409 で DB 不変、`failures` に (id, code) があること。
    fn wd_confirm_fails(&mut self, body: Value, id: i64, code: &str) -> Value {
        let before = self.snapshot();
        let r = self.wd_confirm_call(body);
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(r.body["error"], "reconciliation_confirm_failed", "{}", r.body);
        let found = r.body["failures"]
            .as_array()
            .expect("failures")
            .iter()
            .any(|x| x["id"] == id && x["code"] == code);
        assert!(found, "failures に ({id},{code}) が無い: {}", r.body);
        assert_eq!(self.snapshot(), before, "{code}: DB が変化した");
        r.body
    }

    fn wd_void(&mut self, id: i64) {
        self.expect(
            "POST",
            &format!("{}/void", Self::wd_path(id)),
            Some(Self::void_body()),
            200,
        );
    }

    fn wd_discard(&mut self, id: i64) -> Value {
        self.expect(
            "POST",
            &format!("{}/discard", Self::wd_path(id)),
            Some(json!({})),
            200,
        )
    }

    fn recon_status(&self, id: i64) -> String {
        self.scalar("SELECT status FROM reconciliations WHERE id=?1", [id])
    }

    fn wd_candidates(&mut self, txn: i64) -> Value {
        self.get(&format!("/api/bank/withdrawals/{txn}/candidates"))
    }

    fn alloc_active(&self, recon: i64) -> i64 {
        self.scalar(
            "SELECT COUNT(*) FROM withdrawal_allocations WHERE reconciliation_id=?1 AND active=1",
            [recon],
        )
    }

    fn rule(&mut self, body: Value) -> i64 {
        self.expect("POST", "/api/bank/rules", Some(body), 201)["id"]
            .as_i64()
            .expect("rule id")
    }

    fn rule_rejected(&mut self, body: Value) {
        self.reject("POST", "/api/bank/rules", Some(body), 400, "invalid_classification_rule");
    }

    // ------------------------------------------------------------ 精算バッチ

    fn payout_stage_call(&mut self, body: Value) -> ApiResponse {
        self.call("POST", "/api/platform-payouts", Some(body))
    }

    fn payout_ok(&mut self, body: Value) -> (i64, String, Value) {
        let r = self.payout_stage_call(body);
        assert_eq!(r.status, 201, "payout stage: {}", r.body);
        (
            r.body["id"].as_i64().expect("id"),
            r.body["digest"].as_str().expect("digest").to_string(),
            r.body,
        )
    }

    fn payout_path(id: i64) -> String {
        format!("/api/platform-payouts/{id}")
    }

    fn payout_confirm_body(digest: &str) -> Value {
        json!({"confirm": true, "stageDigest": digest})
    }

    fn payout_confirm(&mut self, id: i64, digest: &str) -> Value {
        self.expect(
            "POST",
            &format!("{}/confirm", Self::payout_path(id)),
            Some(Self::payout_confirm_body(digest)),
            200,
        )
    }

    fn payout_confirm_fails(&mut self, id: i64, digest: &str, code: &str) -> Value {
        let before = self.snapshot();
        let r = self.call(
            "POST",
            &format!("{}/confirm", Self::payout_path(id)),
            Some(Self::payout_confirm_body(digest)),
        );
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(r.body["error"], "payout_confirm_failed", "{}", r.body);
        assert!(
            failure_codes(&r.body).iter().any(|c| c == code),
            "failures に {code} が無い: {}",
            r.body
        );
        assert_eq!(self.snapshot(), before, "{code}: DB が変化した");
        r.body
    }

    fn payout_discard(&mut self, id: i64) -> Value {
        self.expect(
            "POST",
            &format!("{}/discard", Self::payout_path(id)),
            Some(json!({})),
            200,
        )
    }

    fn payout_void(&mut self, id: i64) -> Value {
        self.expect(
            "POST",
            &format!("{}/void", Self::payout_path(id)),
            Some(json!({"confirm": true, "reason": "精算書誤り"})),
            200,
        )
    }

    // ------------------------------------------------------------ 締め

    fn close_path(key: &str) -> String {
        format!("/api/closing/periods/{key}/close")
    }

    fn close(&mut self, key: &str, mode: &str) -> Value {
        self.expect(
            "POST",
            &Self::close_path(key),
            Some(json!({"confirm": true, "mode": mode})),
            200,
        )
    }

    fn soft(&mut self, key: &str) -> Value {
        self.close(key, "soft")
    }

    fn lock(&mut self, key: &str) -> Value {
        self.close(key, "hard")
    }

    /// override で再開された月を、もう一度仮締めに戻す（既に仮締めなら何もしない）。
    fn ensure_soft(&mut self, key: &str) {
        let r = self.call(
            "POST",
            &Self::close_path(key),
            Some(json!({"confirm": true, "mode": "soft"})),
        );
        assert!(
            r.status == 200 || (r.status == 409 && r.body["error"] == "period_already_closed"),
            "{}",
            r.body
        );
    }

    fn override_audits(&self) -> i64 {
        self.audit_count("period_closure", "override")
    }

    fn soft_blocked(&mut self, method: &str, path: &str, body: Value, month: &str) -> Value {
        let out = self.reject(method, path, Some(body), 409, "period_soft_closed");
        assert_eq!(out["overrideRequired"], true, "{out}");
        assert!(has_period(&out, "month", month), "{out}");
        out
    }

    fn periods(&mut self, year: i32) -> Value {
        self.get(&format!("/api/closing/periods?year={year}"))
    }

    fn month_counts(&mut self, year: i32, month: usize) -> Value {
        let p = self.periods(year);
        p["months"][month - 1]["counts"].clone()
    }

    // ------------------------------------------------------------ 仕訳差分

    fn diff(&mut self, from: &str, to: &str) -> Value {
        self.get(&format!(
            "/api/accounting-export/diff?format=standard_journal&from={from}&to={to}"
        ))
    }

    fn batch(&mut self, from: &str, to: &str) -> Value {
        let digest = self.diff(from, to)["digest"]
            .as_str()
            .expect("digest")
            .to_string();
        let body = json!({
            "format": "standard_journal", "from": from, "to": to,
            "mode": "full", "digest": digest, "confirm": true
        });
        self.expect("POST", "/api/accounting-export/batches", Some(body), 201)
    }

    fn agenda_has_withholding_alert(&mut self) -> bool {
        self.get("/api/agenda")
            .to_string()
            .contains("subcontract_withholding")
    }
}

// ================================================================ 1. スキーマ

#[test]
fn w16_migration_0023_registered_as_23rd_with_new_tables_and_columns() {
    let mut env = Env::new();
    assert_eq!(MIGRATION_COUNT, 23);
    let total: i64 = env.scalar("SELECT COUNT(*) FROM schema_migrations", []);
    assert_eq!(total, 23);
    let last: String = env.scalar(
        "SELECT name FROM schema_migrations ORDER BY name DESC LIMIT 1",
        [],
    );
    assert!(last.starts_with("0023"), "{last}");
    assert_eq!(env.get("/api/health")["migrations"], 23);

    for table in [
        "withdrawal_allocations",
        "platform_payout_batches",
        "platform_payout_lines",
    ] {
        let found: i64 = env.scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [table],
        );
        assert_eq!(found, 1, "{table}");
    }
    let payout_col: i64 = env.scalar(
        "SELECT COUNT(*) FROM pragma_table_info('reconciliations') WHERE name='payout_batch_id'",
        [],
    );
    assert_eq!(payout_col, 1);
    for col in [
        "vendor_id",
        "expense_category",
        "invoice_status",
        "tax_rate_bps",
        "withdrawal_kind",
    ] {
        let found: i64 = env.scalar(
            "SELECT COUNT(*) FROM pragma_table_info('classification_rules') WHERE name=?1",
            [col],
        );
        assert_eq!(found, 1, "classification_rules.{col}");
    }

    let c1 = env.customer("山田商店");
    env.rule(json!({
        "name": "顧客 YAMADA", "pattern": "YAMADA", "action": "customer", "customerId": c1
    }));
    let all_null: i64 = env.scalar(
        "SELECT COUNT(*) FROM classification_rules WHERE vendor_id IS NULL AND expense_category IS NULL
           AND invoice_status IS NULL AND tax_rate_bps IS NULL AND withdrawal_kind IS NULL",
        [],
    );
    assert_eq!(all_null, env.count("classification_rules"));
    assert_eq!(all_null, 1);

    // 旧 Node マイグレーションは 16 本のまま凍結、0023 は crates 側にのみ存在する。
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
    assert!(core_path("migrations/0023_outbound_reconciliation_and_payouts.sql").is_file());

    // 再 bootstrap が成功し、マイグレーション数は変わらない。
    let again = bootstrap(&env.ctx.db_file, true).expect("re-bootstrap");
    let n: i64 = again
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
        .expect("count");
    assert_eq!(n, 23);
}

#[test]
fn w16_schema_guards_reject_invalid_rows_via_raw_sql() {
    let mut env = Env::new();
    let e1 = env.expense("2026-10-03", 5_500);
    let c = &env.conn;
    c.execute("INSERT INTO bank_accounts(id,name) VALUES(1,'合成口座')", [])
        .expect("account");
    let tx = |id: i64, dir: &str, amount: i64| {
        c.execute(
            "INSERT INTO bank_transactions(id,bank_account_id,booked_on,direction,amount,description,
               description_norm,source_file_sha256,source_file_name,source_row_no,dedupe_key)
             VALUES(?1,1,'2026-11-10',?2,?3,'x','X',?4,'a.csv',?1,?5)",
            params![id, dir, amount, "a".repeat(64), format!("{id:064}")],
        )
    };
    tx(1, "in", 1_000).expect("in txn");
    tx(2, "out", 1_000).expect("out txn");
    tx(3, "out", 2_000).expect("out txn 2");
    tx(4, "out", 3_000).expect("out txn 3");

    let rc = |kind: &str, txn: i64, batch: Option<i64>| {
        c.execute(
            "INSERT INTO reconciliations(source_kind,bank_transaction_id,payout_batch_id,stage_digest)
             VALUES(?1,?2,?3,?4)",
            params![kind, txn, batch, "b".repeat(64)],
        )
    };
    rc("bank_withdrawal", 2, None).expect("valid withdrawal reconciliation");
    let r1 = c.last_insert_rowid();
    assert_abort(rc("bank_withdrawal", 1, None), "in 明細への bank_withdrawal", "reconciliation_kind_mismatch");
    assert_abort(rc("platform_payout", 1, None), "payout_batch_id 無しの platform_payout", "reconciliation_kind_mismatch");
    assert_abort(rc("bogus", 3, None), "未知の source_kind", "reconciliation_source_kind_invalid");
    assert_abort(
        c.execute(
            "UPDATE reconciliations SET source_kind='bank_transaction' WHERE id=?1",
            [r1],
        ),
        "source_kind の UPDATE",
        "reconciliation_identity_immutable",
    );

    let al = |rec: i64, line: i64, kind: &str, amount: i64, exp: Option<i64>, active: i64| {
        c.execute(
            "INSERT INTO withdrawal_allocations(reconciliation_id,line_no,kind,amount,expense_id,active)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![rec, line, kind, amount, exp, active],
        )
    };
    al(r1, 1, "expense", 5_500, Some(e1), 1).expect("valid allocation");
    assert_abort(al(r1, 2, "bogus", 100, None, 1), "不正 kind の充当行", "");
    assert_abort(al(r1, 3, "expense", 100, None, 1), "expense_id 無しの expense 行", "");

    rc("bank_withdrawal", 3, None).expect("second reconciliation");
    let r2 = c.last_insert_rowid();
    assert_abort(
        al(r2, 1, "expense", 5_500, Some(e1), 1),
        "同一経費への 2 本目の有効充当",
        "UNIQUE",
    );
    al(r2, 1, "expense", 5_500, Some(e1), 0).expect("非有効の充当は重複可");

    let batch = |ref_: &str, gross: i64, fee: i64, payout: i64, sha: &str| {
        c.execute(
            "INSERT INTO platform_payout_batches(platform_key,statement_ref,period_start,period_end,
               gross_total,fee_total,refund_total,withholding_total,payout_amount,content_sha256,stage_digest)
             VALUES('booth',?1,'2026-10-01','2026-10-31',?2,?3,0,0,?4,?5,?6)",
            params![ref_, gross, fee, payout, sha.repeat(64), "d".repeat(64)],
        )
    };
    batch("bad", 100, 10, 80, "1").expect("不均衡でも staged は保存できる");
    let bad = c.last_insert_rowid();
    let confirm = |id: i64, bank: i64| {
        c.execute(
            "UPDATE platform_payout_batches SET status='confirmed', confirmed_at='2026-11-10T00:00:00Z',
               paid_on='2026-11-10', bank_transaction_id=?2 WHERE id=?1",
            params![id, bank],
        )
    };
    assert_abort(confirm(bad, 1), "不均衡バッチの confirmed", "payout_identity_mismatch");

    batch("ok", 100, 10, 90, "2").expect("balanced batch");
    let ok = c.last_insert_rowid();
    confirm(ok, 1).expect("均衡バッチは confirmed にできる");

    batch("huge", 1_000_000_000_000_000, 0, 1_000_000_000_000_000, "3").expect("huge staged");
    let huge = c.last_insert_rowid();
    assert_abort(confirm(huge, 4), "上限超過バッチの confirmed", "payout_amount_out_of_range");
}

#[test]
fn w16_bank_transaction_core_columns_immutable_memo_and_exclusion_editable() {
    let mut env = Env::new();
    let f = env.f16();
    let fingerprint = |env: &Env, txn: i64| -> String {
        env.scalar(
            "SELECT quote(bank_account_id)||'|'||quote(booked_on)||'|'||quote(direction)||'|'||quote(amount)
               ||'|'||quote(description)||'|'||quote(description_norm)||'|'||quote(balance_after)
               ||'|'||quote(source_file_sha256)||'|'||quote(source_file_name)||'|'||quote(source_row_no)
               ||'|'||quote(dedupe_key) FROM bank_transactions WHERE id=?1",
            [txn],
        )
    };
    let before = fingerprint(&env, f.w1);

    let id = env.wd_settle(f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)]);
    assert_eq!(fingerprint(&env, f.w1), before);
    env.wd_void(id);
    assert_eq!(fingerprint(&env, f.w1), before, "stage→confirm→void の後も 11 列は不変");

    assert_abort(
        env.conn.execute(
            "UPDATE bank_transactions SET amount=amount+1 WHERE id=?1",
            [f.w1],
        ),
        "amount の UPDATE",
        "bank_transaction_immutable",
    );
    assert_abort(
        env.conn.execute(
            "UPDATE bank_transactions SET booked_on='2026-11-11' WHERE id=?1",
            [f.w1],
        ),
        "booked_on の UPDATE",
        "bank_transaction_immutable",
    );
    assert_eq!(fingerprint(&env, f.w1), before);

    env.expect(
        "PUT",
        &format!("/api/bank/transactions/{}", f.w1),
        Some(json!({"memo": "確認済み"})),
        200,
    );
    let memo: String = env.scalar("SELECT memo FROM bank_transactions WHERE id=?1", [f.w1]);
    assert_eq!(memo, "確認済み");
    env.exclude(f.w4);
    let excluded: bool = env.scalar(
        "SELECT excluded_at IS NOT NULL FROM bank_transactions WHERE id=?1",
        [f.w4],
    );
    assert!(excluded);
    env.include(f.w4);
    let excluded: bool = env.scalar(
        "SELECT excluded_at IS NOT NULL FROM bank_transactions WHERE id=?1",
        [f.w4],
    );
    assert!(!excluded);
    assert_eq!(fingerprint(&env, f.w1), before);
}

// ================================================================ 2. in 側互換

#[test]
fn w16_inbound_stage_digest_matches_pre_wave16_golden() {
    let mut env = Env::new();
    let f = env.f16();
    let (id, digest) = env.stage(f.d1, &[receipt(f.o1, 33_000)]);
    assert!(
        is_hex64(GOLDEN_INBOUND_STAGE_DIGEST),
        "基準コミット 206d670 で採取した digest を GOLDEN_INBOUND_STAGE_DIGEST に固定すること"
    );
    assert_eq!(digest, GOLDEN_INBOUND_STAGE_DIGEST, "in 側 digest が基準コミットと一致しない");

    // 同じ DB に出金消込・精算バッチ・新ルールを作る。
    env.wd_stage(f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)]);
    env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    env.rule(json!({
        "name": "経費提案", "pattern": "ACME", "action": "expense_proposal",
        "direction": "out", "expenseCategory": "通信費"
    }));

    let got = env.get(&format!("/api/bank/reconciliations/{id}"));
    assert_eq!(got["digest"], digest, "新機能追加後も in 側 digest は不変");
    let r = env.confirm_in(id, &digest);
    assert_eq!(r["confirmed"][0]["id"], id, "{r}");
}

#[test]
fn w16_inbound_endpoints_still_reject_withdrawals_as_not_deposit() {
    let mut env = Env::new();
    let f = env.f16();
    env.reject(
        "POST",
        "/api/bank/reconciliations",
        Some(json!({"bankTransactionId": f.w1, "lines": [receipt(f.o1, 1_000)]})),
        400,
        "not_deposit",
    );
    env.reject(
        "GET",
        &format!("/api/bank/transactions/{}/candidates", f.w1),
        None,
        400,
        "not_deposit",
    );
    let before = env.snapshot();
    let r = env.expect(
        "POST",
        "/api/bank/reconciliations/stage-suggested",
        Some(json!({"transactionIds": [f.w1]})),
        200,
    );
    let skipped = r["skipped"].as_array().expect("skipped");
    assert!(
        skipped
            .iter()
            .any(|s| s["transactionId"] == f.w1 && s["code"] == "not_deposit"),
        "{r}"
    );
    assert_eq!(env.snapshot(), before);
}

#[test]
fn w16_inbound_reconciliation_api_excludes_and_refuses_other_kinds() {
    let mut env = Env::new();
    let f = env.f16();
    let (in_id, in_digest) = env.stage(f.d1, &[receipt(f.o1, 33_000)]);
    let out_id = env.wd_stage(f.w1, &[exp_line(f.e1, 5_500)]).0;
    let (bid, bdigest, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    let pay_recon = env.payout_confirm(bid, &bdigest)["reconciliationId"]
        .as_i64()
        .expect("reconciliationId");

    let list = items_of(&env.get("/api/bank/reconciliations"));
    let ids: Vec<i64> = list.iter().map(|x| x["id"].as_i64().expect("id")).collect();
    assert!(ids.contains(&in_id), "{ids:?}");
    assert!(!ids.contains(&out_id) && !ids.contains(&pay_recon), "{ids:?}");
    for other in [out_id, pay_recon] {
        env.reject("GET", &format!("/api/bank/reconciliations/{other}"), None, 404, "not_found");
        env.reject(
            "PUT",
            &format!("/api/bank/reconciliations/{other}"),
            Some(json!({"bankTransactionId": f.d1, "lines": [receipt(f.o1, 33_000)]})),
            409,
            "reconciliation_kind_mismatch",
        );
        env.reject(
            "POST",
            &format!("/api/bank/reconciliations/{other}/discard"),
            Some(json!({})),
            409,
            "reconciliation_kind_mismatch",
        );
        env.reject(
            "POST",
            &format!("/api/bank/reconciliations/{other}/void"),
            Some(Env::void_body()),
            409,
            "reconciliation_kind_mismatch",
        );
        env.confirm_in_fails(
            Env::confirm_body(&[(other, &"0".repeat(64))]),
            "reconciliation_kind_mismatch",
        );
    }

    let r = env.confirm_in(in_id, &in_digest);
    assert_eq!(r["confirmed"][0]["id"], in_id, "{r}");
    env.expect(
        "POST",
        &format!("/api/bank/reconciliations/{in_id}/void"),
        Some(Env::void_body()),
        200,
    );
    assert_eq!(env.recon_status(in_id), "voided");
}

// ================================================================ 3. 出金消込 stage / restage / discard

#[test]
fn w16_out_stage_splits_one_withdrawal_across_multiple_expenses() {
    let mut env = Env::new();
    let f = env.f16();
    let cand = env.wd_candidates(f.w1);
    let ids: Vec<i64> = cand["expenses"]
        .as_array()
        .expect("expenses")
        .iter()
        .map(|e| e["id"].as_i64().expect("id"))
        .collect();
    for e in [f.e1, f.e2, f.e3] {
        assert!(ids.contains(&e), "候補に経費 {e} が無い: {cand}");
    }

    let b = env.wd_stage_body(
        f.w1,
        &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)],
    );
    assert_eq!(b["sourceKind"], "bank_withdrawal", "{b}");
    assert_eq!(b["status"], "staged");
    assert_eq!(b["origin"], "manual");
    assert_eq!(b["balanced"], true, "{b}");
    assert_eq!(b["transactionAmount"], 10_000);
    assert_eq!(b["allocatedAmount"], 10_000);
    assert_eq!(b["unallocatedAmount"], 0);
    assert!(is_hex64(b["digest"].as_str().expect("digest")), "{b}");
    assert_eq!(b["lines"].as_array().expect("lines").len(), 3);
    assert_eq!(env.match_status(f.w1), "staged");
    assert_eq!(env.audit_count("reconciliation", "stage"), 1);

    let after = env.wd_candidates(f.w1);
    let ids_after: Vec<i64> = after["expenses"]
        .as_array()
        .expect("expenses")
        .iter()
        .map(|e| e["id"].as_i64().expect("id"))
        .collect();
    for e in [f.e1, f.e2, f.e3] {
        assert!(!ids_after.contains(&e), "stage 後も候補に経費 {e} が残る");
    }

    // 2 行だけの stage は許可され、未配分が残る。
    let e4 = env.expense("2026-10-14", 5_500);
    let e5 = env.expense("2026-10-15", 3_300);
    let w5 = env.withdrawal("2026-11-12", "OUT-W5", 10_000);
    let two = env.wd_stage_body(w5, &[exp_line(e4, 5_500), exp_line(e5, 3_300)]);
    assert_eq!(two["balanced"], false, "{two}");
    assert_eq!(two["allocatedAmount"], 8_800);
    assert_eq!(two["unallocatedAmount"], 1_200);
    assert_eq!(env.audit_count("reconciliation", "stage"), 2);
}

#[test]
fn w16_out_stage_rejects_invalid_transaction_and_expense_lines_without_db_change() {
    let mut env = Env::new();
    let f = env.f16();
    let path = "/api/bank/withdrawal-reconciliations";
    let stage_body = |txn: i64, lines: Vec<Value>| Some(json!({"bankTransactionId": txn, "lines": lines}));

    env.reject("POST", path, stage_body(f.d1, vec![plain_line("owner_draw", 1_000)]), 400, "not_withdrawal");

    let wx = env.withdrawal("2026-11-14", "OUT-WX", 1_000);
    env.exclude(wx);
    env.reject("POST", path, stage_body(wx, vec![plain_line("owner_draw", 1_000)]), 409, "bank_transaction_excluded");

    env.reject("POST", path, stage_body(f.w1, vec![plain_line("bogus", 1_000)]), 400, "unsupported_allocation_kind");
    env.reject("POST", path, stage_body(f.w1, vec![exp_line(f.e1, 0)]), 400, "allocation_amount_invalid");
    env.reject(
        "POST",
        path,
        stage_body(f.w1, vec![json!({"kind": "owner_draw", "expenseId": f.e1, "amount": 1_000})]),
        400,
        "allocation_target_invalid",
    );
    env.reject(
        "POST",
        path,
        stage_body(f.w1, vec![plain_line("owner_draw", 6_000), plain_line("transfer", 5_000)]),
        409,
        "allocation_exceeds_transaction",
    );
    env.reject(
        "POST",
        path,
        stage_body(f.w4, vec![exp_line(f.e1, 5_500), exp_line(f.e1, 5_500)]),
        409,
        "allocation_duplicate_target",
    );
    env.reject("POST", path, stage_body(f.w1, vec![exp_line(999_999, 1_000)]), 409, "allocation_expense_not_found");
    env.reject("POST", path, stage_body(f.w1, vec![exp_line(f.e1, 5_000)]), 409, "allocation_amount_mismatch");

    // 使用中の明細 / 経費。
    let w5 = env.withdrawal("2026-11-12", "OUT-W5", 3_300);
    env.wd_stage(w5, &[exp_line(f.e2, 3_300)]);
    env.reject("POST", path, stage_body(w5, vec![plain_line("owner_draw", 3_300)]), 409, "bank_transaction_in_use");
    let w6 = env.withdrawal("2026-11-13", "OUT-W6", 3_300);
    env.reject("POST", path, stage_body(w6, vec![exp_line(f.e2, 3_300)]), 409, "expense_already_allocated");

    // 入金の自動手数料経費は充当できない。
    env.pay_with_fee(f.o1, "2026-10-10", 33_000, 500);
    let fee_exp: i64 = env.scalar(
        "SELECT fee_expense_id FROM payment_records WHERE fee_expense_id IS NOT NULL LIMIT 1",
        [],
    );
    let fee_amount: i64 = env.scalar("SELECT amount_tax_included FROM expenses WHERE id=?1", [fee_exp]);
    env.reject("POST", path, stage_body(f.w4, vec![exp_line(fee_exp, fee_amount)]), 409, "expense_not_allocatable");
}

#[test]
fn w16_out_stage_rejects_invalid_subcontract_and_tax_lines_without_db_change() {
    let mut env = Env::new();
    let f = env.f16();
    let path = "/api/bank/withdrawal-reconciliations";
    let stage_body = |txn: i64, lines: Vec<Value>| Some(json!({"bankTransactionId": txn, "lines": lines}));

    // 受注が未払いのうちは源泉納付できない。
    env.reject("POST", path, stage_body(f.w3, vec![remit_line(f.s1, 10_210)]), 409, "subcontract_withholding_not_remittable");

    let draft = env.subcontract("W16-S2", f.v1, "2026-10-02", 100_000, 10_210, "draft");
    let cancelled = env.subcontract("W16-S3", f.v1, "2026-10-02", 100_000, 10_210, "cancelled");
    for sub in [draft, cancelled] {
        env.reject("POST", path, stage_body(f.w2, vec![sub_pay_line(sub, 89_790)]), 409, "subcontract_not_payable");
    }

    let paid_old = env.paid_subcontract("W16-S4", f.v1, "2026-10-01", "2026-10-20", 100_000, 10_210);
    env.reject("POST", path, stage_body(f.w2, vec![sub_pay_line(paid_old, 89_790)]), 409, "subcontract_already_paid");

    env.reject("POST", path, stage_body(f.w2, vec![sub_pay_line(f.s1, 89_000)]), 409, "allocation_amount_mismatch");
    let remit_target = env.paid_subcontract("W16-S5", f.v1, "2026-10-01", "2026-10-20", 100_000, 10_210);
    env.reject("POST", path, stage_body(f.w3, vec![remit_line(remit_target, 5_000)]), 409, "allocation_amount_mismatch");

    let early = env.withdrawal("2026-09-20", "OUT-EARLY", 89_790);
    env.reject("POST", path, stage_body(early, vec![sub_pay_line(f.s1, 89_790)]), 409, "subcontract_paid_before_ordered");

    env.reject("POST", path, stage_body(f.w3, vec![plain_line("tax_remittance", 10_210)]), 400, "allocation_note_required");

    // 他の有効な出金消込で使用中の外注。
    env.wd_stage(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    let w2b = env.withdrawal("2026-11-29", "OUT-W2B", 89_790);
    env.reject("POST", path, stage_body(w2b, vec![sub_pay_line(f.s1, 89_790)]), 409, "subcontract_already_allocated");
}

#[test]
fn w16_out_restage_replaces_lines_and_discard_releases_links() {
    let mut env = Env::new();
    let f = env.f16();
    let (id, old_digest) = env.wd_stage(
        f.w1,
        &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)],
    );
    let deletes_before = env.audit_count("withdrawal_allocation", "delete");

    let re = env.wd_restage(id, f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300)]);
    assert_ne!(re["digest"], json!(old_digest), "restage で digest が変わる: {re}");
    assert_eq!(re["lines"].as_array().expect("lines").len(), 2);
    assert!(
        env.audit_count("withdrawal_allocation", "delete") >= deletes_before + 3,
        "旧行の削除監査が無い"
    );
    assert_eq!(env.alloc_active(id), 2);

    // 外した経費は別の出金へ stage できる。
    let w5 = env.withdrawal("2026-11-12", "OUT-W5", 1_200);
    let (w5_recon, w5_digest) = env.wd_stage(w5, &[exp_line(f.e3, 1_200)]);

    // discard で行は非有効、明細は未消込、同じ経費で再 stage できる。
    let d = env.wd_discard(id);
    assert_eq!(d["status"], "discarded", "{d}");
    assert_eq!(env.recon_status(id), "discarded");
    assert_eq!(env.alloc_active(id), 0);
    assert_eq!(env.match_status(f.w1), "unmatched");
    env.wd_stage(f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300)]);

    // confirmed の discard は拒否。
    env.wd_confirm(w5_recon, &w5_digest);
    env.reject(
        "POST",
        &format!("{}/discard", Env::wd_path(w5_recon)),
        Some(json!({})),
        409,
        "reconciliation_not_staged",
    );
}

// ================================================================ 4. 出金消込 confirm / void

#[test]
fn w16_out_confirm_rejects_sum_mismatch_and_stale_digest_keeping_staged() {
    let mut env = Env::new();
    let f = env.f16();

    // 合計不一致。
    let (unbal, unbal_digest) = env.wd_stage(f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300)]);
    env.wd_confirm_fails(
        Env::confirm_body(&[(unbal, &unbal_digest)]),
        unbal,
        "allocation_sum_mismatch",
    );
    assert_eq!(env.recon_status(unbal), "staged");

    // confirm 無し / digest 空は 400。
    env.reject(
        "POST",
        "/api/bank/withdrawal-reconciliations/confirm",
        Some(json!({"items": [{"id": unbal, "digest": unbal_digest}]})),
        400,
        "reconciliation_confirmation_required",
    );
    env.reject(
        "POST",
        "/api/bank/withdrawal-reconciliations/confirm",
        Some(json!({"confirm": true, "items": [{"id": unbal, "digest": ""}]})),
        400,
        "reconciliation_confirmation_required",
    );

    // restage 後に旧 digest で確定すると stale。
    let re = env.wd_restage(unbal, f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)]);
    let new_digest = re["digest"].as_str().expect("digest").to_string();
    env.wd_confirm_fails(
        Env::confirm_body(&[(unbal, &unbal_digest)]),
        unbal,
        "reconciliation_stale",
    );

    // 2 件中 1 件が失敗なら 2 件とも staged のまま。
    let e4 = env.expense("2026-10-14", 5_500);
    let (second, second_digest) = env.wd_stage(f.w4, &[exp_line(e4, 5_500)]);
    env.wd_confirm_fails(
        Env::confirm_body(&[(unbal, &new_digest), (second, &second_digest)]),
        second,
        "allocation_sum_mismatch",
    );
    assert_eq!(env.recon_status(unbal), "staged");
    assert_eq!(env.recon_status(second), "staged");

    // stage 後に経費金額を変えると stale（e4 は `second` で staged 中のため別経費を使う）。
    let e5 = env.expense("2026-10-14", 5_000);
    let lone = env.withdrawal("2026-11-16", "OUT-LONE", 5_000);
    let (lone_id, lone_digest) = env.wd_stage(lone, &[exp_line(e5, 5_000)]);
    env.expect(
        "PUT",
        &format!("/api/expenses/{e5}"),
        Some(Env::expense_body("2026-10-14", 4_800)),
        200,
    );
    env.wd_confirm_fails(
        Env::confirm_body(&[(lone_id, &lone_digest)]),
        lone_id,
        "reconciliation_stale",
    );
}

#[test]
fn w16_out_confirm_links_expenses_without_creating_or_mutating_them() {
    let mut env = Env::new();
    let f = env.f16();
    env.batch("2026-10-01", "2026-10-31");
    let baseline = env.diff("2026-10-01", "2026-10-31");
    let exported_keys = keys_with(&baseline, "exported");
    assert!(!exported_keys.is_empty(), "出力済みの仕訳が無い: {baseline}");
    let summary_before = baseline["summary"].clone();

    let expenses_before = env.count("expenses");
    let exp_json_before: Vec<Value> = [f.e1, f.e2, f.e3]
        .iter()
        .map(|e| env.get(&format!("/api/expenses/{e}")))
        .collect();

    let (id, digest) = env.wd_stage(
        f.w1,
        &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)],
    );
    let out = env.wd_confirm(id, &digest);
    assert_eq!(out["items"][0]["id"], id, "{out}");

    assert_eq!(env.count("expenses"), expenses_before);
    for (e, before) in [f.e1, f.e2, f.e3].iter().zip(exp_json_before) {
        assert_eq!(env.get(&format!("/api/expenses/{e}")), before, "経費 {e} が変化した");
    }
    assert_eq!(env.match_status(f.w1), "reconciled");
    assert_eq!(env.audit_count("reconciliation", "confirm"), 1);

    let after = env.diff("2026-10-01", "2026-10-31");
    assert_eq!(keys_with(&after, "exported"), exported_keys);
    assert_eq!(after["summary"], summary_before, "出金消込の確定で仕訳差分が変化した");
    assert_summary(&after, 0, 0, 0, exported_keys.len() as i64);
}

#[test]
fn w16_out_confirm_marks_subcontract_paid_and_raises_withholding_alert() {
    let mut env = Env::new();
    let f = env.f16();
    assert!(!env.agenda_has_withholding_alert(), "確定前に源泉アラートがある");
    let nov_before = keys_with(&env.diff("2026-11-01", "2026-11-30"), "unexported");
    let updates_before = env.audit_like("%subcontract%");

    let (id, digest) = env.wd_stage(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    assert_eq!(env.sub_row(f.s1).0, "accepted", "stage では外注を変更しない");
    env.wd_confirm(id, &digest);

    let (status, paid_on, method) = env.sub_row(f.s1);
    assert_eq!(status, "paid");
    assert_eq!(paid_on.as_deref(), Some("2026-11-28"));
    assert_eq!(method.as_deref(), Some("bank_transfer"));
    let (applied, prev_status): (i64, String) = env
        .conn
        .query_row(
            "SELECT applied, prev_status FROM withdrawal_allocations WHERE reconciliation_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("allocation");
    assert_eq!((applied, prev_status.as_str()), (1, "accepted"));
    assert!(env.agenda_has_withholding_alert(), "確定後に源泉アラートが出ない");
    assert!(env.audit_like("%subcontract%") > updates_before, "外注の更新監査が無い");
    assert!(
        env.audit_count("reconciliation", "confirm") >= 1,
        "確定の監査が無い"
    );

    let nov_after = keys_with(&env.diff("2026-11-01", "2026-11-30"), "unexported");
    let key = format!("subcontract:{}:2026-11-28:0", f.s1);
    assert!(nov_after.contains(&key), "{key} が差分に無い: {nov_after:?}");
    assert!(!nov_before.contains(&key));
}

#[test]
fn w16_out_tax_remittance_sets_withholding_remitted_and_clears_alert() {
    let mut env = Env::new();
    let f = env.f16();
    env.wd_settle(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    assert!(env.agenda_has_withholding_alert());
    assert_eq!(env.remitted_on(f.s1), None);

    env.wd_settle(f.w3, &[remit_line(f.s1, 10_210)]);
    assert_eq!(env.remitted_on(f.s1).as_deref(), Some("2026-12-10"));
    assert!(!env.agenda_has_withholding_alert(), "納付後も源泉アラートが残る");

    // 分類のみの行は他テーブルを変えない。
    let tables = ["orders", "expenses", "payment_records", "order_receivable_events", "subcontractor_orders"];
    let before: Vec<_> = tables.iter().map(|t| env.dump(t)).collect();
    let w8 = env.withdrawal("2026-12-11", "OUT-W8", 30_000);
    let note_id = env.wd_settle(w8, &[note_line("tax_remittance", 30_000, "予定納税 第2期")]);
    let draw_id = env.wd_settle(f.w4, &[note_line("owner_draw", 50_000, "生活費")]);
    for id in [note_id, draw_id] {
        assert_eq!(env.recon_status(id), "confirmed");
        let applied: i64 = env.scalar(
            "SELECT COUNT(*) FROM withdrawal_allocations WHERE reconciliation_id=?1 AND applied=1",
            [id],
        );
        assert_eq!(applied, 0, "分類のみの行が applied になった");
    }
    let after: Vec<_> = tables.iter().map(|t| env.dump(t)).collect();
    assert_eq!(before, after, "分類のみの確定で帳簿が変化した");
}

#[test]
fn w16_confirmed_out_links_protect_expenses_and_subcontract_payment_fields() {
    let mut env = Env::new();
    let f = env.f16();
    env.wd_settle(f.w1, &[exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)]);
    env.reject("DELETE", &format!("/api/expenses/{}", f.e1), None, 409, "expense_reconciled");
    env.reject(
        "PUT",
        &format!("/api/expenses/{}", f.e1),
        Some(Env::expense_body("2026-10-03", 5_000)),
        409,
        "expense_reconciled",
    );
    let mut renamed = Env::expense_body("2026-10-03", 5_500);
    renamed["purpose"] = json!("文具(更新)");
    env.expect("PUT", &format!("/api/expenses/{}", f.e1), Some(renamed), 200);

    env.wd_settle(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    let put = |status: &str, paid_on: Option<&str>, gross: i64| {
        let mut b = Env::sub_body("W16-S1", f.v1, "2026-10-01", gross, 10_210, status);
        if let Some(p) = paid_on {
            b["paidOn"] = json!(p);
            b["obligationConfirmedOn"] = json!(p);
            b["reportableReward"] = json!(gross);
        }
        b
    };
    let path = format!("/api/subcontract-orders/{}", f.s1);
    env.reject("PUT", &path, Some(put("accepted", None, 100_000)), 409, "subcontract_payment_reconciled");
    env.reject("PUT", &path, Some(put("paid", Some("2026-11-29"), 100_000)), 409, "subcontract_payment_reconciled");
    env.reject("PUT", &path, Some(put("paid", Some("2026-11-28"), 120_000)), 409, "subcontract_payment_reconciled");
    env.reject("DELETE", &path, None, 409, "subcontract_payment_reconciled");

    // 確定中の出金明細は除外・ファイル破棄できない。
    env.reject(
        "POST",
        &format!("/api/bank/transactions/{}/exclude", f.w1),
        Some(json!({"reason": "owner_transfer"})),
        409,
        "bank_transaction_in_use",
    );
    env.reject(
        "POST",
        &format!("/api/bank/accounts/{}/discard-file", env.acct),
        Some(json!({"sourceFileSha256": env.sha_of_txn(f.w1), "confirm": true})),
        409,
        "bank_transaction_in_use",
    );
}

#[test]
fn w16_out_void_restores_subcontract_expense_links_and_match_status_exactly() {
    let mut env = Env::new();
    let f = env.f16();

    // 外注支払の void は確定前の状態を復元する。
    let sub_before = env.row_excluding("subcontractor_orders", f.s1, "updated_at");
    let (id, digest) = env.wd_stage(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    env.reject(
        "POST",
        &format!("{}/void", Env::wd_path(id)),
        Some(Env::void_body()),
        409,
        "reconciliation_not_confirmed",
    );
    env.wd_confirm(id, &digest);
    assert_eq!(env.sub_row(f.s1).0, "paid");
    assert!(env.agenda_has_withholding_alert());

    env.reject(
        "POST",
        &format!("{}/void", Env::wd_path(id)),
        Some(json!({"reason": "誤消込"})),
        400,
        "void_confirmation_required",
    );
    env.reject(
        "POST",
        &format!("{}/void", Env::wd_path(id)),
        Some(json!({"confirm": true})),
        400,
        "reason_required",
    );
    env.wd_void(id);
    assert_eq!(env.row_excluding("subcontractor_orders", f.s1, "updated_at"), sub_before);
    assert_eq!(env.alloc_active(id), 0);
    assert_eq!(env.recon_status(id), "voided");
    let reason: Option<String> = env.scalar("SELECT void_reason FROM reconciliations WHERE id=?1", [id]);
    assert!(reason.is_some_and(|r| !r.is_empty()));
    assert_eq!(env.match_status(f.w2), "unmatched");
    assert!(!env.agenda_has_withholding_alert(), "void 後も源泉アラートが残る");
    env.wd_stage(f.w2, &[sub_pay_line(f.s1, 89_790)]);

    // 経費リンクの void は経費を変えず、再リンクできる。
    let expenses_before = env.dump("expenses");
    let lines = [exp_line(f.e1, 5_500), exp_line(f.e2, 3_300), exp_line(f.e3, 1_200)];
    let rid = env.wd_settle(f.w1, &lines);
    env.wd_void(rid);
    assert_eq!(env.dump("expenses"), expenses_before, "経費が変化した");
    assert_eq!(env.match_status(f.w1), "unmatched");
    env.wd_stage(f.w1, &lines);
}

#[test]
fn w16_out_void_refused_when_downstream_state_exists() {
    let mut env = Env::new();
    let f = env.f16();
    let void_path = |id: i64| format!("{}/void", Env::wd_path(id));

    // (a) 源泉納付済み。
    let id_a = env.wd_settle(f.w2, &[sub_pay_line(f.s1, 89_790)]);
    env.wd_settle(f.w3, &[remit_line(f.s1, 10_210)]);
    env.reject("POST", &void_path(id_a), Some(Env::void_body()), 409, "subcontract_withholding_remitted");

    // (b) 発行済み書類。
    let s_b = env.subcontract("W16-SB", f.v1, "2026-10-01", 100_000, 10_210, "accepted");
    let w_b = env.withdrawal("2026-11-26", "OUT-WB", 89_790);
    let id_b = env.wd_settle(w_b, &[sub_pay_line(s_b, 89_790)]);
    env.issue_document(s_b);
    env.reject("POST", &void_path(id_b), Some(Env::void_body()), 409, "subcontract_has_issued_document");

    // (c) 支払後に経費が紐づいた。
    let s_c = env.subcontract("W16-SC", f.v1, "2026-10-01", 100_000, 10_210, "accepted");
    let w_c = env.withdrawal("2026-11-27", "OUT-WC", 89_790);
    let id_c = env.wd_settle(w_c, &[sub_pay_line(s_c, 89_790)]);
    env.link_sub_expense(s_c, "2026-11-27", 89_790);
    env.reject("POST", &void_path(id_c), Some(Env::void_body()), 409, "subcontract_expense_linked");

    // (d) 現在値が確定時の書込値と一致しない。
    let s_d = env.subcontract("W16-SD", f.v1, "2026-10-01", 100_000, 10_210, "accepted");
    let w_d = env.withdrawal("2026-11-29", "OUT-WD", 89_790);
    let id_d = env.wd_settle(w_d, &[sub_pay_line(s_d, 89_790)]);
    env.conn
        .execute(
            "UPDATE subcontractor_orders SET paid_on='2026-11-30' WHERE id=?1",
            [s_d],
        )
        .expect("diverge");
    env.reject("POST", &void_path(id_d), Some(Env::void_body()), 409, "subcontract_state_diverged");
}

#[test]
fn w16_out_confirm_and_void_respect_period_guard() {
    let mut env = Env::new();
    let f = env.f16();
    let wo = env.withdrawal("2026-10-15", "OUT-WO", 5_500);
    let wo2 = env.withdrawal("2026-10-16", "OUT-WO2", 1_000);
    let w9 = env.withdrawal("2026-09-20", "OUT-W9", 1_000);
    env.lock("2026-09");
    env.soft("2026-10");

    // stage と discard は締めに関係なく可能。
    let (id, digest) = env.wd_stage(wo, &[exp_line(f.e1, 5_500)]);
    let (tmp, _) = env.wd_stage(wo2, &[plain_line("owner_draw", 1_000)]);
    env.wd_discard(tmp);

    // 仮締め月: override 無しは 409、有りは成功。
    let body = Env::confirm_body(&[(id, &digest)]);
    env.soft_blocked("POST", "/api/bank/withdrawal-reconciliations/confirm", body.clone(), "2026-10");
    let overrides_before = env.override_audits();
    env.expect(
        "POST",
        "/api/bank/withdrawal-reconciliations/confirm",
        Some(with_override(body)),
        200,
    );
    assert_eq!(env.recon_status(id), "confirmed");
    assert!(env.override_audits() > overrides_before, "override の監査が無い");
    assert!(
        env.audit_count("period_closure", "reopen") >= 1,
        "reopen の監査が無い"
    );

    // 再び仮締めにして void も同様。
    env.ensure_soft("2026-10");
    env.soft_blocked(
        "POST",
        &format!("{}/void", Env::wd_path(id)),
        Env::void_body(),
        "2026-10",
    );
    env.expect(
        "POST",
        &format!("{}/void", Env::wd_path(id)),
        Some(with_override(Env::void_body())),
        200,
    );
    assert_eq!(env.recon_status(id), "voided");

    // hard lock 月は override 付きでも 409。
    let (hid, hdigest) = env.wd_stage(w9, &[plain_line("owner_draw", 1_000)]);
    let out = env.reject(
        "POST",
        "/api/bank/withdrawal-reconciliations/confirm",
        Some(with_override(Env::confirm_body(&[(hid, &hdigest)]))),
        409,
        "period_locked",
    );
    assert!(has_period(&out, "month", "2026-09") || has_period(&out, "year", "2026"), "{out}");
}

// ================================================================ 5. ルール・提案

#[test]
fn w16_out_rule_validation_and_suggestion_shapes() {
    let mut env = Env::new();
    let f = env.f16();
    let vendor = env.vendor("合成電気株式会社", false);
    let inactive = env.vendor("合成休止商会", false);
    env.conn
        .execute("UPDATE vendors SET is_active=0 WHERE id=?1", [inactive])
        .expect("deactivate vendor");

    let proposal = |extra: Value| {
        let mut b = json!({
            "name": "経費提案", "pattern": "ACME", "action": "expense_proposal",
            "direction": "out", "expenseCategory": "通信費"
        });
        if let (Value::Object(base), Value::Object(add)) = (&mut b, extra) {
            for (k, v) in add {
                base.insert(k, v);
            }
        }
        b
    };
    let kind_rule = |extra: Value| {
        let mut b = json!({
            "name": "出金種別", "pattern": "OWNER", "action": "withdrawal_kind",
            "direction": "out", "withdrawalKind": "owner_draw"
        });
        if let (Value::Object(base), Value::Object(add)) = (&mut b, extra) {
            for (k, v) in add {
                base.insert(k, v);
            }
        }
        b
    };

    // 違反は全て 400 invalid_classification_rule。
    env.rule_rejected(proposal(json!({"direction": "in"})));
    env.rule_rejected(proposal(json!({"direction": "any"})));
    env.rule_rejected(proposal(json!({"expenseCategory": null})));
    env.rule_rejected(proposal(json!({"customerId": f.c1})));
    env.rule_rejected(proposal(json!({"excludeReason": "owner_transfer"})));
    env.rule_rejected(proposal(json!({"withdrawalKind": "transfer"})));
    env.rule_rejected(proposal(json!({"vendorId": 999_999})));
    env.rule_rejected(proposal(json!({"vendorId": inactive})));
    env.rule_rejected(kind_rule(json!({"direction": "in"})));
    env.rule_rejected(kind_rule(json!({"direction": "any"})));
    env.rule_rejected(kind_rule(json!({"withdrawalKind": null})));
    for extra in [
        json!({"customerId": f.c1}),
        json!({"excludeReason": "owner_transfer"}),
        json!({"vendorId": vendor}),
        json!({"expenseCategory": "通信費"}),
        json!({"invoiceStatus": "qualified"}),
        json!({"taxRateBps": 1000}),
    ] {
        env.rule_rejected(kind_rule(extra));
    }
    env.rule_rejected(json!({
        "name": "顧客", "pattern": "YAMADA", "action": "customer", "customerId": f.c1,
        "expenseCategory": "通信費"
    }));
    env.rule_rejected(json!({
        "name": "除外", "pattern": "ATM", "action": "exclude", "excludeReason": "owner_transfer",
        "vendorId": vendor
    }));

    // 正しいルールは作成できる。
    let proposal_id = env.rule(proposal(json!({
        "vendorId": vendor, "invoiceStatus": "qualified", "taxRateBps": 1000
    })));
    let kind_id = env.rule(kind_rule(json!({})));
    let customer_id = env.rule(json!({
        "name": "顧客 YAMADA", "pattern": "YAMADA", "action": "customer", "customerId": f.c1
    }));
    let listed = items_of(&env.get("/api/bank/rules"));
    let created = listed
        .iter()
        .find(|r| r["id"] == kind_id)
        .unwrap_or_else(|| panic!("ルール一覧に無い: {listed:?}"));
    assert_eq!(created["withdrawalKind"], "owner_draw", "{created}");

    // 出金明細の suggestion は新 7 キー形。
    let t1 = env.withdrawal("2026-11-18", "ACME-CARD", 11_000);
    let s1 = env.wd_candidates(t1)["suggestion"].clone();
    assert_eq!(
        sorted_keys(&s1),
        ["action", "expenseCategory", "invoiceStatus", "ruleId", "taxRateBps", "vendorId", "withdrawalKind"],
        "{s1}"
    );
    assert_eq!(s1["ruleId"], proposal_id);
    assert_eq!(s1["action"], "expense_proposal");
    assert_eq!(s1["expenseCategory"], "通信費");
    assert_eq!(s1["vendorId"], vendor);
    assert_eq!(s1["taxRateBps"], 1000);
    let t2 = env.withdrawal("2026-11-19", "OWNER-DRAW", 20_000);
    let s2 = env.wd_candidates(t2)["suggestion"].clone();
    assert_eq!(s2["ruleId"], kind_id);
    assert_eq!(s2["withdrawalKind"], "owner_draw");

    // in 側ルールの suggestion は従来の 4 キーと完全一致。
    let d3 = env.deposit("2026-11-21", "YAMADA-FURIKOMI", 5_000);
    let s3 = env.candidates(d3)["ruleSuggestion"].clone();
    assert_eq!(sorted_keys(&s3), ["action", "customerId", "excludeReason", "ruleId"], "{s3}");
    assert_eq!(s3["ruleId"], customer_id);
    assert_eq!(s3["customerId"], f.c1);
}

/// 提案テスト共通: 法人の外注先・経費提案ルール。
fn proposal_setup(env: &mut Env) -> (i64, i64) {
    let vendor = env.vendor("合成電気株式会社", false);
    env.conn
        .execute(
            "UPDATE vendors SET invoice_reg_no=?1 WHERE id=?2",
            params![VENDOR_INVOICE_NO, vendor],
        )
        .expect("vendor invoice no");
    let rule = env.rule(json!({
        "name": "経費提案 CARDSHOP", "pattern": "CARDSHOP", "action": "expense_proposal",
        "direction": "out", "vendorId": vendor, "expenseCategory": "通信費",
        "invoiceStatus": "qualified", "taxRateBps": 1000
    }));
    (vendor, rule)
}

fn proposal_get(env: &mut Env, txn: i64) -> Value {
    env.get(&format!("/api/bank/withdrawals/{txn}/expense-proposal"))
}

fn proposal_path(txn: i64) -> String {
    format!("/api/bank/withdrawals/{txn}/expense-proposal/confirm")
}

#[test]
fn w16_out_expense_proposal_preview_is_read_only_and_digest_bound() {
    let mut env = Env::new();
    let f = env.f16();
    let (_vendor, rule) = proposal_setup(&mut env);
    let dup = env.expense("2026-11-02", 11_000);
    let wp = env.withdrawal("2026-11-18", "CARDSHOP-NOV", 11_000);

    let before = env.snapshot();
    let changes = env.conn.total_changes();
    let p = proposal_get(&mut env, wp);
    assert_eq!(env.snapshot(), before, "プレビューが DB を変更した");
    assert_eq!(env.conn.total_changes(), changes, "プレビューが書込みを行った");

    assert_eq!(p["bankTransactionId"], wp);
    assert_eq!(p["ruleId"], rule);
    let digest = p["previewDigest"].as_str().expect("previewDigest").to_string();
    assert!(is_hex64(&digest), "{p}");
    let d = &p["draft"];
    assert_eq!(d["spentAt"], "2026-11-18", "{p}");
    assert_eq!(d["amountTaxIncluded"], 11_000);
    assert_eq!(d["paymentMethod"], "bank_transfer");
    assert_eq!(d["purpose"], "CARDSHOP-NOV");
    assert_eq!(d["vendor"], "合成電気株式会社");
    assert_eq!(d["category"], "通信費");
    assert_eq!(d["invoiceStatus"], "qualified");
    assert_eq!(d["supplierInvoiceNo"], VENDOR_INVOICE_NO);
    assert_eq!(d["taxRateBps"], 1000);
    assert_eq!(d["taxAmount"], 1_000, "11,000 円（税込 10%）の税額は 1,000 円");
    let dups: Vec<i64> = p["duplicateCandidates"]
        .as_array()
        .expect("duplicateCandidates")
        .iter()
        .map(|e| e["id"].as_i64().expect("id"))
        .collect();
    assert_eq!(dups, [dup], "{p}");
    assert_eq!(p["sources"], json!(["S3", "S4", "S17"]));
    assert!(
        p["disclaimer"].as_str().is_some_and(|s| s.contains(DISCLAIMER_HINT)),
        "{p}"
    );

    let confirm = |digest: &str, extra: Value| {
        let mut b = json!({
            "confirm": true, "previewDigest": digest, "resolution": "create", "overrides": {}
        });
        if let (Value::Object(base), Value::Object(add)) = (&mut b, extra) {
            for (k, v) in add {
                base.insert(k, v);
            }
        }
        b
    };
    env.reject(
        "POST",
        &proposal_path(wp),
        Some(confirm(&digest, json!({"confirm": false}))),
        400,
        "withdrawal_proposal_confirmation_required",
    );
    env.reject(
        "POST",
        &proposal_path(wp),
        Some(confirm(&"0".repeat(64), json!({"acknowledgeDuplicates": true}))),
        409,
        "preview_stale",
    );
    env.reject(
        "POST",
        &proposal_path(wp),
        Some(confirm(&digest, json!({}))),
        409,
        "duplicate_candidates_unacknowledged",
    );
    env.reject(
        "POST",
        &proposal_path(wp),
        Some(confirm(&digest, json!({"resolution": "link_existing", "expenseId": f.e1}))),
        409,
        "withdrawal_proposal_candidate_invalid",
    );

    // ルールに一致しない明細は category が無く、上書きも無ければ拒否。
    let wn = env.withdrawal("2026-11-22", "NORULE-4400", 4_400);
    let pn = proposal_get(&mut env, wn);
    assert!(pn["draft"]["category"].is_null(), "{pn}");
    let dn = pn["previewDigest"].as_str().expect("previewDigest").to_string();
    env.reject(
        "POST",
        &proposal_path(wn),
        Some(confirm(&dn, json!({}))),
        400,
        "withdrawal_proposal_category_required",
    );
}

#[test]
fn w16_out_expense_proposal_confirm_creates_one_expense_and_only_stages() {
    let mut env = Env::new();
    let _f = env.f16();
    let (_vendor, _rule) = proposal_setup(&mut env);
    let dup = env.expense("2026-11-02", 11_000);
    let wp = env.withdrawal("2026-11-18", "CARDSHOP-NOV", 11_000);

    let digest = proposal_get(&mut env, wp)["previewDigest"]
        .as_str()
        .expect("previewDigest")
        .to_string();
    let expenses_before = env.count("expenses");
    let out = env.expect(
        "POST",
        &proposal_path(wp),
        Some(json!({
            "confirm": true, "previewDigest": digest, "resolution": "create",
            "acknowledgeDuplicates": true, "overrides": {"category": "消耗品費"}
        })),
        201,
    );
    assert_eq!(out["created"], true, "{out}");
    assert_eq!(env.count("expenses"), expenses_before + 1);
    let eid = out["expenseId"].as_i64().expect("expenseId");
    let e = env.get(&format!("/api/expenses/{eid}"));
    assert_eq!(e["amountTaxIncluded"], 11_000, "{e}");
    assert_eq!(e["spentAt"], "2026-11-18");
    assert_eq!(e["category"], "消耗品費", "上書き値");
    assert_eq!(e["vendor"], "合成電気株式会社", "ルール値");
    assert_eq!(e["invoiceStatus"], "qualified");

    let rec = &out["reconciliation"];
    assert_eq!(rec["status"], "staged", "{out}");
    assert_eq!(rec["origin"], "suggested");
    assert_eq!(rec["balanced"], true);
    assert_eq!(rec["lines"].as_array().expect("lines").len(), 1);
    assert_eq!(rec["lines"][0]["expenseId"], eid);
    assert_eq!(env.match_status(wp), "staged", "確定はされない");
    let confirmed: i64 = env.scalar("SELECT COUNT(*) FROM reconciliations WHERE status='confirmed'", []);
    assert_eq!(confirmed, 0);

    // link_existing は経費を作らず既存経費へ stage する。
    let wl = env.withdrawal("2026-11-19", "CARDSHOP-LNK", 11_000);
    let pl = proposal_get(&mut env, wl);
    let ids: Vec<i64> = pl["duplicateCandidates"]
        .as_array()
        .expect("duplicateCandidates")
        .iter()
        .map(|x| x["id"].as_i64().expect("id"))
        .collect();
    assert!(ids.contains(&dup), "{pl}");
    let count = env.count("expenses");
    let linked = env.expect(
        "POST",
        &proposal_path(wl),
        Some(json!({
            "confirm": true, "previewDigest": pl["previewDigest"], "resolution": "link_existing",
            "expenseId": dup, "overrides": {}
        })),
        201,
    );
    assert_eq!(linked["created"], false, "{linked}");
    assert_eq!(linked["expenseId"], dup);
    assert_eq!(env.count("expenses"), count);
    assert_eq!(linked["reconciliation"]["status"], "staged");

    // 仮締め月の spentAt は期間ガードで拒否。
    let wo = env.withdrawal("2026-10-22", "CARDSHOP-OCT", 2_200);
    env.soft("2026-10");
    let po = proposal_get(&mut env, wo);
    env.reject(
        "POST",
        &proposal_path(wo),
        Some(json!({
            "confirm": true, "previewDigest": po["previewDigest"], "resolution": "create",
            "overrides": {}
        })),
        409,
        "period_soft_closed",
    );
}

#[test]
fn w16_out_stage_suggested_never_creates_expenses_or_confirms() {
    let mut env = Env::new();
    let f = env.f16();
    env.rule(json!({
        "name": "生活費引出し", "pattern": "OWNERDRAW", "action": "withdrawal_kind",
        "direction": "out", "withdrawalKind": "owner_draw"
    }));
    let unique_expense = env.expense("2026-11-05", 4_400);
    env.expense("2026-11-06", 2_500);
    env.expense("2026-11-07", 2_500);

    let t_rule = env.withdrawal("2026-11-20", "OWNERDRAW-1", 20_000);
    let t_unique = env.withdrawal("2026-11-21", "SHOP-A", 4_400);
    let t_excluded = env.withdrawal("2026-11-22", "OUT-EXCL", 700);
    env.exclude(t_excluded);
    let t_active = env.withdrawal("2026-11-23", "OUT-ACTIVE", 600);
    env.wd_stage(t_active, &[plain_line("owner_draw", 600)]);
    let t_none = env.withdrawal("2026-11-24", "OUT-NONE", 100);
    let t_ambiguous = env.withdrawal("2026-11-25", "OUT-AMBIG", 2_500);

    let expenses_before = env.dump("expenses");
    let subs_before = env.dump("subcontractor_orders");
    let r = env.expect(
        "POST",
        "/api/bank/withdrawals/stage-suggested",
        Some(json!({"transactionIds": [
            t_rule, t_unique, f.d1, t_excluded, t_active, t_none, t_ambiguous
        ]})),
        200,
    );
    let staged = r["staged"].as_array().expect("staged");
    let basis_of = |txn: i64| -> String {
        staged
            .iter()
            .find(|s| s["transactionId"] == txn)
            .unwrap_or_else(|| panic!("staged に {txn} が無い: {r}"))["basis"]
            .as_str()
            .expect("basis")
            .to_string()
    };
    assert_eq!(basis_of(t_rule), "rule_withdrawal_kind");
    assert_eq!(basis_of(t_unique), "unique_exact_expense");
    assert_eq!(staged.len(), 2, "{r}");

    let skipped = r["skipped"].as_array().expect("skipped");
    let code_of = |txn: i64| -> String {
        skipped
            .iter()
            .find(|s| s["transactionId"] == txn)
            .unwrap_or_else(|| panic!("skipped に {txn} が無い: {r}"))["code"]
            .as_str()
            .expect("code")
            .to_string()
    };
    assert_eq!(code_of(f.d1), "not_withdrawal");
    assert_eq!(code_of(t_excluded), "excluded");
    assert_eq!(code_of(t_active), "already_active");
    assert_eq!(code_of(t_none), "no_candidate");
    assert_eq!(code_of(t_ambiguous), "ambiguous_top");

    // 規則一致は 1 行（全額・メモ=ルール名）、唯一の同額経費はその経費へ。
    let rec_rule = staged.iter().find(|s| s["transactionId"] == t_rule).expect("staged")["reconciliationId"]
        .as_i64()
        .expect("reconciliationId");
    let one = env.get(&Env::wd_path(rec_rule));
    assert_eq!(one["lines"][0]["kind"], "owner_draw", "{one}");
    assert_eq!(one["lines"][0]["note"], "生活費引出し");
    let rec_unique = staged.iter().find(|s| s["transactionId"] == t_unique).expect("staged")["reconciliationId"]
        .as_i64()
        .expect("reconciliationId");
    assert_eq!(env.get(&Env::wd_path(rec_unique))["lines"][0]["expenseId"], unique_expense);

    assert_eq!(env.dump("expenses"), expenses_before, "経費が作成・変更された");
    assert_eq!(env.dump("subcontractor_orders"), subs_before, "外注が変更された");
    let confirmed: i64 = env.scalar("SELECT COUNT(*) FROM reconciliations WHERE status='confirmed'", []);
    assert_eq!(confirmed, 0, "確定された消込がある");
}

// ================================================================ 6. 締め前カウント・ポリシー

#[test]
fn w16_period_counts_report_unmatched_withdrawals_alongside_existing_keys() {
    let mut env = Env::new();
    let c2 = env.customer("合成プラットフォーム顧客");
    let a1 = env.order("booth:A-2001", "2026-10-20", Some(c2), 33_000, 0, None);
    env.account("合成口座");
    let i1 = env.deposit("2026-10-31", "IN-I1", 33_000);
    let _i2 = env.deposit("2026-10-31", "IN-I2", 2_000);
    let _oa = env.withdrawal("2026-10-05", "OUT-OA", 1_000);
    let ob = env.withdrawal("2026-10-06", "OUT-OB", 2_000);
    let oc = env.withdrawal("2026-10-07", "OUT-OC", 3_000);
    let od = env.withdrawal("2026-10-08", "OUT-OD", 4_000);
    let _oe = env.withdrawal("2026-10-09", "OUT-OE", 5_000);
    env.exclude(ob);
    env.wd_stage(oc, &[plain_line("owner_draw", 3_000)]);
    env.wd_settle(od, &[plain_line("owner_draw", 4_000)]);

    let c = env.month_counts(2026, 10);
    assert_eq!(sorted_keys(&c), ["stagedReconciliations", "unmatchedDeposits", "unmatchedWithdrawals"], "{c}");
    assert_eq!(
        c,
        json!({"stagedReconciliations": 1, "unmatchedDeposits": 2, "unmatchedWithdrawals": 2}),
        "未消込の出金は OA, OE のみ（除外・staged・confirmed は数えない）"
    );

    // 精算で確定した入金は unmatchedDeposits から外れる。
    let (bid, digest, _) = env.payout_ok(payout_json(
        "2026-10",
        Some(i1),
        vec![sale_by_id(a1, 33_000)],
        (33_000, 0, 0, 0, 33_000),
    ));
    env.payout_confirm(bid, &digest);
    assert_eq!(
        env.month_counts(2026, 10),
        json!({"stagedReconciliations": 1, "unmatchedDeposits": 1, "unmatchedWithdrawals": 2})
    );

    // in 側だけのデータでは既存 2 キーの値は従来どおり、出金は 0。
    let mut env2 = Env::new();
    let c1 = env2.customer("山田商店");
    let o1 = env2.order("R-1001", "2026-10-05", Some(c1), 33_000, 3_000, None);
    env2.account("合成口座");
    let d_a = env2.deposit("2026-10-31", "IN-A", 33_000);
    let _d_b = env2.deposit("2026-10-31", "IN-B", 2_000);
    env2.deposit("2026-11-05", "IN-E", 5_000);
    env2.stage(d_a, &[receipt(o1, 33_000)]);
    assert_eq!(
        env2.month_counts(2026, 10),
        json!({"stagedReconciliations": 1, "unmatchedDeposits": 1, "unmatchedWithdrawals": 0})
    );
    assert_eq!(
        env2.month_counts(2026, 11),
        json!({"stagedReconciliations": 0, "unmatchedDeposits": 1, "unmatchedWithdrawals": 0})
    );
}

#[test]
fn w16_close_warns_on_unmatched_withdrawals_and_blocks_hard_lock_only_under_block_policy() {
    let mut env = Env::new();
    let f = env.f16();
    let _wa = env.withdrawal("2026-10-12", "OUT-OA", 1_000);
    let wb = env.withdrawal("2026-10-13", "OUT-OB", 2_000);
    env.wd_stage(wb, &[plain_line("owner_draw", 2_000)]);

    // soft close は常に警告のみ。staged 警告が先、未消込出金の警告が後。
    let soft = env.soft("2026-10");
    let codes = warning_codes(&soft);
    let staged_at = codes.iter().position(|c| c == "period_has_staged_work").expect("staged 警告");
    let unmatched_at = codes
        .iter()
        .position(|c| c == "period_has_unmatched_withdrawals")
        .expect("未消込出金の警告");
    assert!(staged_at < unmatched_at, "{codes:?}");

    // closing-policy は 2 キーのまま。新設定の既定は warn。
    let policy = env.get("/api/settings/closing-policy");
    assert_eq!(sorted_keys(&policy), ["monthDefaultMode", "yearDefaultMode"], "{policy}");
    assert_eq!(
        env.get("/api/settings/reconciliation-policy"),
        json!({"unmatchedWithdrawalsOnHardLock": "warn"})
    );

    // 既定 warn: hard close は 200（警告つき）。
    let hard = env.lock("2026-11");
    assert!(
        warning_codes(&hard).iter().any(|c| c == "period_has_unmatched_withdrawals"),
        "{hard}"
    );

    // 不正値は 400、block にすると hard close は 409。
    env.reject(
        "PUT",
        "/api/settings/reconciliation-policy",
        Some(json!({"unmatchedWithdrawalsOnHardLock": "maybe"})),
        400,
        "invalid_payload",
    );
    let put = env.expect(
        "PUT",
        "/api/settings/reconciliation-policy",
        Some(json!({"unmatchedWithdrawalsOnHardLock": "block"})),
        200,
    );
    assert_eq!(put, json!({"unmatchedWithdrawalsOnHardLock": "block"}));
    // 実行日時点で終了済みの別月（2026-09）に未消込の出金を 1 件だけ置く。
    // 2026-11 は上で締め済み、2026-10 は staged があり、2026-12 は未終了のため使えない。
    let wsep = env.withdrawal("2026-09-15", "OUT-SEP", 1_000);
    env.reject(
        "POST",
        &Env::close_path("2026-09"),
        Some(json!({"confirm": true, "mode": "hard"})),
        409,
        "period_has_unmatched_withdrawals",
    );
    // 消込むか除外すると成功する。
    env.exclude(wsep);
    env.lock("2026-09");
    assert_eq!(
        env.get("/api/settings/closing-policy").as_object().map(|m| m.len()),
        Some(2)
    );
}

// ================================================================ 7. 精算バッチ stage

#[test]
fn w16_payout_stage_persists_batch_and_reports_balance_without_touching_ledgers() {
    let mut env = Env::new();
    let f = env.f16();

    // 即時エラー（DB 不変）。有効なバッチを作る前に確認する。
    let mut b = base_payout(&f, "bad-1", Some(f.d2));
    b["lines"][0]["grossAmount"] = json!(0);
    let out = env.reject("POST", "/api/platform-payouts", Some(b), 400, "payout_line_invalid");
    assert_eq!(out["lineNo"], 1, "{out}");

    let mut b = base_payout(&f, "bad-2", Some(f.d2));
    b["lines"][0] = sale_by_no("booth:NOPE", 33_000);
    let out = env.reject("POST", "/api/platform-payouts", Some(b), 409, "payout_order_not_found");
    assert_eq!(out["lineNo"], 1, "{out}");

    let mut b = base_payout(&f, "bad-3", Some(f.d2));
    b["lines"] = json!([sale_by_no("booth:A-2001", 33_000), sale_by_id(f.a1, 33_000)]);
    env.reject("POST", "/api/platform-payouts", Some(b), 409, "payout_line_duplicate_order");

    let mut b = base_payout(&f, "bad-4", Some(f.d2));
    b.as_object_mut().expect("object").remove("fee");
    env.reject("POST", "/api/platform-payouts", Some(b), 400, "payout_fee_invalid");

    let mut b = base_payout(&f, "bad-5", Some(f.d2));
    b["periodStart"] = json!("2026-11-01");
    env.reject("POST", "/api/platform-payouts", Some(b), 400, "payout_period_invalid");

    env.reject(
        "POST",
        "/api/platform-payouts",
        Some(base_payout(&f, "bad-6", Some(f.w1))),
        400,
        "not_deposit",
    );

    // 有効な stage。
    let ledgers = ["payment_records", "expenses", "order_receivable_events", "reconciliations"];
    let before: Vec<i64> = ledgers.iter().map(|t| env.count(t)).collect();
    let (id, digest, body) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    assert_eq!(body["status"], "staged", "{body}");
    assert_eq!(body["balanced"], true);
    assert_eq!(body["identityDiff"], "0");
    assert_eq!(body["issues"], json!([]));
    assert!(is_hex64(&digest), "{body}");
    assert!(is_hex64(body["contentSha256"].as_str().expect("contentSha256")), "{body}");
    assert_eq!(body["lineTotals"], json!({"gross": "55000", "refund": "0", "withholding": "0"}));
    assert_eq!(body["lines"][0]["orderId"], f.a1, "orderNo が orderId に解決される");
    assert_eq!(body["lines"][0]["orderNo"], "booth:A-2001");
    assert_eq!(body["lines"][1]["orderId"], f.a2);
    assert_eq!(body["sources"], json!(["S3", "S4", "S17", "S20"]));
    assert!(body["disclaimer"].as_str().is_some_and(|s| !s.is_empty()), "{body}");
    let after: Vec<i64> = ledgers.iter().map(|t| env.count(t)).collect();
    assert_eq!(before, after, "stage が帳簿を変更した");
    assert_eq!(env.match_status(f.d2), "unmatched");
    assert_eq!(env.audit_count("platform_payout", "stage"), 1);

    // PUT で行と digest が更新される。
    let updates = env.audit_count("platform_payout", "update");
    let put = env.expect(
        "PUT",
        &Env::payout_path(id),
        Some(json!({
            "note": "更新",
            "lines": ([sale_by_no("booth:A-2001", 33_000), sale_by_id(f.a2, 22_000)]
                .into_iter()
                .enumerate()
                .map(|(i, mut l)| {
                    if i == 0 {
                        l["externalRef"] = json!("A-2001-R");
                    }
                    l
                })
                .collect::<Vec<_>>())
        })),
        200,
    );
    assert_ne!(put["digest"], json!(digest), "{put}");
    assert_eq!(put["note"], "更新");
    assert_eq!(put["lines"][0]["externalRef"], "A-2001-R");
    assert_eq!(env.audit_count("platform_payout", "update"), updates + 1);
}

#[test]
fn w16_payout_identity_mismatch_blocks_confirm_including_i64_wraparound_case() {
    let mut env = Env::new();
    let f = env.f16();

    // fee を 1 円ずらす。
    let mut b = base_payout(&f, "mis-1", Some(f.d2));
    b["feeTotal"] = json!(3_081);
    let (id, digest, body) = env.payout_ok(b);
    assert_eq!(body["balanced"], false, "{body}");
    assert_eq!(body["identityDiff"], "-1");
    env.payout_confirm_fails(id, &digest, "payout_identity_mismatch");
    env.payout_discard(id);

    // 行合計のずれ。
    let mut b = base_payout(&f, "mis-2", Some(f.d2));
    b["lines"] = json!([sale_by_no("booth:A-2001", 33_000)]);
    let (id, digest, _) = env.payout_ok(b);
    env.payout_confirm_fails(id, &digest, "payout_lines_gross_mismatch");
    env.payout_discard(id);

    let mut b = base_payout(&f, "mis-3", Some(f.d2));
    b["refundTotal"] = json!(1_000);
    b["payoutAmount"] = json!(50_920);
    let (id, digest, _) = env.payout_ok(b);
    env.payout_confirm_fails(id, &digest, "payout_lines_refund_mismatch");
    env.payout_discard(id);

    let mut b = base_payout(&f, "mis-4", Some(f.d2));
    b["withholdingTotal"] = json!(100);
    b["payoutAmount"] = json!(51_820);
    let (id, digest, _) = env.payout_ok(b);
    env.payout_confirm_fails(id, &digest, "payout_lines_withholding_mismatch");
    env.payout_discard(id);

    // i64 を溢れさせる組合せ: 0 − MAX − MAX − 0 − 2 = −2^64。
    let mut b = base_payout(&f, "wrap", None);
    b["grossTotal"] = json!(0);
    b["feeTotal"] = json!(I64_MAX);
    b["refundTotal"] = json!(I64_MAX);
    b["withholdingTotal"] = json!(0);
    b["payoutAmount"] = json!(2);
    let (id, digest, body) = env.payout_ok(b);
    assert_eq!(body["balanced"], false, "{body}");
    assert_eq!(body["identityDiff"], "-18446744073709551616", "{body}");
    let r = env.payout_confirm_fails(id, &digest, "payout_identity_mismatch");
    assert!(
        failure_codes(&r).iter().any(|c| c == "payout_amount_out_of_range"),
        "上限超過も報告される: {r}"
    );
}

// ================================================================ 8. 精算バッチ confirm

#[test]
fn w16_payout_confirm_creates_payments_single_fee_expense_and_bank_reconciliation_atomically() {
    let mut env = Env::new();
    let f = env.f16();
    let (bid, digest, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    let payments_before = env.count("payment_records");
    let expenses_before = env.count("expenses");

    let out = env.payout_confirm(bid, &digest);
    assert_eq!(out["status"], "confirmed", "{out}");
    assert_eq!(out["id"], bid);
    assert_eq!(out["paidOn"], "2026-11-20");
    assert_eq!(out["refundEventIds"], json!([]));

    // 入金 2 件（手数料なし・経費リンクなし）。
    let payment_ids = ids_of(&out["paymentIds"]);
    assert_eq!(payment_ids.len(), 2);
    assert_eq!(env.count("payment_records"), payments_before + 2);
    for (pid, expected) in payment_ids.iter().zip([33_000_i64, 22_000]) {
        let (paid_on, amount, fee, no_fee_expense): (String, i64, i64, bool) = env
            .conn
            .query_row(
                "SELECT paid_on, amount, fee_amount, fee_expense_id IS NULL FROM payment_records WHERE id=?1",
                [pid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .expect("payment");
        assert_eq!((paid_on.as_str(), amount, fee, no_fee_expense), ("2026-11-20", expected, 0, true));
    }

    // 手数料経費はちょうど 1 件。
    assert_eq!(env.count("expenses"), expenses_before + 1);
    let fee_id = out["feeExpenseId"].as_i64().expect("feeExpenseId");
    let fee = env.get(&format!("/api/expenses/{fee_id}"));
    assert_eq!(fee["category"], "支払手数料", "{fee}");
    assert_eq!(fee["amountTaxIncluded"], 3_080);
    assert_eq!(fee["spentAt"], "2026-11-20");
    assert_eq!(fee["invoiceStatus"], "qualified");
    assert_eq!(fee["supplierInvoiceNo"], FEE_INVOICE_NO);
    assert_eq!(fee["taxRateBps"], 1000);

    // 消込 1 行。
    let (rid, kind, status, txn, batch): (i64, String, String, i64, i64) = env
        .conn
        .query_row(
            "SELECT id, source_kind, status, bank_transaction_id, payout_batch_id FROM reconciliations
             WHERE payout_batch_id=?1",
            [bid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("reconciliation");
    assert_eq!((kind.as_str(), status.as_str(), txn, batch), ("platform_payout", "confirmed", f.d2, bid));
    assert_eq!(out["reconciliationId"], rid);

    // 注文は入金済みで残高 0、明細は消込済み、応答 ID は DB と一致。
    assert_eq!(env.unpaid(f.a1), 0);
    assert_eq!(env.unpaid(f.a2), 0);
    assert_eq!(env.match_status(f.d2), "reconciled");
    let line_payments: Vec<i64> = {
        let mut stmt = env
            .conn
            .prepare("SELECT payment_id FROM platform_payout_lines WHERE batch_id=?1 ORDER BY line_no")
            .expect("prepare");
        stmt.query_map([bid], |r| r.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    assert_eq!(line_payments, payment_ids);
    let batch_fee: i64 = env.scalar("SELECT fee_expense_id FROM platform_payout_batches WHERE id=?1", [bid]);
    assert_eq!(batch_fee, fee_id);
}

#[test]
fn w16_payout_fee_is_journaled_exactly_once_and_existing_keys_stay_stable() {
    let mut env = Env::new();
    let f = env.f16();
    env.batch("2026-10-01", "2026-10-31");
    let oct_before = env.diff("2026-10-01", "2026-10-31");
    let oct_exported = keys_with(&oct_before, "exported");
    assert!(!oct_exported.is_empty(), "出力済みの仕訳が無い: {oct_before}");
    let nov_before = keys_with(&env.diff("2026-11-01", "2026-11-30"), "unexported");

    let (bid, digest, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    let out = env.payout_confirm(bid, &digest);
    let fee_id = out["feeExpenseId"].as_i64().expect("feeExpenseId");

    // 確定前に出力済みだったキーは exported のまま。
    let oct_after = env.diff("2026-10-01", "2026-10-31");
    assert_eq!(keys_with(&oct_after, "exported"), oct_exported);
    assert_eq!(oct_after["summary"], oct_before["summary"]);

    // 新規キーは既存ソースの payment 2 件と expense（手数料）1 件のみ。
    let nov_after_diff = env.diff("2026-11-01", "2026-11-30");
    let new_keys: Vec<String> = keys_with(&nov_after_diff, "unexported")
        .into_iter()
        .filter(|k| !nov_before.contains(k))
        .collect();
    let payment_keys: Vec<&String> = new_keys.iter().filter(|k| k.starts_with("payment:")).collect();
    let fee_prefix = format!("expense:{fee_id}:");
    let fee_keys: Vec<&String> = new_keys.iter().filter(|k| k.starts_with(&fee_prefix)).collect();
    assert_eq!(payment_keys.len(), 2, "{new_keys:?}");
    assert_eq!(fee_keys.len(), 1, "{new_keys:?}");
    assert_eq!(new_keys.len(), 3, "他の新規キーが出ている: {new_keys:?}");

    // 手数料 3,080 は expense ソースの 1 回だけ。payment ソースに手数料行は無い。
    let payment_total: i64 = payment_keys
        .iter()
        .map(|k| journal_total(journal_with_key(&nov_after_diff, k)))
        .sum();
    let fee_total = journal_total(journal_with_key(&nov_after_diff, fee_keys[0]));
    assert_eq!(payment_total, 55_000);
    assert_eq!(fee_total, 3_080);
    for k in &payment_keys {
        let text = journal_with_key(&nov_after_diff, k).to_string();
        assert!(!text.contains("payment_fee"), "payment ソースに手数料行がある: {text}");
    }
    assert_eq!(payment_total - fee_total, 51_920, "銀行勘定の純増");
}

#[test]
fn w16_payout_confirm_rejects_bank_mismatch_in_use_and_settled_orders_with_full_rollback() {
    let mut env = Env::new();
    let f = env.f16();

    // 銀行明細が未指定。
    let (id, digest, _) = env.payout_ok(base_payout(&f, "c-1", None));
    env.payout_confirm_fails(id, &digest, "payout_bank_transaction_required");
    env.payout_discard(id);

    // 銀行明細の金額が違う（D1 は 33,000）。
    let (id, digest, _) = env.payout_ok(base_payout(&f, "c-2", Some(f.d1)));
    env.payout_confirm_fails(id, &digest, "payout_bank_amount_mismatch");
    env.payout_discard(id);

    // 明細を in 側で stage 済み。
    let d3 = env.deposit("2026-11-21", "IN-D3", 33_000);
    let (id, digest, _) = env.payout_ok(payout_json(
        "c-3",
        Some(d3),
        vec![sale_by_id(f.a1, 33_000)],
        (33_000, 0, 0, 0, 33_000),
    ));
    env.stage(d3, &[receipt(f.o1, 33_000)]);
    env.payout_confirm_fails(id, &digest, "bank_transaction_in_use");
    env.payout_discard(id);

    // 自動手数料付きで入金済みの注文 + 最終行だけ不正でも何も残らない。
    env.pay_with_fee(f.a3, "2026-10-30", 11_000, 300);
    let d4 = env.deposit("2026-11-22", "IN-D4", 29_920);
    let (id, digest, _) = env.payout_ok(payout_json(
        "c-4",
        Some(d4),
        vec![sale_by_id(f.a2, 22_000), sale_by_id(f.a3, 11_000)],
        (33_000, 3_080, 0, 0, 29_920),
    ));
    env.payout_confirm_fails(id, &digest, "payout_line_exceeds_outstanding");
    env.payout_discard(id);

    // 注文日より前の入金日。
    let late = env.order("booth:B-1", "2026-12-05", Some(f.c2), 11_000, 0, None);
    let d5 = env.deposit("2026-11-23", "IN-D5", 11_000);
    let (id, digest, _) = env.payout_ok(payout_json(
        "c-5",
        Some(d5),
        vec![sale_by_id(late, 11_000)],
        (11_000, 0, 0, 0, 11_000),
    ));
    env.payout_confirm_fails(id, &digest, "payout_line_before_order_date");
    env.payout_discard(id);

    // 現金回収していない注文への返金。
    env.order("booth:X-1", "2026-10-02", Some(f.c2), 5_000, 0, None);
    env.order("booth:Y-1", "2026-10-02", Some(f.c2), 3_000, 0, None);
    let d6 = env.deposit("2026-11-24", "IN-D6", 4_000);
    let (id, digest, _) = env.payout_ok(payout_json(
        "c-6",
        Some(d6),
        vec![sale_by_no("booth:X-1", 5_000), refund_by_no("booth:Y-1", 1_000)],
        (5_000, 0, 1_000, 0, 4_000),
    ));
    env.payout_confirm_fails(id, &digest, "payout_line_refund_invalid");
    env.payout_discard(id);

    // 旧 digest は stale、confirm 無し / digest 空は 400。
    let (id, digest, _) = env.payout_ok(base_payout(&f, "c-7", Some(f.d2)));
    env.reject(
        "POST",
        &format!("{}/confirm", Env::payout_path(id)),
        Some(Env::payout_confirm_body(&"0".repeat(64))),
        409,
        "payout_stale",
    );
    env.reject(
        "POST",
        &format!("{}/confirm", Env::payout_path(id)),
        Some(json!({"stageDigest": digest})),
        400,
        "payout_confirmation_required",
    );
    env.reject(
        "POST",
        &format!("{}/confirm", Env::payout_path(id)),
        Some(json!({"confirm": true, "stageDigest": ""})),
        400,
        "payout_confirmation_required",
    );
    assert_eq!(env.recon_count_for_batch(id), 0);
}

impl Env {
    fn recon_count_for_batch(&self, batch: i64) -> i64 {
        self.scalar(
            "SELECT COUNT(*) FROM reconciliations WHERE payout_batch_id=?1",
            [batch],
        )
    }
}

#[test]
fn w16_payout_duplicate_statement_detected_and_released_after_void_or_discard() {
    let mut env = Env::new();
    let f = env.f16();
    let (id1, _, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));

    // 同じ (platform, statementRef)。
    let out = env.reject(
        "POST",
        "/api/platform-payouts",
        Some(base_payout(&f, "2026-10", None)),
        409,
        "payout_statement_duplicate",
    );
    assert_eq!(out["reason"], "statement_ref", "{out}");
    assert_eq!(out["existingBatchId"], id1);

    // ref が違っても内容が同じ。
    let out = env.reject(
        "POST",
        "/api/platform-payouts",
        Some(base_payout(&f, "2026-10-bis", None)),
        409,
        "payout_statement_duplicate",
    );
    assert_eq!(out["reason"], "content", "{out}");
    assert_eq!(out["existingBatchId"], id1);

    // 別 platform の同 ref は可。
    let mut other = base_payout(&f, "2026-10", None);
    other["platform"] = json!("other");
    let (id_other, _, _) = env.payout_ok(other);
    env.payout_discard(id_other);

    // discard 後に再 stage できる。
    env.payout_discard(id1);
    let (id2, digest2, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));

    // void 後にも再 stage できる。
    env.payout_confirm(id2, &digest2);
    env.payout_void(id2);
    let (id3, _, _) = env.payout_ok(base_payout(&f, "2026-10", Some(f.d2)));
    assert!(id3 > id2);

    // 同じ銀行明細を指す 2 本目の stage は拒否。
    let different = payout_json(
        "2026-10-other",
        Some(f.d2),
        vec![sale_by_id(f.a3, 11_000)],
        (11_000, 0, 0, 0, 11_000),
    );
    env.reject("POST", "/api/platform-payouts", Some(different), 409, "bank_transaction_in_use");
}

#[test]
fn w16_payout_void_reverses_payments_fee_expense_refund_events_and_reconciliation() {
    let mut env = Env::new();
    let f = env.f16();
    env.pay(f.o1, "2026-10-10", 33_000);
    let wh_order = env.order("booth:WH-1", "2026-10-21", Some(f.c2), 33_000, 3_000, Some(3_300));
    let deposit = env.deposit("2026-11-25", "IN-D9", 58_700);

    let orders = [f.o1, wh_order, f.a2, f.a3];
    let states_before: Vec<(Value, Value)> = orders.iter().map(|o| env.order_state(*o)).collect();
    let counts_before = (
        env.count("payment_records"),
        env.count("expenses"),
        env.count("order_receivable_events"),
    );

    let body = payout_json(
        "2026-10-mix",
        Some(deposit),
        vec![
            sale_wh_by_id(wh_order, 33_000, 3_300),
            sale_by_id(f.a2, 22_000),
            sale_by_id(f.a3, 11_000),
            refund_by_id(f.o1, 1_000),
        ],
        (66_000, 3_000, 1_000, 3_300, 58_700),
    );
    let (bid, digest, staged) = env.payout_ok(body.clone());
    assert_eq!(staged["balanced"], true, "{staged}");

    // staged への void は拒否。
    env.reject(
        "POST",
        &format!("{}/void", Env::payout_path(bid)),
        Some(json!({"confirm": true, "reason": "誤り"})),
        409,
        "payout_not_confirmed",
    );

    let out = env.payout_confirm(bid, &digest);
    let payment_ids = ids_of(&out["paymentIds"]);
    let fee_id = out["feeExpenseId"].as_i64().expect("feeExpenseId");
    assert_eq!(payment_ids.len(), 3);
    assert_eq!(ids_of(&out["refundEventIds"]).len(), 1);

    // 確定中はバッチ由来の入金・手数料経費を削除/変更できない。
    env.reject("DELETE", &format!("/api/payments/{}", payment_ids[0]), None, 409, "payment_reconciled");
    env.reject("DELETE", &format!("/api/expenses/{fee_id}"), None, 409, "linked_fee_expense");
    env.reject(
        "PUT",
        &format!("/api/expenses/{fee_id}"),
        Some(Env::expense_body("2026-11-25", 2_000)),
        409,
        "linked_fee_expense",
    );

    let backups_before = env.scalar::<i64>("SELECT COUNT(*) FROM audit_logs WHERE entity_type='row_backup'", []);
    env.payout_void(bid);

    assert_eq!(
        (
            env.count("payment_records"),
            env.count("expenses"),
            env.count("order_receivable_events")
        ),
        counts_before
    );
    for (o, before) in orders.iter().zip(states_before) {
        assert_eq!(env.order_state(*o), before, "注文 {o} の状態が確定前と一致しない");
    }
    assert_eq!(env.match_status(deposit), "unmatched");
    let rstatus: String = env.scalar(
        "SELECT status FROM reconciliations WHERE payout_batch_id=?1",
        [bid],
    );
    assert_eq!(rstatus, "voided");
    let bstatus: String = env.scalar("SELECT status FROM platform_payout_batches WHERE id=?1", [bid]);
    assert_eq!(bstatus, "voided");
    let dangling: i64 = env.scalar(
        "SELECT COUNT(*) FROM platform_payout_lines WHERE batch_id=?1
           AND (payment_id IS NOT NULL OR receivable_event_id IS NOT NULL)",
        [bid],
    );
    assert_eq!(dangling, 0, "行の入金/イベント ID が NULL に戻っていない");
    assert!(
        env.scalar::<i64>("SELECT COUNT(*) FROM audit_logs WHERE entity_type='row_backup'", []) > backups_before,
        "削除バックアップが無い"
    );
    assert_eq!(env.audit_count("platform_payout", "void"), 1);
}

#[test]
fn w16_payout_confirm_and_void_respect_period_guard_and_audit_every_mutation() {
    let mut env = Env::new();
    let f = env.f16();
    let d_oct = env.deposit("2026-10-31", "IN-OCT", 51_920);
    let sep_order = env.order("booth:S-9001", "2026-09-10", Some(f.c2), 1_000, 0, None);
    let d_sep = env.deposit("2026-09-30", "IN-SEP", 1_000);
    env.lock("2026-09");
    env.soft("2026-10");

    // 各操作で監査 platform_payout が 1 件ずつ増える。
    let n = |env: &Env, action: &str| env.audit_count("platform_payout", action);
    let (s0, u0, d0, c0, v0) = (n(&env, "stage"), n(&env, "update"), n(&env, "discard"), n(&env, "confirm"), n(&env, "void"));
    let (x, x_digest, _) = env.payout_ok(base_payout(&f, "x", Some(d_oct)));
    assert_eq!(n(&env, "stage"), s0 + 1);
    let put = env.expect("PUT", &Env::payout_path(x), Some(json!({"note": "更新"})), 200);
    let x_digest = put["digest"].as_str().map(str::to_string).unwrap_or(x_digest);
    assert_eq!(n(&env, "update"), u0 + 1);
    let (y, _, _) = env.payout_ok(payout_json(
        "y",
        None,
        vec![sale_by_id(f.a3, 11_000)],
        (11_000, 0, 0, 0, 11_000),
    ));
    assert_eq!(n(&env, "stage"), s0 + 2);
    env.payout_discard(y);
    assert_eq!(n(&env, "discard"), d0 + 1);

    // 仮締め月: override 無しは 409、有りは成功。
    let confirm_path = format!("{}/confirm", Env::payout_path(x));
    env.soft_blocked("POST", &confirm_path, Env::payout_confirm_body(&x_digest), "2026-10");
    assert_eq!(n(&env, "confirm"), c0);
    let (pay_audits, exp_audits, rec_confirms) = (
        env.audit_like("%payment%"),
        env.audit_like("%expense%"),
        env.audit_count("reconciliation", "confirm"),
    );
    env.expect(
        "POST",
        &confirm_path,
        Some(with_override(Env::payout_confirm_body(&x_digest))),
        200,
    );
    assert_eq!(n(&env, "confirm"), c0 + 1);
    assert!(env.audit_like("%payment%") > pay_audits, "入金の監査が無い");
    assert!(env.audit_like("%expense%") > exp_audits, "経費の監査が無い");
    assert_eq!(env.audit_count("reconciliation", "confirm"), rec_confirms + 1);

    env.ensure_soft("2026-10");
    let void_path = format!("{}/void", Env::payout_path(x));
    env.soft_blocked(
        "POST",
        &void_path,
        json!({"confirm": true, "reason": "精算書誤り"}),
        "2026-10",
    );
    env.expect(
        "POST",
        &void_path,
        Some(with_override(json!({"confirm": true, "reason": "精算書誤り"}))),
        200,
    );
    assert_eq!(n(&env, "void"), v0 + 1);
    assert_eq!(env.match_status(d_oct), "unmatched");

    // hard lock 月は override 付きでも 409 period_locked（DB 不変）。
    let (z, z_digest, _) = env.payout_ok(payout_json(
        "z",
        Some(d_sep),
        vec![sale_by_id(sep_order, 1_000)],
        (1_000, 0, 0, 0, 1_000),
    ));
    env.reject(
        "POST",
        &format!("{}/confirm", Env::payout_path(z)),
        Some(with_override(Env::payout_confirm_body(&z_digest))),
        409,
        "period_locked",
    );
    assert_eq!(env.recon_count_for_batch(z), 0);
}
