use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, ApiResponse, RouterContext},
};
use rusqlite::Connection;
use serde_json::{json, Value};

fn request(db: &mut Connection, path: &str, data: Option<Value>) -> ApiResponse {
    dispatch(
        db,
        &RouterContext {
            data_dir: Default::default(),
            db_file: Default::default(),
        },
        if data.is_some() { "PATCH" } else { "GET" },
        path,
        data,
    )
}
fn get(db: &mut Connection, path: &str) -> Value {
    let r = request(db, path, None);
    assert_eq!(r.status, 200, "{path}: {}", r.body);
    r.body
}
#[test]
fn tied_keys_month_limits_and_exact_totals() {
    let mut db = bootstrap_in_memory(false).unwrap();
    assert_eq!(
        get(&mut db, "/api/expenses/list")["filteredTotals"]["count"],
        0
    );
    db.execute_batch("INSERT INTO expenses(spent_at,category,amount_tax_included) VALUES
     ('2024-02-29','a',0),('2024-02-29','a',0),('2024-02-29','a',0),('2024-03-01','b',9007199254740993);
     INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included) SELECT id,spent_at,'test',amount_tax_included FROM expenses;").unwrap();
    for kind in ["expenses", "sales"] {
        for sort in ["date", "amount"] {
            for dir in ["asc", "desc"] {
                let path = format!(
                    "/api/{kind}/list?scope=month&month=2024-02&sort={sort}&dir={dir}&limit=1"
                );
                let mut page = get(&mut db, &path);
                assert_eq!(page["filteredTotals"]["count"], 3);
                for i in 1..=3 {
                    assert_eq!(page["items"][0]["id"], if dir == "asc" { i } else { 4 - i });
                    assert_eq!(page["pageTotals"]["amountTaxIncluded"], "0");
                    if i == 3 {
                        assert!(page["nextCursor"].is_null());
                        break;
                    }
                    let url = format!("{path}&cursor={}", page["nextCursor"].as_str().unwrap());
                    assert_eq!(
                        request(&mut db, &format!("{url}&q=x"), None).body["error"],
                        "invalid_cursor"
                    );
                    page = get(&mut db, &url);
                    assert!(page["filteredTotals"].is_null());
                }
            }
        }
    }
    for query in [
        "limit=0",
        "limit=201",
        "cursor=broken",
        "scope=month",
        "scope=month&month=2023-13",
        "dir=x",
        "sort=x",
        "att=x",
    ] {
        assert_eq!(
            request(&mut db, &format!("/api/expenses/list?{query}"), None).status,
            400
        );
    }
    let p = get(
        &mut db,
        "/api/expenses/list?att=missing&category=b&limit=200",
    );
    assert_eq!(p["items"][0]["amountTaxIncluded"], "9007199254740993");
    assert_eq!(p["filteredTotals"]["count"], 1);
    db.execute(
        "UPDATE expenses SET amount_tax_included=?1 WHERE id=4",
        [i64::MAX],
    )
    .unwrap();
    assert_eq!(
        get(&mut db, "/api/expenses/list?limit=4")["filteredTotals"]["amountTaxIncluded"],
        i64::MAX.to_string()
    );
    db.execute("UPDATE expenses SET amount_tax_included=1 WHERE id=1", [])
        .unwrap();
    assert_eq!(
        request(&mut db, "/api/expenses/list?limit=1", None).body["error"],
        "amount_out_of_range"
    );
}
#[test]
fn status_and_partial_payment() {
    let mut db = bootstrap_in_memory(false).unwrap();
    db.execute_batch("INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included,payment_status,refund_status)
    VALUES ('1','2024-01-01','test',100,'pending','none'),('2','2024-01-01','test',20,'paid','none'),
    ('3','2024-01-01','test',50,'paid','refunded'),('4','2024-01-01','test',80,'cancelled','none');
    INSERT INTO payment_records(order_id,paid_on,amount) VALUES(1,'2024-02-01',40);").unwrap();
    let page = get(&mut db, "/api/sales/list?status=unpaid&limit=1");
    assert_eq!(page["items"][0]["unpaidAmount"], "60");
    assert_eq!(page["filteredTotals"]["count"], 1);
    assert_eq!(
        get(&mut db, "/api/sales/list?status=paid")["filteredTotals"]["count"],
        1
    );
    assert_eq!(
        get(&mut db, "/api/sales/list?status=refunded")["filteredTotals"]["count"],
        2
    );
}
#[test]
fn normalized_literal_search_and_rank() {
    let mut db = bootstrap_in_memory(false).unwrap();
    db.execute_batch("INSERT INTO customers(display_name) VALUES('xぱん'),('パン屋'),('ﾊﾟﾝ'),('ＡＢＣ'),('%_''');
    INSERT INTO vendors(name) VALUES('ぱん');
    INSERT INTO attachments(file_path,original_filename,deleted_at) VALUES ('a','ぱん',NULL),('b','パン','2020');
    INSERT INTO obligations(title,category) VALUES('test','ぱん');
    INSERT INTO expenses(spent_at,vendor,category,amount_tax_included) VALUES ('2025-02-01','パン','test',5);
    INSERT INTO orders(order_no,ordered_at,channel,subtotal_tax_included) VALUES ('one','2025-02-01','test',50);
    INSERT INTO products(sku,title,product_type,price_tax_included) VALUES('P','パン','service',25);
    INSERT INTO order_items(order_id,product_id,unit_price_tax_included) VALUES(1,1,25),(1,1,25);").unwrap();
    for term in ["ぱん", "ﾊﾟﾝ", "パン", "ぱん"] {
        let groups = get(&mut db, &format!("/api/search?q={term}"))["groups"].clone();
        assert_eq!(groups.as_object().unwrap().len(), 6);
        for (key, rows) in groups.as_object().unwrap() {
            if key == "customer" {
                assert_eq!(
                    rows.as_array()
                        .unwrap()
                        .iter()
                        .map(|r| r["id"].as_i64().unwrap())
                        .collect::<Vec<_>>(),
                    [3, 2, 1]
                )
            } else {
                assert_eq!(rows.as_array().unwrap().len(), 1, "{key}")
            }
        }
    }
    assert_eq!(
        get(&mut db, "/api/sales/list?q=ぱん")["filteredTotals"]["count"],
        1
    );
    assert_eq!(
        get(&mut db, "/api/search?q=abc")["groups"]["customer"][0]["id"],
        4
    );
    assert_eq!(
        get(&mut db, "/api/search?q=%25_%27")["groups"]["customer"][0]["id"],
        5
    );
    assert_eq!(
        get(&mut db, "/api/search?q=ぱん&limitPerType=1")["groups"]["customer"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get(&mut db, "/api/search?q=+　")["groups"]["customer"],
        json!([])
    );
    get(
        &mut db,
        &format!("/api/search?limitPerType=20&q={}", "１".repeat(100)),
    );
    for q in [
        "limitPerType=0".into(),
        "limitPerType=21".into(),
        format!("q={}", "１".repeat(101)),
    ] {
        assert_eq!(
            request(&mut db, &format!("/api/search?{q}"), None).status,
            400
        );
    }
}
#[test]
fn atomic_batch_retry_validation_and_rollback() {
    let mut db = bootstrap_in_memory(false).unwrap();
    db.execute_batch("WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i<200)
        INSERT INTO expenses(id,spent_at,category,amount_tax_included,business_use_ratio_bps) SELECT i,'2024-01-01','old',100,3333 FROM seq;
        CREATE TRIGGER fail_update BEFORE UPDATE ON expenses WHEN OLD.id=2 BEGIN SELECT RAISE(ABORT,'test'); END;").unwrap();
    let send = |db: &mut Connection, ids: Vec<i64>, cat: &str| {
        let items = ids
            .iter()
            .map(|id| json!({"id":id,"expectedCategory":"old"}))
            .collect::<Vec<_>>();
        request(
            db,
            "/api/expenses/bulk-category",
            Some(json!({"items":items,"category":cat})),
        )
    };
    for ids in [vec![], vec![1, 1], (1..=201).collect(), vec![1, 2]] {
        assert_eq!(send(&mut db, ids, "new").status, 400)
    }
    assert_eq!(send(&mut db, vec![1, 201], "new").status, 404);
    assert_eq!(send(&mut db, vec![1], " ").status, 400);
    assert_eq!(send(&mut db, vec![1], &"a".repeat(101)).status, 400);
    let count = |db: &Connection, sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM audit_logs"), 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM app_settings WHERE key LIKE 'row_backup:%'"
        ),
        0
    );
    assert_eq!(
        count(&db, "SELECT count(*) FROM expenses WHERE category='old'"),
        200
    );
    db.execute_batch("DROP TRIGGER fail_update").unwrap();
    assert_eq!(send(&mut db, vec![1], " new ").body["updatedCount"], 1);
    assert_eq!(send(&mut db, vec![2, 1], "other").status, 409);
    assert_eq!(
        send(&mut db, (1..=200).collect(), "new").body["updatedCount"],
        199
    );
    assert_eq!(
        send(&mut db, (1..=200).collect(), "new").body["unchangedCount"],
        200
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM audit_logs WHERE action='update' AND entity_type='expense'"
        ),
        200
    );
    assert_eq!(count(&db,"SELECT count(*) FROM app_settings WHERE key LIKE 'row_backup:%' AND json_extract(value,'$.category')='old'"),200);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM expenses WHERE category='new' AND business_use_ratio_bps=3333"
        ),
        200
    );
}

#[test]
fn upgrade_0018_preserves_ledger_and_registers_indexes_once() {
    let mut db = bootstrap_in_memory(false).unwrap();
    db.execute_batch("DROP INDEX idx_orders_amount_id; DROP INDEX idx_expenses_amount_id;
       DELETE FROM schema_migrations WHERE name='0019_ledger_list_indexes.sql';
       INSERT INTO expenses(spent_at,category,amount_tax_included) VALUES ('2024-12-31','test',77);").unwrap();
    let result = free_worker_core::db::migrate(&mut db).unwrap();
    assert_eq!(result.applied, ["0019_ledger_list_indexes.sql"]);
    assert_eq!(result.already_at_version, 19);
    assert_eq!(
        get(&mut db, "/api/expenses/list?sort=amount")["pageTotals"]["amountTaxIncluded"],
        "77"
    );
    assert!(free_worker_core::db::migrate(&mut db)
        .unwrap()
        .applied
        .is_empty());
}
