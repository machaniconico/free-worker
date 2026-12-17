use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};
fn api(db: &mut Connection, path: &str, data: Option<Value>, status: u16) -> Value {
    let r = dispatch(
        db,
        &RouterContext {
            data_dir: Default::default(),
            db_file: Default::default(),
        },
        if data.is_some() { "POST" } else { "GET" },
        path,
        data,
    );
    assert_eq!(r.status, status, "{}", r.body);
    r.body
}
fn row<'a>(sheet: &'a Value, name: &str) -> &'a Value {
    sheet["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == name)
        .unwrap()
}
#[test]
fn years_unknown_zero_and_no_writes() {
    let mut db = bootstrap_in_memory(true).unwrap();
    db.execute_batch("INSERT INTO deduction_records(fiscal_year,deduction_type,label,paid_amount,deductible_amount,certificate_received_flag)
        VALUES (2000,'other','合成控除',0,0,1),(2000,'other','不明',0,NULL,0); PRAGMA query_only=ON;").unwrap();
    let before = db.total_changes();
    let years = api(&mut db, "/api/tax-report/years", None, 200);
    assert!(years.as_array().unwrap().contains(&json!(2000)));
    for y in [1999, 2000, 2100, 2101] {
        let valid = (2000..=2100).contains(&y);
        let sheet = api(
            &mut db,
            &format!("/api/tax-report/filing-sheet?year={y}"),
            None,
            if valid { 200 } else { 400 },
        );
        if valid {
            assert!(sheet["rulePackId"].is_null());
            assert!(row(&sheet, "事業所得")["amount"].is_null());
            assert_eq!(row(&sheet, "事業所得")["status"], "要確認");
            if y == 2000 {
                assert_eq!(row(&sheet, "合成控除（登録控除額）")["amount"], "0");
                assert!(row(&sheet, "不明（登録控除額）")["amount"].is_null());
            }
        }
    }
    assert_eq!(before, db.total_changes());
}
#[test]
fn locked_year_asset_refund_and_credit() {
    let mut db = bootstrap_in_memory(true).unwrap();
    db.execute_batch("INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,payment_status,refund_status,withholding_tax)
        VALUES('a','2026-01-01','test',100000,'paid','none',500),('b','2026-12-31','test',800,'paid','refunded',200);
        INSERT INTO expenses(spent_at,category,amount_tax_included,business_use_ratio_bps)
        VALUES('2026-01-01','business',120000,10000),('2026-02-01','personal',700,0),('2026-03-01','other',500,10000);
        INSERT INTO fixed_assets(asset_code,name,category,acquisition_date,in_service_date,cost_tax_included,method,expense_id)
        VALUES('A','test','tools','2026-01-01','2026-01-01',120000,'lump_sum_3y',1);").unwrap();
    api(
        &mut db,
        "/api/fiscal-snapshots",
        Some(json!({"fiscalYear":2026,"snapshotKind":"draft","lock":true})),
        201,
    );
    api(
        &mut db,
        "/api/tax-reserve/snapshots",
        Some(json!({"fiscalYear":2026,"asOf":"2026-12-31","prepaymentPaid":300})),
        201,
    );
    db.execute_batch("PRAGMA query_only=ON").unwrap();
    let sheet = api(&mut db, "/api/tax-report/filing-sheet?year=2026", None, 200);
    assert_eq!(sheet["rulePackLocked"], true);
    for (label, amount) in [
        ("家事分", "700"),
        ("減価償却費", "40000"),
        ("事業所得", "59500"),
        ("源泉徴収税額", "500"),
        ("予定納税の納付記録（照合用）", "300"),
        ("還付見込み（納付記録ベース）", "800"),
    ] {
        assert_eq!(row(&sheet, label)["amount"], amount, "{label}");
    }
    assert!(row(&sheet, "簡易課税")["amount"].is_null());
    let rows = sheet["rows"].as_array().unwrap();
    for source in ["S17", "S18", "S21", "S22", "S26", "S27"] {
        assert!(rows
            .iter()
            .any(|r| r["sourceId"] == source && r["checkedOn"].as_str().unwrap().len() == 10));
    }
    let mut sections = rows
        .iter()
        .map(|r| r["section"].as_str().unwrap())
        .collect::<Vec<_>>();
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
