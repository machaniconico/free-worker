//! Wave 9-1 (R3) 受け入れテスト: 一時領域に平文を残さない(SPEC 2.2)。
//! TMPDIR をプロセス全体で差し替えるため、このファイルは単独プロセス・1 テストのみとする。

use std::fs;
use std::path::{Path, PathBuf};

use free_worker_core::db::bootstrap;
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use free_worker_core::services::attachments::{ingest_attachment_file, AttachmentInput};
use free_worker_core::services::backup::{create_backup_v2, CreateBackupOptions};
use free_worker_core::settings::set_setting;
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;

const PASS: &str = "synthetic-passphrase-2026";

struct Env {
    _tmp: TempDir,
    ctx: RouterContext,
    conn: Connection,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize");
        let db_file = data_dir.join("free-worker.sqlite");
        let conn = bootstrap(&db_file, true).expect("bootstrap target");
        set_setting(&conn, "restore_marker", "TGT").expect("set marker");
        Self {
            _tmp: tmp,
            ctx: RouterContext { data_dir, db_file },
            conn,
        }
    }

    fn restore(&mut self, backup: &Path, passphrase: &str) -> ApiResponse {
        dispatch(
            &mut self.conn,
            &self.ctx,
            "POST",
            "/api/backup/restore",
            Some(json!({
                "filePath": backup.to_str().expect("utf8 path"),
                "passphrase": passphrase,
                "confirmOverwrite": true,
            })),
        )
    }
}

fn assert_empty(dir: &Path, after: &str) {
    let left: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read dedicated temp dir")
        .map(|e| e.expect("entry").path())
        .collect();
    assert!(left.is_empty(), "leftover after {after}: {left:?}");
}

#[test]
fn restore_leaves_no_plaintext_staging_in_temp_dir() {
    // 準備物はすべて TMPDIR 差し替え前に作る。
    let src_tmp = TempDir::new().expect("tempdir");
    let src_dir = fs::canonicalize(src_tmp.path()).expect("canonicalize");
    let src_db = src_dir.join("source.sqlite");
    let out_dir = src_dir.join("out");
    fs::create_dir_all(&out_dir).expect("create out dir");
    let stored = {
        let mut conn = bootstrap(&src_db, true).expect("bootstrap source");
        set_setting(&conn, "restore_marker", "SRC").expect("set marker");
        let receipt = src_dir.join("receipt.pdf");
        fs::write(&receipt, b"%PDF-1.4\nsynthetic receipt\n%%EOF").expect("write receipt");
        let input = AttachmentInput {
            transaction_date: "2026-11-01".to_string(),
            amount_tax_included: 1_100,
            counterparty: "Synthetic Co".to_string(),
            doc_category: Some("receipt".to_string()),
            label: Some("test".to_string()),
        };
        ingest_attachment_file(&mut conn, &src_dir, &receipt, input, "tester")
            .expect("ingest_attachment_file")
            .file_path
    };
    let backup = PathBuf::from(
        create_backup_v2(&src_db, PASS, &out_dir, CreateBackupOptions::default())
            .expect("create_backup_v2")
            .file_path,
    );

    let mut success = Env::new();
    let mut wrong = Env::new();
    let mut conflict = Env::new();
    let placed = conflict.ctx.data_dir.join(&stored);
    fs::create_dir_all(placed.parent().expect("parent")).expect("create bucket");
    fs::write(&placed, b"%PDF-1.4\ndifferent content\n%%EOF").expect("pre-place");

    let dedicated = TempDir::new().expect("tempdir");
    #[cfg(windows)]
    {
        std::env::set_var("TMP", dedicated.path());
        std::env::set_var("TEMP", dedicated.path());
    }
    #[cfg(not(windows))]
    std::env::set_var("TMPDIR", dedicated.path());

    let res = success.restore(&backup, PASS);
    assert_eq!(res.status, 200, "{}", res.body);
    assert_empty(dedicated.path(), "successful restore");

    let res = wrong.restore(&backup, "totally-wrong-passphrase");
    assert_eq!(res.body["error"], "invalid_backup", "{}", res.body);
    assert_empty(dedicated.path(), "wrong passphrase");

    let res = conflict.restore(&backup, PASS);
    assert_eq!(res.body["error"], "attachment_conflict", "{}", res.body);
    assert_empty(dedicated.path(), "attachment conflict");
}
