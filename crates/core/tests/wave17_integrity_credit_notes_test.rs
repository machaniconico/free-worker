//! Wave 17 Backend（R3）独立受け入れテスト: データ保全強化（17a）& 適格返還請求書・訂正インボイス（17b）。
//!
//! 期待値は SPEC（w17_s6_fable.md）§1〜§3 と、既存の公開エンドポイント・公開関数・投入データからの
//! 独立計算だけから導く。実装ソース（`crates/core/src/`）は参照していない。
//! ハッシュの期待値は SPEC §2.3.1 の式を、このファイル内で `serde_json` + `sha2` + `hex` により
//! 独立に再計算する（プロダクトコードの関数で期待値を作らない）。
//!
//! 禁止事項（SPEC §4）:
//! - `#[ignore]` / 空アサート / `todo!()` は置かない。
//! - 実装の内部関数は呼ばない。呼ぶのは SPEC §2 が公開面として定義した API
//!   （`dispatch` / `dispatch_ipc` / `acquire_data_dir_lock` / `bootstrap_locked` / `migrate` /
//!   `RestoreTicketStore` / `restore_with_ticket` / `write_audit` / `today_agenda`）だけ。
//! - システム時刻・乱数に依存しない（`issuedOn`・`now_ms`・`today` は固定値）。
//! - 書き込みは `TempDir` の中だけ。データは合成のみ（登録番号は `print_views_test` と同じ合成値）。
//!
//! フィクスチャ接続点（SPEC から名前・シグネチャを確定できないもの）。食い違う場合は該当箇所だけを直す
//! （テストの基準は緩めない）:
//! - `use` 行: `services::audit::write_audit` / `services::backup::{RestoreTicketStore, restore_with_ticket}` /
//!   `db::{acquire_data_dir_lock, bootstrap_locked, migrate}` / `router::dispatch_ipc` の配置。
//! - `audit()`: `write_audit(conn, actor, action, entity_type, entity_id, before, after)` の呼び出し 1 か所。
//! - `new_store()`: `RestoreTicketStore` の生成 1 か所（`Default` を想定）。
//! - `Env::add_refund` / `add_legacy_refund` / `mark_refund_status`: `order_receivable_events` / `orders` への
//!   直接 INSERT / UPDATE（wave15 テストと同じ列）。
//! - `insert_dyn`: `restore_test_logs` / `issued_documents` / `document_sequences` の NOT NULL 列を
//!   `PRAGMA table_info` から補完する（列名を決め打ちしない）。

use std::fmt::{Debug, Display};
use std::fs;
use std::path::{Path, PathBuf};

use free_worker_core::db::{
    acquire_data_dir_lock, bootstrap, bootstrap_in_memory, bootstrap_locked, migrate,
};
use free_worker_core::router::{dispatch, dispatch_ipc, ApiResponse, RouterContext};
use free_worker_core::services::agenda::{today_agenda, TodayAgendaOptions};
use free_worker_core::audit::write_audit;
use free_worker_core::services::backup::{
    create_backup_v2, restore_with_ticket, CreateBackupOptions, RestoreTicketStore,
};
use free_worker_core::settings::{get_setting, set_setting};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

// ───────────────────────── 定数 ─────────────────────────

const PASS: &str = "synthetic-passphrase-2026";
const TAX_NO: &str = "T1234567890123";
const ORDER_DATE: &str = "2026-10-05";
const PAID_DATE: &str = "2026-10-06";
const RECEIPT_DATE: &str = "2026-10-07";
const REFUND_DATE_1: &str = "2026-11-10";
const REFUND_DATE_2: &str = "2026-11-20";
const REFUND_DATE_3: &str = "2026-11-25";
const CN_ISSUED_ON: &str = "2026-11-30";
const RESTORE_PATH: &str = "/api/backup/restore";
const RESTORE_REQUIRES_DEDICATED: &str = "restore_requires_dedicated_command";

// ───────────────────────── 汎用ヘルパー ─────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// `H(x) = hex_lower(SHA-256(serde_json::to_vec(&x)))`（SPEC §2.3.1）。
fn ser_hash<T: Serialize>(value: &T) -> String {
    sha256_hex(&serde_json::to_vec(value).expect("serialize for hash"))
}

fn et<E: Debug + Display>(e: &E) -> String {
    format!("{e:?} / {e}")
}

fn is_ts(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 19
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b' ',
            13 | 16 => *c == b':',
            _ => c.is_ascii_digit(),
        })
}

fn scalar_i64(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0))
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn query_values(conn: &Connection, sql: &str) -> Vec<Vec<SqlValue>> {
    let mut stmt = conn.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let n = stmt.column_count();
    let rows = stmt
        .query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, SqlValue>(i))
                .collect::<rusqlite::Result<Vec<SqlValue>>>()
        })
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows
}

fn dump(conn: &Connection, table: &str) -> Vec<Vec<SqlValue>> {
    query_values(conn, &format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
}

fn text_values_of(conn: &Connection, table: &str) -> Vec<String> {
    dump(conn, table)
        .into_iter()
        .flatten()
        .filter_map(|v| match v {
            SqlValue::Text(s) => Some(s),
            _ => None,
        })
        .collect()
}

fn opt_text(v: SqlValue) -> Option<String> {
    match v {
        SqlValue::Null => None,
        SqlValue::Text(s) => Some(s),
        SqlValue::Integer(i) => Some(i.to_string()),
        SqlValue::Real(f) => Some(f.to_string()),
        SqlValue::Blob(b) => Some(String::from_utf8_lossy(&b).to_string()),
    }
}

fn canon_tmp() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().expect("tempdir");
    let dir = fs::canonicalize(tmp.path()).expect("canonicalize tempdir");
    (tmp, dir)
}

/// `PRAGMA table_info` から NOT NULL かつ既定値なしの列を補完して 1 行 INSERT する。
/// `overrides` のうち存在しない列は無視する。値は必ずプレースホルダで渡す。
fn insert_dyn(
    conn: &Connection,
    table: &str,
    overrides: &[(&str, SqlValue)],
) -> rusqlite::Result<i64> {
    let info = query_values(conn, &format!("PRAGMA table_info(\"{table}\")"));
    assert!(!info.is_empty(), "テーブル {table} が存在しない");
    let mut cols: Vec<String> = Vec::new();
    let mut vals: Vec<SqlValue> = Vec::new();
    for row in info {
        let name = match &row[1] {
            SqlValue::Text(s) => s.clone(),
            other => panic!("table_info name: {other:?}"),
        };
        let ty = match &row[2] {
            SqlValue::Text(s) => s.to_uppercase(),
            _ => String::new(),
        };
        let notnull = matches!(row[3], SqlValue::Integer(1));
        let has_default = !matches!(row[4], SqlValue::Null);
        let pk = matches!(row[5], SqlValue::Integer(n) if n > 0);
        if let Some((_, v)) = overrides.iter().find(|(n, _)| *n == name) {
            cols.push(format!("\"{name}\""));
            vals.push(v.clone());
        } else if notnull && !has_default && !pk {
            let v = if ty.contains("INT") {
                SqlValue::Integer(1)
            } else if ty.contains("REAL") || ty.contains("NUM") {
                SqlValue::Real(1.0)
            } else if name.ends_with("_json") {
                SqlValue::Text("{}".to_string())
            } else if name.ends_with("_on") || name.ends_with("_at") || name.contains("date") {
                SqlValue::Text("2026-10-01".to_string())
            } else {
                SqlValue::Text("w17".to_string())
            };
            cols.push(format!("\"{name}\""));
            vals.push(v);
        }
    }
    let marks: Vec<String> = (1..=cols.len()).map(|i| format!("?{i}")).collect();
    let sql = format!(
        "INSERT INTO \"{table}\" ({}) VALUES ({})",
        cols.join(", "),
        marks.join(", ")
    );
    conn.execute(&sql, rusqlite::params_from_iter(vals.iter()))?;
    Ok(conn.last_insert_rowid())
}

fn t(s: &str) -> SqlValue {
    SqlValue::Text(s.to_string())
}

fn n(i: i64) -> SqlValue {
    SqlValue::Integer(i)
}

fn assert_error(res: &ApiResponse, status: u16, code: &str) {
    assert_eq!(res.status, status, "unexpected response: {}", res.body);
    assert_eq!(res.body["error"], code, "unexpected response: {}", res.body);
}

// ───────────────────────── 監査ハッシュ連鎖の独立オラクル ─────────────────────────

#[derive(Clone, Debug)]
struct AuditRow {
    id: i64,
    created_at: String,
    actor: String,
    action: String,
    entity_type: String,
    entity_id: Option<String>,
    before_json: Option<String>,
    after_json: Option<String>,
    prev_hash: Option<String>,
    entry_hash: Option<String>,
}

fn read_audit_rows(conn: &Connection) -> Vec<AuditRow> {
    query_values(
        conn,
        "SELECT id, created_at, actor, action, entity_type, entity_id, before_json, after_json, \
         prev_hash, entry_hash FROM audit_logs ORDER BY id",
    )
    .into_iter()
    .map(|r| {
        let mut it = r.into_iter();
        let id = match it.next().unwrap() {
            SqlValue::Integer(i) => i,
            other => panic!("audit id: {other:?}"),
        };
        let mut next = || opt_text(it.next().unwrap());
        AuditRow {
            id,
            created_at: next().unwrap_or_default(),
            actor: next().unwrap_or_default(),
            action: next().unwrap_or_default(),
            entity_type: next().unwrap_or_default(),
            entity_id: next(),
            before_json: next(),
            after_json: next(),
            prev_hash: next(),
            entry_hash: next(),
        }
    })
    .collect()
}

fn probe_rows(conn: &Connection) -> Vec<AuditRow> {
    read_audit_rows(conn)
        .into_iter()
        .filter(|r| r.entity_type == "w17_probe")
        .collect()
}

fn row_bytes(r: &AuditRow) -> Vec<u8> {
    serde_json::to_vec(&(
        r.id,
        r.created_at.as_str(),
        r.actor.as_str(),
        r.action.as_str(),
        r.entity_type.as_str(),
        r.entity_id.as_deref(),
        r.before_json.as_deref(),
        r.after_json.as_deref(),
    ))
    .expect("row bytes")
}

/// legacy ダイジェスト: `id <= anchor_last_id` の行を id 昇順に `R(row) || "\n"` で連結した SHA-256。
fn legacy_digest(conn: &Connection, anchor_last_id: i64) -> String {
    let mut buf: Vec<u8> = Vec::new();
    for r in read_audit_rows(conn)
        .into_iter()
        .filter(|r| r.id <= anchor_last_id)
    {
        buf.extend(row_bytes(&r));
        buf.push(b'\n');
    }
    sha256_hex(&buf)
}

fn read_anchor(conn: &Connection) -> (i64, i64, Option<String>) {
    conn.query_row(
        "SELECT anchor_last_id, anchor_row_count, anchor_hash FROM audit_chain_anchor WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .expect("audit_chain_anchor の 1 行")
}

fn expected_anchor_hash(conn: &Connection) -> String {
    let (last, count, _) = read_anchor(conn);
    ser_hash(&("FWAUD1-ANCHOR", last, count, legacy_digest(conn, last)))
}

fn expected_entry_hash(r: &AuditRow, prev: &str) -> String {
    ser_hash(&(
        "FWAUD1",
        r.id,
        r.created_at.as_str(),
        r.actor.as_str(),
        r.action.as_str(),
        r.entity_type.as_str(),
        r.entity_id.as_deref(),
        r.before_json.as_deref(),
        r.after_json.as_deref(),
        prev,
    ))
}

/// SPEC §2.3.1 の式だけで連鎖全体を検算し、不整合の説明を返す（空なら健全）。
fn chain_problems(conn: &Connection) -> Vec<String> {
    let mut problems = Vec::new();
    let (last, _count, stored) = read_anchor(conn);
    let expected = expected_anchor_hash(conn);
    if stored.as_deref() != Some(expected.as_str()) {
        problems.push(format!("anchor_hash 不一致: {stored:?} != {expected}"));
    }
    let mut prev = expected;
    for r in read_audit_rows(conn).into_iter().filter(|r| r.id > last) {
        if r.prev_hash.as_deref() != Some(prev.as_str()) {
            problems.push(format!("id {} の prev_hash 不一致: {:?} != {prev}", r.id, r.prev_hash));
        }
        let calc = expected_entry_hash(&r, r.prev_hash.as_deref().unwrap_or(""));
        if r.entry_hash.as_deref() != Some(calc.as_str()) {
            problems.push(format!("id {} の entry_hash 不一致: {:?} != {calc}", r.id, r.entry_hash));
        }
        prev = r.entry_hash.clone().unwrap_or_default();
    }
    problems
}

/// `write_audit` の呼び出し接続点（SPEC §2.3.3: シグネチャは不変）。
fn audit(
    conn: &Connection,
    actor: &str,
    action: &str,
    entity_type: &str,
    entity_id: Option<&str>,
    before: Option<&Value>,
    after: Option<&Value>,
) {
    write_audit(
        conn,
        actor,
        action,
        entity_type,
        entity_id.map(str::to_string),
        before,
        after,
    )
    .expect("write_audit");
}

/// `entity_type = "w17_probe"` の監査行を `count` 件書く（NULL / 非 NULL・日本語を混在）。
fn probe_audits(conn: &Connection, count: usize) {
    for i in 0..count {
        let id = format!("p{i}");
        let before = json!({"番号": i, "メモ": "変更前"});
        let after = json!({"番号": i + 1, "メモ": "変更後・日本語の本文"});
        match i % 3 {
            0 => audit(conn, "tester-ア", "w17.probe", "w17_probe", Some(&id), None, Some(&after)),
            1 => audit(conn, "tester-ア", "w17.probe", "w17_probe", None, Some(&before), Some(&after)),
            _ => audit(conn, "tester-ア", "w17.probe", "w17_probe", Some(&id), Some(&before), None),
        }
    }
}

// ───────────────────────── Env ─────────────────────────

struct Env {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
    seq: u32,
}

impl Env {
    fn with_seed(seed: bool) -> Self {
        let (tmp, data_dir) = canon_tmp();
        let db_file = data_dir.join("free-worker.sqlite");
        let conn = bootstrap(&db_file, seed).expect("bootstrap");
        Self {
            _tmp: tmp,
            ctx: RouterContext { data_dir, db_file },
            conn,
            seq: 0,
        }
    }

    fn new() -> Self {
        Self::with_seed(true)
    }

    fn unseeded() -> Self {
        Self::with_seed(false)
    }

    fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> ApiResponse {
        dispatch(&mut self.conn, &self.ctx, method, path, body)
    }

    fn expect(&mut self, method: &str, path: &str, body: Option<Value>, status: u16) -> Value {
        let r = self.call(method, path, body);
        assert_eq!(r.status, status, "{method} {path}: {}", r.body);
        r.body
    }

    fn count(&self, table: &str) -> i64 {
        scalar_i64(&self.conn, &format!("SELECT COUNT(*) FROM \"{table}\""))
    }

    fn verify(&mut self, query: &str) -> ApiResponse {
        self.call("GET", &format!("/api/audit/verify{query}"), None)
    }

    /// 「何も書かない」検査用のスナップショット（連番・発行済み文書・監査）。
    fn write_snapshot(&self) -> (Vec<Vec<SqlValue>>, Vec<Vec<SqlValue>>, Vec<Vec<SqlValue>>) {
        (
            dump(&self.conn, "document_sequences"),
            dump(&self.conn, "issued_documents"),
            dump(&self.conn, "audit_logs"),
        )
    }

    // ---------------------------------------------------------------- 帳簿フィクスチャ

    fn profile(&mut self, body: Value) {
        self.expect("POST", "/api/profile", Some(body), 201);
    }

    fn profile_qualified(&mut self) {
        self.profile(json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegistrationNumber": TAX_NO,
            "invoiceRegisteredOn": "2024-10-01"
        }));
    }

    fn customer(&mut self, name: &str) -> i64 {
        self.expect("POST", "/api/customers", Some(json!({"displayName": name})), 201)["id"]
            .as_i64()
            .expect("customer id")
    }

    /// 顧客・商品・受注(明細 = `lines` の各税込額)・入金・領収書発行までを作る。
    /// 戻り値は (受注 id, 領収書 documentId, 領収書 doc_no)。
    fn paid_order_with_receipt(
        &mut self,
        order_no: &str,
        buyer: &str,
        lines: &[i64],
        tax: i64,
    ) -> (i64, i64, String) {
        let customer = self.customer(buyer);
        let total: i64 = lines.iter().sum();
        let product = self.expect(
            "POST",
            "/api/products",
            Some(json!({
                "sku": format!("SKU-{order_no}"),
                "title": format!("商品-{order_no}"),
                "productType": "service",
                "priceTaxIncluded": lines[0]
            })),
            201,
        )["id"]
            .as_i64()
            .expect("product id");
        let items: Vec<Value> = lines
            .iter()
            .map(|p| json!({"productId": product, "quantity": 1, "unitPriceTaxIncluded": p}))
            .collect();
        let order = self.expect(
            "POST",
            "/api/sales",
            Some(json!({
                "orderNo": order_no,
                "orderedAt": ORDER_DATE,
                "channel": "direct",
                "subtotalTaxIncluded": total,
                "taxAmount": tax,
                "customerId": customer,
                "items": items
            })),
            201,
        )["id"]
            .as_i64()
            .expect("order id");
        self.expect(
            "POST",
            "/api/payments",
            Some(json!({
                "orderId": order,
                "paidOn": PAID_DATE,
                "amount": total,
                "method": "bank_transfer",
                "feeAmount": 0,
                "withholdingApplied": 0
            })),
            201,
        );
        self.expect(
            "POST",
            &format!("/api/print/receipt/{order}"),
            Some(json!({"issuedOn": RECEIPT_DATE, "deliveryChannel": "paper"})),
            201,
        );
        let (doc_id, doc_no): (i64, String) = self
            .conn
            .query_row(
                "SELECT id, doc_no FROM issued_documents \
                 WHERE order_id = ?1 AND doc_type = 'receipt' AND status = 'issued'",
                params![order],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("発行済み領収書");
        (order, doc_id, doc_no)
    }

    /// 金額既知の返金イベント（`cash_refund` は累積値）を直接追加する。
    fn add_refund(&mut self, order: i64, effective_on: &str, cumulative: i64) -> i64 {
        let candidates = [
            "INSERT INTO order_receivable_events \
             (order_id, kind, effective_on, status, claim_reduction, cash_refund, legacy) \
             VALUES (?1, 'refund', ?2, 'partial', 0, ?3, 0)",
            "INSERT INTO order_receivable_events (order_id, kind, effective_on, status, cash_refund) \
             VALUES (?1, 'refund', ?2, 'partial', ?3)",
        ];
        for sql in candidates {
            if self
                .conn
                .execute(sql, params![order, effective_on, cumulative])
                .is_ok()
            {
                return self.conn.last_insert_rowid();
            }
        }
        panic!("返金イベントを追加できない（order_receivable_events の列を確認）");
    }

    /// 金額が記録されていない旧形式の返金（`legacy=1`、両金額 NULL）。
    fn add_legacy_refund(&mut self, order: i64, effective_on: &str) -> i64 {
        self.conn
            .execute(
                "INSERT INTO order_receivable_events (order_id, kind, effective_on, status, legacy) \
                 VALUES (?1, 'refund', ?2, 'partial', 1)",
                params![order, effective_on],
            )
            .expect("legacy 返金イベント");
        self.conn.last_insert_rowid()
    }

    fn mark_refund_status(&self, order: i64, status: &str) {
        for col in ["refund_status", "refunded_status", "refund_state"] {
            let sql = format!("UPDATE orders SET {col} = ?1 WHERE id = ?2");
            if matches!(self.conn.execute(&sql, params![status, order]), Ok(1)) {
                return;
            }
        }
        panic!("注文 {order} の返金状態を設定できない");
    }

    /// 2026 年の締め状態を固定する（wave15 テストと同じ直接書込み）。
    fn close_year(&mut self, mode: &str) {
        let status = match mode {
            "soft" => "soft_closed",
            "hard" => "hard_locked",
            other => panic!("未知の締めモード: {other}"),
        };
        self.conn
            .execute(
                "INSERT INTO period_closures(period_kind,period_key,status,closed_at)
                 VALUES('year','2026',?1,CURRENT_TIMESTAMP)
                 ON CONFLICT(period_kind,period_key) DO UPDATE SET status=excluded.status,
                    closed_at=CURRENT_TIMESTAMP,reopened_at=NULL,reopen_reason=NULL,
                    reopen_trigger=NULL,unlock_backup_sha256=NULL,updated_at=CURRENT_TIMESTAMP",
                params![status],
            )
            .expect("close year (direct)");
    }

    // ---------------------------------------------------------------- 返還請求書ルート

    fn cn_query(&mut self, event: i64, original: i64, extra: &str) -> ApiResponse {
        self.call(
            "GET",
            &format!(
                "/api/credit-notes/preview?refundEventId={event}&originalDocumentId={original}\
                 &issuedOn={CN_ISSUED_ON}&deliveryChannel=paper{extra}"
            ),
            None,
        )
    }

    fn cn_body(event: i64, original: i64) -> Value {
        json!({
            "refundEventId": event,
            "originalDocumentId": original,
            "issuedOn": CN_ISSUED_ON,
            "deliveryChannel": "paper"
        })
    }

    fn cn_post(&mut self, body: Value) -> ApiResponse {
        self.call("POST", "/api/credit-notes", Some(body))
    }

    fn cn_list(&mut self, order: i64) -> Value {
        self.expect("GET", &format!("/api/credit-notes?orderId={order}"), None, 200)
    }

    fn cn_row(&self, doc_id: i64) -> (String, String, Option<i64>, Option<i64>, Option<String>, i64, i64, String) {
        self.conn
            .query_row(
                "SELECT doc_type, doc_no, refund_event_id, original_document_id, original_doc_no, \
                 amount_tax_included, tax_amount, status FROM issued_documents WHERE id = ?1",
                params![doc_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .expect("issued_documents 行")
    }

    fn doc_id_of_event(&mut self, order: i64, event: i64) -> i64 {
        let list = self.cn_list(order);
        list["items"]
            .as_array()
            .expect("items 配列")
            .iter()
            .find(|i| i["refundEventId"].as_i64() == Some(event))
            .unwrap_or_else(|| panic!("イベント {event} が一覧に無い: {list}"))["issued"]["documentId"]
            .as_i64()
            .expect("issued.documentId")
    }

    fn unique(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }
}

// ───────────────────────── バックアップ / 復元ヘルパー ─────────────────────────

/// marker=SRC の source DB から v2 バックアップ（`.fwbak`）を 1 つ作る。
fn source_backup(passphrase: &str) -> (TempDir, PathBuf) {
    let (tmp, dir) = canon_tmp();
    let db_file = dir.join("source.sqlite");
    let out_dir = dir.join("out");
    fs::create_dir_all(&out_dir).expect("out dir");
    {
        let conn = bootstrap(&db_file, true).expect("bootstrap source");
        set_setting(&conn, "restore_marker", "SRC").expect("marker");
    }
    let entry = create_backup_v2(&db_file, passphrase, &out_dir, CreateBackupOptions::default())
        .expect("create_backup_v2");
    (tmp, PathBuf::from(entry.file_path))
}

fn target_env() -> Env {
    let env = Env::new();
    set_setting(&env.conn, "restore_marker", "TGT").expect("marker");
    env
}

fn marker(conn: &Connection) -> String {
    get_setting(conn, "restore_marker")
        .expect("read marker")
        .expect("marker present")
}

/// 業務テーブル全体の論理ダイジェスト（audit_logs / backup_history と backup_v2:% を除く）。
fn business_digest(conn: &Connection) -> String {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
             AND name NOT IN ('audit_logs', 'backup_history') ORDER BY name",
        )
        .expect("prepare")
        .query_map([], |r| r.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("names");
    let mut hasher = Sha256::new();
    for table in tables {
        let filter = if table == "app_settings" {
            " WHERE key NOT LIKE 'backup_v2:%'"
        } else {
            ""
        };
        let mut rows: Vec<String> = query_values(
            conn,
            &format!("SELECT * FROM \"{table}\"{filter}"),
        )
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
        rows.sort();
        hasher.update(table.as_bytes());
        for row in rows {
            hasher.update(row.as_bytes());
        }
    }
    hex::encode(hasher.finalize())
}

fn new_store() -> RestoreTicketStore {
    RestoreTicketStore::default()
}

fn fwbak(dir: &Path, name: &str, byte: u8, len: usize) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, vec![byte; len]).expect("write synthetic .fwbak");
    p
}

// =====================================================================
// 17a-1 DB 多重起動防止
// =====================================================================

#[test]
fn w17_lock_second_acquire_rejected_with_db_already_open() {
    let (_t1, dir1) = canon_tmp();
    let (_t2, dir2) = canon_tmp();
    let db1 = dir1.join("app.sqlite");

    let (lock1, conn) = bootstrap_locked(&dir1, &db1, true).expect("1 つ目のロックと接続");

    let e = acquire_data_dir_lock(&dir1)
        .err()
        .expect("同じデータディレクトリの 2 回目の取得は失敗する");
    let text = et(&e);
    assert!(text.contains("db_already_open"), "{text}");
    assert!(text.contains("Conflict"), "{text}");
    assert!(text.contains("使用中"), "メッセージは日本語で『使用中』を含む: {text}");

    // 2 つ目の bootstrap_locked は失敗し、DB ファイルを開かない（作らない）。
    let db_other = dir1.join("must-not-be-created.sqlite");
    let e = bootstrap_locked(&dir1, &db_other, true)
        .err()
        .expect("bootstrap_locked の 2 回目も失敗する");
    let text = et(&e);
    assert!(text.contains("db_already_open"), "{text}");
    assert!(text.contains("使用中"), "{text}");
    assert!(
        !db_other.exists(),
        "ロック失敗時は DB ファイルを開かない / マイグレーションしない"
    );

    // 別のデータディレクトリは同時に取得できる。
    let lock2 = acquire_data_dir_lock(&dir2).expect("別ディレクトリは同時に取得できる");

    // 失敗後も先行接続は読み書きできる。
    set_setting(&conn, "w17_probe", "alive").expect("先行接続で書込み");
    assert_eq!(
        get_setting(&conn, "w17_probe").expect("read"),
        Some("alive".to_string())
    );
    drop(lock2);
    drop(lock1);
}

#[test]
fn w17_lock_reacquired_after_drop_with_leftover_lock_file() {
    let (_t, dir) = canon_tmp();
    let lock_path = dir.join(".free-worker-instance.lock");

    let first = acquire_data_dir_lock(&dir).expect("初回取得");
    assert!(lock_path.exists(), "ロックファイルは削除されず残る前提");
    drop(first);
    assert!(lock_path.exists(), "drop 後もロックファイルを削除しない");

    // 任意内容が書き込まれていても、ファイルの有無・内容に依存せず再取得できる。
    fs::write(&lock_path, b"pid=99999\nstale lock contents\n").expect("garbage");
    let second = acquire_data_dir_lock(&dir).expect("残ったロックファイルでも再取得できる");
    drop(second);
    let third = acquire_data_dir_lock(&dir).expect("さらに再取得できる");
    drop(third);

    // 通常ファイル以外（シンボリックリンク・ディレクトリ）は db_already_open 以外のエラーで拒否する。
    #[cfg(unix)]
    {
        let target = dir.join("elsewhere.txt");
        fs::write(&target, b"x").expect("symlink target");
        fs::remove_file(&lock_path).expect("remove lock file");
        std::os::unix::fs::symlink(&target, &lock_path).expect("symlink");
        let e = acquire_data_dir_lock(&dir)
            .err()
            .expect("シンボリックリンクのロックファイルは拒否される");
        assert!(!et(&e).contains("db_already_open"), "{}", et(&e));
        fs::remove_file(&lock_path).expect("remove symlink");
    }
    if lock_path.exists() {
        fs::remove_file(&lock_path).expect("remove lock file");
    }
    fs::create_dir(&lock_path).expect("directory as lock path");
    let e = acquire_data_dir_lock(&dir)
        .err()
        .expect("ディレクトリのロックファイルは拒否される");
    assert!(!et(&e).contains("db_already_open"), "{}", et(&e));
}

// =====================================================================
// 17a-2 本復元の保護
// =====================================================================

#[test]
fn w17_ipc_dispatch_rejects_generic_backup_restore() {
    let (_src_tmp, backup) = source_backup(PASS);
    let mut env = target_env();
    let body = json!({
        "filePath": backup.to_str().expect("utf8 path"),
        "passphrase": PASS,
        "confirmOverwrite": true
    });

    let digest_before = business_digest(&env.conn);
    let audit_before = env.count("audit_logs");
    let history_before = env.count("backup_history");

    for method in ["POST", "post"] {
        for path in [RESTORE_PATH, "/api/backup/restore?x=1"] {
            let res = dispatch_ipc(&mut env.conn, &env.ctx, method, path, Some(body.clone()));
            assert_eq!(res.status, 403, "{method} {path}: {}", res.body);
            assert_eq!(res.body["error"], RESTORE_REQUIRES_DEDICATED, "{}", res.body);
            assert_eq!(
                res.body["message"], "本復元は専用の復元画面からのみ実行できます。",
                "{}",
                res.body
            );
        }
    }

    assert_eq!(business_digest(&env.conn), digest_before, "業務テーブルは不変");
    assert_eq!(env.count("audit_logs"), audit_before, "監査行も書かない");
    assert_eq!(env.count("backup_history"), history_before);
    assert_eq!(marker(&env.conn), "TGT", "復元は実行されていない");
}

#[test]
fn w17_ipc_dispatch_passes_other_routes_and_core_dispatch_keeps_restore_route() {
    let (_src_tmp, backup) = source_backup(PASS);
    let mut env = target_env();

    let list = dispatch_ipc(&mut env.conn, &env.ctx, "GET", "/api/backup", None);
    assert_eq!(list.status, 200, "{}", list.body);

    let made = dispatch_ipc(
        &mut env.conn,
        &env.ctx,
        "POST",
        "/api/backup",
        Some(json!({"passphrase": PASS})),
    );
    assert!(
        made.status == 200 || made.status == 201,
        "POST /api/backup は素通しで成功する: {} {}",
        made.status,
        made.body
    );

    // コアの dispatch の本復元ルートは残っている（確認なしは従来どおり 400）。
    let res = env.call(
        "POST",
        RESTORE_PATH,
        Some(json!({
            "filePath": backup.to_str().expect("utf8 path"),
            "passphrase": PASS,
            "confirmOverwrite": false
        })),
    );
    assert_error(&res, 400, "restore_confirmation_required");
    assert_eq!(marker(&env.conn), "TGT");
}

#[test]
fn w17_restore_ticket_is_single_use() {
    let (_t, dir) = canon_tmp();
    let file = fwbak(&dir, "a.fwbak", b'A', 64);
    let store = new_store();

    let t1 = store.issue(&file, 1_000).expect("issue");
    let path = store.redeem(&t1.ticket, 2_000).expect("1 回目の redeem は成功する");
    assert_eq!(path, fs::canonicalize(&file).expect("canonicalize"));
    let e = store.redeem(&t1.ticket, 2_001).expect_err("2 回目は失敗する");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));

    // 未知トークンは invalid で、格納中の正規チケットを消費しない。
    let t2 = store.issue(&file, 3_000).expect("issue");
    let e = store
        .redeem("00000000000000000000000000000000", 3_001)
        .expect_err("未知トークン");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));
    let path = store
        .redeem(&t2.ticket, 3_002)
        .expect("未知トークンの後も正規チケットは有効");
    assert_eq!(path, fs::canonicalize(&file).expect("canonicalize"));
}

#[test]
fn w17_restore_ticket_expires_at_ttl_boundary() {
    let (_t, dir) = canon_tmp();
    let file = fwbak(&dir, "ttl.fwbak", b'T', 48);
    let store = new_store();
    let issued = 10_000_i64;

    let a = store.issue(&file, issued).expect("issue");
    store
        .redeem(&a.ticket, issued + 599_999)
        .expect("TTL 直前（599_999ms）は成功する");

    let b = store.issue(&file, issued).expect("issue");
    let e = store
        .redeem(&b.ticket, issued + 600_000)
        .expect_err("600_000ms ちょうどは期限切れ");
    assert!(et(&e).contains("restore_ticket_expired"), "{}", et(&e));
    let e = store
        .redeem(&b.ticket, issued + 1)
        .expect_err("期限切れ判定後の同トークンは使用済み");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));

    let c = store.issue(&file, issued).expect("issue");
    let e = store
        .redeem(&c.ticket, issued - 1)
        .expect_err("負の経過は期限切れ扱い");
    assert!(et(&e).contains("restore_ticket_expired"), "{}", et(&e));
}

#[test]
fn w17_restore_ticket_rejects_file_swapped_after_selection() {
    let (_t, dir) = canon_tmp();
    let store = new_store();

    // (a) 同サイズ・別内容に差し替え
    let file = fwbak(&dir, "swap.fwbak", b'A', 64);
    let ticket = store.issue(&file, 1_000).expect("issue");
    fs::write(&file, vec![b'B'; 64]).expect("overwrite same size");
    let e = store.redeem(&ticket.ticket, 2_000).expect_err("同サイズ別内容");
    assert!(et(&e).contains("restore_file_changed"), "{}", et(&e));
    let e = store.redeem(&ticket.ticket, 2_001).expect_err("消費済み");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));

    // (b) サイズ変更
    let file = fwbak(&dir, "grow.fwbak", b'A', 64);
    let ticket = store.issue(&file, 1_000).expect("issue");
    fs::write(&file, vec![b'A'; 80]).expect("grow");
    let e = store.redeem(&ticket.ticket, 2_000).expect_err("サイズ変更");
    assert!(et(&e).contains("restore_file_changed"), "{}", et(&e));
    let e = store.redeem(&ticket.ticket, 2_001).expect_err("消費済み");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));

    // (c) 削除
    let file = fwbak(&dir, "gone.fwbak", b'A', 64);
    let ticket = store.issue(&file, 1_000).expect("issue");
    fs::remove_file(&file).expect("delete");
    let e = store.redeem(&ticket.ticket, 2_000).expect_err("削除");
    assert!(et(&e).contains("restore_file_changed"), "{}", et(&e));
    let e = store.redeem(&ticket.ticket, 2_001).expect_err("消費済み");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));
}

#[test]
fn w17_restore_ticket_issue_validates_path_and_supersedes_previous() {
    let (_t, dir) = canon_tmp();
    let store = new_store();

    let sub = dir.join("a-directory.fwbak");
    fs::create_dir(&sub).expect("dir");
    let e = store.issue(&sub, 1_000).err().expect("ディレクトリは拒否");
    assert!(et(&e).contains("restore_file_invalid"), "{}", et(&e));

    let e = store
        .issue(&dir.join("missing.fwbak"), 1_000)
        .err()
        .expect("不存在パスは拒否");
    assert!(et(&e).contains("restore_file_invalid"), "{}", et(&e));

    let wrong_ext = dir.join("backup.zip");
    fs::write(&wrong_ext, b"x").expect("write");
    let e = store.issue(&wrong_ext, 1_000).err().expect("拡張子違いは拒否");
    assert!(et(&e).contains("restore_file_invalid"), "{}", et(&e));

    // 大文字小文字を無視して `.fwbak` を受け付ける。
    let upper = fwbak(&dir, "UPPER.FWBAK", b'U', 32);
    store.issue(&upper, 1_000).expect("拡張子は大文字小文字を無視する");

    // 2 枚目の発行で 1 枚目は無効になる。
    let file = fwbak(&dir, "two.fwbak", b'Z', 96);
    let first = store.issue(&file, 5_000).expect("issue 1");
    let second = store.issue(&file, 5_100).expect("issue 2");
    let e = store.redeem(&first.ticket, 5_200).expect_err("1 枚目は無効");
    assert!(et(&e).contains("restore_ticket_invalid"), "{}", et(&e));

    // 表示用 JSON: 4 キーのみ、32 桁 hex、絶対パスを含まない。
    let json = serde_json::to_value(&second).expect("ticket json");
    let mut keys: Vec<&str> = json
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["expiresAtMs", "fileName", "sizeBytes", "ticket"], "{json}");
    assert!(is_hex(json["ticket"].as_str().expect("ticket"), 32), "{json}");
    assert_eq!(json["fileName"], "two.fwbak");
    assert_eq!(json["sizeBytes"], 96);
    assert_eq!(json["expiresAtMs"], 5_100 + 600_000);
    let text = json.to_string();
    assert!(
        !text.contains(dir.to_str().expect("utf8")),
        "絶対パスを含んではいけない: {text}"
    );
    store.redeem(&second.ticket, 5_300).expect("2 枚目は有効");
}

#[test]
fn w17_restore_with_ticket_requires_confirmation_then_restores() {
    let (_src_tmp, backup) = source_backup(PASS);
    let mut env = target_env();
    let store = new_store();
    let now = 1_000_000_i64;
    let ticket = store.issue(&backup, now).expect("issue");

    let body = |confirm: bool| {
        Some(json!({
            "ticket": ticket.ticket,
            "passphrase": PASS,
            "confirmOverwrite": confirm
        }))
    };

    // 確認なしは 400 で、チケットは消費されない。
    let res = restore_with_ticket(&mut env.conn, &env.ctx, &store, body(false), now + 1_000);
    assert_error(&res, 400, "restore_confirmation_required");
    assert_eq!(marker(&env.conn), "TGT", "確認なしでは復元されない");

    // 同じチケットで confirmOverwrite:true にすると成功し、バックアップ時点に戻る。
    let res = restore_with_ticket(&mut env.conn, &env.ctx, &store, body(true), now + 2_000);
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["restored"], true, "{}", res.body);
    assert_eq!(marker(&env.conn), "SRC", "バックアップ時点のデータに戻る");

    // 同チケットの再送は invalid。
    let res = restore_with_ticket(&mut env.conn, &env.ctx, &store, body(true), now + 3_000);
    assert_error(&res, 400, "restore_ticket_invalid");

    // pre_restore 履歴と restore 監査行が存在する。
    assert!(
        scalar_i64(
            &env.conn,
            "SELECT COUNT(*) FROM backup_history WHERE kind = 'pre_restore'"
        ) >= 1,
        "pre_restore 履歴が無い"
    );
    assert!(
        scalar_i64(
            &env.conn,
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'restore' AND entity_type = 'backup'"
        ) >= 1,
        "restore 監査行が無い"
    );
}

// =====================================================================
// 17a-3 監査ログハッシュ連鎖
// =====================================================================

/// 0024 より前のスキーマまでを適用した DB を作る（SPEC §3 の手順）。
fn pre0024_conn(db_file: &Path) -> Connection {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for dir in [root.join("../../packages/core/migrations"), root.join("migrations")] {
        let rd = fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        for entry in rd {
            let p = entry.expect("dir entry").path();
            if p.extension().and_then(|e| e.to_str()) == Some("sql") {
                let name = p.file_name().expect("name").to_string_lossy().to_string();
                if name.as_str() < "0024_" {
                    files.push((name, p));
                }
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(files.len() >= 23, "0001〜0023 が揃っている前提: {}", files.len());

    let conn = Connection::open(db_file).expect("open legacy db");
    conn.execute_batch(
        "CREATE TABLE schema_migrations(name TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);",
    )
    .expect("schema_migrations");
    for (name, path) in files {
        let sql = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        conn.execute_batch(&sql)
            .unwrap_or_else(|e| panic!("{name} の適用に失敗: {e}"));
        conn.execute("INSERT INTO schema_migrations(name) VALUES (?1)", params![name])
            .expect("register migration");
    }
    conn
}

fn run_migrate(conn: &mut Connection) -> Vec<String> {
    migrate(conn)
        .expect("migrate")
        .applied
        .into_iter()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn w17_migration_0024_seals_anchor_over_existing_audit_rows() {
    let (_t, dir) = canon_tmp();
    let db_file = dir.join("legacy.sqlite");
    let mut conn = pre0024_conn(&db_file);
    let masked = sha256_hex(b"synthetic-tax-number");

    let after_masked = format!("{{\"invoiceRegistrationNumberSha256\":\"{masked}\"}}");
    let legacy: [(i64, &str, &str, &str, &str, Option<&str>, Option<&str>, Option<&str>); 3] = [
        (1, "2026-10-01 09:00:00", "local", "create", "customers", Some("1"), None, Some("{\"displayName\":\"旧顧客\"}")),
        (2, "2026-10-02 10:30:00", "local", "update", "customers", Some("1"), Some("{\"displayName\":\"旧顧客\"}"), Some("{\"displayName\":\"旧顧客A\"}")),
        (3, "2026-10-03 11:45:00", "local", "update", "business_profiles", Some("1"), None, Some(after_masked.as_str())),
    ];
    for row in &legacy {
        conn.execute(
            "INSERT INTO audit_logs(id, created_at, actor, action, entity_type, entity_id, before_json, after_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7],
        )
        .expect("legacy audit row");
    }
    let cols = "id, created_at, actor, action, entity_type, entity_id, before_json, after_json";
    let before = query_values(&conn, &format!("SELECT {cols} FROM audit_logs ORDER BY id"));
    assert_eq!(before.len(), 3);

    let applied = run_migrate(&mut conn);
    assert_eq!(applied, vec!["0024_audit_chain_and_credit_notes.sql".to_string()]);

    // 既存列は 1 バイトも変わらず、prev_hash / entry_hash は NULL のまま。
    let after = query_values(&conn, &format!("SELECT {cols} FROM audit_logs ORDER BY id"));
    assert_eq!(after, before, "既存 3 行の既存列は不変");
    assert_eq!(
        scalar_i64(
            &conn,
            "SELECT COUNT(*) FROM audit_logs WHERE prev_hash IS NOT NULL OR entry_hash IS NOT NULL"
        ),
        0,
        "legacy 行へハッシュをバックフィルしない"
    );

    // アンカーは §2.3.1 の式（リテラルの legacy 行から独立に計算）と一致する。
    let mut buf: Vec<u8> = Vec::new();
    for row in &legacy {
        buf.extend(serde_json::to_vec(row).expect("row bytes"));
        buf.push(b'\n');
    }
    let expected_anchor = ser_hash(&("FWAUD1-ANCHOR", 3_i64, 3_i64, sha256_hex(&buf)));
    let (last, count, stored) = read_anchor(&conn);
    assert_eq!((last, count), (3, 3));
    assert_eq!(stored.as_deref(), Some(expected_anchor.as_str()));

    // 再度 migrate してもアンカー行は不変。
    let anchor_before = query_values(&conn, "SELECT * FROM audit_chain_anchor");
    let again = run_migrate(&mut conn);
    assert!(again.is_empty(), "適用済みなら何も適用しない: {again:?}");
    assert_eq!(query_values(&conn, "SELECT * FROM audit_chain_anchor"), anchor_before);

    // その後の write_audit は id=4、prev_hash=anchor_hash。
    audit(&conn, "tester", "w17.probe", "w17_probe", Some("p"), None, Some(&json!({"k": 1})));
    let rows = read_audit_rows(&conn);
    let r4 = rows.iter().find(|r| r.id == 4).expect("id=4 の行");
    assert_eq!(r4.prev_hash.as_deref(), Some(expected_anchor.as_str()));
    assert_eq!(
        r4.entry_hash.as_deref(),
        Some(expected_entry_hash(r4, &expected_anchor).as_str())
    );

    // verify は ok:true、legacyCount=3。
    let ctx = RouterContext { data_dir: dir.clone(), db_file: db_file.clone() };
    let res = dispatch(&mut conn, &ctx, "GET", "/api/audit/verify", None);
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], true, "{}", res.body);
    assert_eq!(res.body["legacyCount"], 3, "{}", res.body);
    assert_eq!(res.body["chainedCount"], 1, "{}", res.body);

    // legacy 行を 1 列書き換えると legacy_modified。
    conn.execute("UPDATE audit_logs SET after_json = ?1 WHERE id = 2", params!["{\"displayName\":\"改ざん\"}"])
        .expect("tamper legacy");
    let res = dispatch(&mut conn, &ctx, "GET", "/api/audit/verify", None);
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], false, "{}", res.body);
    assert_eq!(res.body["status"], "broken", "{}", res.body);
    assert_eq!(res.body["firstBreak"]["kind"], "legacy_modified", "{}", res.body);
}

#[test]
fn w17_audit_entry_hash_matches_spec_formula() {
    let env = Env::unseeded();
    let (anchor_last, anchor_count, _) = read_anchor(&env.conn);
    assert_eq!((anchor_last, anchor_count), (0, 0), "新規 DB のアンカーは 0 / 0");
    let empty_anchor = ser_hash(&("FWAUD1-ANCHOR", 0_i64, 0_i64, sha256_hex(b"")));
    assert_eq!(expected_anchor_hash(&env.conn), empty_anchor);

    let preceding = read_audit_rows(&env.conn).last().cloned();
    probe_audits(&env.conn, 3);

    let rows = probe_rows(&env.conn);
    assert_eq!(rows.len(), 3);
    // 1 件目は entity_id NULL、2 件目は before NULL でないなど、NULL / 非 NULL が混在している。
    assert!(rows.iter().any(|r| r.entity_id.is_none()));
    assert!(rows.iter().any(|r| r.before_json.is_none()));
    assert!(rows.iter().any(|r| r.after_json.is_none()));
    assert!(rows.iter().any(|r| r.after_json.as_deref().is_some_and(|s| s.contains("日本語"))));

    let mut prev = match preceding {
        Some(p) => p.entry_hash.expect("先行行も連鎖済み"),
        None => empty_anchor.clone(),
    };
    let mut last_id: Option<i64> = None;
    for r in &rows {
        assert!(is_ts(&r.created_at), "created_at は UTC の YYYY-MM-DD HH:MM:SS: {}", r.created_at);
        assert_eq!(r.prev_hash.as_deref(), Some(prev.as_str()), "id {} の prev_hash", r.id);
        let expected = expected_entry_hash(r, &prev);
        assert_eq!(r.entry_hash.as_deref(), Some(expected.as_str()), "id {} の entry_hash", r.id);
        assert!(is_hex(&expected, 64));
        if let Some(l) = last_id {
            assert_eq!(r.id, l + 1, "id は連番");
        }
        last_id = Some(r.id);
        prev = expected;
    }
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
}

#[test]
fn w17_audit_verify_detects_modified_row() {
    let mut env = Env::unseeded();
    probe_audits(&env.conn, 5);
    let rows = probe_rows(&env.conn);
    let third = rows[2].id;
    env.conn
        .execute(
            "UPDATE audit_logs SET after_json = ?1 WHERE id = ?2",
            params!["{\"改ざん\":true}", third],
        )
        .expect("tamper");

    let before = env.count("audit_logs");
    let res = env.verify("");
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], false, "{}", res.body);
    assert_eq!(res.body["status"], "broken", "{}", res.body);
    assert_eq!(res.body["firstBreak"], json!({"kind": "entry_hash_mismatch", "id": third}), "{}", res.body);
    assert_eq!(res.body["breakCount"], 1, "{}", res.body);
    assert_eq!(env.count("audit_logs"), before, "verify は監査行を書かない");
}

#[test]
fn w17_audit_verify_detects_deleted_row() {
    // 中間行の削除。
    let mut env = Env::unseeded();
    probe_audits(&env.conn, 5);
    let rows = probe_rows(&env.conn);
    env.conn
        .execute("DELETE FROM audit_logs WHERE id = ?1", params![rows[2].id])
        .expect("delete middle");
    let res = env.verify("");
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], false, "{}", res.body);
    assert_eq!(
        res.body["firstBreak"],
        json!({"kind": "prev_hash_mismatch", "id": rows[3].id}),
        "{}",
        res.body
    );

    // 末尾行の削除はパラメータ無しでは検知できない（限界の明示）。
    let mut env = Env::unseeded();
    probe_audits(&env.conn, 5);
    let rows = probe_rows(&env.conn);
    let head = rows.last().expect("head").clone();
    let head_hash = head.entry_hash.clone().expect("head hash");
    env.conn
        .execute("DELETE FROM audit_logs WHERE id = ?1", params![head.id])
        .expect("delete tail");

    let res = env.verify("");
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], true, "末尾削除はチェーン単体では検知できない: {}", res.body);
    let limits = res.body["limitations"].as_array().expect("limitations");
    assert!(
        limits.iter().any(|l| l == "tail_truncation_requires_expected_head"),
        "{}",
        res.body
    );

    // 控えた head を渡すと検知する。
    let res = env.verify(&format!("?expectedHeadId={}&expectedHeadHash={head_hash}", head.id));
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], false, "{}", res.body);
    assert_eq!(res.body["firstBreak"]["kind"], "expected_head_missing", "{}", res.body);
    assert_eq!(res.body["firstBreak"]["id"], Value::Null, "{}", res.body);

    // 片方のみの指定は 400。
    let res = env.verify(&format!("?expectedHeadId={}", head.id));
    assert_error(&res, 400, "invalid_payload");
}

#[test]
fn w17_audit_verify_detects_reordered_rows() {
    let mut env = Env::unseeded();
    probe_audits(&env.conn, 5);
    let rows = probe_rows(&env.conn);
    let (r2, r4) = (rows[1].clone(), rows[3].clone());

    // 一意索引に当たらないよう、一時的に r4 のハッシュを外してから内容（id 以外）を入れ替える。
    env.conn
        .execute(
            "UPDATE audit_logs SET prev_hash = NULL, entry_hash = NULL WHERE id = ?1",
            params![r4.id],
        )
        .expect("detach r4 hashes");
    let set_row = |conn: &Connection, id: i64, src: &AuditRow| {
        conn.execute(
            "UPDATE audit_logs SET created_at=?1, actor=?2, action=?3, entity_type=?4, entity_id=?5, \
             before_json=?6, after_json=?7, prev_hash=?8, entry_hash=?9 WHERE id=?10",
            params![
                src.created_at,
                src.actor,
                src.action,
                src.entity_type,
                src.entity_id,
                src.before_json,
                src.after_json,
                src.prev_hash,
                src.entry_hash,
                id
            ],
        )
        .expect("swap row content");
    };
    set_row(&env.conn, r2.id, &r4);
    set_row(&env.conn, r4.id, &r2);

    let res = env.verify("");
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["ok"], false, "{}", res.body);
    assert_eq!(res.body["firstBreak"]["id"], r2.id, "{}", res.body);
    assert_eq!(res.body["firstBreak"]["kind"], "prev_hash_mismatch", "{}", res.body);
}

#[test]
fn w17_audit_rollback_leaves_chain_contiguous() {
    let mut env = Env::unseeded();
    probe_audits(&env.conn, 2);
    let last_before = read_audit_rows(&env.conn).pop().expect("last row");
    let count_before = env.count("audit_logs");

    // ROLLBACK した分は行もチェーンも残らない。
    {
        let tx = env.conn.transaction().expect("begin");
        audit(&tx, "tester", "w17.rollback", "w17_rollback", Some("x"), None, Some(&json!({"k": "巻き戻し"})));
        tx.rollback().expect("rollback");
    }
    assert_eq!(env.count("audit_logs"), count_before, "ロールバック分の行は存在しない");
    assert_eq!(
        scalar_i64(&env.conn, "SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'w17_rollback'"),
        0
    );

    // 続く別トランザクションの COMMIT 行は、ロールバック前の最終行に連なる。
    {
        let tx = env.conn.transaction().expect("begin");
        audit(&tx, "tester", "w17.commit", "w17_commit", Some("y"), None, Some(&json!({"k": "確定"})));
        tx.commit().expect("commit");
    }
    let rows = read_audit_rows(&env.conn);
    let new_row = rows.last().expect("new row");
    assert_eq!(new_row.id, last_before.id + 1, "id は連続（欠番を残さない）");
    assert_eq!(new_row.prev_hash, last_before.entry_hash);
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
    let res = env.verify("");
    assert_eq!(res.body["ok"], true, "{}", res.body);

    // 同一ファイル DB を 2 接続で交互に autocommit write_audit しても連鎖は壊れない。
    let conn2 = bootstrap(&env.ctx.db_file, false).expect("second connection");
    for i in 0..2 {
        audit(&env.conn, "c1", "w17.alt", "w17_alt", Some(&format!("a{i}")), None, Some(&json!({"conn": 1, "i": i})));
        audit(&conn2, "c2", "w17.alt", "w17_alt", Some(&format!("b{i}")), None, Some(&json!({"conn": 2, "i": i})));
    }
    assert_eq!(
        scalar_i64(&env.conn, "SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'w17_alt'"),
        4
    );
    assert_eq!(
        scalar_i64(
            &env.conn,
            "SELECT COUNT(*) FROM (SELECT prev_hash FROM audit_logs WHERE prev_hash IS NOT NULL \
             GROUP BY prev_hash HAVING COUNT(*) > 1)"
        ),
        0,
        "prev_hash の重複（分岐）が無い"
    );
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
    let res = env.verify("");
    assert_eq!(res.body["ok"], true, "{}", res.body);
}

#[test]
fn w17_audit_chain_survives_live_restore() {
    let mut env = Env::new();
    probe_audits(&env.conn, 2);
    let backup_time_last = read_audit_rows(&env.conn).pop().expect("last row at backup time");

    let out = TempDir::new().expect("out dir");
    let entry = create_backup_v2(&env.ctx.db_file, PASS, out.path(), CreateBackupOptions::default())
        .expect("create_backup_v2");
    probe_audits(&env.conn, 3);
    assert_eq!(probe_rows(&env.conn).len(), 5);

    let res = env.call(
        "POST",
        RESTORE_PATH,
        Some(json!({
            "filePath": entry.file_path,
            "passphrase": PASS,
            "confirmOverwrite": true
        })),
    );
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.body["restored"], true, "{}", res.body);

    assert_eq!(probe_rows(&env.conn).len(), 2, "バックアップ後に足した 3 行は巻き戻る");
    let rows = read_audit_rows(&env.conn);
    // AGENTS 不変条件 5: pre_restore 履歴作成も audit_logs に記録するため、
    // 復元後の末尾 2 行は [create(backup/pre_restore), restore(backup)] になる。
    assert!(rows.len() >= 2, "復元後の末尾に 2 行以上ある");
    let last = rows.last().expect("last row");
    let prev_row = &rows[rows.len() - 2];
    assert_eq!(last.action, "restore");
    assert_eq!(last.entity_type, "backup");
    assert_eq!(prev_row.action, "create");
    assert_eq!(prev_row.entity_type, "backup");
    assert_eq!(
        prev_row.prev_hash, backup_time_last.entry_hash,
        "pre_restore の create 行はバックアップ時点の末尾に連なる"
    );
    assert_eq!(
        last.prev_hash, prev_row.entry_hash,
        "restore 行は pre_restore の create 行に連なる"
    );
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
    assert_eq!(env.verify("").body["ok"], true);

    // 復元後に追加した行も連鎖する。
    probe_audits(&env.conn, 1);
    let rows = read_audit_rows(&env.conn);
    let added = rows.last().expect("added row");
    let restore_row = &rows[rows.len() - 2];
    assert_eq!(restore_row.action, "restore");
    assert_eq!(added.prev_hash, restore_row.entry_hash);
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
    let res = env.verify("");
    assert_eq!(res.body["ok"], true, "{}", res.body);
}

#[test]
fn w17_audit_chain_keeps_tax_number_masked() {
    let mut env = Env::unseeded();
    env.profile(json!({
        "tradeName": "テスト商店",
        "taxationMethod": "general",
        "invoiceRegistrationNumber": TAX_NO,
        "invoiceRegisteredOn": "2024-10-01"
    }));

    let rows = read_audit_rows(&env.conn);
    assert!(!rows.is_empty(), "プロフィール作成で監査行が書かれる");
    for r in &rows {
        for text in [r.before_json.as_deref(), r.after_json.as_deref(), r.prev_hash.as_deref(), r.entry_hash.as_deref()]
            .into_iter()
            .flatten()
        {
            assert!(!text.contains(TAX_NO), "監査行 {} に平文の登録番号: {text}", r.id);
        }
    }
    assert!(
        text_values_of(&env.conn, "audit_logs").iter().all(|s| !s.contains(TAX_NO)),
        "audit_logs のどこにも平文の登録番号が無い"
    );

    // 保存済み（マスク後）JSON 文字列から再計算した entry_hash と一致する。
    assert!(chain_problems(&env.conn).is_empty(), "{:?}", chain_problems(&env.conn));
    let profile_row = rows
        .iter()
        .find(|r| r.after_json.as_deref().is_some_and(|s| s.contains("テスト商店")))
        .unwrap_or_else(|| panic!("プロフィールの監査行が見つからない: {rows:?}"));
    assert_eq!(
        profile_row.entry_hash.as_deref(),
        Some(expected_entry_hash(profile_row, profile_row.prev_hash.as_deref().unwrap_or("")).as_str())
    );
    let res = env.verify("");
    assert_eq!(res.body["ok"], true, "{}", res.body);
}

// =====================================================================
// 17a-4 復元ドリル Agenda 通知
// =====================================================================

fn drill_alerts(conn: &Connection, today: &str) -> Vec<Value> {
    let alerts = today_agenda(
        conn,
        Some(today),
        TodayAgendaOptions { soon_days: Some(14), stale_days: None },
    )
    .expect("today_agenda")
    .alerts;
    serde_json::to_value(&alerts)
        .expect("alerts json")
        .as_array()
        .expect("alerts 配列")
        .iter()
        .filter(|a| a["kind"] == "restore_drill")
        .cloned()
        .collect()
}

fn aref(alert: &Value) -> &Value {
    if alert.get("ref").is_some() {
        &alert["ref"]
    } else {
        &alert["reference"]
    }
}

fn due_of(alert: &Value) -> &Value {
    if alert.get("dueDate").is_some() {
        &alert["dueDate"]
    } else {
        &alert["due_date"]
    }
}

fn add_restore_test(conn: &Connection, tested_at: &str, result: &str) {
    insert_dyn(
        conn,
        "restore_test_logs",
        &[("tested_at", t(tested_at)), ("result", t(result))],
    )
    .expect("restore_test_logs 行");
}

fn add_backup_history(conn: &Connection, created_at: &str) {
    conn.execute(
        "INSERT INTO backup_history(file_path,sha256,size_bytes,created_at) VALUES('test','x',1,?1)",
        params![created_at],
    )
    .expect("backup_history 行");
}

#[test]
fn w17_agenda_restore_drill_alerts_after_90_days_boundary() {
    let conn = bootstrap_in_memory(false).expect("in-memory");
    add_restore_test(&conn, "2026-07-01 10:00:00", "success");

    // 最終成功日 2026-07-01 から、ちょうど 90 日後（2026-09-29）では出さない。
    assert!(drill_alerts(&conn, "2026-09-29").is_empty(), "ちょうど 90 日は出さない");
    assert!(drill_alerts(&conn, "2026-09-01").is_empty(), "90 日以内は出さない");

    // 91 日後（2026-09-30）では出る。
    let alerts = drill_alerts(&conn, "2026-09-30");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    let a = &alerts[0];
    assert_eq!(a["severity"], "overdue", "{a}");
    assert_eq!(aref(a)["reason"], "stale", "{a}");
    assert_eq!(aref(a)["daysSince"], 91, "{a}");
    assert_eq!(aref(a)["intervalDays"], 90, "{a}");
    assert_eq!(aref(a)["lastSuccessOn"], "2026-07-01", "{a}");
    assert_eq!(due_of(a), "2026-09-29", "{a}");
    assert_eq!(a["title"], "復元テスト(復元ドリル)を実施してください", "{a}");

    // 成功記録が最終成功日より未来の today（= 負の経過）では出ない。
    assert!(drill_alerts(&conn, "2026-06-30").is_empty(), "負の経過は出さない");
}

#[test]
fn w17_agenda_restore_drill_ignores_failures_and_stores_no_passphrase() {
    // 成功が無く backup_history が 1 件以上なら never / due_soon。
    let conn = bootstrap_in_memory(false).expect("in-memory");
    add_backup_history(&conn, "2026-12-18");
    assert!(scalar_i64(&conn, "SELECT COUNT(*) FROM backup_history") >= 1);
    let alerts = drill_alerts(&conn, "2026-12-19");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(alerts[0]["severity"], "due_soon", "{}", alerts[0]);
    assert_eq!(aref(&alerts[0])["reason"], "never", "{}", alerts[0]);
    assert_eq!(due_of(&alerts[0]), &Value::Null, "{}", alerts[0]);
    assert_eq!(aref(&alerts[0])["lastSuccessOn"], Value::Null, "{}", alerts[0]);
    assert_eq!(aref(&alerts[0])["daysSince"], Value::Null, "{}", alerts[0]);
    // failure だけがあっても never のまま（最終成功日を更新しない）。
    add_restore_test(&conn, "2026-12-18 09:00:00", "failure");
    let alerts = drill_alerts(&conn, "2026-12-19");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(aref(&alerts[0])["reason"], "never", "{}", alerts[0]);

    // backup_history が 0 件なら restore_drill は出さない。
    let conn = bootstrap_in_memory(false).expect("in-memory");
    assert_eq!(scalar_i64(&conn, "SELECT COUNT(*) FROM backup_history"), 0);
    assert!(drill_alerts(&conn, "2026-12-19").is_empty(), "バックアップ未実施は既存通知に任せる");

    // 古い成功(100 日前)と新しい failure(昨日)がある場合は stale。
    let conn = bootstrap_in_memory(false).expect("in-memory");
    add_restore_test(&conn, "2026-09-10 10:00:00", "success");
    add_restore_test(&conn, "2026-12-18 10:00:00", "failure");
    let alerts = drill_alerts(&conn, "2026-12-19");
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert_eq!(aref(&alerts[0])["reason"], "stale", "{}", alerts[0]);
    assert_eq!(aref(&alerts[0])["daysSince"], 100, "{}", alerts[0]);
    assert_eq!(aref(&alerts[0])["lastSuccessOn"], "2026-09-10", "{}", alerts[0]);

    // 復元テストをパスフレーズ付きで実行しても、そのパスフレーズはどこにも保存されない。
    let unique = "w17-unique-passphrase-Zq8xK3";
    let mut env = Env::new();
    let out = TempDir::new().expect("out dir");
    let entry = create_backup_v2(&env.ctx.db_file, unique, out.path(), CreateBackupOptions::default())
        .expect("create_backup_v2");
    let res = env.call(
        "POST",
        "/api/backup/restore-test",
        Some(json!({"filePath": entry.file_path, "passphrase": unique})),
    );
    assert!(res.status == 200 || res.status == 201, "{} {}", res.status, res.body);
    assert!(
        scalar_i64(&env.conn, "SELECT COUNT(*) FROM restore_test_logs") >= 1,
        "復元テストの記録が残っていること（走査が空振りしない）"
    );
    for table in ["restore_test_logs", "audit_logs", "app_settings", "backup_history"] {
        assert!(
            text_values_of(&env.conn, table).iter().all(|s| !s.contains(unique)),
            "{table} にパスフレーズが保存されている"
        );
    }
}

// =====================================================================
// 17b-0 マイグレーション 0024: issued_documents の再構築
// =====================================================================

#[test]
fn w17_migration_0024_preserves_issued_documents_and_extends_doc_types() {
    let (_t, dir) = canon_tmp();
    let db_file = dir.join("legacy.sqlite");
    let mut conn = pre0024_conn(&db_file);

    let old_cols: Vec<String> = query_values(&conn, "PRAGMA table_info(issued_documents)")
        .into_iter()
        .map(|r| match &r[1] {
            SqlValue::Text(s) => s.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    let snapshot = "{\"title\":\"領収書\",\"備考\":\"旧データ\"}";
    for (doc_type, doc_no, amount) in [("receipt", "RC-2026-000001", 11_000), ("delivery_note", "DN-2026-000001", 22_000)] {
        insert_dyn(
            &conn,
            "issued_documents",
            &[
                ("doc_type", t(doc_type)),
                ("doc_no", t(doc_no)),
                ("status", t("issued")),
                ("issued_on", t("2026-10-05")),
                ("amount_tax_included", n(amount)),
                ("tax_amount", n(amount / 11)),
                ("snapshot_json", t(snapshot)),
                ("counterparty_name", t("旧取引先")),
            ],
        )
        .unwrap_or_else(|e| panic!("旧 issued_documents 行: {e}"));
    }
    insert_dyn(
        &conn,
        "document_sequences",
        &[("doc_type", t("receipt")), ("calendar_year", n(2026)), ("last_no", n(1))],
    )
    .expect("document_sequences 行");

    let old_select = format!(
        "SELECT {} FROM issued_documents ORDER BY id",
        old_cols.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(", ")
    );
    let rows_before = query_values(&conn, &old_select);
    let seq_before = dump(&conn, "document_sequences");
    assert_eq!(rows_before.len(), 2);

    let applied = run_migrate(&mut conn);
    assert_eq!(applied, vec!["0024_audit_chain_and_credit_notes.sql".to_string()]);

    // 既存列は全行全値不変、新 3 列は NULL、FK 違反なし。
    assert_eq!(query_values(&conn, &old_select), rows_before, "既存列は全行全値不変");
    assert_eq!(
        scalar_i64(
            &conn,
            "SELECT COUNT(*) FROM issued_documents WHERE original_document_id IS NOT NULL \
             OR original_doc_no IS NOT NULL OR refund_event_id IS NOT NULL"
        ),
        0,
        "新 3 列は NULL"
    );
    assert_eq!(dump(&conn, "document_sequences"), seq_before, "document_sequences は不変");
    assert!(
        query_values(&conn, "PRAGMA foreign_key_check").is_empty(),
        "PRAGMA foreign_key_check は空"
    );

    let receipt_id = scalar_i64(&conn, "SELECT id FROM issued_documents WHERE doc_type = 'receipt'");
    let base = |doc_type: &str, doc_no: &str| -> Vec<(&'static str, SqlValue)> {
        vec![
            ("doc_type", t(doc_type)),
            ("doc_no", t(doc_no)),
            ("status", t("issued")),
            ("issued_on", t("2026-11-15")),
            ("amount_tax_included", n(5_500)),
            ("tax_amount", n(500)),
            ("snapshot_json", t("{}")),
            ("counterparty_name", t("新取引先")),
        ]
    };

    // 旧 5 種別の INSERT は従来どおり可能。uq_issued_documents_current_order は receipt の重複を拒否する。
    conn.execute_batch("PRAGMA foreign_keys = OFF;").expect("fk off");
    insert_dyn(&conn, "issued_documents", &base("delivery_note", "DN-2026-000002")).expect("旧種別は INSERT 可");
    let mut r1 = base("receipt", "RC-2026-000010");
    r1.push(("order_id", n(9_001)));
    insert_dyn(&conn, "issued_documents", &r1).expect("receipt(order 9001)");
    let mut r2 = base("receipt", "RC-2026-000011");
    r2.push(("order_id", n(9_001)));
    assert!(
        insert_dyn(&conn, "issued_documents", &r2).is_err(),
        "同一受注の発行済み receipt の重複は UNIQUE 違反"
    );

    // credit_note は original_* 無しだと CHECK 違反。
    assert!(
        insert_dyn(&conn, "issued_documents", &base("credit_note", "CN-2026-000001")).is_err(),
        "credit_note は original_* 必須（CHECK）"
    );
    // 存在しない original_document_id は FK 違反（foreign_keys=ON）。
    conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk on");
    let mut bad = base("credit_note", "CN-2026-000002");
    bad.push(("original_document_id", n(999_999)));
    bad.push(("original_doc_no", t("RC-NONE")));
    assert!(insert_dyn(&conn, "issued_documents", &bad).is_err(), "存在しない original は FK 違反");
    // 正しい参照なら INSERT 可。
    let mut ok = base("credit_note", "CN-2026-000003");
    ok.push(("original_document_id", n(receipt_id)));
    ok.push(("original_doc_no", t("RC-2026-000001")));
    insert_dyn(&conn, "issued_documents", &ok).expect("正しい参照の credit_note は INSERT 可");

    // 同一 refund_event_id の 2 行目は UNIQUE 違反（イベント行は FK=OFF で孤児 id を使う）。
    conn.execute_batch("PRAGMA foreign_keys = OFF;").expect("fk off");
    let mut e1 = base("credit_note", "CN-2026-000004");
    e1.push(("original_document_id", n(receipt_id)));
    e1.push(("original_doc_no", t("RC-2026-000001")));
    e1.push(("refund_event_id", n(424_242)));
    insert_dyn(&conn, "issued_documents", &e1).expect("refund_event_id 付き credit_note");
    let mut e2 = base("credit_note", "CN-2026-000005");
    e2.push(("original_document_id", n(receipt_id)));
    e2.push(("original_doc_no", t("RC-2026-000001")));
    e2.push(("refund_event_id", n(424_242)));
    assert!(
        insert_dyn(&conn, "issued_documents", &e2).is_err(),
        "同一 refund_event_id は UNIQUE 違反"
    );

    // 未知の doc_type は CHECK 違反。
    assert!(
        insert_dyn(&conn, "issued_documents", &base("bogus_type", "XX-2026-000001")).is_err(),
        "未知の doc_type は CHECK 違反"
    );
}

// =====================================================================
// 17b 適格返還請求書
// =====================================================================

#[test]
fn w17_credit_note_preview_does_not_consume_sequence() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, _) = env.paid_order_with_receipt("W17-0021", "山田太郎", &[11_000], 1_000);
    let event = env.add_refund(order, REFUND_DATE_1, 5_500);

    let snapshot = env.write_snapshot();
    for _ in 0..3 {
        let preview = env.cn_query(event, receipt, "");
        assert_eq!(preview.status, 200, "{}", preview.body);
        assert_eq!(preview.body["docNo"], Value::Null, "{}", preview.body);
        assert_eq!(preview.body["canIssue"], true, "{}", preview.body);
        assert_eq!(preview.body["totalReturnTaxIncluded"], 5_500, "{}", preview.body);
        assert_eq!(preview.body["docType"], "credit_note", "{}", preview.body);

        let list = env.cn_list(order);
        let items = list["items"].as_array().expect("items");
        assert_eq!(items.len(), 1, "{list}");
        assert_eq!(items[0]["refundEventId"], event, "{list}");
        assert_eq!(items[0]["returnAmountTaxIncluded"], 5_500, "{list}");
        assert_eq!(items[0]["canIssue"], true, "{list}");
        assert_eq!(items[0]["issued"], Value::Null, "{list}");
    }
    assert_eq!(env.write_snapshot(), snapshot, "preview / 一覧は連番・文書・監査を変更しない");

    let res = env.cn_post(Env::cn_body(event, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000001", "preview 後の初回発行が 000001");
}

#[test]
fn w17_credit_note_issue_links_refund_event_and_original_document() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, receipt_no) = env.paid_order_with_receipt("W17-0022", "山田太郎", &[11_000], 1_000);
    let (_order_b, other_receipt, _) = env.paid_order_with_receipt("W17-0022B", "鈴木花子", &[22_000], 2_000);
    let ev1 = env.add_refund(order, REFUND_DATE_1, 5_500);
    let ev2 = env.add_refund(order, REFUND_DATE_2, 8_800);
    let original_before = dump(&env.conn, "issued_documents")
        .into_iter()
        .filter(|r| r[0] == SqlValue::Integer(receipt))
        .collect::<Vec<_>>();
    assert_eq!(original_before.len(), 1);
    let audit_before = scalar_i64(&env.conn, "SELECT COUNT(*) FROM audit_logs WHERE action = 'issue_document'");

    // originalDocumentId 欠落は 400。別受注の文書は 409 credit_note_original_invalid。
    let res = env.cn_post(json!({
        "refundEventId": ev1, "issuedOn": CN_ISSUED_ON, "deliveryChannel": "paper"
    }));
    assert_eq!(res.status, 400, "{}", res.body);
    let res = env.cn_post(Env::cn_body(ev2, other_receipt));
    assert_error(&res, 409, "credit_note_original_invalid");

    // 1 件目: 累積 5,500 → 返還額 5,500。
    let res = env.cn_post(Env::cn_body(ev1, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000001", "{}", res.body);
    assert_eq!(res.body["docType"], "credit_note", "{}", res.body);
    let id1 = env.doc_id_of_event(order, ev1);
    let row = env.cn_row(id1);
    assert_eq!(row.0, "credit_note");
    assert_eq!(row.1, "CN-2026-000001");
    assert_eq!(row.2, Some(ev1), "refund_event_id");
    assert_eq!(row.3, Some(receipt), "original_document_id");
    assert_eq!(row.4.as_deref(), Some(receipt_no.as_str()), "original_doc_no は元 receipt の doc_no");
    assert_eq!(row.5, 5_500, "amount_tax_included = 累積差分");
    assert_eq!(row.6, 500, "tax_amount");
    assert_eq!(row.7, "issued");

    // 2 件目: 累積 8,800 → 差分 3,300 のみ。
    let res2 = env.cn_post(Env::cn_body(ev2, receipt));
    assert_eq!(res2.status, 201, "{}", res2.body);
    assert_eq!(res2.body["docNo"], "CN-2026-000002", "{}", res2.body);
    let id2 = env.doc_id_of_event(order, ev2);
    let row2 = env.cn_row(id2);
    assert_eq!(row2.5, 3_300, "2 件目は差分のみ");
    assert_eq!(row2.6, 300);
    assert_eq!(row2.2, Some(ev2));

    // 元文書の行は発行前後で全列一致。
    let original_after = dump(&env.conn, "issued_documents")
        .into_iter()
        .filter(|r| r[0] == SqlValue::Integer(receipt))
        .collect::<Vec<_>>();
    assert_eq!(original_after, original_before, "元文書は一切 UPDATE しない");
    let audit_after = scalar_i64(&env.conn, "SELECT COUNT(*) FROM audit_logs WHERE action = 'issue_document'");
    assert_eq!(audit_after, audit_before + 2, "発行ごとに issue_document 監査が 1 件増える");

    // GET /api/credit-notes/{id} は発行時応答と同内容で、出典と注意書きを含む。
    let got = env.expect("GET", &format!("/api/credit-notes/{id1}"), None, 200);
    assert_eq!(got, res.body, "保存済みスナップショット = 発行時応答");
    let sources = got["sources"].as_array().expect("sources");
    assert!(sources.iter().any(|s| s == "S3") && sources.iter().any(|s| s == "S4"), "{got}");
    assert!(
        got["disclaimer"].as_str().is_some_and(|s| s.contains("専門家確認")),
        "{got}"
    );
    // 受領した別文書を credit_note として引いても 404（doc_type 不一致）。
    let res = env.call("GET", &format!("/api/credit-notes/{receipt}"), None);
    assert_eq!(res.status, 404, "{}", res.body);
}

#[test]
fn w17_credit_note_duplicate_issue_rejected_and_numbers_never_reused() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, _) = env.paid_order_with_receipt("W17-0023", "山田太郎", &[11_000], 1_000);
    let ev1 = env.add_refund(order, REFUND_DATE_1, 5_500);
    let ev2 = env.add_refund(order, REFUND_DATE_2, 8_800);
    let ev3 = env.add_refund(order, REFUND_DATE_3, 9_900);

    let res = env.cn_post(Env::cn_body(ev1, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000001");
    let id1 = env.doc_id_of_event(order, ev1);

    // 同一 refundEventId の再発行は 409。連番・行数・監査件数は不変。
    let snapshot = env.write_snapshot();
    let res = env.cn_post(Env::cn_body(ev1, receipt));
    assert_error(&res, 409, "credit_note_already_issued");
    assert_eq!(env.write_snapshot(), snapshot, "再発行拒否は何も書かない");

    // 発行済み文書を直接 voided にしても、同イベントは再発行不可。
    env.conn
        .execute("UPDATE issued_documents SET status = 'voided' WHERE id = ?1", params![id1])
        .expect("void");
    let res = env.cn_post(Env::cn_body(ev1, receipt));
    assert_error(&res, 409, "credit_note_already_issued");

    // 別イベントは 000002（000001 を再利用しない）。
    let res = env.cn_post(Env::cn_body(ev2, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000002", "void 後も番号を再利用しない");

    // 発行途中の失敗（audit_logs への INSERT を失敗させる）では行も連番も増えない。
    env.conn
        .execute_batch(
            "CREATE TRIGGER w17_fail_audit BEFORE INSERT ON audit_logs \
             BEGIN SELECT RAISE(ABORT, 'w17 injected failure'); END;",
        )
        .expect("failure trigger");
    let snapshot = env.write_snapshot();
    let res = env.cn_post(Env::cn_body(ev3, receipt));
    assert!(res.status >= 400, "失敗が返る: {} {}", res.status, res.body);
    assert_eq!(env.write_snapshot(), snapshot, "ロールバックされ、連番も進まない");
    env.conn.execute_batch("DROP TRIGGER w17_fail_audit;").expect("drop trigger");

    let res = env.cn_post(Env::cn_body(ev3, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000003", "失敗分の番号は消費されない");
}

#[test]
fn w17_credit_note_legacy_refund_is_not_issuable_with_reason() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, _) = env.paid_order_with_receipt("W17-0024", "山田太郎", &[11_000], 1_000);
    let legacy = env.add_legacy_refund(order, "2026-11-05");
    let known = env.add_refund(order, REFUND_DATE_1, 3_000);
    let decreased = env.add_refund(order, REFUND_DATE_2, 2_000);

    // legacy: preview は 200 / canIssue:false / 日本語メッセージ付き blocker。
    let preview = env.cn_query(legacy, receipt, "");
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["canIssue"], false, "{}", preview.body);
    assert_eq!(preview.body["blockers"][0]["code"], "credit_note_legacy_refund", "{}", preview.body);
    assert!(
        preview.body["blockers"][0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("旧形式")),
        "{}",
        preview.body
    );

    // 一覧でも canIssue:false / 金額は null。
    let list = env.cn_list(order);
    let item = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["refundEventId"].as_i64() == Some(legacy))
        .unwrap_or_else(|| panic!("legacy イベントが一覧に無い: {list}"));
    assert_eq!(item["canIssue"], false, "{list}");
    assert_eq!(item["returnAmountTaxIncluded"], Value::Null, "{list}");

    // POST は 409 で連番不変。
    let snapshot = env.write_snapshot();
    let res = env.cn_post(Env::cn_body(legacy, receipt));
    assert_error(&res, 409, "credit_note_legacy_refund");

    // legacy の直後の金額既知イベントは prior_refund_unknown。
    let res = env.cn_post(Env::cn_body(known, receipt));
    assert_error(&res, 409, "credit_note_prior_refund_unknown");
    let preview = env.cn_query(known, receipt, "");
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["blockers"][0]["code"], "credit_note_prior_refund_unknown", "{}", preview.body);

    // 累積が減少したイベントは no_return_amount。
    let res = env.cn_post(Env::cn_body(decreased, receipt));
    assert_error(&res, 409, "credit_note_no_return_amount");
    assert_eq!(env.write_snapshot(), snapshot, "拒否された発行は連番・文書・監査を変更しない");
}

#[test]
fn w17_credit_note_exemption_note_boundary_at_10000_yen() {
    let mut env = Env::new();
    env.profile_qualified();
    for (idx, (amount, obligation)) in [(9_999_i64, "exempt"), (10_000, "required"), (10_001, "required")]
        .into_iter()
        .enumerate()
    {
        let order_no = format!("W17-0025-{idx}");
        let (order, receipt, _) =
            env.paid_order_with_receipt(&order_no, &format!("山田太郎{idx}"), &[20_000], 1_818);
        let event = env.add_refund(order, REFUND_DATE_1, amount);

        let preview = env.cn_query(event, receipt, "");
        assert_eq!(preview.status, 200, "{}", preview.body);
        assert_eq!(preview.body["qualified"], true, "{}", preview.body);
        assert_eq!(preview.body["canIssue"], true, "{}", preview.body);
        assert_eq!(preview.body["totalReturnTaxIncluded"], amount, "{}", preview.body);
        assert_eq!(preview.body["issuanceObligation"], obligation, "{amount}: {}", preview.body);

        let res = env.cn_post(Env::cn_body(event, receipt));
        assert_eq!(res.status, 201, "{amount}: {}", res.body);
        assert_eq!(res.body["qualified"], true, "{}", res.body);
        assert_eq!(res.body["issuanceObligation"], obligation, "{amount}: {}", res.body);
        assert!(
            res.body["title"].as_str().is_some_and(|s| s.contains("適格返還請求書")),
            "{}",
            res.body
        );
        assert_eq!(res.body["issuer"]["invoiceRegistrationNumber"], TAX_NO, "{}", res.body);
        if obligation == "exempt" {
            assert!(
                res.body["exemptionNote"].as_str().is_some_and(|s| s.contains("1万円未満")),
                "{}",
                res.body
            );
        } else {
            assert_eq!(res.body["exemptionNote"], Value::Null, "{amount}: {}", res.body);
        }
    }
}

#[test]
fn w17_credit_note_unregistered_issuer_is_not_qualified() {
    let profiles = [
        // 登録番号なし
        json!({"tradeName": "テスト商店", "taxationMethod": "general"}),
        // 免税事業者
        json!({"tradeName": "テスト商店", "taxationMethod": "exempt"}),
        // 登録日が元取引日(2026-10-05)より後
        json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegistrationNumber": TAX_NO,
            "invoiceRegisteredOn": "2026-10-10"
        }),
    ];
    for (idx, profile) in profiles.into_iter().enumerate() {
        let mut env = Env::new();
        env.profile(profile);
        let (order, receipt, _) =
            env.paid_order_with_receipt(&format!("W17-0026-{idx}"), "山田太郎", &[11_000], 1_000);
        let event = env.add_refund(order, REFUND_DATE_1, 5_500);

        let check = |body: &Value, label: &str| {
            assert_eq!(body["qualified"], false, "{label}: {body}");
            assert!(
                !body["title"].as_str().unwrap_or("").contains("適格返還請求書"),
                "{label}: {body}"
            );
            assert_eq!(body["title"], "返金明細書", "{label}: {body}");
            assert_eq!(body["issuer"]["invoiceRegistrationNumber"], Value::Null, "{label}: {body}");
            assert_eq!(body["issuanceObligation"], "not_applicable", "{label}: {body}");
            assert!(body["nonQualifiedNote"].is_string(), "{label}: {body}");
            assert!(
                body["qualifiedCheck"]["missing"].as_array().is_some_and(|m| !m.is_empty()),
                "{label}: {body}"
            );
        };

        let preview = env.cn_query(event, receipt, "");
        assert_eq!(preview.status, 200, "{}", preview.body);
        check(&preview.body, "preview");

        let res = env.cn_post(Env::cn_body(event, receipt));
        assert_eq!(res.status, 201, "プロフィール {idx}: 非適格でも発行は可能: {}", res.body);
        check(&res.body, "issue");

        let stored: String = env
            .conn
            .query_row(
                "SELECT snapshot_json FROM issued_documents WHERE doc_type = 'credit_note'",
                [],
                |r| r.get(0),
            )
            .expect("snapshot_json");
        let stored: Value = serde_json::from_str(&stored).expect("snapshot is JSON");
        assert_eq!(stored, res.body, "保存スナップショットも同内容");
    }
}

#[test]
fn w17_credit_note_tax_rounded_once_per_rate() {
    let mut env = Env::new();
    env.profile_qualified();
    // 税込 105 円 × 3 明細（10%）。明細別の切捨て合算では 9 × 3 = 27、1 回丸めでは floor(315 × 10 / 110) = 28。
    let (order, receipt, _) = env.paid_order_with_receipt("W17-0027", "山田太郎", &[105, 105, 105], 28);
    let event = env.add_refund(order, REFUND_DATE_1, 315);
    env.mark_refund_status(order, "refunded");

    // 単一税率受注に別税率の配賦を指定すると 400（発行前に検証する）。
    let snapshot = env.write_snapshot();
    let mut body = Env::cn_body(event, receipt);
    body["allocationStandard"] = json!(314);
    body["allocationReduced"] = json!(1);
    let res = env.cn_post(body);
    assert_error(&res, 400, "credit_note_allocation_invalid");
    // 配賦合計 ≠ 返還額も同 code。
    let mut body = Env::cn_body(event, receipt);
    body["allocationStandard"] = json!(300);
    body["allocationReduced"] = json!(0);
    let res = env.cn_post(body);
    assert_error(&res, 400, "credit_note_allocation_invalid");
    assert_eq!(env.write_snapshot(), snapshot, "不正配賦は何も書かない");

    let res = env.cn_post(Env::cn_body(event, receipt));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(
        res.body["taxRateBreakdown"],
        json!([{"taxRate": 10, "returnAmountTaxIncluded": 315, "taxAmount": 28, "reducedRate": false}]),
        "{}",
        res.body
    );
    assert_eq!(res.body["totalReturnTaxIncluded"], 315, "{}", res.body);
    assert_eq!(res.body["totalTaxAmount"], 28, "{}", res.body);
    let id = env.doc_id_of_event(order, event);
    let row = env.cn_row(id);
    assert_eq!(row.5, 315);
    assert_eq!(row.6, 28, "行の tax_amount = 28（明細別切捨て合算の 27 ではない）");
}

#[test]
fn w17_credit_note_closed_period_goes_through_period_guard() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, _) = env.paid_order_with_receipt("W17-0028", "山田太郎", &[11_000], 1_000);
    let ev1 = env.add_refund(order, REFUND_DATE_1, 5_500);
    let ev2 = env.add_refund(order, REFUND_DATE_2, 8_800);

    // ソフト締め: 409 period_soft_closed（overrideRequired:true）。連番・行は不変。
    env.close_year("soft");
    let snapshot = env.write_snapshot();
    let res = env.cn_post(Env::cn_body(ev1, receipt));
    assert_error(&res, 409, "period_soft_closed");
    assert_eq!(res.body["overrideRequired"], true, "{}", res.body);
    assert_eq!(env.write_snapshot(), snapshot, "締め済みの拒否は何も書かない");

    // preview は締め済みでも 200 で DB 不変。
    let preview = env.cn_query(ev1, receipt, "");
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["docNo"], Value::Null, "{}", preview.body);
    assert_eq!(env.write_snapshot(), snapshot, "preview は締め済みでも何も書かない");

    // closingOverride 付きなら 201 で、period_closure の override 監査が残る。
    let mut body = Env::cn_body(ev1, receipt);
    body["closingOverride"] = json!({"confirm": true, "reason": "返金処理の確定に伴う発行"});
    let res = env.cn_post(body);
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CN-2026-000001", "{}", res.body);
    assert!(
        scalar_i64(
            &env.conn,
            "SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'period_closure' AND action = 'override'"
        ) >= 1,
        "override 監査が残っていない"
    );

    // ハードロック: override 付きでも 409 period_locked。
    env.close_year("hard");
    let snapshot = env.write_snapshot();
    let mut body = Env::cn_body(ev2, receipt);
    body["closingOverride"] = json!({"confirm": true, "reason": "返金処理の確定に伴う発行"});
    let res = env.cn_post(body);
    assert_error(&res, 409, "period_locked");
    assert_eq!(env.write_snapshot(), snapshot, "ハードロックの拒否は何も書かない");
}

// =====================================================================
// 17b 訂正インボイス
// =====================================================================

#[test]
fn w17_corrected_invoice_references_original_and_keeps_it_immutable() {
    let mut env = Env::new();
    env.profile_qualified();
    let (order, receipt, receipt_no) = env.paid_order_with_receipt("W17-0029", "山田太郎", &[11_000], 1_000);
    let customer: i64 = env
        .conn
        .query_row("SELECT customer_id FROM orders WHERE id = ?1", params![order], |r| r.get(0))
        .expect("customer_id");
    let rename = |env: &Env, name: &str| {
        let candidates = [
            "UPDATE customers SET display_name = ?1 WHERE id = ?2",
            "UPDATE customers SET name = ?1 WHERE id = ?2",
        ];
        for sql in candidates {
            if matches!(env.conn.execute(sql, params![name, customer]), Ok(1)) {
                return;
            }
        }
        panic!("顧客名を変更できない");
    };
    let original_row = |env: &Env| -> Vec<Vec<SqlValue>> {
        dump(&env.conn, "issued_documents")
            .into_iter()
            .filter(|r| r[0] == SqlValue::Integer(receipt))
            .collect()
    };
    let original_before = original_row(&env);

    let post = |env: &mut Env, original: i64, reason: Value| {
        env.call(
            "POST",
            "/api/corrected-invoices",
            Some(json!({
                "originalDocumentId": original,
                "reason": reason,
                "issuedOn": "2026-11-20",
                "deliveryChannel": "paper"
            })),
        )
    };

    // 差分が無い間は 409 corrected_invoice_no_change。
    let res = post(&mut env, receipt, json!("宛名の誤記訂正"));
    assert_error(&res, 409, "corrected_invoice_no_change");

    // 買手名を変更したうえで、reason 欠落は 400 reason_required。
    rename(&env, "山田次郎");
    let res = env.call(
        "POST",
        "/api/corrected-invoices",
        Some(json!({"originalDocumentId": receipt, "issuedOn": "2026-11-20", "deliveryChannel": "paper"})),
    );
    assert_error(&res, 400, "reason_required");

    // preview は連番を消費しない。
    let snapshot = env.write_snapshot();
    let preview = env.call(
        "GET",
        &format!(
            "/api/corrected-invoices/preview?originalDocumentId={receipt}&issuedOn=2026-11-20\
             &deliveryChannel=paper&reason=typo-fix"
        ),
        None,
    );
    assert_eq!(preview.status, 200, "{}", preview.body);
    assert_eq!(preview.body["docNo"], Value::Null, "{}", preview.body);
    assert_eq!(env.write_snapshot(), snapshot, "preview は何も書かない");

    // 発行: CI-2026-000001、元文書への参照、corrections に buyerName の before / after。
    let res = post(&mut env, receipt, json!("宛名の誤記訂正"));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CI-2026-000001", "{}", res.body);
    assert_eq!(res.body["docType"], "corrected_invoice", "{}", res.body);
    assert_eq!(res.body["correctionSeq"], 1, "{}", res.body);
    let buyer = res.body["corrections"]
        .as_array()
        .expect("corrections")
        .iter()
        .find(|c| c["field"] == "buyerName")
        .unwrap_or_else(|| panic!("buyerName の差分が無い: {}", res.body));
    assert_eq!(buyer["before"], "山田太郎", "{}", res.body);
    assert_eq!(buyer["after"], "山田次郎", "{}", res.body);
    let row: (String, Option<i64>, Option<String>, Option<i64>) = env
        .conn
        .query_row(
            "SELECT doc_no, original_document_id, original_doc_no, refund_event_id \
             FROM issued_documents WHERE doc_type = 'corrected_invoice'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("訂正インボイスの行");
    assert_eq!(row.0, "CI-2026-000001");
    assert_eq!(row.1, Some(receipt));
    assert_eq!(row.2.as_deref(), Some(receipt_no.as_str()));
    assert_eq!(row.3, None, "refund_event_id は NULL");
    assert_eq!(original_row(&env), original_before, "元文書の行は全列不変（void もしない）");

    // 名前を元に戻すと差分が無くなり 409。別の名前なら correctionSeq=2。
    rename(&env, "山田太郎");
    let res = post(&mut env, receipt, json!("元に戻した"));
    assert_error(&res, 409, "corrected_invoice_no_change");
    rename(&env, "山田三郎");
    let res = post(&mut env, receipt, json!("再訂正"));
    assert_eq!(res.status, 201, "{}", res.body);
    assert_eq!(res.body["docNo"], "CI-2026-000002", "{}", res.body);
    assert_eq!(res.body["correctionSeq"], 2, "{}", res.body);

    // 元文書に corrected_invoice を指定すると 409。
    let corrected_id: i64 = env
        .conn
        .query_row(
            "SELECT id FROM issued_documents WHERE doc_no = 'CI-2026-000001'",
            [],
            |r| r.get(0),
        )
        .expect("corrected id");
    let res = post(&mut env, corrected_id, json!("訂正の訂正"));
    assert_error(&res, 409, "corrected_invoice_original_invalid");
    assert_eq!(original_row(&env), original_before, "元文書は最後まで不変");
}

// =====================================================================
// 17b 税額試算への返還控除
// =====================================================================

#[test]
fn w17_tax_sim_deducts_returned_consideration() {
    let mut env = Env::new();
    env.profile(json!({
        "tradeName": "テスト商店",
        "taxationMethod": "general",
        "invoiceRegisteredOn": "2020-01-01",
        "basePeriodTaxableSales": 3_000_000
    }));
    let sale = |env: &mut Env, no: &str, date: &str, total: i64, tax: i64| -> i64 {
        env.expect(
            "POST",
            "/api/sales",
            Some(json!({
                "orderNo": no,
                "orderedAt": date,
                "channel": "direct",
                "subtotalTaxIncluded": total,
                "taxAmount": tax
            })),
            201,
        )["id"]
            .as_i64()
            .expect("order id")
    };
    let sim = |env: &mut Env, year: i32| -> Value {
        env.expect("GET", &format!("/api/tax-sim/invoice?year={year}&businessClass=1"), None, 200)
    };
    let warnings = |v: &Value| -> Vec<String> {
        v["warnings"]
            .as_array()
            .map(|a| a.iter().map(|w| w.to_string()).collect())
            .unwrap_or_default()
    };

    let order_a = sale(&mut env, "W17-0030-A", "2026-05-01", 110_000, 10_000);

    // 返金が無い基準値。
    let base = sim(&mut env, 2026);
    let base_output = base["sales"]["nationalOutputTax"].clone();
    assert!(base_output.is_i64(), "nationalOutputTax が整数: {base}");
    let base_gross = base["sales"]["grossStandard"].clone();
    let clean_warnings = warnings(&base);

    // 部分返金だが返金イベントが無い（金額不明）→ 従来の警告が出て、返還控除は 0。
    env.mark_refund_status(order_a, "partial");
    let unknown = sim(&mut env, 2026);
    let partial_warnings: Vec<String> = warnings(&unknown)
        .into_iter()
        .filter(|w| !clean_warnings.contains(w))
        .collect();
    assert!(!partial_warnings.is_empty(), "従来の部分返金警告が出ること: {unknown}");
    assert_eq!(unknown["sales"]["returnsStandard"], 0, "{unknown}");
    assert_eq!(unknown["sales"]["nationalReturnTax"], 0, "{unknown}");

    // 期間内・金額既知の部分返金（差分 11,000 円）。
    env.add_refund(order_a, "2026-06-01", 11_000);
    let with_event = sim(&mut env, 2026);
    assert_eq!(with_event["sales"]["returnsStandard"], 11_000, "{with_event}");
    assert_eq!(with_event["sales"]["returnsUnallocated"], 0, "{with_event}");
    assert_eq!(with_event["sales"]["nationalReturnTax"], 780, "floor(11000 × 78 / 1100) = 780: {with_event}");
    assert_eq!(with_event["sales"]["nationalOutputTax"], base_output, "返金前と同値");
    assert_eq!(
        with_event["sales"]["nationalOutputTaxAfterReturns"].as_i64().expect("after returns"),
        base_output.as_i64().expect("base output") - 780,
        "{with_event}"
    );
    assert_eq!(with_event["sales"]["grossStandard"], base_gross, "売上集計は変わらない");
    let after_event_warnings = warnings(&with_event);
    assert!(
        partial_warnings.iter().all(|w| !after_event_warnings.contains(w)),
        "金額が確定して控除した受注には従来の部分返金警告を出さない: {with_event}"
    );

    // 金額不明の部分返金受注を追加しても returns* は増えず、従来警告が出る。
    let order_b = sale(&mut env, "W17-0030-B", "2026-07-01", 55_000, 5_000);
    env.mark_refund_status(order_b, "partial");
    let with_unknown = sim(&mut env, 2026);
    assert_eq!(with_unknown["sales"]["returnsStandard"], 11_000, "金額不明は控除しない: {with_unknown}");
    assert_eq!(with_unknown["sales"]["nationalReturnTax"], 780, "{with_unknown}");
    assert!(
        warnings(&with_unknown).iter().any(|w| !clean_warnings.contains(w)),
        "金額不明の部分返金受注には従来警告が出る: {with_unknown}"
    );

    // 全額返金済み受注は売上にも返還にも入らない。
    let gross_before = with_unknown["sales"]["grossStandard"].clone();
    let order_c = sale(&mut env, "W17-0030-C", "2026-08-01", 33_000, 3_000);
    env.mark_refund_status(order_c, "refunded");
    env.add_refund(order_c, "2026-08-15", 33_000);
    let with_full = sim(&mut env, 2026);
    assert_eq!(with_full["sales"]["grossStandard"], gross_before, "全額返金済みは売上に入らない: {with_full}");
    assert_eq!(with_full["sales"]["returnsStandard"], 11_000, "全額返金済みは返還にも入らない: {with_full}");

    // 翌年（期間外）の返金イベントは 2026 年の returns* に入らない。
    env.add_refund(order_a, "2027-02-01", 22_000);
    let with_next_year = sim(&mut env, 2026);
    assert_eq!(with_next_year["sales"]["returnsStandard"], 11_000, "期間外は入らない: {with_next_year}");
    assert_eq!(with_next_year["sales"]["nationalReturnTax"], 780, "{with_next_year}");
}
