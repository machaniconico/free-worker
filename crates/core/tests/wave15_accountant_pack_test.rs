//! Wave 15 Backend（R3）独立受け入れテスト: 年次決算プリフライト診断 & 税理士渡しパック。
//!
//! 期待値は SPEC（w15_s6_fable.md）§1〜§3 と、既存の公開エンドポイント・公開関数・投入データからの
//! 独立計算だけから導く。実装ソースは参照していない。
//!
//! 禁止事項（§4 17〜21）:
//! - `#[ignore]` / 空アサート / 「エラーにならないこと」だけのテストは置かない。
//! - 実装の内部関数（`collect` / `*_in_tx`）は呼ばない。`dispatch` と `accountant_pack::*` の公開面のみ。
//! - システム時刻・乱数に依存しない（`as_of` と `generated_at` は固定値）。
//! - 書き込みは `TempDir` の中だけ。
//!
//! フィクスチャ接続点（既存 API のパス・列名を SPEC から確定できないもの）は `Env` の
//! `add_*` / `post_any` / `insert_any` にまとめてある。接続点が実装と食い違う場合は
//! そこだけを直す（テストの基準は緩めない）。
//!
//! SPEC の件数表記の差異: §2.5 の一覧は MANIFEST を除き 12 ファイル（01〜09 の 11 件 + README）で、
//! 「13 ファイル」は MANIFEST を含む出力ディレクトリの総数と読める。本テストは §2.5 の列挙を正とする。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use free_worker_core::db::bootstrap;
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use free_worker_core::services::accountant_pack::{self, PackRequest};
use free_worker_core::services::attachments::{self, AttachmentInput};
use free_worker_core::services::subcontracts::{self, ReportBasis};
use free_worker_core::services::tax_report;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

// ───────────────────────── 定数 ─────────────────────────

const YEAR: i32 = 2026;
const AS_OF: &str = "2026-12-19";
const GEN_AT: &str = "2026-12-19T03:04:05Z";
const GEN_AT_2: &str = "2026-12-19T05:06:07Z";
const PASS: &str = "synthetic-passphrase-2026";
const FORMATS: [&str; 4] = ["standard_journal", "freee", "mf_cloud", "yayoi"];
const INVOICE_NO: &str = "T9876543210987";

/// §2.2 の項目順と severity。
const ITEM_KEYS: [(&str, &str); 8] = [
    ("unfiled_inbox", "warning"),
    ("unmatched_deposits", "blocker"),
    ("journal_export_diff", "warning"),
    ("withholding_report_discrepancy", "blocker"),
    ("missing_deduction_certificates", "warning"),
    ("legacy_refund_unknown_amount", "blocker"),
    ("expenses_without_evidence", "warning"),
    ("provisional_rules", "warning"),
];

const RR_PATH: &str = "/api/received-withholding-reports";

/// §1.6 の `after_json` のキー集合。
const AUDIT_KEYS: [&str; 17] = [
    "year",
    "format",
    "asOf",
    "generatedAt",
    "isProvisionalDraft",
    "closureStatus",
    "rulePackId",
    "rulePackSha256",
    "packDigest",
    "manifestSha256",
    "fileCount",
    "dirName",
    "includeEncryptedEvidence",
    "evidenceFileCount",
    "evidenceBundleSha256",
    "blockers",
    "warnings",
];

// ───────────────────────── 汎用ヘルパー ─────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn contains_sub(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.len() >= needle.len() && hay.windows(needle.len()).any(|w| w == needle)
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// 仕様の固定ファイル名（MANIFEST を除く）。名前昇順。
fn expected_data_files(format: &str) -> Vec<String> {
    let mut v = vec![
        "01_filing_sheet.csv".to_string(),
        "01_filing_sheet.json".to_string(),
        "02_monthly_trend.csv".to_string(),
        format!("03_journal_{format}.csv"),
        "04_fixed_assets_depreciation.csv".to_string(),
        "05_withholding_outgoing_report.csv".to_string(),
        "06_withholding_received_reconciliation.csv".to_string(),
        "07_withholding_remittances.csv".to_string(),
        "08_evidence_index.csv".to_string(),
        "09_unresolved_issues.csv".to_string(),
        "09_unresolved_issues.json".to_string(),
        "README.txt".to_string(),
    ];
    v.sort();
    v
}

/// ディレクトリ配下の全ファイルを「相対パス(/ 区切り) → バイト列」で返す。
fn read_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .expect("strip")
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).expect("read file"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// ディレクトリ配下の全エントリ名（ディレクトリは末尾 `/`）。
fn list_all(root: &Path) -> BTreeSet<String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for entry in rd {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(format!("{rel}/"));
                walk(base, &path, out);
            } else {
                out.insert(rel);
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(root, root, &mut out);
    out
}

/// 生のセルを読む最小 CSV パーサ（BOM 除去・引用・`""` エスケープ・引用内改行に対応）。
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let t = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_quote = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quote {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cell.push('"');
                    chars.next();
                } else {
                    in_quote = false;
                }
            } else {
                cell.push(c);
            }
        } else {
            match c {
                '"' => in_quote = true,
                ',' => row.push(std::mem::take(&mut cell)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut cell));
                    rows.push(std::mem::take(&mut row));
                }
                _ => cell.push(c),
            }
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows
}

fn is_dangerous_start(cell: &str) -> bool {
    matches!(cell.chars().next(), Some('=' | '+' | '-' | '@' | '\t' | '\r'))
}

fn csv_text(tree: &BTreeMap<String, Vec<u8>>, name: &str) -> String {
    String::from_utf8(
        tree.get(name)
            .unwrap_or_else(|| panic!("{name} が出力に無い: {:?}", tree.keys().collect::<Vec<_>>()))
            .clone(),
    )
    .unwrap_or_else(|_| panic!("{name} が UTF-8 でない"))
}

fn json_of(tree: &BTreeMap<String, Vec<u8>>, name: &str) -> Value {
    serde_json::from_slice(
        tree.get(name)
            .unwrap_or_else(|| panic!("{name} が出力に無い")),
    )
    .unwrap_or_else(|e| panic!("{name} が JSON でない: {e}"))
}

/// ダウンロード系レスポンスの本文テキストを取り出す。
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(m) => {
            for k in ["csv", "content", "text", "body"] {
                if let Some(Value::String(s)) = m.get(k) {
                    return s.clone();
                }
            }
            panic!("テキスト本文を取り出せない: {v}");
        }
        other => panic!("テキスト本文を取り出せない: {other}"),
    }
}

fn num_of(v: &Value, aliases: &[&str]) -> i64 {
    for k in aliases {
        if let Some(n) = v.get(*k).and_then(Value::as_i64) {
            return n;
        }
    }
    panic!("数値キー {aliases:?} が無い: {v}");
}

fn item<'a>(pf: &'a Value, key: &str) -> &'a Value {
    pf["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items が配列でない: {pf}"))
        .iter()
        .find(|i| i["key"] == key)
        .unwrap_or_else(|| panic!("項目 {key} が無い: {pf}"))
}

fn count_of(pf: &Value, key: &str) -> i64 {
    item(pf, key)["count"]
        .as_i64()
        .unwrap_or_else(|| panic!("{key}.count が整数でない: {pf}"))
}

fn sample_ids(pf: &Value, key: &str) -> Vec<i64> {
    item(pf, key)["samples"]
        .as_array()
        .unwrap_or_else(|| panic!("{key}.samples が配列でない"))
        .iter()
        .map(|s| s["id"].as_i64().expect("sample id"))
        .collect()
}

fn without_key(v: &Value, key: &str) -> Value {
    let mut c = v.clone();
    if let Value::Object(m) = &mut c {
        m.remove(key);
    }
    c
}

/// 生成テストの標準リクエスト。
fn req(format: &str, digest: &str, include: bool, pass: Option<&str>) -> PackRequest {
    PackRequest {
        year: YEAR,
        format: format.to_string(),
        expected_digest: digest.to_string(),
        include_encrypted_evidence: include,
        passphrase: pass.map(str::to_string),
        as_of: Some(AS_OF.to_string()),
    }
}

// ───────────────────────── Env ─────────────────────────

struct Env {
    _tmp: TempDir,
    outs: Vec<TempDir>,
    ctx: RouterContext,
    conn: Connection,
    seq: u32,
    /// 作成済み顧客（表示名 → id）。受領調書の customerId 紐付けに使う。
    customers: BTreeMap<String, i64>,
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
            outs: Vec::new(),
            ctx,
            conn,
            seq: 0,
            customers: BTreeMap::new(),
        }
    }

    /// 出力先の親ディレクトリ（空・canonical・TempDir 内）。
    fn out(&mut self) -> PathBuf {
        let d = TempDir::new().expect("out tempdir");
        let p = fs::canonicalize(d.path()).expect("canonicalize out");
        self.outs.push(d);
        p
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
    ) {
        let b = self.expect(method, path, body, status);
        assert_eq!(b["error"], code, "{method} {path}: {b}");
    }

    fn get(&mut self, path: &str) -> Value {
        self.expect("GET", path, None, 200)
    }

    fn scalar_i64(&self, sql: &str) -> i64 {
        self.conn
            .query_row(sql, [], |r| r.get(0))
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn count(&self, table: &str) -> i64 {
        self.scalar_i64(&format!("SELECT COUNT(*) FROM {table}"))
    }

    fn pack_audit_n(&self) -> i64 {
        self.scalar_i64("SELECT COUNT(*) FROM audit_logs WHERE entity_type='accountant_pack'")
    }

    /// テーブル全行を決定的な文字列列として取る（内容比較用）。
    fn dump(&self, table: &str) -> Vec<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |r| {
                let mut cols = Vec::with_capacity(n);
                for i in 0..n {
                    let v: rusqlite::types::Value = r.get(i)?;
                    cols.push(format!("{v:?}"));
                }
                Ok(cols)
            })
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("rows");
        rows
    }

    /// プリフライト/プレビュー系の「何も書かない」検査用スナップショット。
    fn write_probe(&self) -> (i64, i64, i64, i64, u64) {
        (
            self.count("audit_logs"),
            self.count("export_batches"),
            self.count("export_batch_items"),
            self.count("period_closures"),
            self.conn.total_changes(),
        )
    }

    fn data_files(&self) -> BTreeSet<String> {
        list_all(&self.ctx.data_dir)
            .into_iter()
            .filter(|n| !n.starts_with("free-worker.sqlite"))
            .collect()
    }

    // ------------------------------------------------------------ 汎用フィクスチャ接続

    /// 候補パスを順に試し、200/201 になった最初の本文を返す。
    #[allow(dead_code)]
    fn post_any(&mut self, paths: &[&str], body: Value) -> Value {
        let mut fails = Vec::new();
        for p in paths {
            let r = self.call("POST", p, Some(body.clone()));
            if r.status == 200 || r.status == 201 {
                return r.body;
            }
            fails.push(format!("{p} => {} {}", r.status, r.body));
        }
        panic!("fixture POST が通らない: {fails:?}");
    }

    /// 候補 SQL を順に試し、最初に成功した行の rowid を返す。
    fn insert_any(&self, label: &str, sqls: &[String]) -> i64 {
        for s in sqls {
            if self.conn.execute(s, []).is_ok() {
                return self.conn.last_insert_rowid();
            }
        }
        panic!("fixture {label}: 候補 SQL がすべて失敗: {sqls:?}");
    }

    // ------------------------------------------------------------ 帳簿フィクスチャ

    fn customer(&mut self, name: &str) -> i64 {
        let id = self.expect(
            "POST",
            "/api/customers",
            Some(json!({"displayName": name})),
            201,
        )["id"]
            .as_i64()
            .expect("customer id");
        self.customers.insert(name.to_string(), id);
        // 受領調書の突合は customerId が必須。支払者名が同じで未紐付けの調書を、この顧客に紐付ける
        // （resolved 済みの調書の保存済み比較は更新しないので、実績が変われば stale になる）。
        self.conn
            .execute(
                "UPDATE received_withholding_reports SET customer_id=?1 WHERE payer_name=?2 AND customer_id IS NULL",
                params![id, name],
            )
            .expect("link received reports to customer");
        id
    }

    fn order(
        &mut self,
        no: &str,
        date: &str,
        customer: i64,
        total: i64,
        tax: i64,
        withholding: Option<i64>,
    ) -> i64 {
        let mut body = json!({
            "orderNo": no,
            "orderedAt": date,
            "customerId": customer,
            "channel": "direct",
            "subtotalTaxIncluded": total,
            "taxAmount": tax
        });
        if let Some(w) = withholding {
            body["withholdingTax"] = json!(w);
        }
        self.expect("POST", "/api/sales", Some(body), 201)["id"]
            .as_i64()
            .expect("order id")
    }

    fn expense(&mut self, date: &str, amount: i64) -> i64 {
        self.expect(
            "POST",
            "/api/expenses",
            Some(json!({
                "spentAt": date,
                "vendor": "さくら文具",
                "category": "通信費",
                "amountTaxIncluded": amount
            })),
            201,
        )["id"]
            .as_i64()
            .expect("expense id")
    }

    fn link_expense(&self, expense: i64, attachment: i64) {
        let n = self
            .conn
            .execute(
                "UPDATE expenses SET attachment_id=?1 WHERE id=?2",
                params![attachment, expense],
            )
            .expect("link expense");
        assert_eq!(n, 1, "経費 {expense} に証憑を紐付けられない");
    }

    /// 仕訳が出る最小の帳簿（売上 2・経費 1）。
    fn fx_base(&mut self) -> (i64, i64, i64) {
        let c = self.customer("山田商店");
        let o1 = self.order("W15-1001", "2026-10-05", c, 33_000, 3_000, None);
        let o3 = self.order("W15-1003", "2026-10-12", c, 110_000, 10_000, Some(10_210));
        let _ = self.expense("2026-10-06", 5_000);
        (c, o1, o3)
    }

    fn add_attachment(
        &mut self,
        file_name: &str,
        content: &[u8],
        date: &str,
        amount: i64,
        counterparty: &str,
    ) -> i64 {
        // POST /api/attachments は存在しないため、公開関数 `ingest_attachment_file` で取り込む。
        // 元ファイルは data_dir の外の一時ディレクトリに置く（original_filename は file_name になる）。
        let src_dir = TempDir::new().expect("attachment source dir");
        let src = src_dir.path().join(file_name);
        fs::write(&src, content).expect("write attachment source");
        let input = AttachmentInput {
            transaction_date: date.to_string(),
            amount_tax_included: amount,
            counterparty: counterparty.to_string(),
            doc_category: Some("receipt".to_string()),
            label: None,
        };
        let att = attachments::ingest_attachment_file(
            &mut self.conn,
            &self.ctx.data_dir,
            &src,
            input,
            "wave15-test",
        )
        .expect("ingest attachment");
        self.outs.push(src_dir);
        att.id
    }

    fn soft_delete_attachment(&self, id: i64) {
        let n = self
            .conn
            .execute(
                "UPDATE attachments SET deleted_at='2026-06-01T00:00:00Z' WHERE id=?1",
                params![id],
            )
            .expect("soft delete");
        assert_eq!(n, 1);
    }

    /// 管理下に保存された原本ファイル（`{sha256}.{ext}`）の実パス。
    fn find_stored(&self, content: &[u8]) -> PathBuf {
        let sha = sha256_hex(content);
        fn walk(dir: &Path, sha: &str) -> Option<PathBuf> {
            for entry in fs::read_dir(dir).ok()? {
                let p = entry.ok()?.path();
                if p.is_dir() {
                    if let Some(f) = walk(&p, sha) {
                        return Some(f);
                    }
                } else if p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(sha))
                {
                    return Some(p);
                }
            }
            None
        }
        walk(&self.ctx.data_dir.join("attachments"), &sha)
            .unwrap_or_else(|| panic!("管理下に原本 {sha} が無い"))
    }

    fn add_inbox(&mut self, status: &str) -> i64 {
        self.seq += 1;
        let n = self.seq;
        // attachment_inbox.attachment_id は NOT NULL UNIQUE。日付なしの attachments 行を先に作る
        // （年別の証憑件数には影響しない）。
        self.conn
            .execute(
                "INSERT INTO attachments (file_path) VALUES (?1)",
                params![format!("inbox-{n}")],
            )
            .expect("attachments row for inbox");
        let att = self.conn.last_insert_rowid();
        // CHECK: (status='filed') = (resolved_action IS NOT NULL) / (status='pending') = (resolved_at IS NULL)
        let sql = match status {
            "pending" => format!("INSERT INTO attachment_inbox (attachment_id, status) VALUES ({att}, 'pending')"),
            "filed" => format!(
                "INSERT INTO attachment_inbox (attachment_id, status, resolved_action, resolved_entity_type, resolved_at) \
                 VALUES ({att}, 'filed', 'linkExpense', 'expense', CURRENT_TIMESTAMP)"
            ),
            "skipped" => format!(
                "INSERT INTO attachment_inbox (attachment_id, status, resolved_at) VALUES ({att}, 'skipped', CURRENT_TIMESTAMP)"
            ),
            other => panic!("未知の inbox status: {other}"),
        };
        self.insert_any("attachment_inbox", &[sql])
    }

    fn add_deduction(&mut self, year: i32, received: bool) -> i64 {
        let f = i32::from(received);
        let sqls = vec![format!(
            "INSERT INTO deduction_records (fiscal_year, deduction_type, label, paid_amount, certificate_received_flag) \
             VALUES ({year}, 'life_ins_general', '生命保険料控除', 50000, {f})"
        )];
        self.insert_any("deduction_records", &sqls)
    }

    /// 返金状態だけが立ち、返金イベントが無い注文（旧データ）にする。
    fn mark_refund_status(&self, order: i64, status: &str) {
        let sqls = [
            format!("UPDATE orders SET refund_status='{status}' WHERE id={order}"),
            format!("UPDATE orders SET refunded_status='{status}' WHERE id={order}"),
            format!("UPDATE orders SET refund_state='{status}' WHERE id={order}"),
        ];
        for s in &sqls {
            if matches!(self.conn.execute(s, []), Ok(1)) {
                return;
            }
        }
        panic!("注文 {order} の返金状態を設定できない: {sqls:?}");
    }

    fn add_refund_event(&mut self, order: i64, effective_on: &str, cash_refund: i64) -> i64 {
        let sqls = vec![format!(
            "INSERT INTO order_receivable_events (order_id, kind, effective_on, status, cash_refund) \
             VALUES ({order}, 'refund', '{effective_on}', 'partial', {cash_refund})"
        )];
        self.insert_any("order_receivable_events", &sqls)
    }

    fn add_received_report(
        &mut self,
        fiscal_year: i32,
        payer: &str,
        gross: i64,
        tax: i64,
    ) -> i64 {
        let mut body = json!({
            "fiscalYear": fiscal_year,
            "payerName": payer,
            "reportedGrossAmount": gross,
            "reportedWithholdingTax": tax
        });
        // 受領日は未来日不可（既存検証）。その年分の翌年 1 月末が過去の場合だけ入れる。
        if fiscal_year < YEAR {
            body["receivedOn"] = json!(format!("{}-01-31", fiscal_year + 1));
        }
        // 突合には customerId が必要。同名の顧客が既にあれば紐付ける（後から作られた場合は customer() が紐付ける）。
        if let Some(cid) = self.customers.get(payer) {
            body["customerId"] = json!(*cid);
        }
        self.expect("POST", RR_PATH, Some(body), 201)["id"]
            .as_i64()
            .expect("received report id")
    }

    fn received_reports(&mut self, fiscal_year: i32) -> Vec<Value> {
        let body = self.get(&format!("{RR_PATH}?year={fiscal_year}"));
        body.as_array()
            .unwrap_or_else(|| panic!("受領調書の一覧が配列でない: {body}"))
            .iter()
            .filter(|x| x["fiscalYear"].as_i64() == Some(i64::from(fiscal_year)))
            .cloned()
            .collect()
    }

    fn resolve_received_report(&mut self, id: i64) {
        self.expect(
            "PUT",
            &format!("{RR_PATH}/{id}"),
            Some(json!({"reconciliationStatus": "resolved", "note": "確認済み"})),
            200,
        );
    }

    /// 外注先への支払（源泉あり）を 1 件登録する。
    fn add_subcontract_payment(&mut self, payee: &str, paid_on: &str, gross: i64, tax: i64) {
        self.seq += 1;
        let n = self.seq;
        let vid = self.expect(
            "POST",
            "/api/vendors",
            Some(json!({
                "name": payee,
                "isIndividual": true,
                "withholdingRequired": true
            })),
            201,
        )["id"]
            .as_i64()
            .expect("vendor id");
        // order_no は一意。報酬は支払確定日基準の集計に入るよう obligationConfirmedOn / reportableReward を入れる。
        self.expect(
            "POST",
            "/api/subcontract-orders",
            Some(json!({
                "orderNo": format!("W15-SUB-{n:04}"),
                "vendorId": vid,
                "title": "デザイン制作",
                "orderedOn": paid_on,
                "dueDate": paid_on,
                "grossAmount": gross,
                "withholdingTax": tax,
                "status": "paid",
                "paidOn": paid_on,
                "obligationConfirmedOn": paid_on,
                "reportableReward": gross
            })),
            201,
        );
    }

    fn add_fixed_asset(&mut self, name: &str, cost: i64) {
        self.seq += 1;
        let n = self.seq;
        self.expect(
            "POST",
            "/api/fixed-assets",
            Some(json!({
                "assetCode": format!("W15-FA-{n:03}"),
                "name": name,
                "category": "器具備品",
                "acquisitionDate": "2026-04-01",
                "inServiceDate": "2026-04-01",
                "costTaxIncluded": cost,
                "method": "straight_line",
                "usefulLifeYears": 4
            })),
            201,
        );
    }

    fn set_invoice_number(&mut self, number: &str) {
        let sql = format!("UPDATE business_profiles SET invoice_registration_number='{number}'");
        if matches!(self.conn.execute(&sql, []), Ok(n) if n > 0) {
            return;
        }
        // 事業プロフィールが未作成なら作る（tradeName 必須）。
        self.expect(
            "POST",
            "/api/profile",
            Some(json!({
                "tradeName": "テスト事業",
                "invoiceRegistrationNumber": number
            })),
            201,
        );
    }

    // ------------------------------------------------------------ 銀行・締め・出力

    fn bank_account(&mut self) -> i64 {
        let body = json!({
            "name": "テスト銀行",
            "csvProfile": {
                "headerRow": 1,
                "encoding": "auto",
                "columns": {
                    "bookedOn": "日付",
                    "description": "摘要",
                    "deposit": "入金",
                    "withdrawal": "出金",
                    "balance": "残高"
                }
            }
        });
        self.expect("POST", "/api/bank/accounts", Some(body), 201)["id"]
            .as_i64()
            .expect("account id")
    }

    /// 1 行 1 ファイルで取り込み、明細 id を返す。`deposit`/`withdrawal` の片方だけ指定する。
    fn bank_txn(&mut self, account: i64, date: &str, desc: &str, deposit: i64, withdrawal: i64) -> i64 {
        let d = if deposit > 0 { deposit.to_string() } else { String::new() };
        let w = if withdrawal > 0 { withdrawal.to_string() } else { String::new() };
        let text = format!("日付,摘要,入金,出金,残高\n{date},{desc},{d},{w},\n");
        let body = json!({
            "fileName": "synthetic-bank.csv",
            "contentBase64": STANDARD.encode(text.as_bytes())
        });
        let r = self.expect(
            "POST",
            &format!("/api/bank/accounts/{account}/import"),
            Some(body),
            201,
        );
        assert_eq!(r["inserted"], 1, "{r}");
        self.scalar_i64(&format!(
            "SELECT id FROM bank_transactions WHERE source_file_sha256='{}' ORDER BY source_row_no LIMIT 1",
            sha256_hex(text.as_bytes())
        ))
    }

    fn stage_receipt(&mut self, txn: i64, order: i64, amount: i64) -> (i64, String) {
        let r = self.expect(
            "POST",
            "/api/bank/reconciliations",
            Some(json!({
                "bankTransactionId": txn,
                "lines": [{"kind": "receipt", "orderId": order, "amount": amount}]
            })),
            201,
        );
        (
            r["id"].as_i64().expect("reconciliation id"),
            r["digest"].as_str().expect("digest").to_string(),
        )
    }

    fn confirm(&mut self, id: i64, digest: &str) {
        self.expect(
            "POST",
            "/api/bank/reconciliations/confirm",
            Some(json!({"confirm": true, "items": [{"id": id, "digest": digest}]})),
            200,
        );
    }

    fn closure_status(&self, key: &str) -> String {
        self.conn
            .query_row(
                "SELECT status FROM period_closures WHERE period_kind='year' AND period_key=?1",
                params![key],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("年 {key} の締め行が無い: {e}"))
    }

    /// 2026 年の締め状態を固定する。現在日が 2026-12-19 のため API は `period_not_ended` になるので、
    /// SPEC どおり `period_closures` へ直接書いて状態を作る（API と同じ列・値）。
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

    fn reopen_year(&mut self) {
        let n = self
            .conn
            .execute(
                "UPDATE period_closures SET status='reopened',reopened_at=CURRENT_TIMESTAMP,
                    reopen_trigger='manual',reopen_reason='追記のため再開',updated_at=CURRENT_TIMESTAMP
                 WHERE period_kind='year' AND period_key='2026'",
                [],
            )
            .expect("reopen year (direct)");
        assert_eq!(n, 1, "2026 年の締め行が無い");
    }

    /// 仕訳エクスポートの履歴（発行済みバッチ）を 1 つ作る。差分プレビューの digest を確認して発行する。
    fn issue_batch(&mut self, format: &str) {
        let preview = self.export_diff(format);
        let digest = preview["digest"].as_str().expect("diff digest").to_string();
        self.expect(
            "POST",
            "/api/accounting-export/batches",
            Some(json!({
                "format": format,
                "from": "2026-01-01",
                "to": "2026-12-31",
                "mode": "full",
                "digest": digest,
                "confirm": true
            })),
            201,
        );
    }

    fn export_diff(&mut self, format: &str) -> Value {
        self.get(&format!(
            "/api/accounting-export/diff?format={format}&from=2026-01-01&to=2026-12-31"
        ))
    }

    // ------------------------------------------------------------ プリフライト・プレビュー・生成

    fn pf(&mut self, year: i32, as_of: &str, extra: &str) -> Value {
        self.get(&format!(
            "/api/closing/preflight?year={year}&asOf={as_of}{extra}"
        ))
    }

    fn preview_q(&mut self, format: &str, include: bool) -> Value {
        let extra = if include { "&includeEncryptedEvidence=true" } else { "" };
        self.get(&format!(
            "/api/accountant-pack/preview?year={YEAR}&format={format}&asOf={AS_OF}{extra}"
        ))
    }

    fn digest(&mut self, format: &str, include: bool) -> String {
        self.preview_q(format, include)["packDigest"]
            .as_str()
            .expect("packDigest")
            .to_string()
    }

    /// プレビューの digest で生成する。失敗は `Debug` 文字列で返す。
    fn try_generate(
        &mut self,
        format: &str,
        include: bool,
        pass: Option<&str>,
        out: &Path,
        generated_at: &str,
    ) -> Result<accountant_pack::PackOutcome, String> {
        let digest = self.digest(format, include);
        self.try_generate_with(req(format, &digest, include, pass), out, generated_at)
    }

    fn try_generate_with(
        &mut self,
        request: PackRequest,
        out: &Path,
        generated_at: &str,
    ) -> Result<accountant_pack::PackOutcome, String> {
        match accountant_pack::generate(
            &mut self.conn,
            &self.ctx,
            request,
            out,
            AS_OF,
            generated_at,
            "local_user",
        ) {
            Ok(o) => Ok(o),
            Err(e) => Err(format!("{e:?}")),
        }
    }

    fn generate(
        &mut self,
        format: &str,
        include: bool,
        pass: Option<&str>,
        out: &Path,
        generated_at: &str,
    ) -> accountant_pack::PackOutcome {
        match self.try_generate(format, include, pass, out, generated_at) {
            Ok(o) => o,
            Err(e) => panic!("generate が失敗: {e}"),
        }
    }

    /// 生成が `code` で失敗し、出力・監査が変化しないことを確認する。
    fn assert_generate_fails(
        &mut self,
        request: PackRequest,
        out: &Path,
        generated_at: &str,
        code: &str,
        secret: Option<&str>,
    ) {
        let before_dir = list_all(out);
        let before_audit = self.pack_audit_n();
        let before_db = (self.count("audit_logs"), self.count("export_batches"));
        let err = match self.try_generate_with(request, out, generated_at) {
            Ok(_) => panic!("{code} で失敗するはずが成功した"),
            Err(e) => e,
        };
        assert!(err.contains(code), "{code} を期待: {err}");
        if let Some(s) = secret {
            assert!(!err.contains(s), "エラー文にパスフレーズが含まれる: {err}");
        }
        assert_eq!(list_all(out), before_dir, "{code}: 出力先が変化した");
        assert_eq!(self.pack_audit_n(), before_audit, "{code}: 監査が増えた");
        assert_eq!(
            (self.count("audit_logs"), self.count("export_batches")),
            before_db,
            "{code}: DB が変化した"
        );
    }
}

/// 生成された出力ディレクトリの実体。
fn pack_dir(out: &Path, outcome: &accountant_pack::PackOutcome) -> PathBuf {
    let p = out.join(&outcome.dir_name);
    assert!(p.is_dir(), "出力ディレクトリが無い: {}", outcome.dir_name);
    p
}

fn manifest_of(tree: &BTreeMap<String, Vec<u8>>) -> Value {
    json_of(tree, "MANIFEST.json")
}

// ═════════════════════════ プリフライト（10 件）═════════════════════════

#[test]
fn w15_preflight_rejects_invalid_year_and_non_get_methods() {
    let mut e = Env::new();
    for path in [
        "/api/closing/preflight",
        "/api/closing/preflight?asOf=2026-12-19",
        "/api/closing/preflight?year=abcd",
        "/api/closing/preflight?year=199",
        "/api/closing/preflight?year=20260",
    ] {
        e.expect_error("GET", path, None, 400, "invalid_year");
    }
    for method in ["POST", "PUT", "DELETE"] {
        let r = e.call(method, "/api/closing/preflight?year=2026", Some(json!({})));
        assert_eq!(r.status, 404, "{method}: {}", r.body);
        assert_eq!(r.body["error"], "not_found", "{method}: {}", r.body);
    }
}

#[test]
fn w15_preflight_empty_year_returns_eight_items_in_fixed_order() {
    let mut e = Env::new();
    let pf = e.pf(2026, AS_OF, "");
    let items = pf["items"].as_array().expect("items");
    assert_eq!(items.len(), 8, "{pf}");
    for (i, (key, severity)) in ITEM_KEYS.iter().enumerate() {
        assert_eq!(items[i]["key"], *key, "項目 {i}: {pf}");
        assert_eq!(items[i]["severity"], *severity, "項目 {key}: {pf}");
        assert_eq!(items[i]["count"], 0, "項目 {key}: {pf}");
    }
    let s = &pf["summary"];
    assert_eq!(s["blockers"], 0, "{pf}");
    assert_eq!(s["warnings"], 0, "{pf}");
    assert_eq!(s["blockerItems"], 0, "{pf}");
    assert_eq!(s["warningItems"], 0, "{pf}");
    assert_eq!(s["readyToClose"], true, "{pf}");
    assert!(
        pf["notice"].as_str().is_some_and(|n| n.contains("専門家")),
        "notice に「専門家」が無い: {pf}"
    );
}

#[test]
fn w15_preflight_evidence_gaps_count_pending_inbox_and_unattached_expenses() {
    let mut e = Env::new();
    e.add_inbox("pending");
    e.add_inbox("pending");
    e.add_inbox("filed");
    e.add_inbox("skipped");
    let att = e.add_attachment("w15-3.pdf", b"%PDF-1.4 W15-3-EVIDENCE", "2026-06-15", 1_000, "テスト商店");

    let first = e.expense("2026-01-01", 100);
    let last = e.expense("2026-12-31", 200);
    e.expense("2025-12-31", 300);
    e.expense("2027-01-01", 400);
    let linked = e.expense("2026-06-15", 500);
    e.link_expense(linked, att);

    let pf26 = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf26, "unfiled_inbox"), 2, "pending のみ数える: {pf26}");
    assert_eq!(item(&pf26, "unfiled_inbox")["scope"], "all", "{pf26}");
    assert_eq!(item(&pf26, "unfiled_inbox")["severity"], "warning");
    assert_eq!(
        count_of(&pf26, "expenses_without_evidence"),
        2,
        "年初・年末を含み前年末・翌年元日・証憑リンク済みを除く: {pf26}"
    );
    let mut want = vec![first, last];
    want.sort();
    assert_eq!(sample_ids(&pf26, "expenses_without_evidence"), want, "id 昇順");

    let pf25 = e.pf(2025, "2025-12-31", "");
    assert_eq!(count_of(&pf25, "unfiled_inbox"), 2, "年度に依存しない: {pf25}");
    assert_eq!(count_of(&pf25, "expenses_without_evidence"), 1, "{pf25}");
}

#[test]
fn w15_preflight_unmatched_deposits_match_closing_period_count() {
    let mut e = Env::new();
    let c = e.customer("山田商店");
    let o_staged = e.order("W15-4001", "2026-10-05", c, 33_000, 3_000, None);
    let o_confirmed = e.order("W15-4002", "2026-10-06", c, 22_000, 2_000, None);
    let acct = e.bank_account();

    // 数える: 2026 年の未消込入金 2 件
    let d1 = e.bank_txn(acct, "2026-10-20", "ﾃｽﾄA", 11_000, 0);
    let d2 = e.bank_txn(acct, "2026-11-02", "ﾃｽﾄB", 12_000, 0);
    // 数えない: 出金・除外済み・staged・confirmed・他年
    e.bank_txn(acct, "2026-10-21", "ﾃｽﾄ出金", 0, 5_000);
    let excluded = e.bank_txn(acct, "2026-10-22", "ﾃｽﾄ除外", 7_000, 0);
    e.expect(
        "POST",
        &format!("/api/bank/transactions/{excluded}/exclude"),
        Some(json!({"reason": "owner_transfer"})),
        200,
    );
    let staged = e.bank_txn(acct, "2026-10-25", "ﾃｽﾄ消込中", 33_000, 0);
    e.stage_receipt(staged, o_staged, 33_000);
    let confirmed = e.bank_txn(acct, "2026-10-26", "ﾃｽﾄ確定", 22_000, 0);
    let (rid, digest) = e.stage_receipt(confirmed, o_confirmed, 22_000);
    e.confirm(rid, &digest);
    e.bank_txn(acct, "2025-12-30", "ﾃｽﾄ前年", 9_000, 0);
    let _ = (d1, d2);

    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf, "unmatched_deposits"), 2, "{pf}");
    assert_eq!(item(&pf, "unmatched_deposits")["severity"], "blocker");
    assert_eq!(item(&pf, "unmatched_deposits")["scope"], "year");

    let periods = e.get("/api/closing/periods?year=2026");
    let year_period = &periods["year"];
    assert!(
        year_period["kind"] == "year" && year_period["key"] == "2026",
        "年の期間が無い: {periods}"
    );
    assert_eq!(
        year_period["counts"]["unmatchedDeposits"],
        count_of(&pf, "unmatched_deposits"),
        "既存の締め画面の件数と一致する"
    );
}

#[test]
fn w15_preflight_export_diff_uses_formats_with_history_only() {
    let mut e = Env::new();
    e.fx_base();

    // 履歴なし・format 省略
    let pf = e.pf(2026, AS_OF, "");
    let it = item(&pf, "journal_export_diff");
    assert_eq!(it["count"], 0, "{pf}");
    assert_eq!(it["details"]["status"], "no_export_history", "{pf}");

    // freee を発行 → 仕訳を増やす
    e.issue_batch("freee");
    let c = e.customer("追加商店");
    e.order("W15-5002", "2026-11-03", c, 44_000, 4_000, None);

    let diff = e.export_diff("freee");
    let want = diff["summary"]["unexported"].as_i64().expect("unexported")
        + diff["summary"]["changed"].as_i64().expect("changed");
    assert!(want > 0, "フィクスチャが差分を作っていない: {diff}");

    let pf = e.pf(2026, AS_OF, "");
    let it = item(&pf, "journal_export_diff");
    assert_eq!(it["count"], want, "{pf}");
    assert_eq!(it["severity"], "warning");
    let formats = it["details"]["formats"].as_array().expect("details.formats");
    assert_eq!(formats.len(), 1, "履歴のある形式だけ: {pf}");
    assert_eq!(formats[0]["format"], "freee", "{pf}");

    // 履歴の無い形式を明示 → その形式の全仕訳が未出力
    let diff_mf = e.export_diff("mf_cloud");
    let all_mf = diff_mf["summary"]["unexported"].as_i64().expect("unexported");
    assert!(all_mf > 0, "{diff_mf}");
    let pf = e.pf(2026, AS_OF, "&format=mf_cloud");
    assert_eq!(count_of(&pf, "journal_export_diff"), all_mf, "{pf}");
}

#[test]
fn w15_preflight_withholding_discrepancy_counts_live_and_stale_resolved() {
    let mut e = Env::new();
    // 一致しうる報告（売上側に源泉あり）
    let c = e.customer("株式会社マッチ");
    e.order("W15-6001", "2026-03-10", c, 110_000, 10_000, Some(10_210));
    e.add_received_report(2026, "株式会社マッチ", 100_000, 10_210);
    // 突合できない報告
    e.add_received_report(2026, "株式会社ズレ", 500_000, 51_050);
    e.add_received_report(2026, "株式会社ペンディング", 120_000, 12_252);
    // resolved 後に実績が変わり stale になる報告
    let stale = e.add_received_report(2026, "株式会社スタール", 300_000, 30_630);
    e.resolve_received_report(stale);
    let cs = e.customer("株式会社スタール");
    e.order("W15-6002", "2026-05-01", cs, 55_000, 5_000, Some(5_105));
    // 他年度
    e.add_received_report(2025, "株式会社ゼンネン", 400_000, 40_840);

    let reports = e.received_reports(2026);
    let oracle = reports
        .iter()
        .filter(|r| {
            r["reconciliationStatus"] == "discrepancy"
                || (r["staleResolution"] == true && r["liveStatus"] == "discrepancy")
        })
        .count() as i64;
    let others = reports
        .iter()
        .filter(|r| r["reconciliationStatus"] != "discrepancy" && r["staleResolution"] != true)
        .count();
    assert!(oracle >= 2, "フィクスチャが discrepancy を作っていない: {reports:?}");
    assert!(others >= 1, "discrepancy 以外の状態が無く除外を検証できない: {reports:?}");
    assert!(
        reports.iter().any(|r| r["staleResolution"] == true),
        "staleResolution の報告が無い: {reports:?}"
    );

    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf, "withholding_report_discrepancy"), oracle, "{pf}");
    assert_eq!(item(&pf, "withholding_report_discrepancy")["severity"], "blocker");
    assert_eq!(item(&pf, "withholding_report_discrepancy")["scope"], "year");
    assert_eq!(pf["summary"]["readyToClose"], false, "{pf}");
}

#[test]
fn w15_preflight_missing_deduction_certificates_are_year_scoped() {
    let mut e = Env::new();
    e.add_deduction(2026, false);
    e.add_deduction(2026, false);
    e.add_deduction(2026, true);
    e.add_deduction(2025, false);

    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf, "missing_deduction_certificates"), 2, "{pf}");
    assert_eq!(item(&pf, "missing_deduction_certificates")["severity"], "warning");
    assert_eq!(item(&pf, "missing_deduction_certificates")["scope"], "year");
    let pf25 = e.pf(2025, "2025-12-31", "");
    assert_eq!(count_of(&pf25, "missing_deduction_certificates"), 1, "{pf25}");
}

#[test]
fn w15_preflight_legacy_refund_unknown_amount_is_blocker() {
    let mut e = Env::new();
    let c = e.customer("山田商店");
    let partial = e.order("W15-8001", "2026-02-01", c, 33_000, 3_000, None);
    let refunded = e.order("W15-8002", "2026-03-01", c, 22_000, 2_000, None);
    let with_event = e.order("W15-8003", "2026-04-01", c, 44_000, 4_000, None);
    let other_year = e.order("W15-8004", "2025-04-01", c, 11_000, 1_000, None);
    e.mark_refund_status(partial, "partial");
    e.mark_refund_status(refunded, "refunded");
    e.mark_refund_status(with_event, "partial");
    e.add_refund_event(with_event, "2026-05-01", 1_000);
    e.mark_refund_status(other_year, "partial");

    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf, "legacy_refund_unknown_amount"), 2, "{pf}");
    assert_eq!(item(&pf, "legacy_refund_unknown_amount")["severity"], "blocker");
    assert_eq!(pf["summary"]["blockers"], 2, "{pf}");
    assert_eq!(pf["summary"]["readyToClose"], false, "{pf}");
}

#[test]
fn w15_preflight_provisional_rules_and_missing_pack_are_warnings() {
    let mut e = Env::new();

    let pf27 = e.pf(2027, "2027-02-01", "");
    let it = item(&pf27, "provisional_rules");
    assert_eq!(it["severity"], "warning");
    assert_eq!(it["count"], 4, "未上書きの暫定値は 4 件: {pf27}");
    let mut paths: Vec<String> = it["samples"]
        .as_array()
        .expect("samples")
        .iter()
        .map(|s| s["id"].as_str().expect("path").to_string())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            "calendar.holidays",
            "incomeTax",
            "incomeTax.defenseSurtaxBps",
            "incomeTax.kokuhoDefaultParams"
        ],
        "{pf27}"
    );
    for s in it["samples"].as_array().unwrap() {
        assert!(
            s["label"].as_str().is_some_and(|l| l.starts_with("要確認: 暫定値を含みます")),
            "label が既存警告文でない: {s}"
        );
    }
    assert_eq!(it["details"]["entries"].as_array().expect("entries").len(), 4, "{pf27}");
    assert!(it["details"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|x| x["overridden"] == false));

    let pf26 = e.pf(2026, AS_OF, "");
    assert_eq!(count_of(&pf26, "provisional_rules"), 0, "暫定値の無い年: {pf26}");

    let pf_missing = e.pf(2030, "2030-01-10", "");
    assert_eq!(pf_missing["rulePack"]["status"], "missing", "{pf_missing}");
    let it = item(&pf_missing, "provisional_rules");
    assert_eq!(it["count"], 1, "{pf_missing}");
    assert_eq!(it["details"]["rulePackStatus"], "missing", "{pf_missing}");
}

#[test]
fn w15_preflight_reports_closure_state_and_writes_nothing() {
    let mut e = Env::new();
    e.fx_base();

    // open（締め行なし）
    let before = e.write_probe();
    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(e.write_probe(), before, "open: 書き込みが発生した");
    assert_eq!(pf["closure"]["status"], "open", "{pf}");
    assert_eq!(pf["closure"]["hardLocked"], false, "{pf}");

    // soft_closed
    e.close_year("soft");
    let before = e.write_probe();
    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(e.write_probe(), before, "soft_closed: 書き込みが発生した");
    assert_eq!(e.closure_status("2026"), "soft_closed");
    assert_eq!(pf["closure"]["status"], "soft_closed", "{pf}");
    assert_eq!(pf["closure"]["hardLocked"], false, "{pf}");

    // reopened
    e.reopen_year();
    let sql_status = e.closure_status("2026");
    assert_eq!(sql_status, "reopened");
    let before = e.write_probe();
    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(e.write_probe(), before, "reopened: 書き込みが発生した");
    assert_eq!(pf["closure"]["status"], "reopened", "{pf}");
    assert_eq!(pf["closure"]["hardLocked"], false, "{pf}");

    // hard_locked
    e.close_year("hard");
    assert_eq!(e.closure_status("2026"), "hard_locked");
    let before = e.write_probe();
    let pf = e.pf(2026, AS_OF, "");
    assert_eq!(e.write_probe(), before, "hard_locked: 書き込みが発生した");
    assert_eq!(pf["closure"]["status"], "hard_locked", "{pf}");
    assert_eq!(pf["closure"]["hardLocked"], true, "{pf}");
}

// ═════════════════════════ プレビュー・ルーティング（4 件）═════════════════════════

#[test]
fn w15_preview_validates_inputs_and_rejects_secret_or_path_params() {
    let mut e = Env::new();
    let base = "/api/accountant-pack/preview";
    for q in [
        "",
        "?format=freee",
        "?year=abcd&format=freee",
        "?year=199&format=freee",
        "?year=20260&format=freee",
    ] {
        e.expect_error("GET", &format!("{base}{q}"), None, 400, "invalid_year");
    }
    for q in [
        "?year=2026",
        "?year=2026&format=standard",
        "?year=2026&format=mf",
        "?year=2026&format=FREEE",
    ] {
        e.expect_error("GET", &format!("{base}{q}"), None, 400, "invalid_format");
    }
    for key in ["passphrase", "outDir", "path", "filePath", "dir"] {
        e.expect_error(
            "GET",
            &format!("{base}?year=2026&format=freee&{key}=x"),
            None,
            400,
            "pack_param_not_allowed",
        );
    }
    e.expect_error(
        "GET",
        &format!("{base}?year=2026&format=freee&includeEncryptedEvidence=yes"),
        None,
        400,
        "invalid_payload",
    );
}

#[test]
fn w15_preview_lists_fixed_file_set_and_writes_nothing() {
    let mut e = Env::new();
    e.fx_base();
    let files_before = e.data_files();
    let tables_before = e.write_probe();
    let pack_audit_before = e.pack_audit_n();

    let p = e.preview_q("freee", false);
    assert!(is_hex64(p["packDigest"].as_str().expect("packDigest")), "{p}");
    let files = p["files"].as_array().expect("files");
    let names: Vec<String> = files.iter().map(|f| f["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, expected_data_files("freee"), "名前昇順の固定一覧: {p}");
    assert!(!names.iter().any(|n| n == "MANIFEST.json" || n.starts_with("evidence/")));
    for f in files {
        assert!(f["rows"].is_number() || f["rows"].is_null(), "{f}");
        assert!(f["bytes"].as_u64().is_some_and(|b| b > 0), "{f}");
        assert!(is_hex64(f["sha256"].as_str().expect("sha256")), "{f}");
        assert!(f["bom"].is_boolean(), "{f}");
        assert!(f["role"].is_string(), "{f}");
    }

    assert_eq!(e.data_files(), files_before, "data_dir にファイルが増えた");
    assert_eq!(e.write_probe().0, tables_before.0);
    assert_eq!(e.write_probe().1, tables_before.1);
    assert_eq!(e.write_probe().2, tables_before.2);
    assert_eq!(e.write_probe().3, tables_before.3);
    assert_eq!(e.write_probe().4, tables_before.4, "total_changes が動いた");
    assert_eq!(e.pack_audit_n(), pack_audit_before);
}

#[test]
fn w15_router_has_no_pack_generation_or_path_route() {
    let mut e = Env::new();
    e.fx_base();
    let stray = TempDir::new().expect("tempdir");
    let out_dir = stray.path().to_string_lossy().to_string();
    let before = (e.write_probe(), list_all(stray.path()), e.data_files());
    for (method, path) in [
        ("POST", "/api/accountant-pack/preview"),
        ("POST", "/api/accountant-pack/generate"),
        ("GET", "/api/accountant-pack/generate"),
        ("POST", "/api/accountant-pack"),
        ("POST", "/api/accountant-pack/export"),
    ] {
        for body in [
            None,
            Some(json!({"year": 2026, "format": "freee"})),
            Some(json!({"year": 2026, "format": "freee", "outDir": out_dir})),
        ] {
            let r = e.call(method, path, body);
            assert_eq!(r.status, 404, "{method} {path}: {}", r.body);
            assert_eq!(r.body["error"], "not_found", "{method} {path}: {}", r.body);
        }
    }
    let after = (e.write_probe(), list_all(stray.path()), e.data_files());
    assert_eq!(after, before, "404 のルートが何かを書いた");
}

#[test]
fn w15_is_provisional_draft_follows_year_hard_lock() {
    let mut e = Env::new();
    e.fx_base();

    for step in ["open", "soft", "reopened"] {
        match step {
            "soft" => e.close_year("soft"),
            "reopened" => e.reopen_year(),
            _ => {}
        }
        let p = e.preview_q("freee", false);
        assert_eq!(p["isProvisionalDraft"], true, "{step}: {p}");
        let out = e.out();
        let o = e.generate("freee", false, None, &out, GEN_AT);
        assert!(o.dir_name.contains("-DRAFT-"), "{step}: {}", o.dir_name);
        assert!(o.is_provisional_draft, "{step}");
        let tree = read_tree(&pack_dir(&out, &o));
        assert_eq!(manifest_of(&tree)["isProvisionalDraft"], true, "{step}");
    }

    e.close_year("hard");
    let closures_before = e.dump("period_closures");
    let p = e.preview_q("freee", false);
    assert_eq!(p["isProvisionalDraft"], false, "{p}");
    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    assert!(!o.dir_name.contains("-DRAFT"), "{}", o.dir_name);
    assert!(!o.is_provisional_draft);
    let tree = read_tree(&pack_dir(&out, &o));
    assert_eq!(manifest_of(&tree)["isProvisionalDraft"], false);
    assert_eq!(e.dump("period_closures"), closures_before, "period_closures が変化した");
    assert_eq!(e.closure_status("2026"), "hard_locked");
}

// ═════════════════════════ 生成（14 件）═════════════════════════

#[test]
fn w15_generate_writes_fixed_file_set_with_manifest_hashes() {
    let mut e = Env::new();
    e.fx_base();
    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    let dir = pack_dir(&out, &o);

    let mut expected: BTreeSet<String> = expected_data_files("freee").into_iter().collect();
    expected.insert("MANIFEST.json".to_string());
    assert_eq!(list_all(&dir), expected, "余分/不足のファイル・ディレクトリ");
    assert_eq!(o.file_count, 12, "MANIFEST を除く出力数");

    let tree = read_tree(&dir);
    let m = manifest_of(&tree);
    assert_eq!(m["schemaVersion"], 1);
    assert_eq!(m["kind"], "free-worker.accountant-pack");
    assert_eq!(m["year"], 2026);
    assert_eq!(m["format"], "freee");
    assert!(m["rulePack"]["packId"].as_str().is_some_and(|s| !s.is_empty()), "{m}");
    assert!(is_hex64(m["rulePack"]["sha256"].as_str().expect("rulePack.sha256")), "{m}");
    assert!(m["closure"].is_object() && m["summary"].is_object() && m["preflight"].is_object());
    assert!(m["notice"].as_str().is_some_and(|n| n.contains("専門家")), "{m}");

    let files = m["files"].as_array().expect("files");
    let names: Vec<String> = files.iter().map(|f| f["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, expected_data_files("freee"));
    for f in files {
        let name = f["name"].as_str().unwrap();
        let bytes = &tree[name];
        assert_eq!(f["sha256"], sha256_hex(bytes), "{name}");
        assert_eq!(f["bytes"], bytes.len(), "{name}");
    }

    let acc = e.get("/api/accounting-export?year=2026&format=freee");
    let totals = &acc["totals"];
    let j = &m["summary"]["journal"];
    assert_eq!(
        j["count"],
        acc["journals"].as_array().expect("journals").len(),
        "{acc}"
    );
    assert_eq!(j["debitTotal"], num_of(totals, &["debitTotal", "debit", "debits"]));
    assert_eq!(j["creditTotal"], num_of(totals, &["creditTotal", "credit", "credits"]));
}

#[test]
fn w15_generate_is_byte_deterministic_and_matches_preview_digest() {
    let mut e = Env::new();
    e.fx_base();
    e.add_attachment("w15-16.pdf", b"%PDF-1.4 W15-16-EVIDENCE", "2026-07-01", 3_000, "テスト商店");
    let preview_digest = e.digest("freee", false);

    let out_a = e.out();
    let out_b = e.out();
    let a = e.generate("freee", false, None, &out_a, GEN_AT);
    let b = e.generate("freee", false, None, &out_b, GEN_AT_2);
    assert_ne!(a.dir_name, b.dir_name, "generated_at が違えばディレクトリ名が違う");
    assert_eq!(a.pack_digest, preview_digest);
    assert_eq!(b.pack_digest, preview_digest);

    let ta = read_tree(&pack_dir(&out_a, &a));
    let tb = read_tree(&pack_dir(&out_b, &b));
    for name in expected_data_files("freee") {
        assert_eq!(ta[&name], tb[&name], "{name} がバイト一致しない");
    }
    let ma = manifest_of(&ta);
    let mb = manifest_of(&tb);
    assert_ne!(ma["generatedAt"], mb["generatedAt"]);
    assert_eq!(without_key(&ma, "generatedAt"), without_key(&mb, "generatedAt"));
    assert_eq!(ma["packDigest"], preview_digest);
}

#[test]
fn w15_generate_failures_leave_no_output_and_no_audit() {
    let mut e = Env::new();
    e.fx_base();
    let out = e.out();

    // (a) プレビュー後に DB を変更
    let stale_digest = e.digest("freee", false);
    e.expense("2026-11-11", 1_234);
    e.assert_generate_fails(
        req("freee", &stale_digest, false, None),
        &out,
        GEN_AT,
        "pack_preview_stale",
        None,
    );

    // (b) 同じ generated_at で 2 回目
    let first = e.generate("freee", false, None, &out, GEN_AT);
    let first_tree = read_tree(&pack_dir(&out, &first));
    let digest = e.digest("freee", false);
    e.assert_generate_fails(
        req("freee", &digest, false, None),
        &out,
        GEN_AT,
        "pack_output_exists",
        None,
    );
    assert_eq!(read_tree(&pack_dir(&out, &first)), first_tree, "1 回目の内容が変化した");

    // (c) out_parent が不正
    let digest = e.digest("freee", false);
    let missing = e.out().join("does-not-exist");
    e.assert_generate_fails(req("freee", &digest, false, None), &missing, GEN_AT_2, "pack_output_invalid", None);

    let file_parent = e.out().join("plain-file.txt");
    fs::write(&file_parent, b"x").expect("write plain file");
    e.assert_generate_fails(req("freee", &digest, false, None), &file_parent, GEN_AT_2, "pack_output_invalid", None);

    let store = e.ctx.data_dir.join("attachments").join("2026");
    fs::create_dir_all(&store).expect("create store dir");
    e.assert_generate_fails(req("freee", &digest, false, None), &store, GEN_AT_2, "pack_output_invalid", None);
}

#[test]
fn w15_generate_journal_matches_export_endpoint_and_keeps_export_batches_untouched() {
    let mut e = Env::new();
    e.fx_base();
    e.issue_batch("freee");
    let c = e.customer("追加商店");
    e.order("W15-18-2", "2026-11-03", c, 44_000, 4_000, None);

    let diffs_before: Vec<(Value, Value)> = FORMATS
        .iter()
        .map(|f| {
            let d = e.export_diff(f);
            (d["summary"].clone(), d["digest"].clone())
        })
        .collect();
    let batches_before = e.dump("export_batches");
    let items_before = e.dump("export_batch_items");
    assert!(!batches_before.is_empty(), "発行済みバッチが無い");

    for format in FORMATS {
        let download = e.get(&format!(
            "/api/accounting-export?year=2026&format={format}&download=true"
        ));
        let want = text_of(&download);
        let out = e.out();
        let o = e.generate(format, false, None, &out, GEN_AT);
        let tree = read_tree(&pack_dir(&out, &o));
        let got = tree
            .get(&format!("03_journal_{format}.csv"))
            .unwrap_or_else(|| panic!("03_journal_{format}.csv が無い"));
        assert_eq!(got.as_slice(), want.as_bytes(), "{format}: 既存エンドポイントとバイト一致しない");
    }

    assert_eq!(e.dump("export_batches"), batches_before, "export_batches が変化した");
    assert_eq!(e.dump("export_batch_items"), items_before, "export_batch_items が変化した");
    let diffs_after: Vec<(Value, Value)> = FORMATS
        .iter()
        .map(|f| {
            let d = e.export_diff(f);
            (d["summary"].clone(), d["digest"].clone())
        })
        .collect();
    assert_eq!(diffs_after, diffs_before, "既存の差分出力の summary / digest が変化した");
}

#[test]
fn w15_generate_reuses_existing_csv_bytes_for_trend_index_and_outgoing_report() {
    let mut e = Env::new();
    e.fx_base();
    e.add_attachment("w15-19-a.pdf", b"%PDF-1.4 W15-19-A", "2026-05-01", 2_000, "テスト商店");
    e.add_attachment("w15-19-b.pdf", b"%PDF-1.4 W15-19-B", "2026-08-01", 4_000, "別の商店");
    e.add_subcontract_payment("外注太郎", "2026-09-30", 100_000, 10_210);

    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    let tree = read_tree(&pack_dir(&out, &o));

    let trend = tax_report::export_annual_report_csv(&mut e.conn, Some(YEAR)).expect("annual csv");
    assert_eq!(
        tree["02_monthly_trend.csv"].as_slice(),
        trend.to_string().as_bytes(),
        "02 が既存の年次レポート CSV と一致しない"
    );

    let index = e.get("/api/attachments/export?from=2026-01-01&to=2026-12-31");
    assert_eq!(
        tree["08_evidence_index.csv"].as_slice(),
        text_of(&index).as_bytes(),
        "08 が既存の証憑エクスポートと一致しない"
    );

    let outgoing = subcontracts::outgoing_report(&mut e.conn, YEAR, ReportBasis::Confirmed, None, None, false)
        .expect("outgoing report")
        .csv();
    assert_eq!(
        tree["05_withholding_outgoing_report.csv"].as_slice(),
        outgoing.to_string().as_bytes(),
        "05 が既存の支払調書 CSV と一致しない"
    );
}

#[test]
fn w15_generate_new_csvs_are_formula_injection_guarded() {
    let mut e = Env::new();
    let dangerous = ["=1+1", "+cmd|calc", "-2+3", "@SUM(A1)", "\t=evil"];
    e.fx_base();
    for (i, v) in dangerous.iter().enumerate() {
        e.add_fixed_asset(&format!("{v}"), 120_000 + i as i64);
        e.add_received_report(2026, &format!("{v}"), 100_000 + i as i64, 10_210);
        e.add_subcontract_payment(&format!("{v}"), "2026-09-30", 100_000 + i as i64, 10_210);
        e.add_attachment(
            &format!("{}-{i}.pdf", v.trim_start_matches(['=', '+', '-', '@', '\t'])),
            format!("%PDF-1.4 W15-20-{i}").as_bytes(),
            "2026-06-01",
            1_000 + i as i64,
            v,
        );
        e.expense("2026-06-02", 700 + i as i64);
    }
    // POST /api/fixed-assets は name を trim() するため "\t=evil" は "=evil" で保存される。
    // 先頭タブの保護は trim しない経路（SQL 直挿し相当）の値で検証する。
    let n = e
        .conn
        .execute(
            "UPDATE fixed_assets SET name=?1 WHERE name=?2",
            params!["\t=evil", "=evil"],
        )
        .expect("fixed_assets 名を先頭タブ付きに差し替え");
    assert_eq!(n, 1, "API 経由で trim 保存された '=evil' の資産が 1 件ある前提");
    // 受領調書の payerName / 取引先の name も POST API が trim() して保存するため同様に差し替える。
    let n = e
        .conn
        .execute(
            "UPDATE received_withholding_reports SET payer_name=?1 WHERE payer_name=?2",
            params!["\t=evil", "=evil"],
        )
        .expect("received_withholding_reports 支払者名を先頭タブ付きに差し替え");
    assert_eq!(n, 1, "API 経由で trim 保存された '=evil' の受領調書が 1 件ある前提");
    let n = e
        .conn
        .execute(
            "UPDATE vendors SET name=?1 WHERE name=?2",
            params!["\t=evil", "=evil"],
        )
        .expect("vendors 取引先名を先頭タブ付きに差し替え");
    assert_eq!(n, 1, "API 経由で trim 保存された '=evil' の取引先が 1 件ある前提");

    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    let tree = read_tree(&pack_dir(&out, &o));

    for (file, label) in [
        ("04_fixed_assets_depreciation.csv", "資産名"),
        ("06_withholding_received_reconciliation.csv", "支払者名"),
        ("07_withholding_remittances.csv", "取引先名"),
    ] {
        let rows = parse_csv(&csv_text(&tree, file));
        let cells: Vec<&String> = rows.iter().skip(1).flatten().collect();
        for v in dangerous {
            // API 経由の値は POST で trim() 保存されるため、trim 後の値で比較する。
            let stored = v.trim();
            assert!(
                cells.iter().any(|c| c.starts_with('\'') && c.ends_with(stored)),
                "{file}: {label} {stored:?} が ' 前置で出力されていない: {cells:?}"
            );
        }
        // 先頭タブの保護は SQL 直挿しした行（"\t=evil"）で検証する。
        assert!(
            cells
                .iter()
                .any(|c| c.starts_with('\'') && c.ends_with("\t=evil")),
            "{file}: {label} 先頭タブ付き \"\\t=evil\" が ' 前置で出力されていない: {cells:?}"
        );
    }

    let mut scanned = 0;
    for (name, bytes) in &tree {
        if !name.ends_with(".csv") {
            continue;
        }
        scanned += 1;
        for row in parse_csv(std::str::from_utf8(bytes).expect("utf8")) {
            for cell in row {
                assert!(
                    !is_dangerous_start(&cell),
                    "{name}: 数式注入の危険パターンで始まる生セル {cell:?}"
                );
            }
        }
    }
    assert_eq!(scanned, 9, "CSV は 01,02,03,04,05,06,07,08,09 の 9 本");
}

#[test]
fn w15_generate_unresolved_issues_equal_preflight_response() {
    let mut e = Env::new();
    let (c, o1, _o3) = e.fx_base();
    // 1 unfiled_inbox
    e.add_inbox("pending");
    // 2 unmatched_deposits
    let acct = e.bank_account();
    e.bank_txn(acct, "2026-10-20", "ﾃｽﾄ入金", 11_000, 0);
    // 4 withholding_report_discrepancy
    e.add_received_report(2026, "株式会社ズレ", 500_000, 51_050);
    // resolved 後に実績が変わり stale（live discrepancy）になる報告
    // （w15_preflight_withholding_discrepancy_counts_live_and_stale_resolved と同手順）
    let stale = e.add_received_report(2026, "株式会社スタール", 300_000, 30_630);
    e.resolve_received_report(stale);
    let cs = e.customer("株式会社スタール");
    e.order("W15-21-S", "2026-05-01", cs, 55_000, 5_000, Some(5_105));
    // 5 missing_deduction_certificates
    e.add_deduction(2026, false);
    // 6 legacy_refund_unknown_amount
    let refund = e.order("W15-21-R", "2026-02-02", c, 22_000, 2_000, None);
    e.mark_refund_status(refund, "partial");
    // 3 journal_export_diff（履歴の後に仕訳を増やす）
    e.issue_batch("freee");
    e.order("W15-21-N", "2026-11-03", c, 44_000, 4_000, None);
    // 7 expenses_without_evidence は fx_base の経費
    let _ = o1;

    let pf = e.pf(2026, AS_OF, "");
    for (key, _) in &ITEM_KEYS[..7] {
        assert!(count_of(&pf, key) > 0, "{key} のフィクスチャが効いていない: {pf}");
    }

    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    let tree = read_tree(&pack_dir(&out, &o));

    assert_eq!(json_of(&tree, "09_unresolved_issues.json"), pf, "09 JSON がプリフライト応答と一致しない");

    let rows = parse_csv(&csv_text(&tree, "09_unresolved_issues.csv"));
    assert_eq!(rows[0], vec!["key", "severity", "count", "scope", "sourceId", "checkedOn"]);
    assert_eq!(rows.len(), 9, "ヘッダ + データ 8 行");
    for (i, (key, severity)) in ITEM_KEYS.iter().enumerate() {
        let r = &rows[i + 1];
        assert_eq!(r[0], *key);
        assert_eq!(r[1], *severity);
        assert_eq!(r[2], count_of(&pf, key).to_string(), "{key}");
    }

    let m = manifest_of(&tree);
    assert_eq!(m["preflight"]["blockers"], pf["summary"]["blockers"]);
    assert_eq!(m["preflight"]["warnings"], pf["summary"]["warnings"]);
    assert_eq!(m["summary"]["unresolved"]["blockers"], pf["summary"]["blockers"]);
    assert_eq!(m["summary"]["unresolved"]["warnings"], pf["summary"]["warnings"]);
    let mi = m["preflight"]["items"].as_array().expect("preflight.items");
    assert_eq!(mi.len(), 8);
    for (i, (key, severity)) in ITEM_KEYS.iter().enumerate() {
        assert_eq!(mi[i]["key"], *key);
        assert_eq!(mi[i]["severity"], *severity);
        assert_eq!(mi[i]["count"], count_of(&pf, key));
    }
}

#[test]
fn w15_generate_excludes_evidence_originals_by_default() {
    let mut e = Env::new();
    e.fx_base();
    let a = b"%PDF-1.4 W15-22-ORIGINAL-A".to_vec();
    let b = b"%PDF-1.4 W15-22-ORIGINAL-B".to_vec();
    e.add_attachment("w15-22-a.pdf", &a, "2026-05-01", 2_000, "テスト商店");
    e.add_attachment("w15-22-b.pdf", &b, "2026-08-01", 4_000, "別の商店");

    let out = e.out();
    let o = e.generate("freee", false, None, &out, GEN_AT);
    let dir = pack_dir(&out, &o);
    assert!(!dir.join("evidence").exists(), "既定で evidence/ が作られた");

    let tree = read_tree(&dir);
    let db_shas: BTreeSet<String> = {
        let mut stmt = e.conn.prepare("SELECT sha256 FROM attachments").expect("prepare");
        stmt.query_map([], |r| r.get::<_, String>(0))
            .expect("query")
            .map(|r| r.expect("row"))
            .collect()
    };
    assert!(db_shas.contains(&sha256_hex(&a)) && db_shas.contains(&sha256_hex(&b)));
    for (name, bytes) in &tree {
        assert!(
            !db_shas.contains(&sha256_hex(bytes)),
            "{name} が原本と同一バイト列"
        );
        assert!(!contains_sub(bytes, &a) && !contains_sub(bytes, &b), "{name} に原本が含まれる");
    }

    let m = manifest_of(&tree);
    assert_eq!(m["evidence"]["included"], false, "{m}");
    assert!(m["evidence"]["bundle"].is_null(), "{m}");
    let rows = parse_csv(&csv_text(&tree, "08_evidence_index.csv"));
    assert_eq!(rows.len() - 1, 2, "索引の行数が証憑件数と一致しない: {rows:?}");
}

#[test]
fn w15_generate_evidence_option_enforces_passphrase_rules() {
    let mut e = Env::new();
    e.fx_base();
    e.add_attachment("w15-23.pdf", b"%PDF-1.4 W15-23-ORIGINAL", "2026-05-01", 2_000, "テスト商店");
    let out = e.out();

    let digest_inc = e.digest("freee", true);
    let digest_exc = e.digest("freee", false);

    for pass in [None, Some("")] {
        e.assert_generate_fails(
            req("freee", &digest_inc, true, pass),
            &out,
            GEN_AT,
            "pack_passphrase_required",
            None,
        );
    }

    // 7 文字は既存のパスフレーズ検査で 400（コードは既存のもの）
    let short = "abc1234";
    let before_dir = list_all(&out);
    let before_audit = e.pack_audit_n();
    match e.try_generate_with(req("freee", &digest_inc, true, Some(short)), &out, GEN_AT) {
        Ok(_) => panic!("7 文字のパスフレーズが受理された"),
        Err(msg) => assert!(!msg.contains(short), "エラー文にパスフレーズが含まれる: {msg}"),
    }
    assert_eq!(list_all(&out), before_dir);
    assert_eq!(e.pack_audit_n(), before_audit);

    let secret = "unexpected-passphrase-2026";
    e.assert_generate_fails(
        req("freee", &digest_exc, false, Some(secret)),
        &out,
        GEN_AT,
        "pack_passphrase_unexpected",
        Some(secret),
    );
}

#[test]
fn w15_evidence_bundle_roundtrips_and_holds_no_plaintext() {
    let mut e = Env::new();
    e.fx_base();
    let a = b"%PDF-1.4 W15-24-ORIGINAL-A-0123456789".to_vec();
    let b = b"%PDF-1.4 W15-24-ORIGINAL-B-0123456789".to_vec();
    let other_year = b"%PDF-1.4 W15-24-OTHERYEAR-0123456789".to_vec();
    let deleted = b"%PDF-1.4 W15-24-DELETED-0123456789".to_vec();
    e.add_attachment("w15-24-a.pdf", &a, "2026-05-01", 2_000, "テスト商店");
    e.add_attachment("w15-24-b.pdf", &b, "2026-08-01", 4_000, "別の商店");
    e.add_attachment("w15-24-c.pdf", &other_year, "2025-08-01", 5_000, "前年商店");
    let del_id = e.add_attachment("w15-24-d.pdf", &deleted, "2026-09-01", 6_000, "削除商店");
    e.soft_delete_attachment(del_id);
    e.add_inbox("pending");

    let out = e.out();
    let o = e.generate("freee", true, Some(PASS), &out, GEN_AT);
    let dir = pack_dir(&out, &o);
    let bundle_path = dir.join("evidence").join("evidence-2026.fwevd");
    let bundle = fs::read(&bundle_path).expect("bundle");
    assert_eq!(&bundle[..8], b"FWEVD001", "magic");

    let tree = read_tree(&dir);
    for (label, orig) in [("A", &a), ("B", &b), ("他年", &other_year), ("削除", &deleted)] {
        for (name, bytes) in &tree {
            assert!(!contains_sub(bytes, orig), "{name} に原本 {label} が平文で現れる");
        }
    }
    let m = manifest_of(&tree);
    assert_eq!(m["evidence"]["included"], true, "{m}");
    assert_eq!(m["evidence"]["bundle"]["fileCount"], 2, "{m}");
    assert_eq!(m["evidence"]["bundle"]["container"], "FWEVD001", "{m}");
    assert_eq!(m["evidence"]["bundle"]["sha256"], sha256_hex(&bundle), "{m}");

    // 正しいパスフレーズで展開 → 対象年 2 件だけ
    let dest_ok = e.out();
    let manifest = accountant_pack::extract_evidence_bundle(&bundle_path, PASS, &dest_ok).expect("extract");
    assert!(manifest.is_object(), "{manifest}");
    let restored = read_tree(&dest_ok);
    let originals: BTreeSet<String> = restored
        .iter()
        .filter(|(k, _)| k.as_str() != "manifest.json")
        .map(|(k, v)| {
            let stem = Path::new(k).file_stem().unwrap().to_string_lossy().to_string();
            assert_eq!(stem, sha256_hex(v), "{k}: ファイル名の sha と内容が不一致");
            stem
        })
        .collect();
    let want: BTreeSet<String> = [sha256_hex(&a), sha256_hex(&b)].into_iter().collect();
    assert_eq!(originals, want, "対象年の 2 件だけが復元される");

    // 誤パスフレーズ
    let dest_bad = e.out();
    assert!(accountant_pack::extract_evidence_bundle(&bundle_path, "wrong-passphrase-2026", &dest_bad).is_err());
    assert!(list_all(&dest_bad).is_empty(), "誤パスフレーズで展開先に残った");

    // 1 バイト改ざん
    let mut tampered = bundle.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x01;
    let tamper_dir = e.out();
    let tampered_path = tamper_dir.join("tampered.fwevd");
    fs::write(&tampered_path, &tampered).expect("write tampered");
    let dest_t = e.out();
    assert!(accountant_pack::extract_evidence_bundle(&tampered_path, PASS, &dest_t).is_err());
    assert!(list_all(&dest_t).is_empty(), "改ざんバンドルで展開先に残った");
}

#[test]
fn w15_evidence_bundle_fails_closed_on_missing_or_tampered_original() {
    let mut e = Env::new();
    e.fx_base();
    let a = b"%PDF-1.4 W15-25-ORIGINAL-A-0123456789".to_vec();
    e.add_attachment("w15-25-a.pdf", &a, "2026-05-01", 2_000, "テスト商店");
    let stored = e.find_stored(&a);
    let out = e.out();
    let digest_inc = e.digest("freee", true);

    // 欠落
    fs::remove_file(&stored).expect("remove original");
    e.assert_generate_fails(
        req("freee", &digest_inc, true, Some(PASS)),
        &out,
        GEN_AT,
        "pack_evidence_integrity_failed",
        Some(PASS),
    );
    assert!(list_all(&out).is_empty(), "出力先にステージングが残った");

    // 改ざん（内容を書き換え）
    fs::write(&stored, b"%PDF-1.4 TAMPERED-CONTENT-DIFFERENT").expect("tamper original");
    e.assert_generate_fails(
        req("freee", &digest_inc, true, Some(PASS)),
        &out,
        GEN_AT,
        "pack_evidence_integrity_failed",
        Some(PASS),
    );
    assert!(list_all(&out).is_empty(), "出力先にステージングが残った");

    // 同じ状態でも同梱なしなら成功する
    let o = e.generate("freee", false, None, &out, GEN_AT);
    assert!(pack_dir(&out, &o).is_dir());
    assert!(!pack_dir(&out, &o).join("evidence").exists());
}

#[test]
fn w15_evidence_bundle_is_not_a_restorable_backup() {
    let mut e = Env::new();
    e.fx_base();
    e.add_attachment("w15-26.pdf", b"%PDF-1.4 W15-26-ORIGINAL", "2026-05-01", 2_000, "テスト商店");
    let out = e.out();
    let o = e.generate("freee", true, Some(PASS), &out, GEN_AT);
    let bundle = fs::read(pack_dir(&out, &o).join("evidence").join("evidence-2026.fwevd")).expect("bundle");

    let tables = ["orders", "expenses", "customers", "attachments", "backup_history"];
    let before: Vec<i64> = tables.iter().map(|t| e.count(t)).collect();
    // 復元 API は filePath（ディスク上のファイル）を取る。バンドルを別の一時ディレクトリへ置いて渡す。
    let bundle_dir = e.out();
    let bundle_path = bundle_dir.join("evidence-2026.fwevd");
    fs::write(&bundle_path, &bundle).expect("write bundle copy");
    let file_path = bundle_path.to_string_lossy().to_string();

    // restore-test は失敗しても HTTP 200 で `success: false` を返す。
    let r = e.call(
        "POST",
        "/api/backup/restore-test",
        Some(json!({"filePath": file_path, "passphrase": PASS})),
    );
    assert!(
        r.status >= 400 || r.body["success"] == false,
        "/api/backup/restore-test: 証憑バンドルが復元対象として受理された: {} {}",
        r.status,
        r.body
    );
    let after: Vec<i64> = tables.iter().map(|t| e.count(t)).collect();
    assert_eq!(after, before, "restore-test: 主要テーブルの行数が変化した");

    let r = e.call(
        "POST",
        "/api/backup/restore",
        Some(json!({"filePath": file_path, "passphrase": PASS, "confirmOverwrite": true})),
    );
    assert!(
        r.status >= 400,
        "/api/backup/restore: 証憑バンドルが復元対象として受理された: {} {}",
        r.status,
        r.body
    );
    let after: Vec<i64> = tables.iter().map(|t| e.count(t)).collect();
    assert_eq!(after, before, "restore: 主要テーブルの行数が変化した");
}

#[test]
fn w15_generate_writes_one_audit_log_without_secrets() {
    let mut e = Env::new();
    e.fx_base();
    e.set_invoice_number(INVOICE_NO);
    e.add_attachment("w15-27-a.pdf", b"%PDF-1.4 W15-27-A-0123456789", "2026-05-01", 2_000, "テスト商店");
    e.add_attachment("w15-27-b.pdf", b"%PDF-1.4 W15-27-B-0123456789", "2026-08-01", 4_000, "別の商店");
    let out = e.out();

    // プレビューとプリフライトでは増えない
    let before = e.pack_audit_n();
    e.preview_q("freee", true);
    e.pf(2026, AS_OF, "");
    assert_eq!(e.pack_audit_n(), before, "プレビュー/プリフライトで監査が増えた");

    let o = e.generate("freee", true, Some(PASS), &out, GEN_AT);
    assert_eq!(e.pack_audit_n(), before + 1, "成功 1 回で監査が 1 行増える");

    let (action, entity_id, actor, before_null, after_json): (String, String, String, bool, String) = e
        .conn
        .query_row(
            "SELECT action, entity_id, actor, before_json IS NULL, after_json \
             FROM audit_logs WHERE entity_type='accountant_pack'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .expect("audit row");
    assert_eq!(action, "generate");
    assert_eq!(entity_id, "2026");
    assert_eq!(actor, "local_user");
    assert!(before_null, "before_json は NULL");

    let after: Value = serde_json::from_str(&after_json).expect("after_json は JSON");
    let keys: BTreeSet<String> = after.as_object().expect("object").keys().cloned().collect();
    let want: BTreeSet<String> = AUDIT_KEYS.iter().map(|k| k.to_string()).collect();
    assert_eq!(keys, want, "after_json のキー集合が §1.6 と一致しない");

    let dir = pack_dir(&out, &o);
    let manifest_bytes = fs::read(dir.join("MANIFEST.json")).expect("MANIFEST");
    let tree = read_tree(&dir);
    let m = manifest_of(&tree);
    assert_eq!(after["manifestSha256"], sha256_hex(&manifest_bytes));
    assert_eq!(after["packDigest"], m["packDigest"]);
    assert_eq!(after["year"], 2026);
    assert_eq!(after["format"], "freee");
    assert_eq!(after["asOf"], AS_OF);
    assert_eq!(after["generatedAt"], GEN_AT);
    assert_eq!(after["dirName"], o.dir_name.as_str());
    assert_eq!(after["includeEncryptedEvidence"], true);
    assert_eq!(after["evidenceFileCount"], 2);
    assert!(after["evidenceBundleSha256"].as_str().is_some_and(is_hex64), "{after}");
    assert_eq!(after["fileCount"], m["files"].as_array().unwrap().len());

    for forbidden in [
        PASS.to_string(),
        out.to_string_lossy().to_string(),
        e.ctx.data_dir.to_string_lossy().to_string(),
        INVOICE_NO.to_string(),
    ] {
        assert!(!after_json.contains(&forbidden), "after_json に {forbidden:?} が含まれる");
    }
}

#[test]
fn w15_confidentiality_check_blocks_leaks_and_is_recorded_in_manifest() {
    let mut e = Env::new();
    e.fx_base();
    e.set_invoice_number(INVOICE_NO);
    e.add_attachment("w15-28.pdf", b"%PDF-1.4 W15-28-ORIGINAL", "2026-05-01", 2_000, "テスト商店");
    let out = e.out();
    let o = e.generate("freee", true, Some(PASS), &out, GEN_AT);
    let dir = pack_dir(&out, &o);
    let tree = read_tree(&dir);

    let m = manifest_of(&tree);
    assert_eq!(m["confidentialityCheck"]["passed"], true, "{m}");
    let keys: Vec<&str> = m["confidentialityCheck"]["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .map(|c| c["key"].as_str().expect("key"))
        .collect();
    assert_eq!(
        keys,
        vec![
            "no_plaintext_evidence",
            "no_passphrase",
            "no_local_paths",
            "csv_formula_guard",
            "no_tax_id_in_manifest"
        ]
    );
    assert!(m["confidentialityCheck"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["passed"] == true));

    let data_dir = e.ctx.data_dir.to_string_lossy().to_string();
    let out_str = out.to_string_lossy().to_string();
    for (name, bytes) in &tree {
        assert!(!contains_sub(bytes, PASS.as_bytes()), "{name} にパスフレーズが現れる");
        assert!(!contains_sub(bytes, data_dir.as_bytes()), "{name} に data_dir の絶対パスが現れる");
        assert!(!contains_sub(bytes, out_str.as_bytes()), "{name} に out_parent の絶対パスが現れる");
    }
    assert!(
        !contains_sub(&tree["MANIFEST.json"], INVOICE_NO.as_bytes()),
        "MANIFEST.json に登録番号が現れる"
    );

    // 取引先名にパスフレーズと同じ文字列がある → 409 で出力・監査なし
    let mut e2 = Env::new();
    e2.fx_base();
    e2.customer(PASS);
    e2.add_attachment("w15-28-leak.pdf", b"%PDF-1.4 W15-28-LEAK", "2026-05-02", 3_000, PASS);
    let out2 = e2.out();
    let digest = e2.digest("freee", true);
    e2.assert_generate_fails(
        req("freee", &digest, true, Some(PASS)),
        &out2,
        GEN_AT,
        "pack_confidentiality_check_failed",
        None,
    );
}
