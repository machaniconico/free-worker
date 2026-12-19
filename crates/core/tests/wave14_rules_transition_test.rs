//! Wave 14 Backend（R3）独立受け入れテスト。
//!
//! 期待値は SPEC（w14_s6_fable.md）§1〜§3 と、独立オラクル（固定ハッシュ・再計算ハッシュ・
//! 同一取引を別年の日付で登録した双子 DB）だけから導く。実装ソースは参照していない。
//!
//! 仕様上の禁止事項（§4 15〜19）:
//! - `#[ignore]` / 空本体 / `assert!(true)` / 条件付きスキップは置かない。
//! - システム日付は使わない（日付は必ず `today` / `asOf` / クエリで与える）。
//! - 2025 / 2026 パックのハッシュ期待値は §1.1 の固定文字列を使い、再計算値で上書きしない。
//! - provisional の値そのもの（110 / 100、国保の各額）は固定 assert しない。

use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tempfile::TempDir;

// ───────────────────────── 共通ハーネス ─────────────────────────

struct Env {
    _dir: TempDir,
    ctx: RouterContext,
    conn: Connection,
}

impl Env {
    fn new(seed: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let ctx = RouterContext {
            data_dir: dir.path().to_path_buf(),
            db_file: dir.path().join("app.db"),
        };
        let conn = bootstrap_in_memory(seed).unwrap();
        Env { _dir: dir, ctx, conn }
    }

    fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let r = dispatch(&mut self.conn, &self.ctx, method, path, body);
        (r.status, r.body)
    }

    fn get(&mut self, path: &str) -> (u16, Value) {
        self.call("GET", path, None)
    }

    fn get_ok(&mut self, path: &str) -> Value {
        let (s, b) = self.get(path);
        assert_eq!(s, 200, "GET {path} => {s} {b}");
        b
    }

    fn post_status(&mut self, path: &str, body: Value, status: u16) -> Value {
        let (s, b) = self.call("POST", path, Some(body));
        assert_eq!(s, status, "POST {path} => {s} {b}");
        b
    }

    fn exec(&self, sql: &str) {
        self.conn.execute_batch(sql).unwrap();
    }

    fn scalar(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }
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

const RAW_2025: &str = include_str!("../rules/jp-sole-2025-v1.json");
const RAW_2026: &str = include_str!("../rules/jp-sole-2026-v1.json");
const RAW_2027: &str = include_str!("../rules/jp-sole-2027-v1.json");

// §1.1 の固定ハッシュ（再計算値で上書きしない）
const SHA_2025: &str = "9b6077391abe5aed7970b365580211f0779e7cc3a799bb482217fea56b92dbf3";
const SHA_2026: &str = "01251b618fba5a852561846e58b8f8a76b9a7d6bc700651fdb4dcd4d5234a552";

const HOLIDAYS_2027: [&str; 17] = [
    "2027-01-01",
    "2027-01-11",
    "2027-02-11",
    "2027-02-23",
    "2027-03-21",
    "2027-03-22",
    "2027-04-29",
    "2027-05-03",
    "2027-05-04",
    "2027-05-05",
    "2027-07-19",
    "2027-08-11",
    "2027-09-20",
    "2027-09-23",
    "2027-10-11",
    "2027-11-03",
    "2027-11-23",
];

// (path, basis, sourceId, reviewAfter) — §1.4 の 4 件・この順
const PROVISIONAL_2027: [(&str, &str, Option<&str>, &str); 4] = [
    ("incomeTax", "pending_legislation", Some("S22"), "2027-04-01"),
    (
        "incomeTax.defenseSurtaxBps",
        "unverified",
        Some("S22"),
        "2027-04-01",
    ),
    (
        "incomeTax.kokuhoDefaultParams",
        "unpublished",
        Some("S25"),
        "2027-06-01",
    ),
    ("calendar.holidays", "unpublished", None, "2027-03-01"),
];

const BASIS_VALUES: [&str; 4] = [
    "carry_forward",
    "pending_legislation",
    "unpublished",
    "unverified",
];

const DISCLAIMER: &str =
    "登録された取引とルールパックに基づく試算です。実際の申告では適用要件と帳簿・請求書を確認してください。";
const SIMPLIFIED_PRINCIPLE: &str =
    "簡易課税制度選択届出書は原則として適用年分の前年12月31日までに提出します。";
const SIMPLIFIED_TRANSITIONAL: &str = "2割・3割特例の適用後は、翌課税期間の申告期限までに届出できる場合があります。翌課税期間が2026年9月30日以前に終わる場合は、その課税期間の末日が期限です。";

fn pack_2027() -> Value {
    serde_json::from_str(RAW_2027).unwrap()
}

/// 2027 パックを複製し、packId / fiscalYear / 有効期間を差し替え、`f` で改変後に sha256 を再計算する。
fn clone_pack(pack_id: &str, fiscal_year: i64, f: impl FnOnce(&mut Value)) -> Value {
    let mut v = pack_2027();
    v["packId"] = json!(pack_id);
    v["fiscalYear"] = json!(fiscal_year);
    v["effectiveFrom"] = json!(format!("{fiscal_year}-01-01"));
    v["effectiveUntil"] = json!(format!("{fiscal_year}-12-31"));
    f(&mut v);
    let sha = canonical_sha256(&v);
    v["sha256"] = json!(sha);
    v
}

fn import_pack(e: &mut Env, pack: Value) -> (u16, Value) {
    e.call("POST", "/api/rule-packs/import", Some(pack))
}

fn find_pack<'a>(list: &'a Value, pack_id: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|p| p["packId"] == pack_id)
        .unwrap_or_else(|| panic!("packId {pack_id} が一覧に無い: {list}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap_or_else(|| panic!("配列でない: {v}"))
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

fn warnings_of(v: &Value) -> Vec<String> {
    strings(&v["warnings"])
}

fn food_warnings(v: &Value) -> Vec<String> {
    warnings_of(v)
        .into_iter()
        .filter(|w| w.contains("飲食料品"))
        .collect()
}

fn at<'a>(v: &'a Value, ptr: &str) -> &'a Value {
    v.pointer(ptr)
        .unwrap_or_else(|| panic!("JSON pointer {ptr} が見つからない: {v}"))
}

fn at_i64(v: &Value, ptr: &str) -> i64 {
    at(v, ptr)
        .as_i64()
        .unwrap_or_else(|| panic!("{ptr} が整数でない: {}", at(v, ptr)))
}

fn at_bool(v: &Value, ptr: &str) -> bool {
    at(v, ptr)
        .as_bool()
        .unwrap_or_else(|| panic!("{ptr} が bool でない: {}", at(v, ptr)))
}

fn assert_integral(v: &Value, path: &str) {
    match v {
        Value::Number(n) => assert!(
            n.is_i64() || n.is_u64(),
            "整数でない数値: {path} = {n}"
        ),
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                assert_integral(x, &format!("{path}[{i}]"));
            }
        }
        Value::Object(m) => {
            for (k, x) in m {
                assert_integral(x, &format!("{path}.{k}"));
            }
        }
        _ => {}
    }
}

fn zero_or_null(v: &Value) -> bool {
    v.is_null() || v.as_i64() == Some(0)
}

// ── 売掛 fixture（SQL 直挿し）──

fn insert_order(e: &Env, order_no: &str, total: i64) -> i64 {
    e.conn
        .execute(
            "INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,payment_status,refund_status,withholding_tax) \
             VALUES(?1,'2026-12-01','test',?2,'pending','none',0)",
            rusqlite::params![order_no, total],
        )
        .unwrap();
    e.conn.last_insert_rowid()
}

fn insert_event(
    e: &Env,
    order_id: i64,
    kind: &str,
    effective_on: &str,
    status: &str,
    claim_reduction: Option<i64>,
    cash_refund: Option<i64>,
) {
    e.conn
        .execute(
            "INSERT INTO order_receivable_events(order_id,kind,effective_on,status,claim_reduction,cash_refund,legacy) \
             VALUES(?1,?2,?3,?4,?5,?6,0)",
            rusqlite::params![order_id, kind, effective_on, status, claim_reduction, cash_refund],
        )
        .unwrap();
}

fn aging_sum(e: &mut Env, as_of: &str) -> i64 {
    let b = e.get_ok(&format!("/api/sales/aging?asOf={as_of}"));
    b["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["amount"].as_i64().unwrap())
        .sum()
}

fn unpaid_of(e: &mut Env, order_id: i64, as_of: &str) -> i64 {
    let b = e.get_ok(&format!("/api/payments?orderId={order_id}&asOf={as_of}"));
    b["summary"]["unpaidAmount"].as_i64().unwrap()
}

/// T01 の状態: 受注 110000 + 当日 T 区切りの部分返金（減額 30000）
fn setup_timed_refund(e: &Env) -> i64 {
    let id = insert_order(e, "W14-1", 110000);
    insert_event(
        e,
        id,
        "refund",
        "2026-12-19T10:00:00",
        "partial",
        Some(30000),
        Some(0),
    );
    id
}

// ── agenda ヘルパー ──

fn agenda(e: &mut Env, today: &str) -> Value {
    e.get_ok(&format!("/api/agenda?today={today}"))
}

fn checklist_alerts(body: &Value) -> Vec<&Value> {
    body["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["kind"] == "year_transition_checklist")
        .collect()
}

fn the_checklist(body: &Value) -> &Value {
    let list = checklist_alerts(body);
    assert_eq!(list.len(), 1, "year_transition_checklist は 1 件のはず: {body}");
    list[0]
}

fn item<'a>(alert: &'a Value, key: &str) -> &'a Value {
    alert["ref"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == key)
        .unwrap_or_else(|| panic!("item {key} が無い: {alert}"))
}

fn sev_rank(s: &str) -> u8 {
    match s {
        "overdue" => 0,
        "due_soon" => 1,
        "info" => 2,
        _ => 3,
    }
}

/// 既存ソート規則（severity ランク → dueDate → kind → title）の昇順であること。
fn assert_alerts_sorted(alerts: &[Value]) {
    for w in alerts.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        let ra = sev_rank(a["severity"].as_str().unwrap_or(""));
        let rb = sev_rank(b["severity"].as_str().unwrap_or(""));
        assert!(ra <= rb, "severity 順が崩れている: {a} → {b}");
        if ra == rb {
            if let (Some(da), Some(db)) = (a["dueDate"].as_str(), b["dueDate"].as_str()) {
                assert!(da <= db, "dueDate 順が崩れている: {a} → {b}");
                if da == db {
                    let ka = (
                        a["kind"].as_str().unwrap_or(""),
                        a["title"].as_str().unwrap_or(""),
                    );
                    let kb = (
                        b["kind"].as_str().unwrap_or(""),
                        b["title"].as_str().unwrap_or(""),
                    );
                    assert!(ka <= kb, "kind/title 順が崩れている: {a} → {b}");
                }
            }
        }
    }
}

// ── インボイス試算 fixture ──

fn post_profile(e: &mut Env, registered_on: &str, base: i64) {
    e.post_status(
        "/api/profile",
        json!({
            "tradeName": "テスト商店",
            "taxationMethod": "general",
            "invoiceRegisteredOn": registered_on,
            "basePeriodTaxableSales": base
        }),
        201,
    );
}

fn post_expense(e: &mut Env, spent_at: &str, vendor: &str, gross: i64, tax: i64, status: &str) {
    e.post_status(
        "/api/expenses",
        json!({
            "spentAt": spent_at,
            "vendor": vendor,
            "category": "consumables",
            "amountTaxIncluded": gross,
            "taxAmount": tax,
            "invoiceStatus": status
        }),
        201,
    );
}

fn post_sale(e: &mut Env, order_no: &str, ordered_at: &str, gross: i64, tax: i64) {
    e.post_status(
        "/api/sales",
        json!({
            "orderNo": order_no,
            "orderedAt": ordered_at,
            "channel": "direct",
            "subtotalTaxIncluded": gross,
            "taxAmount": tax
        }),
        201,
    );
}

fn sim(e: &mut Env, year: i32) -> Value {
    e.get_ok(&format!("/api/tax-sim/invoice?year={year}&businessClass=1"))
}

/// 同一取引を「年だけ」差し替えて登録する双子 DB 用 fixture。
fn load_twin(e: &mut Env, y: i32) {
    post_profile(e, "2020-01-01", 3_000_000);
    post_sale(e, "S1", &format!("{y}-05-01"), 11_000, 1_000);
    post_sale(e, "S2", &format!("{y}-11-15"), 22_000, 2_000);
    post_expense(e, &format!("{y}-03-01"), "VendorQ", 11_000, 1_000, "qualified");
    post_expense(e, &format!("{y}-05-01"), "VendorNQ", 11_000, 1_000, "non_qualified");
    post_expense(e, &format!("{y}-11-01"), "VendorNQ", 22_000, 2_000, "non_qualified");
    // 同一仕入先の年間上限（2026-10-01 以後の期間は 1 億円）に掛かる組
    post_expense(
        e,
        &format!("{y}-04-01"),
        "VendorCap",
        99_000_000,
        9_000_000,
        "non_qualified",
    );
    post_expense(
        e,
        &format!("{y}-06-01"),
        "VendorCap",
        11_000_000,
        1_000_000,
        "non_qualified",
    );
}

/// うるう日 / 平年読み替え用の最小 fixture
fn load_leap(e: &mut Env, date: &str) {
    post_profile(e, "2020-01-01", 3_000_000);
    post_sale(e, "L1", date, 11_000, 1_000);
    post_expense(e, date, "VendorLeap", 11_000, 1_000, "non_qualified");
}

// ═════════════════════ A. 売掛金イベントの日付境界（6 件）═════════════════════

#[test]
fn w14_receivable_timed_same_day_refund_event_reduces_aging_balance() {
    let mut e = Env::new(true);
    let id = setup_timed_refund(&e);

    assert_eq!(aging_sum(&mut e, "2026-12-19"), 80000);
    assert_eq!(aging_sum(&mut e, "2026-12-18"), 110000);
    // 別経路（注文単位）でも同じ残高
    assert_eq!(unpaid_of(&mut e, id, "2026-12-19"), 80000);
    assert_eq!(unpaid_of(&mut e, id, "2026-12-18"), 110000);
}

#[test]
fn w14_receivable_timed_same_day_payment_event_applies_on_cutoff_day() {
    let mut e = Env::new(true);
    let id = insert_order(&e, "W14-1", 110000);
    insert_event(&e, id, "payment", "2026-12-19 23:59:59", "cancelled", None, None);

    assert_eq!(aging_sum(&mut e, "2026-12-19"), 0);
    assert_eq!(aging_sum(&mut e, "2026-12-18"), 110000);
    assert_eq!(unpaid_of(&mut e, id, "2026-12-19"), 0);
    assert_eq!(unpaid_of(&mut e, id, "2026-12-18"), 110000);
}

#[test]
fn w14_receivable_next_day_midnight_excluded_and_same_day_latest_wins() {
    let mut e = Env::new(true);
    // 受注 X: 日付のみ（減額 10000）と、翌日 0 時（減額 50000）
    let x = insert_order(&e, "W14-X", 110000);
    insert_event(&e, x, "refund", "2026-12-19", "partial", Some(10000), Some(0));
    insert_event(&e, x, "refund", "2026-12-20T00:00:00", "partial", Some(50000), Some(0));
    // 受注 Y: 日付のみ（減額 10000）と、同日 15:00（減額 30000）
    let y = insert_order(&e, "W14-Y", 110000);
    insert_event(&e, y, "refund", "2026-12-19", "partial", Some(10000), Some(0));
    insert_event(&e, y, "refund", "2026-12-19T15:00:00", "partial", Some(30000), Some(0));

    // X: 翌日 0 時のイベントは 12-19 に含めない（日付のみの値の挙動は不変）
    assert_eq!(unpaid_of(&mut e, x, "2026-12-18"), 110000);
    assert_eq!(unpaid_of(&mut e, x, "2026-12-19"), 100000);
    assert_eq!(unpaid_of(&mut e, x, "2026-12-20"), 60000);
    // Y: 同日内は effective_on 昇順の最後が有効
    assert_eq!(unpaid_of(&mut e, y, "2026-12-18"), 110000);
    assert_eq!(unpaid_of(&mut e, y, "2026-12-19"), 80000);
    // 集計（エイジング）も注文単位の合計と一致する
    assert_eq!(aging_sum(&mut e, "2026-12-19"), 100000 + 80000);
    assert_eq!(aging_sum(&mut e, "2026-12-20"), 60000 + 80000);
}

#[test]
fn w14_receivable_current_boundary_includes_9999_events() {
    let mut e = Env::new(true);
    let id = insert_order(&e, "W14-1", 110000);
    insert_event(
        &e,
        id,
        "refund",
        "9999-12-31T23:59:59",
        "partial",
        Some(30000),
        Some(0),
    );

    // 番兵日付 9999-12-31 の当日（時刻付き）イベントまで有効
    assert_eq!(unpaid_of(&mut e, id, "9999-12-31"), 80000);
    assert_eq!(unpaid_of(&mut e, id, "9999-12-30"), 110000);
}

#[test]
fn w14_receivable_append_idempotent_against_timed_same_day_event() {
    let mut e = Env::new(true);
    let id = setup_timed_refund(&e);
    let before = e.scalar(&format!(
        "SELECT COUNT(*) FROM order_receivable_events WHERE order_id={id} AND kind='refund'"
    ));
    assert_eq!(before, 1);

    let (status, body) = e.call(
        "PUT",
        &format!("/api/sales/{id}"),
        Some(json!({
            "refundStatus": "partial",
            "claimReduction": 30000,
            "cashRefund": 0,
            "effectiveOn": "2026-12-19"
        })),
    );
    assert_eq!(status, 200, "{body}");

    let after = e.scalar(&format!(
        "SELECT COUNT(*) FROM order_receivable_events WHERE order_id={id} AND kind='refund'"
    ));
    assert_eq!(after, 1, "同一状態の再送で refund イベントが増えてはいけない");
    assert_eq!(aging_sum(&mut e, "2026-12-19"), 80000);
}

#[test]
fn w14_receivable_timed_event_consistent_across_aging_followups_cashflow() {
    let mut e = Env::new(true);
    let id = insert_order(&e, "W14-1", 110000);
    insert_event(&e, id, "payment", "2026-12-19 23:59:59", "cancelled", None, None);

    // 基準日 2026-12-19: どの経路にも未回収として現れない
    let aging = e.get_ok("/api/sales/aging?asOf=2026-12-19");
    assert_eq!(aging["total"], json!({"amount": 0, "count": 0}), "{aging}");
    assert_eq!(aging_sum(&mut e, "2026-12-19"), 0);

    let summary = e.get_ok("/api/sales/summary?asOf=2026-12-19");
    let uncollected: i64 = summary
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uncollectedAmount"].as_i64().unwrap())
        .sum();
    assert_eq!(uncollected, 0);

    let cashflow = e.get_ok("/api/cashflow/summary?asOf=2026-12-19&months=1");
    let receivable_entries = cashflow["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["source"] == "receivable")
        .count();
    assert_eq!(receivable_entries, 0, "{cashflow}");

    let ag = agenda(&mut e, "2026-12-19");
    assert!(
        !ag["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "ar_followup_due"),
        "{ag}"
    );

    // 対照（前日）: 同じ受注 110000 が資金繰り・エイジングに未回収として現れる
    assert_eq!(aging_sum(&mut e, "2026-12-18"), 110000);
    let cashflow_prev = e.get_ok("/api/cashflow/summary?asOf=2026-12-18&months=1");
    let prev: Vec<&Value> = cashflow_prev["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["source"] == "receivable")
        .collect();
    assert_eq!(prev.len(), 1, "{cashflow_prev}");
    assert_eq!(prev[0]["amount"], 110000);
    assert_eq!(unpaid_of(&mut e, id, "2026-12-18"), 110000);
}

// ═════════════════ B. 出典 ID・ルールパック・provisional（7 件）═════════════════

#[test]
fn w14_sources_accept_s26_s27_and_reject_unknown_ids() {
    let mut e = Env::new(true);
    assert_eq!(e.scalar("SELECT COUNT(*) FROM sources"), 27);

    // S26 / S27 を含むパックは受理される
    let ok = clone_pack("w14-src-ok", 2051, |v| {
        let arr = v["sources"].as_array_mut().unwrap();
        arr.push(json!("S26"));
        arr.push(json!("S27"));
    });
    let (status, body) = import_pack(&mut e, ok);
    assert_eq!(status, 201, "{body}");

    // 未登録 ID・表記ゆれはすべて 400
    for (i, bad) in ["S28", "S027", "s27", "S0", "S27 "].iter().enumerate() {
        let bad_pack = clone_pack(&format!("w14-src-bad-{i}"), 2052 + i as i64, |v| {
            v["sources"].as_array_mut().unwrap().push(json!(bad));
        });
        let (status, body) = import_pack(&mut e, bad_pack);
        assert_eq!(status, 400, "出典 ID {bad:?} は拒否されるべき: {body}");
    }
    assert_eq!(e.scalar("SELECT COUNT(*) FROM sources"), 27);
}

#[test]
fn w14_bundled_2025_2026_sha_and_content_unchanged() {
    let mut e = Env::new(true);
    let list = e.get_ok("/api/rule-packs");

    for (pack_id, raw, fixed) in [
        ("jp-sole-2025-v1", RAW_2025, SHA_2025),
        ("jp-sole-2026-v1", RAW_2026, SHA_2026),
    ] {
        let parsed: Value = serde_json::from_str(raw).unwrap();
        // 同梱ファイルの宣言ハッシュ・再計算ハッシュとも固定値
        assert_eq!(parsed["sha256"], fixed, "{pack_id}: raw の sha256");
        assert_eq!(canonical_sha256(&parsed), fixed, "{pack_id}: 再計算ハッシュ");
        // 既存パックは provisional キーを持たない
        assert!(parsed.get("provisional").is_none(), "{pack_id}");
        // DB に登録された値も固定
        assert_eq!(find_pack(&list, pack_id)["sha256"], fixed, "{pack_id}: 一覧");
    }

    for year in [2025, 2026] {
        let active = e.get_ok(&format!("/api/rule-packs/active?year={year}"));
        assert_eq!(active["provisional"], json!([]), "year={year}");
    }
}

#[test]
fn w14_bundled_2027_pack_seeded_active_with_verified_sha() {
    let mut e = Env::new(true);
    let list = e.get_ok("/api/rule-packs");
    assert_eq!(list.as_array().unwrap().len(), 3, "{list}");

    let raw = pack_2027();
    let recomputed = canonical_sha256(&raw);
    assert_eq!(raw["sha256"], recomputed, "同梱ファイルの宣言ハッシュが不正");

    let p = find_pack(&list, "jp-sole-2027-v1");
    assert_eq!(p["packId"], "jp-sole-2027-v1");
    assert_eq!(p["sourceOrigin"], "bundled");
    assert_eq!(p["isActive"], true);
    assert_eq!(p["schemaVersion"], 1);
    assert_eq!(p["effectiveFrom"], "2027-01-01");
    assert_eq!(p["effectiveUntil"], "2027-12-31");
    assert_eq!(p["sha256"], recomputed);
    assert!(
        p["checkedOn"].as_str().unwrap() >= "2026-11-28",
        "checkedOn: {}",
        p["checkedOn"]
    );
    // 既存 2 パックは active のまま
    for id in ["jp-sole-2025-v1", "jp-sole-2026-v1"] {
        assert_eq!(find_pack(&list, id)["isActive"], true);
    }
}

#[test]
fn w14_pack_2027_confirmed_values_match_spec() {
    let mut e = Env::new(true);
    let a26 = e.get_ok("/api/rule-packs/active?year=2026");
    let a27 = e.get_ok("/api/rule-packs/active?year=2027");
    let r26 = &a26["rules"];
    let r27 = &a27["rules"];

    for key in [
        "consumptionTax",
        "withholding",
        "stampDuty",
        "freelanceAct",
        "transitions",
    ] {
        assert_eq!(r26[key], r27[key], "{key} は 2026 と deep-equal のはず");
    }
    assert_eq!(r26["calendar"]["templates"], r27["calendar"]["templates"]);
    assert_eq!(r27["calendar"]["templates"].as_array().unwrap().len(), 6);
    assert_eq!(r27["transitions"].as_array().unwrap().len(), 7);

    // assets: 償却資産免税点だけが異なる
    assert_eq!(r26["assets"]["depreciableAssetTaxExemptionYen"], 1_500_000);
    assert_eq!(r27["assets"]["depreciableAssetTaxExemptionYen"], 1_800_000);
    let mut assets26 = r26["assets"].as_object().unwrap().clone();
    let mut assets27 = r27["assets"].as_object().unwrap().clone();
    assets26.remove("depreciableAssetTaxExemptionYen");
    assets27.remove("depreciableAssetTaxExemptionYen");
    assert_eq!(assets26, assets27);

    // 祝日は §1.4 の 17 日と完全一致
    assert_eq!(strings(&r27["calendar"]["holidays"]), HOLIDAYS_2027.to_vec());

    // 70% 区間と 3 割特例
    let seventy = r27["consumptionTax"]["invoiceTransitionalSchedule"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["rateBps"] == 7000)
        .expect("70% の区間");
    assert_eq!(seventy["effectiveFrom"], "2026-10-01");
    assert_eq!(seventy["effectiveUntil"], "2028-09-30");
    let three = &r27["consumptionTax"]["threeTenthsSpecial"];
    assert_eq!(three["soleProprietorFirstFiscalYear"], 2027);
    assert_eq!(three["soleProprietorFinalFiscalYear"], 2028);
    assert_eq!(three["taxBurdenBps"], 3000);
}

#[test]
fn w14_pack_2027_provisional_items_declared_not_guessed() {
    let mut e = Env::new(true);
    let a26 = e.get_ok("/api/rule-packs/active?year=2026");
    let a27 = e.get_ok("/api/rule-packs/active?year=2027");

    let prov = a27["provisional"].as_array().expect("provisional 配列");
    assert_eq!(prov.len(), 4, "{prov:?}");
    // パック記載順で 4 件（path 集合も一致）
    let paths: Vec<&str> = prov.iter().map(|p| p["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        PROVISIONAL_2027.iter().map(|x| x.0).collect::<Vec<_>>()
    );

    for (view, (path, basis, source_id, review_after)) in prov.iter().zip(PROVISIONAL_2027.iter())
    {
        assert!(
            !view["reason"].as_str().unwrap_or("").trim().is_empty(),
            "{path}: reason が空"
        );
        assert!(BASIS_VALUES.contains(&view["basis"].as_str().unwrap()), "{path}");
        assert_eq!(view["basis"], *basis, "{path}");
        match source_id {
            Some(s) => assert_eq!(view["sourceId"], *s, "{path}"),
            None => assert!(view["sourceId"].is_null(), "{path}"),
        }
        assert_eq!(view["reviewAfter"], *review_after, "{path}");
        assert_eq!(view["overridden"], false, "{path}");
    }

    // 推測値を入れていない: 国保パラメータと所得税率表は 2026 の据置
    assert_eq!(
        a27["rules"]["incomeTax"]["kokuhoDefaultParams"],
        a26["rules"]["incomeTax"]["kokuhoDefaultParams"]
    );
    assert_eq!(
        a27["rules"]["incomeTax"]["incomeTaxBrackets"],
        a26["rules"]["incomeTax"]["incomeTaxBrackets"]
    );
    // 復興 + 防衛の合計は 210（内訳の値そのものは固定しない）
    let recon = a27["rules"]["incomeTax"]["reconstructionSurtaxBps"]
        .as_i64()
        .unwrap();
    let defense = a27["rules"]["incomeTax"]["defenseSurtaxBps"]
        .as_i64()
        .unwrap();
    assert_eq!(recon + defense, 210);

    // 同梱ファイル側も provisional はパックのトップレベルにあり、rules の内側には無い
    let raw = pack_2027();
    assert_eq!(raw["provisional"].as_array().unwrap().len(), 4);
    assert!(raw["rules"].get("provisional").is_none());
}

#[test]
fn w14_provisional_schema_validation_and_sha_protection() {
    let mut e = Env::new(true);

    // 対照: 無改変の複製は受理される
    let (status, body) = import_pack(&mut e, clone_pack("w14-prov-ok", 2060, |_| {}));
    assert_eq!(status, 201, "{body}");

    let mut n = 0i64;
    let mut expect_invalid = |e: &mut Env, label: &str, f: &dyn Fn(&mut Value)| {
        n += 1;
        let pack = clone_pack(&format!("w14-prov-bad-{n}"), 2060 + n, |v| f(v));
        let (status, body) = import_pack(e, pack);
        assert_eq!(status, 400, "{label}: {body}");
        assert_eq!(body["error"], "invalid_payload", "{label}: {body}");
    };

    // (a) item に未知キー
    expect_invalid(&mut e, "(a) 未知キー", &|v| {
        v["provisional"][0]["unknownKey"] = json!(1);
    });
    // (b) 実在しない path
    expect_invalid(&mut e, "(b) 実在しない path", &|v| {
        v["provisional"][0]["path"] = json!("incomeTax.doesNotExist");
    });
    // (c) path 重複
    expect_invalid(&mut e, "(c) path 重複", &|v| {
        let first = v["provisional"][0].clone();
        v["provisional"].as_array_mut().unwrap().push(first);
    });
    // (d) 不正な basis
    expect_invalid(&mut e, "(d) 不正な basis", &|v| {
        v["provisional"][0]["basis"] = json!("invalid_basis");
    });
    // (e) reason が空白のみ
    expect_invalid(&mut e, "(e) reason 空白のみ", &|v| {
        v["provisional"][0]["reason"] = json!("   ");
    });
    // §1.3 の追加境界
    expect_invalid(&mut e, "reason が 201 文字", &|v| {
        v["provisional"][0]["reason"] = json!("あ".repeat(201));
    });
    expect_invalid(&mut e, "sourceId が未登録", &|v| {
        v["provisional"][0]["sourceId"] = json!("S28");
    });
    expect_invalid(&mut e, "reviewAfter が不正な日付", &|v| {
        v["provisional"][0]["reviewAfter"] = json!("2027-13-01");
    });
    expect_invalid(&mut e, "path に空セグメント", &|v| {
        v["provisional"][0]["path"] = json!("incomeTax..kokuhoDefaultParams");
    });
    expect_invalid(&mut e, "path が配列添字", &|v| {
        v["provisional"][0]["path"] = json!("calendar.holidays.0");
    });

    // (f) provisional を改変し sha256 は据置 → 保護対象なので SHA256_MISMATCH
    let mut stale = clone_pack("w14-prov-stale", 2090, |_| {});
    stale["provisional"][0]["reason"] = json!("改ざん後の理由");
    let (status, body) = import_pack(&mut e, stale);
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "SHA256_MISMATCH", "{body}");

    // (g) provisional キーを持たないパックは受理（後方互換）
    let no_key = clone_pack("w14-prov-nokey", 2091, |v| {
        v.as_object_mut().unwrap().remove("provisional");
    });
    let (status, body) = import_pack(&mut e, no_key);
    assert_eq!(status, 201, "{body}");
    // 空配列も許可
    let empty = clone_pack("w14-prov-empty", 2092, |v| {
        v["provisional"] = json!([]);
    });
    let (status, body) = import_pack(&mut e, empty);
    assert_eq!(status, 201, "{body}");
}

#[test]
fn w14_provisional_overridden_flag_and_locked_snapshot() {
    let mut e = Env::new(true);
    let kokuho = e.get_ok("/api/rule-packs/active?year=2027")["rules"]["incomeTax"]
        ["kokuhoDefaultParams"]
        .clone();

    // override 前は全件 overridden:false
    let before = e.get_ok("/api/rule-packs/active?year=2027");
    for v in before["provisional"].as_array().unwrap() {
        assert_eq!(v["overridden"], false, "{v}");
    }

    let (status, body) = e.call(
        "PUT",
        "/api/rule-packs/overrides",
        Some(json!({
            "fiscalYear": 2027,
            "rulePath": "incomeTax.kokuhoDefaultParams",
            "value": kokuho,
            "reason": "W14 provisional override テスト"
        })),
    );
    assert_eq!(status, 201, "{body}");

    let active = e.get_ok("/api/rule-packs/active?year=2027");
    let flags: BTreeMap<String, bool> = active["provisional"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["path"].as_str().unwrap().to_string(),
                v["overridden"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(flags.len(), 4);
    // 祖先（incomeTax）と当該 path は true、兄弟・無関係は false
    assert!(flags["incomeTax"]);
    assert!(flags["incomeTax.kokuhoDefaultParams"]);
    assert!(!flags["incomeTax.defenseSurtaxBps"]);
    assert!(!flags["calendar.holidays"]);

    // 確定スナップショットのロック後も provisional は 4 件のまま
    e.post_status(
        "/api/fiscal-snapshots",
        json!({"fiscalYear": 2027, "snapshotKind": "draft", "lock": true}),
        201,
    );
    let locked = e.get_ok("/api/rule-packs/active?year=2027");
    assert_eq!(locked["resolution"], "snapshot", "{locked}");
    assert_eq!(locked["provisional"].as_array().unwrap().len(), 4, "{locked}");
}

// ═════════════════════════ C. 申告準備シート（2 件）═════════════════════════

fn sheet_row<'a>(sheet: &'a Value, label: &str) -> Option<&'a Value> {
    sheet["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == label)
}

fn row_amount(sheet: &Value, label: &str) -> Option<i64> {
    sheet_row(sheet, label).and_then(|r| match &r["amount"] {
        Value::String(s) => Some(s.parse::<i64>().unwrap()),
        Value::Number(n) => n.as_i64(),
        _ => None,
    })
}

#[test]
fn w14_filing_sheet_2027_surfaces_provisional_as_youkakunin() {
    let mut e = Env::new(true);
    e.exec(
        "INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,payment_status,refund_status,withholding_tax)
         VALUES('a','2027-03-01','test',5000000,'paid','none',0);
         INSERT INTO expenses(spent_at,category,amount_tax_included,business_use_ratio_bps)
         VALUES('2027-04-01','business',1000000,10000);",
    );
    e.exec("PRAGMA query_only=ON");
    let changes_before = e.conn.total_changes();

    let sheet = e.get_ok("/api/tax-report/filing-sheet?year=2027");
    assert_eq!(sheet["rulePackId"], "jp-sole-2027-v1", "{sheet}");

    // provisional 4 件（パック記載順）
    let prov = sheet["provisional"].as_array().expect("provisional 配列");
    assert_eq!(prov.len(), 4, "{sheet}");
    let paths: Vec<&str> = prov.iter().map(|p| p["path"].as_str().unwrap()).collect();
    assert_eq!(
        paths,
        PROVISIONAL_2027.iter().map(|x| x.0).collect::<Vec<_>>()
    );

    // 警告: 「要確認: 暫定値を含みます（{path}）— {reason}」が末尾に記載順で並ぶ
    let w = warnings_of(&sheet);
    assert!(
        !w.iter().any(|s| s == "対象年分のルールパックが未収録です。"),
        "{w:?}"
    );
    let youkakunin: Vec<&String> = w.iter().filter(|s| s.starts_with("要確認")).collect();
    assert!(youkakunin.len() >= 4, "{w:?}");
    let expected_tail: Vec<String> = prov
        .iter()
        .map(|p| {
            format!(
                "要確認: 暫定値を含みます（{}）— {}",
                p["path"].as_str().unwrap(),
                p["reason"].as_str().unwrap()
            )
        })
        .collect();
    assert!(w.len() >= 4);
    assert_eq!(&w[w.len() - 4..], expected_tail.as_slice(), "{w:?}");
    for (path, ..) in PROVISIONAL_2027.iter() {
        assert!(
            w.iter()
                .any(|s| s.starts_with("要確認") && s.contains(path)),
            "{path} に対する要確認警告が無い: {w:?}"
        );
    }

    // 「税額・源泉・予定納税」セクションに「試算」行が残らない（incomeTax 系の provisional あり）
    for r in sheet["rows"].as_array().unwrap() {
        if r["section"] == "税額・源泉・予定納税" {
            assert_ne!(r["status"], "試算", "{r}");
        }
    }

    // 所得税等合計 = 所得税額 + 復興特別所得税 + （あれば）防衛特別所得税
    assert!(sheet_row(&sheet, "所得税等合計").is_some(), "{sheet}");
    if let (Some(total), Some(base), Some(recon)) = (
        row_amount(&sheet, "所得税等合計"),
        row_amount(&sheet, "所得税額"),
        row_amount(&sheet, "復興特別所得税"),
    ) {
        let defense = row_amount(&sheet, "防衛特別所得税").unwrap_or(0);
        assert_eq!(total, base + recon + defense, "{sheet}");
    }

    // 読み取り専用
    assert_eq!(changes_before, e.conn.total_changes());
}

#[test]
fn w14_filing_sheet_2026_unchanged_without_provisional() {
    let mut e = Env::new(true);
    // tax_filing_sheet_test.rs::locked_year_asset_refund_and_credit と同一 fixture
    e.exec(
        "INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,payment_status,refund_status,withholding_tax)
         VALUES('a','2026-01-01','test',100000,'paid','none',500),('b','2026-12-31','test',800,'paid','refunded',200);
         INSERT INTO expenses(spent_at,category,amount_tax_included,business_use_ratio_bps)
         VALUES('2026-01-01','business',120000,10000),('2026-02-01','personal',700,0),('2026-03-01','other',500,10000);
         INSERT INTO fixed_assets(asset_code,name,category,acquisition_date,in_service_date,cost_tax_included,method,expense_id)
         VALUES('A','test','tools','2026-01-01','2026-01-01',120000,'lump_sum_3y',1);",
    );
    e.post_status(
        "/api/fiscal-snapshots",
        json!({"fiscalYear": 2026, "snapshotKind": "draft", "lock": true}),
        201,
    );
    e.post_status(
        "/api/tax-reserve/snapshots",
        json!({"fiscalYear": 2026, "asOf": "2026-12-31", "prepaymentPaid": 300}),
        201,
    );
    e.exec("PRAGMA query_only=ON");

    let sheet = e.get_ok("/api/tax-report/filing-sheet?year=2026");
    assert_eq!(sheet["provisional"], json!([]), "{sheet}");
    assert!(
        !warnings_of(&sheet)
            .iter()
            .any(|w| w.starts_with("要確認: 暫定値")),
        "{sheet}"
    );
    assert!(sheet_row(&sheet, "防衛特別所得税").is_none(), "{sheet}");

    let mut sections: Vec<&str> = sheet["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["section"].as_str().unwrap())
        .collect();
    sections.dedup();
    assert_eq!(
        sections,
        [
            "決算書・収支内訳書の下準備",
            "収入",
            "所得",
            "所得控除",
            "税額・源泉・予定納税",
            "参考・消費税方式比較"
        ]
    );
}

// ═════════════════════════ D. 同梱に伴う挙動（3 件）═════════════════════════

#[test]
fn w14_missing_year_alert_moves_from_2027_to_2028() {
    let mut e = Env::new(true);
    let missing_for = |body: &Value, year: i64| -> Vec<Value> {
        body["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["kind"] == "rule_pack_missing_year" && a["ref"]["fiscalYear"] == year)
            .cloned()
            .collect()
    };

    // 2027 パック同梱後は、2026 年 11 月でも 2027 年分の欠落アラートは出ない
    let nov_2026 = agenda(&mut e, "2026-11-01");
    assert!(missing_for(&nov_2026, 2027).is_empty(), "{nov_2026}");

    // 2028 年分は 2027-11-01 で due_soon が 1 件、2027-10-31 では無い
    let nov_2027 = agenda(&mut e, "2027-11-01");
    let hits = missing_for(&nov_2027, 2028);
    assert_eq!(hits.len(), 1, "{nov_2027}");
    assert_eq!(hits[0]["severity"], "due_soon", "{nov_2027}");

    let oct_2027 = agenda(&mut e, "2027-10-31");
    assert!(missing_for(&oct_2027, 2028).is_empty(), "{oct_2027}");
}

#[test]
fn w14_invoice_sim_2027_uses_bundled_pack_and_keeps_food_rate_warning() {
    let mut e = Env::new(true);
    let s26 = sim(&mut e, 2026);
    let s27 = sim(&mut e, 2027);
    let s28 = sim(&mut e, 2028);

    // 2027: 同梱パックを使い、投影ではない
    assert_eq!(s27["rulePackId"], "jp-sole-2027-v1", "{s27}");
    assert!(s27["ruleSource"].is_string(), "{s27}");
    assert_ne!(s27["ruleSource"], "projected", "{s27}");

    // 2028: 2027 パックからの投影。投影警告が付く
    assert_eq!(s28["ruleSource"], "projected", "{s28}");
    let w27 = warnings_of(&s27);
    let w28 = warnings_of(&s28);
    assert!(
        w28.iter().any(|w| !w27.contains(w)),
        "2028 には 2027 に無い投影警告が付くはず: {w27:?} / {w28:?}"
    );

    // 飲食料品の「対象外」警告: 2027 / 2028 で文言が同一、2026 には無い
    let f27 = food_warnings(&s27);
    let f28 = food_warnings(&s28);
    assert_eq!(f27.len(), 1, "{w27:?}");
    assert_eq!(f27, f28);
    assert!(food_warnings(&s26).is_empty(), "{:?}", warnings_of(&s26));
}

#[test]
fn w14_tax_calendar_2027_generates_six_items_with_business_day_shift() {
    let mut e = Env::new(true);
    let first = e.post_status("/api/tax-calendar/generate", json!({"fiscalYear": 2027}), 200);
    let items = first["items"].as_array().unwrap();
    assert_eq!(items.len(), 6, "{first}");
    assert_eq!(first["inserted"], 6);

    let due = |key: &str| -> String {
        items
            .iter()
            .find(|i| i["ruleKey"] == key)
            .unwrap_or_else(|| panic!("{key} が無い: {first}"))["dueDate"]
            .as_str()
            .unwrap()
            .to_string()
    };
    // 土曜（2027-07-31）の繰延べ、補正なしテンプレート、2028 年祝日が無い状態
    assert_eq!(due("estimated_income_tax_1"), "2027-08-02");
    assert_eq!(due("estimated_income_tax_2"), "2027-11-30");
    assert_eq!(due("simplified_tax_election"), "2027-12-31");
    assert_eq!(due("depreciable_asset_return"), "2028-01-31");
    assert_eq!(due("income_tax_return"), "2028-03-15");
    assert_eq!(due("consumption_tax_return"), "2028-03-31");

    // 2 回目は追加 0 件
    let second = e.post_status("/api/tax-calendar/generate", json!({"fiscalYear": 2027}), 200);
    assert_eq!(second["inserted"], 0, "{second}");
    assert_eq!(second["items"].as_array().unwrap().len(), 6);
}

// ═════════════════════════ E. Agenda 年跨ぎ（6 件）═════════════════════════

#[test]
fn w14_agenda_year_transition_checklist_in_december_and_sort_invariant() {
    let mut e = Env::new(true);
    let body = agenda(&mut e, "2026-12-19");
    let a = the_checklist(&body);

    assert_eq!(a["ref"]["fromYear"], 2026);
    assert_eq!(a["ref"]["toYear"], 2027);
    assert_eq!(a["ref"]["openCount"], 2);
    assert_eq!(a["severity"], "due_soon");
    assert_eq!(a["dueDate"], "2026-12-31");

    let keys: Vec<&str> = a["ref"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        vec![
            "next_year_calendar",
            "withholding_special_remittance",
            "depreciable_asset_return",
            "statutory_reports",
            "annual_closing"
        ]
    );

    for (key, status, due) in [
        ("next_year_calendar", "todo", "2026-12-31"),
        ("withholding_special_remittance", "not_applicable", "2027-01-20"),
        ("depreciable_asset_return", "not_applicable", "2027-02-01"),
        ("statutory_reports", "not_applicable", "2027-02-01"),
        ("annual_closing", "todo", "2027-03-15"),
    ] {
        let it = item(a, key);
        assert_eq!(it["status"], status, "{key}: {it}");
        assert_eq!(it["dueDate"], due, "{key}: {it}");
    }

    // 既存ソート規則の昇順で、items は alerts と同一
    assert_alerts_sorted(body["alerts"].as_array().unwrap());
    assert_eq!(body["items"], body["alerts"]);
}

#[test]
fn w14_agenda_year_transition_window_boundaries() {
    let mut e = Env::new(true);

    let nov = agenda(&mut e, "2026-11-30");
    assert!(checklist_alerts(&nov).is_empty(), "{nov}");

    let dec1 = agenda(&mut e, "2026-12-01");
    let a = the_checklist(&dec1);
    assert_eq!(a["severity"], "info", "{a}");
    assert_eq!(a["ref"]["fromYear"], 2026);

    let feb = agenda(&mut e, "2027-02-28");
    let a = the_checklist(&feb);
    assert_eq!(a["ref"]["fromYear"], 2026, "{a}");
    assert_eq!(a["ref"]["toYear"], 2027, "{a}");

    let mar = agenda(&mut e, "2027-03-01");
    assert!(checklist_alerts(&mar).is_empty(), "{mar}");

    // asOf 指定でも today 指定と同結果
    let by_as_of = e.get_ok("/api/agenda?asOf=2026-12-01");
    assert_eq!(by_as_of["alerts"], dec1["alerts"]);
}

#[test]
fn w14_agenda_year_transition_done_detection_and_disappearance() {
    let mut e = Env::new(true);
    let today = "2027-01-15";

    // 対照: 2027 年分カレンダー未生成なら next_year_calendar は todo
    let b0 = agenda(&mut e, today);
    assert_eq!(item(the_checklist(&b0), "next_year_calendar")["status"], "todo");

    // (1) 2027 年分カレンダーを生成すると done
    e.post_status("/api/tax-calendar/generate", json!({"fiscalYear": 2027}), 200);
    let b1 = agenda(&mut e, today);
    assert_eq!(
        item(the_checklist(&b1), "next_year_calendar")["status"],
        "done",
        "{b1}"
    );

    // (2) 2026 年を soft_closed にすると、未完了項目が無くなりアラート自体が消える
    e.exec(
        "INSERT INTO period_closures(period_kind,period_key,status,closed_at)
         VALUES('year','2026','soft_closed','2027-01-10T00:00:00')",
    );
    let b2 = agenda(&mut e, today);
    assert!(checklist_alerts(&b2).is_empty(), "{b2}");

    // (3) reopened に戻すと再出現し、annual_closing は todo
    e.exec(
        "UPDATE period_closures
         SET status='reopened', reopened_at='2027-01-16T00:00:00', reopen_reason='test'
         WHERE period_kind='year' AND period_key='2026'",
    );
    let b3 = agenda(&mut e, today);
    assert_eq!(
        item(the_checklist(&b3), "annual_closing")["status"],
        "todo",
        "{b3}"
    );
}

#[test]
fn w14_agenda_year_transition_depreciable_obligation_coverage_no_duplicate() {
    let mut e = Env::new(true);
    e.exec(
        "INSERT INTO expenses(spent_at,category,amount_tax_included,business_use_ratio_bps)
         VALUES('2026-01-01','business',120000,10000);
         INSERT INTO fixed_assets(asset_code,name,category,acquisition_date,in_service_date,cost_tax_included,method,expense_id)
         VALUES('A','test','tools','2026-01-01','2026-01-01',120000,'lump_sum_3y',1);",
    );
    let today = "2027-01-25";

    // (1) 固定資産あり・obligation なし → todo
    let b1 = agenda(&mut e, today);
    let it = item(the_checklist(&b1), "depreciable_asset_return").clone();
    assert_eq!(it["status"], "todo", "{it}");
    assert_eq!(it["dueDate"], "2027-02-01", "{it}");
    assert_eq!(it["coveredBy"], json!([]));
    assert!(it["obligationId"].is_null());

    // (2) 2026 年分カレンダー（と 2027 年分）を生成 → obligation が覆う
    e.post_status("/api/tax-calendar/generate", json!({"fiscalYear": 2027}), 200);
    e.post_status("/api/tax-calendar/generate", json!({"fiscalYear": 2026}), 200);
    let ob_id = e.scalar(
        "SELECT id FROM obligations WHERE rule_key='depreciable_asset_return' AND fiscal_year=2026",
    );
    let b2 = agenda(&mut e, today);
    let a2 = the_checklist(&b2);
    let it = item(a2, "depreciable_asset_return");
    assert_eq!(it["status"], "scheduled", "{it}");
    assert_eq!(it["coveredBy"], json!(["obligation"]), "{it}");
    assert_eq!(it["obligationId"], ob_id, "{it}");
    // 既存 obligation アラートはちょうど 1 件（チェックリスト側で二重化しない）
    let ob_alerts = b2["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| {
            a["kind"] == "obligation" && (a["ref"]["id"] == ob_id || a["ref"]["obligationId"] == ob_id)
        })
        .count();
    assert_eq!(ob_alerts, 1, "{b2}");
    // scheduled は緊急度に寄与しない（todo なら期限 7 日前で due_soon 以上になるはず）
    assert_eq!(a2["severity"], "info", "{a2}");

    // (3) obligation を done にするとチェックリスト項目も done
    e.conn
        .execute("UPDATE obligations SET status='done' WHERE id=?1", [ob_id])
        .unwrap();
    let b3 = agenda(&mut e, today);
    assert_eq!(
        item(the_checklist(&b3), "depreciable_asset_return")["status"],
        "done",
        "{b3}"
    );
}

#[test]
fn w14_agenda_year_transition_withholding_and_statutory_coverage() {
    // (a) 外注源泉あり（subcontracts_test.rs の today=2027-01-10 シナリオと同じ fixture）
    {
        let mut e = Env::new(true);
        let vendor = e.post_status(
            "/api/vendors",
            json!({
                "name": "外注先テスト",
                "withholdingRequired": true,
                "withholdingCategory": "professional_tokurei"
            }),
            201,
        );
        let order = e.post_status(
            "/api/subcontract-orders",
            json!({
                "orderNo": "W14-SO1",
                "vendorId": vendor["id"],
                "title": "製造委託",
                "orderedOn": "2026-01-01",
                "dueDate": "2026-03-01",
                "grossAmount": 100000,
                "status": "paid",
                "paidOn": "2026-09-10",
                "withholdingTax": 500,
                "withholdingSpecialApproved": true,
                "obligationConfirmedOn": "2026-09-10"
            }),
            201,
        );
        let order_id = order["id"].as_i64().unwrap();
        let body = agenda(&mut e, "2027-01-10");

        // 既存 subcontract_withholding アラートは 1 件・期限 2027-01-20 のまま
        let existing: Vec<&Value> = body["alerts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| {
                a["kind"] == "subcontract_withholding" && a["ref"]["orderId"] == json!(order_id)
            })
            .collect();
        assert_eq!(existing.len(), 1, "{body}");
        assert_eq!(existing[0]["dueDate"], "2027-01-20");

        let a = the_checklist(&body);
        let wh = item(a, "withholding_special_remittance");
        assert_eq!(wh["status"], "scheduled", "{wh}");
        assert!(
            wh["coveredBy"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "subcontract_withholding"),
            "{wh}"
        );
        assert_eq!(wh["dueDate"], "2027-01-20");
        // 2026 年中の外注支払あり → 法定調書は todo
        assert_eq!(item(a, "statutory_reports")["status"], "todo", "{a}");
    }

    // (b) payroll 有効・2026 年給与あり・外注なし
    {
        let mut e = Env::new(true);
        e.post_status(
            "/api/profile",
            json!({
                "tradeName": "Synthetic",
                "blueReturnEnabled": true,
                "sideJobEnabled": false,
                "payrollEnabled": true
            }),
            201,
        );
        let worker = e.post_status(
            "/api/payroll-workers",
            json!({
                "name": "Synthetic relative",
                "workerType": "blue_family",
                "hiredOn": "2025-01-01",
                "blueFamilyNotificationFiledOn": "2025-02-01",
                "blueFamilyEligibilityConfirmed": true
            }),
            201,
        );
        e.post_status(
            "/api/payroll-payments",
            json!({
                "workerId": worker["id"],
                "fiscalYear": 2026,
                "paidOn": "2026-12-25",
                "payMonth": "2026-12",
                "grossPay": 100000,
                "incomeTaxWithheld": 720,
                "withholdingRemittancePeriod": "monthly"
            }),
            201,
        );
        let body = agenda(&mut e, "2026-12-31");

        // 既存 payroll_salary_report アラートは期限 2027-02-01 のまま
        assert!(
            body["alerts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["kind"] == "payroll_salary_report" && a["dueDate"] == "2027-02-01"),
            "{body}"
        );
        let a = the_checklist(&body);
        let st = item(a, "statutory_reports");
        assert_eq!(st["status"], "scheduled", "{st}");
        assert_eq!(st["coveredBy"], json!(["payroll_salary_report"]), "{st}");
        assert_eq!(st["dueDate"], "2027-02-01");
    }
}

#[test]
fn w14_agenda_year_transition_safe_on_unseeded_db() {
    let mut e = Env::new(false);

    let dec = agenda(&mut e, "2026-12-19");
    let a = the_checklist(&dec);
    let cal = item(a, "next_year_calendar");
    assert_eq!(cal["status"], "blocked", "{cal}");
    assert!(
        cal["coveredBy"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c == "rule_pack_missing_year"),
        "{cal}"
    );
    // 祝日が解決できなくても土日・年末年始のみで補正する（2027-01-31 は日曜 → 2027-02-01）
    assert_eq!(item(a, "depreciable_asset_return")["dueDate"], "2027-02-01");

    let jun = agenda(&mut e, "2026-06-10");
    assert!(checklist_alerts(&jun).is_empty(), "{jun}");
}

// ═════════════════════ F. 制度移行プリフライト API（6 件）═════════════════════

const YT: &str = "/api/tax-sim/year-transition";

#[test]
fn w14_year_transition_default_from_year_and_validation() {
    let mut e = Env::new(true);

    // fromYear 省略 → 「active パックの最大 fiscal_year − 1」= 2026
    let b = e.get_ok(YT);
    assert_eq!(b["fromYear"], 2026, "{b}");
    assert_eq!(b["toYear"], 2027, "{b}");

    for bad in ["abcd", "1999", "2100", "20260"] {
        let (status, body) = e.get(&format!("{YT}?fromYear={bad}"));
        assert_eq!(status, 400, "fromYear={bad}: {body}");
        assert_eq!(body["error"], "invalid_from_year", "fromYear={bad}: {body}");
    }

    let (status, body) = e.get(&format!("{YT}?fromYear=2026&businessClass=7"));
    assert_eq!(status, 400, "{body}");

    // 境界: 2000 と 2099 は受理
    let lo = e.get_ok(&format!("{YT}?fromYear=2000"));
    assert_eq!(lo["fromYear"], 2000);
    assert_eq!(lo["toYear"], 2001);
    let hi = e.get_ok(&format!("{YT}?fromYear=2099"));
    assert_eq!(hi["fromYear"], 2099);
    assert_eq!(hi["toYear"], 2100);

    // シード無し（active パック無し）で省略 → 404 not_found
    let mut unseeded = Env::new(false);
    let (status, body) = unseeded.get(YT);
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"], "not_found", "{body}");
}

#[test]
fn w14_year_transition_empty_ledger_read_only_integer_only() {
    let mut e = Env::new(true);
    e.exec("PRAGMA query_only=ON");
    let changes_before = e.conn.total_changes();

    let b = e.get_ok(&format!("{YT}?fromYear=2026"));
    for key in [
        "fromYear",
        "toYear",
        "current",
        "projected",
        "methods",
        "lowestEstimate",
        "simplifiedElection",
        "transitions",
        "provisional",
        "warnings",
        "disclaimer",
    ] {
        assert!(b.as_object().unwrap().contains_key(key), "キー {key} が無い: {b}");
    }

    // methods は固定 4 件・既定順
    let methods = b["methods"].as_array().unwrap();
    let names: Vec<&str> = methods
        .iter()
        .map(|m| m["method"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["general", "simplified", "two_tenths", "three_tenths"]);

    // データなし → 金額はすべて 0 または null
    for m in methods {
        for side in ["from", "to"] {
            assert!(zero_or_null(&m[side]["totalTax"]), "{m}");
        }
        assert!(zero_or_null(&m["deltaTotalTax"]), "{m}");
    }
    if b["lowestEstimate"].is_object() {
        assert!(zero_or_null(&b["lowestEstimate"]["totalTax"]), "{b}");
    } else {
        assert!(b["lowestEstimate"].is_null());
    }
    assert!(zero_or_null(at(&b, "/current/general/totalTax")), "{b}");
    assert!(zero_or_null(at(&b, "/projected/general/totalTax")), "{b}");

    // 応答内の数値はすべて整数（浮動小数点を含まない）
    assert_integral(&b, "$");

    // 読み取り専用
    assert_eq!(changes_before, e.conn.total_changes());
}

#[test]
fn w14_year_transition_projection_equals_redated_twin_ledger() {
    // DB-A: 2026 年の取引 / DB-B: 同一内容を 2027 年の日付で登録した双子
    let mut a = Env::new(true);
    load_twin(&mut a, 2026);
    let mut b = Env::new(true);
    load_twin(&mut b, 2027);

    let opts = "businessClass=1";
    let a_yt = a.get_ok(&format!("{YT}?fromYear=2026&{opts}"));
    let a_current = a.get_ok(&format!("/api/tax-sim/invoice?year=2026&{opts}"));
    let b_twin = b.get_ok(&format!("/api/tax-sim/invoice?year=2027&{opts}"));

    assert_eq!(a_yt["current"], a_current, "current は /invoice?year=2026 と完全一致");
    assert_eq!(a_yt["projected"], b_twin, "projected は双子 DB の /invoice?year=2027 と完全一致");

    // 年内で率が変わる取引（2026 は 80%/70% 混在、2027 は通年 70%）で控除が減る
    let cur = at_i64(&a_yt, "/current/general/inputCreditNational");
    let prj = at_i64(&a_yt, "/projected/general/inputCreditNational");
    assert!(prj < cur, "projected({prj}) < current({cur}) のはず");

    // うるう日: 2028-02-29 の取引は 2029 年（平年）では 02-28 に読み替える
    let mut c = Env::new(true);
    load_leap(&mut c, "2028-02-29");
    let mut d = Env::new(true);
    load_leap(&mut d, "2029-02-28");
    let c_yt = c.get_ok(&format!("{YT}?fromYear=2028&{opts}"));
    let d_twin = d.get_ok(&format!("/api/tax-sim/invoice?year=2029&{opts}"));
    assert_eq!(c_yt["projected"], d_twin, "うるう日読み替え");
}

/// 3 割特例の税負担率（`threeTenths.taxBurdenBps` または `threeTenths.amount.taxBurdenBps`）
fn three_tenths_burden(cmp: &Value) -> i64 {
    cmp.pointer("/threeTenths/taxBurdenBps")
        .or_else(|| cmp.pointer("/threeTenths/amount/taxBurdenBps"))
        .and_then(|v| v.as_i64())
        .unwrap_or_else(|| panic!("threeTenths の taxBurdenBps が無い: {cmp}"))
}

fn embedded_method(cmp: &Value, method: &str) -> (Option<bool>, Value) {
    match method {
        "general" => (None, cmp["general"]["totalTax"].clone()),
        other => {
            let key = match other {
                "simplified" => "simplified",
                "two_tenths" => "twoTenths",
                "three_tenths" => "threeTenths",
                x => panic!("未知の method {x}"),
            };
            (
                Some(cmp[key]["potentiallyEligible"].as_bool().unwrap()),
                cmp[key]["amount"]["totalTax"].clone(),
            )
        }
    }
}

#[test]
fn w14_year_transition_special_method_switch_and_methods_summary() {
    let mut e = Env::new(true);
    post_profile(&mut e, "2025-10-01", 8_000_000);
    post_sale(&mut e, "S1", "2026-06-01", 5_500_000, 500_000);
    post_expense(&mut e, "2026-07-01", "VendorQ", 1_100_000, 100_000, "qualified");

    let base_query = format!(
        "{YT}?fromYear=2026&businessClass=1&becameTaxableViaInvoice=true&fromBasePeriodTaxableSales=9000000"
    );
    let b = e.get_ok(&format!("{base_query}&basePeriodTaxableSales=9000000"));

    // 2 割特例は 2026-09-30 で終了 → toYear(2027) では対象外、3 割特例へ切替
    assert!(at_bool(&b, "/current/twoTenths/potentiallyEligible"), "{b}");
    assert!(!at_bool(&b, "/projected/twoTenths/potentiallyEligible"), "{b}");
    assert!(b["projected"]["twoTenths"]["amount"].is_null(), "{b}");
    assert!(at_bool(&b, "/projected/threeTenths/potentiallyEligible"), "{b}");
    assert_eq!(three_tenths_burden(&b["projected"]), 3000);

    // methods[i] は埋め込み比較の値と一致し、delta = to - from
    let methods = b["methods"].as_array().unwrap();
    assert_eq!(methods.len(), 4);
    let mut best: Option<(String, i64)> = None;
    for m in methods {
        let name = m["method"].as_str().unwrap();
        let (from_elig, from_total) = embedded_method(&b["current"], name);
        let (to_elig, to_total) = embedded_method(&b["projected"], name);
        assert_eq!(m["from"]["totalTax"], from_total, "{name}: {m}");
        assert_eq!(m["to"]["totalTax"], to_total, "{name}: {m}");
        if let Some(x) = from_elig {
            assert_eq!(m["from"]["potentiallyEligible"], x, "{name}: {m}");
        }
        if let Some(x) = to_elig {
            assert_eq!(m["to"]["potentiallyEligible"], x, "{name}: {m}");
        }
        match (from_total.as_i64(), to_total.as_i64()) {
            (Some(f), Some(t)) => assert_eq!(m["deltaTotalTax"], t - f, "{name}: {m}"),
            _ => assert!(m["deltaTotalTax"].is_null(), "{name}: {m}"),
        }
        // lowestEstimate の独立計算（to 側で適格かつ totalTax が非 null の最小。同額は順序先勝ち）
        let eligible = m["to"]["potentiallyEligible"].as_bool().unwrap();
        if let (true, Some(t)) = (eligible, m["to"]["totalTax"].as_i64()) {
            if best.as_ref().map_or(true, |(_, bt)| t < *bt) {
                best = Some((name.to_string(), t));
            }
        }
    }
    match best {
        Some((name, total)) => {
            assert_eq!(b["lowestEstimate"]["method"], name, "{b}");
            assert_eq!(b["lowestEstimate"]["totalTax"], total, "{b}");
        }
        None => assert!(b["lowestEstimate"].is_null(), "{b}"),
    }

    // 境界: 基準期間売上が 10,000,001 円なら 3 割特例も対象外
    let over = e.get_ok(&format!("{base_query}&basePeriodTaxableSales=10000001"));
    assert!(
        !at_bool(&over, "/projected/threeTenths/potentiallyEligible"),
        "{over}"
    );
}

#[test]
fn w14_year_transition_simplified_election_guide() {
    let mut e = Env::new(true);

    let b = e.get_ok(&format!("{YT}?fromYear=2026"));
    let s = &b["simplifiedElection"];
    assert_eq!(s["appliesToYear"], 2027, "{s}");
    assert_eq!(s["principleDueDate"], "2026-12-31", "{s}");
    assert_eq!(s["principle"], SIMPLIFIED_PRINCIPLE, "{s}");
    assert_eq!(s["transitionalGuidance"], SIMPLIFIED_TRANSITIONAL, "{s}");
    assert_eq!(s["sourceId"], "S17", "{s}");
    assert_eq!(s["basis"], "guidance", "{s}");
    assert_eq!(s["requiresConfirmation"], true, "{s}");

    // transitions: 発効日が [2026-01-01, 2027-12-31] のものだけ、発効日昇順
    let keys: Vec<&str> = b["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        vec![
            "invoice_2wari_expiry",
            "invoice_80_to_70_stepdown",
            "invoice_3wari_start"
        ]
    );

    // 境界: fromYear=2027 では適用年分が 2028、原則期限は 2027-12-31
    let b27 = e.get_ok(&format!("{YT}?fromYear=2027"));
    assert_eq!(b27["simplifiedElection"]["appliesToYear"], 2028);
    assert_eq!(b27["simplifiedElection"]["principleDueDate"], "2027-12-31");
}

#[test]
fn w14_year_transition_warnings_provisional_and_food_rate_out_of_scope() {
    let mut e = Env::new(true);
    // 飲食料品の「対象外」警告の既存文言は /api/tax-sim/invoice?year=2027 から採る
    let food27 = food_warnings(&sim(&mut e, 2027));
    assert_eq!(food27.len(), 1, "{food27:?}");
    let food = &food27[0];
    let active27 = e.get_ok("/api/rule-packs/active?year=2027");

    // fromYear=2026 → toYear=2027
    let b26 = e.get_ok(&format!("{YT}?fromYear=2026"));
    let w = warnings_of(&b26);
    assert_eq!(
        w[0],
        "2026年の実績を2027年の日付に読み替えた試算です。2027年の実際の取引とは異なります。"
    );
    assert!(w.contains(food), "{w:?}");
    assert_eq!(
        w.iter().filter(|s| s.starts_with("要確認")).count(),
        4,
        "{w:?}"
    );
    assert_eq!(b26["provisional"], active27["provisional"]);
    assert_eq!(b26["disclaimer"], DISCLAIMER);

    // fromYear=2025 → toYear=2026: 飲食料品の警告なし、provisional なし
    let b25 = e.get_ok(&format!("{YT}?fromYear=2025"));
    let w25 = warnings_of(&b25);
    assert_eq!(
        w25[0],
        "2025年の実績を2026年の日付に読み替えた試算です。2026年の実際の取引とは異なります。"
    );
    assert!(!w25.iter().any(|s| s.contains("飲食料品")), "{w25:?}");
    assert_eq!(b25["provisional"], json!([]));
    assert!(!w25.iter().any(|s| s.starts_with("要確認")), "{w25:?}");
    assert_eq!(b25["disclaimer"], DISCLAIMER);

    // fromYear=2027 → toYear=2028: 2027 パックからの投影
    let b27 = e.get_ok(&format!("{YT}?fromYear=2027"));
    let w27 = warnings_of(&b27);
    assert_eq!(
        w27[0],
        "2027年の実績を2028年の日付に読み替えた試算です。2028年の実際の取引とは異なります。"
    );
    assert_eq!(b27["projected"]["ruleSource"], "projected", "{b27}");
    let projected_warnings = warnings_of(&b27["projected"]);
    assert!(
        projected_warnings.iter().any(|s| !s.contains("飲食料品")),
        "投影警告が projected.warnings に含まれるはず: {projected_warnings:?}"
    );
    for pw in &projected_warnings {
        assert!(w27.contains(pw), "projected.warnings は warnings にそのまま含まれる: {pw}");
    }
    assert_eq!(b27["provisional"], json!([]));
    assert!(w27.contains(food), "{w27:?}");
    assert_eq!(b27["disclaimer"], DISCLAIMER);
}
