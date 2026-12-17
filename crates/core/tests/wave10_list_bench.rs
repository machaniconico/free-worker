use free_worker_core::{db::bootstrap_in_memory, services::ledger_list::list};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[test]
fn fifty_thousand_per_ledger() {
    let mut db = bootstrap_in_memory(false).unwrap();
    db.execute_batch("WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<50000)
    INSERT INTO orders(id,order_no,ordered_at,channel,subtotal_tax_included,payment_status)
    SELECT n,printf('S%05d',n),printf('2024-%02d-15',n%12+1),'test',n*7919%10000,
        CASE WHEN n%3=0 THEN 'paid' ELSE 'pending' END FROM seq;
    INSERT INTO expenses(id,spent_at,vendor,category,amount_tax_included)
    SELECT id,ordered_at,order_no,CASE WHEN id%3=0 THEN 'A' ELSE 'B' END,subtotal_tax_included FROM orders;").unwrap();
    for (sql,index) in [
        ("EXPLAIN QUERY PLAN SELECT id FROM orders WHERE (subtotal_tax_included,id)<(?1,?2) ORDER BY subtotal_tax_included DESC,id DESC LIMIT 51","idx_orders_amount_id"),
        ("EXPLAIN QUERY PLAN SELECT id FROM expenses WHERE (amount_tax_included,id)>(?1,?2) ORDER BY amount_tax_included,id LIMIT 51","idx_expenses_amount_id"),
        ("EXPLAIN QUERY PLAN SELECT id FROM orders WHERE (ordered_at,id)<(?1,?2) ORDER BY ordered_at DESC,id DESC LIMIT 51","idx_orders_ordered_at"),
        ("EXPLAIN QUERY PLAN SELECT id FROM expenses WHERE (spent_at,id)>(?1,?2) ORDER BY spent_at,id LIMIT 51","idx_expenses_spent_at")
    ]{
        let plan:String=db.query_row(sql,[1,2],|r|r.get(3)).unwrap();
        assert!(plan.contains(index),"{plan}");
    }
    for kind in ["sales", "expenses"] {
        let mut q = HashMap::new();
        for case in ["first", "filter", "unpaid", "deep"] {
            if case == "filter" {
                let (name, value) = if kind == "sales" {
                    ("status", "paid")
                } else {
                    ("category", "A")
                };
                q.insert(name.into(), value.into());
            }
            if case == "unpaid" {
                if kind != "sales" {
                    continue;
                }
                q.insert("status".into(), "unpaid".into());
            }
            if case == "deep" {
                q.clear();
                q.insert("sort".into(), "amount".into());
                q.insert("limit".into(), "200".into());
                for _ in 0..240 {
                    let r = list(&mut db, kind, &q).unwrap();
                    q.insert("cursor".into(), r["nextCursor"].as_str().unwrap().into());
                }
            }
            let mut times = vec![];
            let runs = if cfg!(debug_assertions) { 3 } else { 30 };
            for i in 0..=runs {
                let start = Instant::now();
                let r = list(&mut db, kind, &q).unwrap();
                let elapsed = start.elapsed();
                assert_eq!(
                    r["pageTotals"]["count"],
                    if case == "deep" { 200 } else { 50 }
                );
                if case != "deep" {
                    assert_eq!(
                        r["filteredTotals"]["count"],
                        if case == "first" {
                            50000
                        } else if case == "unpaid" {
                            (1..=50000).filter(|n| n % 3 != 0 && n % 10000 != 0).count()
                        } else {
                            16666
                        }
                    )
                }
                if i == 0 {
                    eprintln!("{kind} {case} cold {elapsed:?}")
                } else {
                    times.push(elapsed)
                }
            }
            times.sort();
            let p95 = times[(runs * 95 - 1) / 100];
            eprintln!("{kind} {case} p95 {p95:?}");
            if !cfg!(debug_assertions) {
                assert!(p95 <= Duration::from_millis(300))
            }
        }
    }
}
