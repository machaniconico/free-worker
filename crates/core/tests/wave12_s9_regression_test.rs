use free_worker_core::{
    db::bootstrap_in_memory,
    router::{dispatch, RouterContext},
    services::{
        attachment_inbox::import_files,
        expenses::{import_expenses_csv, list_expenses},
        pending_deletions::{commit_due, register, WINDOW_MS},
    },
};
use serde_json::{json, to_value};
use sha2::{Digest, Sha256};
use std::fs;

const TODAY: &str = "2024-03-01";
const ACTOR: &str = "tester";
const CSV: &str = "spentAt,category,amountTaxIncluded\n2024-03-01,消耗品,100\n";

#[test]
fn csv_rejects_unfiled_attachment_on_create_and_update() {
    let mut c = bootstrap_in_memory(true).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let ctx = RouterContext {
        data_dir: dir.path().to_owned(),
        db_file: dir.path().join("free-worker.sqlite"),
    };
    let file = dir.path().join("receipt.txt");
    fs::write(&file, "synthetic receipt").unwrap();
    let batch = to_value(import_files(&mut c, dir.path(), &[file], ACTOR, TODAY).unwrap()).unwrap();
    let att = batch["results"][0]["attachmentId"].as_i64().unwrap();
    let reject = |c: &mut rusqlite::Connection, id: &str| {
        let csv = format!(
            "id,spentAt,category,amountTaxIncluded,attachmentId\n\
             ,2024-03-01,交通費,200,\n\
             {id},2024-03-01,交通費,300,{att}\n"
        );
        let r = dispatch(
            c,
            &ctx,
            "POST",
            "/api/expenses/import",
            Some(json!({"csv":csv})),
        );
        assert_eq!(r.status, 409, "{}", r.body);
        assert_eq!(r.body["error"], "attachment_unfiled");
    };
    reject(&mut c, "");
    assert!(list_expenses(&c).unwrap().is_empty());

    import_expenses_csv(&mut c, CSV, ACTOR).unwrap();
    let id = list_expenses(&c).unwrap()[0].id;
    reject(&mut c, &id.to_string());
    let rows = list_expenses(&c).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].attachment_id, None);
    assert_eq!(rows[0].amount_tax_included, 100);
}

#[test]
fn commit_due_reports_both_successes_around_a_foreign_key_failure() {
    let mut c = bootstrap_in_memory(true).unwrap();
    for _ in 0..3 {
        import_expenses_csv(&mut c, CSV, ACTOR).unwrap();
    }
    let expenses = list_expenses(&c).unwrap();
    let ids: Vec<_> = expenses
        .iter()
        .map(|e| {
            register(&mut c, "expense", e.id, ACTOR, 0).unwrap()["id"]
                .as_i64()
                .unwrap()
        })
        .collect();
    c.execute(
        "CREATE TABLE synthetic_ref(expense_id INTEGER REFERENCES expenses(id))",
        [],
    )
    .unwrap();
    c.execute("INSERT INTO synthetic_ref VALUES (?1)", [expenses[1].id])
        .unwrap();
    let result = commit_due(&mut c, ACTOR, WINDOW_MS).unwrap();
    assert_eq!(result["committed"], json!([ids[0], ids[2]]));
    assert_eq!(result["remaining"], 0);
    let code: String = c
        .query_row(
            "SELECT failure_code FROM pending_deletions WHERE id=?1 AND status='failed'",
            [ids[1]],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!code.is_empty());
    assert_eq!(result["failed"], json!([{"id":ids[1],"failureCode":code}]));
    let remaining = list_expenses(&c).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, expenses[1].id);
}

#[test]
fn import_rejects_content_conflict_and_continues() {
    let mut c = bootstrap_in_memory(true).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let bucket = dir.path().join("attachments/2024/03");
    fs::create_dir_all(&bucket).unwrap();
    let conflict = dir.path().join("conflict.txt");
    let good = dir.path().join("good.txt");
    let bytes = b"synthetic receipt";
    fs::write(&conflict, bytes).unwrap();
    fs::write(&good, "another synthetic receipt").unwrap();
    let dest = bucket.join(format!("{:x}.txt", Sha256::digest(bytes)));
    fs::write(&dest, "different").unwrap();
    let batch =
        to_value(import_files(&mut c, dir.path(), &[conflict, good], ACTOR, TODAY).unwrap())
            .unwrap();
    assert_eq!(batch["rejected"], 1);
    assert_eq!(batch["added"], 1);
    assert_eq!(batch["results"][0]["outcome"], "rejected");
    assert_eq!(batch["results"][0]["reason"], "attachment_content_conflict");
    assert_eq!(batch["results"][1]["outcome"], "added");
    assert_eq!(fs::read_to_string(dest).unwrap(), "different");
}
