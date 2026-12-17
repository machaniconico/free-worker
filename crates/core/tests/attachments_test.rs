use free_worker_core::db::bootstrap_in_memory;
use free_worker_core::router::{dispatch, RouterContext};
use free_worker_core::services::attachments::{
    ingest_attachment_file, resolve_confined_attachment_path, AttachmentInput,
    MAX_ATTACHMENT_BYTES,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::TempDir;

fn ctx(temp: &TempDir) -> RouterContext {
    RouterContext {
        data_dir: temp.path().to_path_buf(),
        db_file: temp.path().join("db.sqlite"),
    }
}

fn base_input(counterparty: &str) -> AttachmentInput {
    AttachmentInput {
        transaction_date: "2026-11-09".to_string(),
        amount_tax_included: 123,
        counterparty: counterparty.to_string(),
        doc_category: Some("receipt".to_string()),
        label: Some("テスト添付".to_string()),
    }
}

fn make_fixture(dir: &Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join(name);
    let mut f = fs::File::create(&p).unwrap();
    f.write_all(bytes).unwrap();
    p
}

#[test]
fn attachments_ingest_dedupes_by_hash_and_stores_physically() {
    let temp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let src = make_fixture(temp.path(), "a.txt", b"hello attachment content");

    let row1 = ingest_attachment_file(
        &mut conn,
        temp.path(),
        &src,
        base_input("株式会社あかね"),
        "tester@example.com",
    )
    .unwrap();

    let row2 = ingest_attachment_file(
        &mut conn,
        temp.path(),
        &src,
        base_input("株式会社あお"),
        "tester@example.com",
    )
    .unwrap();

    assert_ne!(row1.id, row2.id);
    assert_eq!(row1.file_path, row2.file_path);

    let mut hasher = Sha256::new();
    hasher.update(b"hello attachment content");
    let expected_hex = hex::encode(hasher.finalize());
    assert_eq!(row1.sha256.as_deref(), Some(expected_hex.as_str()));

    let expected_rel = format!("attachments/2026/11/{}.txt", expected_hex);
    assert_eq!(row1.file_path, expected_rel);

    let stored_abs = temp.path().join(&row1.file_path);
    assert!(stored_abs.exists());
}

#[test]
fn attachments_rejects_oversized_and_path_escape() {
    let temp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();

    let big_path = temp.path().join("big.txt");
    let f = fs::File::create(&big_path).unwrap();
    f.set_len(MAX_ATTACHMENT_BYTES + 1).unwrap();

    let result = ingest_attachment_file(
        &mut conn,
        temp.path(),
        &big_path,
        base_input("株式会社大きい"),
        "tester@example.com",
    );
    assert!(result.is_err());

    assert!(resolve_confined_attachment_path(temp.path(), "../../etc/passwd").is_err());
    assert!(resolve_confined_attachment_path(temp.path(), "/etc/passwd").is_err());
    assert!(resolve_confined_attachment_path(temp.path(), "attachments/2026/11/x.exe").is_err());
}

#[test]
fn attachments_list_export_update_delete_flow() {
    let temp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let c = ctx(&temp);
    let src = make_fixture(temp.path(), "b.txt", b"invoice body text");

    let row = ingest_attachment_file(
        &mut conn,
        temp.path(),
        &src,
        base_input("合同会社みどり"),
        "tester@example.com",
    )
    .unwrap();

    let list_path = "/api/attachments?from=2026-11-09&to=2026-11-09&minAmount=123&maxAmount=123&counterparty=合同会社みどり";
    let resp = dispatch(&mut conn, &c, "GET", list_path, None);
    assert_eq!(resp.status, 200);
    let items = resp.body.as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_i64().unwrap(), row.id);

    let export_path = "/api/attachments/export?from=2026-11-09&to=2026-11-09&minAmount=123&maxAmount=123&counterparty=合同会社みどり";
    let export_resp = dispatch(&mut conn, &c, "GET", export_path, None);
    assert_eq!(export_resp.status, 200);
    assert!(export_resp.body.as_str().is_some());

    let update_body = json!({
        "transactionDate": "2026-11-10",
        "amountTaxIncluded": 456,
        "counterparty": "合同会社みどり更新",
        "docCategory": "invoice_received",
        "label": "更新後ラベル"
    });
    let update_path = format!("/api/attachments/{}", row.id);
    let update_resp = dispatch(&mut conn, &c, "PUT", &update_path, Some(update_body));
    assert_eq!(update_resp.status, 200);
    assert_eq!(
        update_resp.body["filePath"].as_str().unwrap(),
        row.file_path.as_str()
    );
    assert_eq!(
        update_resp.body["sha256"].as_str(),
        row.sha256.as_deref()
    );

    let delete_path = format!("/api/attachments/{}", row.id);
    let missing_reason_resp = dispatch(&mut conn, &c, "DELETE", &delete_path, None);
    assert_eq!(missing_reason_resp.status, 400);

    let blank_reason_resp = dispatch(
        &mut conn,
        &c,
        "DELETE",
        &delete_path,
        Some(json!({"deletionReason": "   "})),
    );
    assert_eq!(blank_reason_resp.status, 400);

    let delete_resp = dispatch(
        &mut conn,
        &c,
        "DELETE",
        &delete_path,
        Some(json!({"deletionReason": "合成"})),
    );
    assert_eq!(delete_resp.status, 204);

    let stored_abs = temp.path().join(&row.file_path);
    assert!(stored_abs.exists());

    let list_after = dispatch(&mut conn, &c, "GET", "/api/attachments", None);
    assert_eq!(list_after.status, 200);
    assert_eq!(list_after.body.as_array().unwrap().len(), 0);
}

#[test]
fn attachments_verify_reports_ok_mismatch_and_missing() {
    let temp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let c = ctx(&temp);
    let src = make_fixture(temp.path(), "c.txt", b"verify target content");

    let row = ingest_attachment_file(
        &mut conn,
        temp.path(),
        &src,
        base_input("検証株式会社"),
        "tester@example.com",
    )
    .unwrap();

    let verify_path = format!("/api/attachments/{}/verify", row.id);
    let ok_resp = dispatch(&mut conn, &c, "GET", &verify_path, None);
    assert_eq!(ok_resp.status, 200);
    assert_eq!(ok_resp.body["status"].as_str().unwrap(), "ok");

    let stored_abs = temp.path().join(&row.file_path);
    let mut f = fs::OpenOptions::new().write(true).open(&stored_abs).unwrap();
    f.write_all(b"TAMPERED").unwrap();

    let mismatch_resp = dispatch(&mut conn, &c, "GET", &verify_path, None);
    assert_eq!(mismatch_resp.status, 200);
    assert_eq!(mismatch_resp.body["status"].as_str().unwrap(), "mismatch");

    fs::remove_file(&stored_abs).unwrap();

    let missing_resp = dispatch(&mut conn, &c, "GET", &verify_path, None);
    assert_eq!(missing_resp.status, 200);
    assert_eq!(missing_resp.body["status"].as_str().unwrap(), "missing");
}

#[cfg(unix)]
#[test]
fn attachments_confined_rejects_symlink() {
    let temp = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();

    let relative = format!("attachments/2026/11/{}.txt", "a".repeat(64));
    let full_path = temp.path().join(&relative);
    fs::create_dir_all(full_path.parent().unwrap()).unwrap();

    let target = other.path().join("tiny.txt");
    fs::write(&target, b"x").unwrap();

    std::os::unix::fs::symlink(&target, &full_path).unwrap();

    assert!(resolve_confined_attachment_path(temp.path(), &relative).is_err());
}

#[test]
fn attachments_legacy_digest_is_unmanaged() {
    let temp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let c = ctx(&temp);
    let old_digest = "a".repeat(64);
    conn.execute(
        "INSERT INTO attachments (file_path, sha256, label) VALUES (?1, ?2, ?3)",
        rusqlite::params!["old-hashed.txt", old_digest, "合成"],
    )
    .unwrap();
    let id = conn.last_insert_rowid();

    let res = dispatch(&mut conn, &c, "GET", "/api/attachments", None);
    assert_eq!(res.status, 200);
    let list = res.body.as_array().unwrap();
    let found = list
        .iter()
        .find(|item| item["filePath"] == json!("old-hashed.txt"))
        .unwrap();
    assert_eq!(found["filePath"], json!("old-hashed.txt"));
    assert_eq!(found["sha256"], json!(old_digest));
    assert_eq!(found["managed"], json!(false));

    let verify_res = dispatch(
        &mut conn,
        &c,
        "GET",
        &format!("/api/attachments/{}/verify", id),
        None,
    );
    assert_eq!(verify_res.status, 200);
    assert_eq!(verify_res.body["status"], json!("unmanaged"));
    assert_eq!(verify_res.body["sha256"], json!(old_digest));
}

#[test]
fn attachments_rejects_executable_extensions_before_storage() {
    let tmp = TempDir::new().unwrap();
    let mut conn = bootstrap_in_memory(true).unwrap();
    let data_dir = tmp.path().join("data");
    let source_dir = tmp.path();

    for ext in ["exe", "sh", "bat"] {
        let fixture = make_fixture(source_dir, &format!("copy.{ext}"), b"hello world");
        let input = base_input(&format!("copy.{ext}"));

        let result = ingest_attachment_file(&mut conn, &data_dir, &fixture, input, "tester");
        assert!(
            result.is_err(),
            "expected ingest to reject .{ext} extension"
        );

        let suspicious_rel = format!("attachments/2026/11/{}.{ext}", "a".repeat(64));
        let resolved = resolve_confined_attachment_path(&data_dir, &suspicious_rel);
        assert!(
            resolved.is_err(),
            "expected resolver to reject relative path for .{ext}"
        );
    }

    assert!(
        !data_dir.exists(),
        "attachments directory must not be created after rejected ingests"
    );

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM attachments", [], |row| row.get(0))
        .expect("count query should succeed");
    assert_eq!(count, 0, "no attachment rows should be inserted");
}
