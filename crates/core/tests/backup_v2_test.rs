use std::fs;
use std::path::Path;

use free_worker_core::db::bootstrap;
use free_worker_core::services::attachments::{
    delete_attachment, ingest_attachment_file, AttachmentInput,
};
use free_worker_core::services::backup::{
    create_backup, create_backup_v2, restore_backup_v2, run_restore_test,
    validate_backup_archive_path, CreateBackupOptions,
};
use free_worker_core::settings::set_setting;
use tempfile::TempDir;

const PASS: &str = "synthetic-passphrase-2026";

fn bootstrap_db(dir: &Path, name: &str) -> rusqlite::Connection {
    bootstrap(&dir.join(name), true).expect("bootstrap")
}

#[test]
fn backup_v2_v1_before_after_restore() {
    let src_dir = TempDir::new().expect("tempdir");
    let conn = bootstrap_db(src_dir.path(), "source.sqlite");
    set_setting(&conn, "marker", "before_v1").expect("set marker before_v1");
    drop(conn);

    let out_dir = TempDir::new().expect("tempdir");
    let out_path = out_dir.path().join("v1.fwbkp");
    let entry = create_backup(
        &src_dir.path().join("source.sqlite"),
        PASS,
        &out_path,
        CreateBackupOptions::default(),
    )
    .expect("create_backup");

    let bytes = fs::read(&entry.file_path).expect("read backup file");
    assert!(bytes.len() >= 8);
    assert_eq!(&bytes[0..8], b"FWBKP001");

    let target_dir = TempDir::new().expect("tempdir");
    let target_db = target_dir.path().join("restored.sqlite");
    restore_backup_v2(Path::new(&entry.file_path), PASS, &target_db).expect("restore_backup_v2");

    let log = run_restore_test(Path::new(&entry.file_path), PASS);
    assert!(log.success);

    let restored_conn = bootstrap(&target_db, false).expect("bootstrap restored");
    let value: String = restored_conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'marker'",
            [],
            |row| row.get(0),
        )
        .expect("read marker from restored db");
    assert_eq!(value, "before_v1");
}

#[cfg(unix)]
#[test]
fn live_restore_audits_non_utf8_backup_path() {
    use free_worker_core::services::backup::restore_live_database;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let dir = TempDir::new().unwrap();
    let db = dir.path().join("live.sqlite");
    drop(bootstrap(&db, true).unwrap());
    let entry = create_backup_v2(&db, PASS, dir.path(), CreateBackupOptions::default()).unwrap();
    let file = dir.path().join(OsStr::from_bytes(b"backup-\xff.fwbkp"));
    fs::rename(entry.file_path, &file).unwrap();

    let mut live = bootstrap(&db, false).unwrap();
    restore_live_database(&mut live, &db, &file, PASS).unwrap();
    let audited: String = live
        .query_row(
            "SELECT json_extract(after_json, '$.backupFile') FROM audit_logs
             WHERE action='restore' AND entity_type='backup' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(audited, file.to_string_lossy());
}

#[test]
fn backup_v2_db_and_attachment_round_trip_with_pre_restore() {
    let src_dir = TempDir::new().expect("tempdir");
    let db_path = src_dir.path().join("source.sqlite");
    let mut conn = bootstrap_db(src_dir.path(), "source.sqlite");

    // allowlist is pdf/png/jpeg/jpg/csv/heic; fake synthetic PDF bytes are accepted by the importer.
    let attach_file = src_dir.path().join("receipt.pdf");
    let original_attachment_bytes: &[u8] = b"%PDF-1.4\nsynthetic receipt content for S4-04\n%%EOF";
    fs::write(&attach_file, original_attachment_bytes).expect("write synthetic receipt pdf");

    let input = AttachmentInput {
        transaction_date: "2026-11-01".to_string(),
        amount_tax_included: 1_100,
        counterparty: "Synthetic Co".to_string(),
        doc_category: Some("receipt".to_string()),
        label: Some("test".to_string()),
    };

    let row = ingest_attachment_file(&mut conn, src_dir.path(), &attach_file, input, "tester")
        .expect("ingest_attachment_file");
    let attachment_id = row.id;
    let stored_rel_path = row.file_path.clone();

    delete_attachment(&mut conn, attachment_id, "no longer needed", "tester")
        .expect("delete_attachment");
    drop(conn);

    let out_dir = TempDir::new().expect("tempdir");
    let out_path = out_dir.path().join("v2.fwbkp");
    let entry = create_backup_v2(&db_path, PASS, &out_path, CreateBackupOptions::default())
        .expect("create_backup_v2");

    assert_eq!(entry.attachment_count, Some(1));

    let bytes = fs::read(&entry.file_path).expect("read backup v2 file");
    assert!(bytes.len() >= 8);
    assert_eq!(&bytes[0..8], b"FWBKP002");

    let log = run_restore_test(Path::new(&entry.file_path), PASS);
    assert!(log.success);
    let restored_row_counts = log
        .restored_row_counts
        .expect("restore test should report restored row counts");
    assert_eq!(restored_row_counts.get("attachment_files"), Some(&1i64));

    let target_dir = TempDir::new().expect("tempdir");
    let target_db = target_dir.path().join("restored.sqlite");
    {
        let target_conn = bootstrap(&target_db, true).expect("bootstrap target pre-restore");
        drop(target_conn);
    }

    restore_backup_v2(Path::new(&entry.file_path), PASS, &target_db).expect("restore_backup_v2");

    let restored_physical = target_db
        .parent()
        .expect("target parent")
        .join(&stored_rel_path);
    assert!(
        restored_physical.exists(),
        "restored attachment file should exist on disk"
    );
    let restored_bytes = fs::read(&restored_physical).expect("read restored attachment file");
    assert_eq!(
        restored_bytes, original_attachment_bytes,
        "restored attachment bytes must match the original exactly"
    );

    let restored_conn = bootstrap(&target_db, false).expect("bootstrap restored target");
    let deleted_at: Option<String> = restored_conn
        .query_row(
            "SELECT deleted_at FROM attachments WHERE id = ?1",
            [attachment_id],
            |row| row.get(0),
        )
        .expect("read deleted_at from restored attachments");
    assert!(deleted_at.is_some());

    let pre_restore_count: i64 = restored_conn
        .query_row(
            "SELECT COUNT(*) FROM backup_history WHERE kind = 'pre_restore'",
            [],
            |row| row.get(0),
        )
        .expect("count pre_restore backup_history rows");
    assert!(pre_restore_count >= 1);
}

#[test]
fn backup_v2_pre_restore_recovers_target_marker() {
    let src_dir = TempDir::new().expect("tempdir");
    let db_path = src_dir.path().join("source.sqlite");
    let conn = bootstrap_db(src_dir.path(), "source.sqlite");
    set_setting(&conn, "marker", "source_marker_value").expect("set source marker");
    drop(conn);

    let out_dir = TempDir::new().expect("tempdir");
    let out_path = out_dir.path().join("v2.fwbkp");
    let entry = create_backup_v2(&db_path, PASS, &out_path, CreateBackupOptions::default())
        .expect("create_backup_v2");

    let target_dir = TempDir::new().expect("tempdir");
    let target_db = target_dir.path().join("restored.sqlite");
    {
        let target_conn =
            bootstrap(&target_db, true).expect("bootstrap target with baseline marker");
        // target baseline marker differs from source marker, so recovery via pre_restore is verifiable.
        set_setting(&target_conn, "marker", "target_baseline_marker")
            .expect("set target baseline marker");
        drop(target_conn);
    }

    restore_backup_v2(Path::new(&entry.file_path), PASS, &target_db).expect("restore_backup_v2");

    let restored_conn = bootstrap(&target_db, false).expect("bootstrap restored target");
    let value_after_restore: String = restored_conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'marker'",
            [],
            |row| row.get(0),
        )
        .expect("read marker after restore");
    assert_eq!(value_after_restore, "source_marker_value");

    let pre_restore_path: String = restored_conn
        .query_row(
            "SELECT file_path FROM backup_history WHERE kind = 'pre_restore' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("read pre_restore backup_history file_path");
    drop(restored_conn);

    let recovered_dir = TempDir::new().expect("tempdir");
    let recovered_db = recovered_dir.path().join("recovered.sqlite");
    restore_backup_v2(Path::new(&pre_restore_path), PASS, &recovered_db)
        .expect("restore_backup_v2 from pre_restore archive");

    let recovered_conn = bootstrap(&recovered_db, false).expect("bootstrap recovered db");
    let recovered_marker: String = recovered_conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'marker'",
            [],
            |row| row.get(0),
        )
        .expect("read marker from pre_restore recovery");
    assert_eq!(
        recovered_marker, "target_baseline_marker",
        "pre_restore archive must recover the target's own baseline marker, not the source's"
    );
}

#[test]
fn backup_v2_corrupted_archive_rejected_and_target_untouched() {
    let src_dir = TempDir::new().expect("tempdir");
    let db_path = src_dir.path().join("source.sqlite");
    let conn = bootstrap_db(src_dir.path(), "source.sqlite");
    drop(conn);

    let out_dir = TempDir::new().expect("tempdir");
    let out_path = out_dir.path().join("good.fwbkp");
    let entry = create_backup_v2(&db_path, PASS, &out_path, CreateBackupOptions::default())
        .expect("create_backup_v2");

    let mut bytes = fs::read(&entry.file_path).expect("read backup");

    // Synthetic-only test: truncate inside the final AES-GCM authentication tag (16 bytes)
    // rather than merely dropping the last byte of the archive, so the corruption actually
    // targets tag verification rather than an arbitrary trailing byte.
    const GCM_TAG_LEN: usize = 16;
    assert!(
        bytes.len() > GCM_TAG_LEN + 8,
        "archive too small to safely truncate inside the gcm tag"
    );
    let truncate_at = bytes.len() - (GCM_TAG_LEN / 2);
    bytes.truncate(truncate_at);

    let corrupt_dir = TempDir::new().expect("tempdir");
    let corrupt_path = corrupt_dir.path().join("corrupt.fwbkp");
    fs::write(&corrupt_path, &bytes).expect("write corrupted archive");

    let log = run_restore_test(&corrupt_path, PASS);
    assert!(!log.success);

    let target_dir = TempDir::new().expect("tempdir");
    let target_db = target_dir.path().join("should_not_exist.sqlite");
    let result = restore_backup_v2(&corrupt_path, PASS, &target_db);
    assert!(result.is_err());
    assert!(
        !target_db.exists(),
        "target db must not be created on rejected restore"
    );
}

#[test]
fn backup_v2_tampered_header_created_at_rejected_target_preserved() {
    let src_dir = TempDir::new().expect("tempdir");
    let db_path = src_dir.path().join("source.sqlite");
    let conn = bootstrap_db(src_dir.path(), "source.sqlite");
    set_setting(&conn, "marker", "header_tamper_source").expect("set source marker");
    drop(conn);

    let out_dir = TempDir::new().expect("tempdir");
    let out_path = out_dir.path().join("tamper.fwbkp");
    let entry = create_backup_v2(&db_path, PASS, &out_path, CreateBackupOptions::default())
        .expect("create_backup_v2");

    let mut bytes = fs::read(&entry.file_path).expect("read backup archive");

    // Locate the createdAt field inside the authenticated header and mutate a single digit
    // in place, so the surrounding JSON structure stays syntactically valid but the bytes
    // that are covered by the AEAD authentication (associated data / tag) no longer match.
    let needle = b"\"createdAt\":\"";
    let needle_pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("createdAt field must be present in the backup header");
    let digit_search_start = needle_pos + needle.len();
    let digit_pos = bytes[digit_search_start..digit_search_start + 32]
        .iter()
        .position(|b| b.is_ascii_digit())
        .map(|i| digit_search_start + i)
        .expect("createdAt timestamp must contain at least one digit");

    let original_digit = bytes[digit_pos];
    let mutated_digit = if original_digit == b'9' {
        b'0'
    } else {
        original_digit + 1
    };
    assert_ne!(mutated_digit, original_digit);
    bytes[digit_pos] = mutated_digit;

    // Confirm the header region around the mutation is still valid JSON (digit-for-digit
    // substitution never breaks JSON syntax), i.e. this is a semantic tamper, not corruption.
    assert_eq!(&bytes[0..8], b"FWBKP002");
    assert!(
        bytes.len() >= 12,
        "archive too short for header length field"
    );
    let header_len = u32::from_be_bytes(
        bytes[8..12]
            .try_into()
            .expect("header length must be 4 bytes"),
    ) as usize;
    let header_start = 12usize;
    let header_end = header_start + header_len;
    assert!(
        bytes.len() >= header_end,
        "archive shorter than declared header length"
    );
    assert!(
        (header_start..header_end).contains(&digit_pos),
        "createdAt mutation must fall inside the length-delimited header"
    );
    let header_slice = &bytes[header_start..header_end];
    let header_str = std::str::from_utf8(header_slice).expect("header bytes must be valid utf8");
    let _: serde_json::Value =
        serde_json::from_str(header_str).expect("tampered header fragment must remain valid JSON");

    let tamper_dir = TempDir::new().expect("tempdir");
    let tamper_path = tamper_dir.path().join("tampered.fwbkp");
    fs::write(&tamper_path, &bytes).expect("write tampered archive");

    let log = run_restore_test(&tamper_path, PASS);
    assert!(
        !log.success,
        "tampering with the authenticated header must fail authentication"
    );

    let target_dir = TempDir::new().expect("tempdir");
    let target_db = target_dir.path().join("restored.sqlite");
    {
        let target_conn = bootstrap(&target_db, true).expect("bootstrap pre-existing target");
        set_setting(&target_conn, "marker", "target_contents_preserved")
            .expect("set target marker");
        drop(target_conn);
    }

    let result = restore_backup_v2(&tamper_path, PASS, &target_db);
    assert!(result.is_err(), "restore from tampered archive must fail");

    let target_conn =
        bootstrap(&target_db, false).expect("bootstrap target after rejected restore");
    let preserved_marker: String = target_conn
        .query_row(
            "SELECT value FROM app_settings WHERE key = 'marker'",
            [],
            |row| row.get(0),
        )
        .expect("read target marker after rejected restore");
    assert_eq!(
        preserved_marker, "target_contents_preserved",
        "target contents must be untouched after a rejected tampered restore"
    );
}

#[test]
fn backup_v2_validate_archive_path_rules() {
    assert!(validate_backup_archive_path("manifest.json").is_ok());
    assert!(validate_backup_archive_path("database.sqlite").is_ok());

    assert!(validate_backup_archive_path("/etc/passwd").is_err());
    assert!(validate_backup_archive_path("../../etc/passwd").is_err());
    assert!(validate_backup_archive_path("attachments/../../../escape.txt").is_err());
    assert!(validate_backup_archive_path("unrelated/random_file.bin").is_err());
}

#[test]
fn backup_v2_restore_preserves_target_page_size_across_4096_and_8192() {
    let cases: [(u32, u32); 2] = [(4096, 8192), (8192, 4096)];

    for (src_page, dst_page) in cases.iter().copied() {
        let tmp = TempDir::new().expect("tempdir");
        let src_path = tmp.path().join(format!("src_{}.db", src_page));
        let dst_path = tmp.path().join(format!("dst_{}.db", dst_page));
        let out_dir = tmp.path().join(format!("out_{}_{}", src_page, dst_page));
        fs::create_dir_all(&out_dir).expect("create out_dir");

        let src_marker = format!("source-page-{}", src_page);
        let dst_marker = format!("target-page-{}", dst_page);

        // --- 復元元 DB: page_size を確定させてから bootstrap ---
        {
            let raw = rusqlite::Connection::open(&src_path).expect("open src raw");
            let _: String = raw
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .expect("src journal_mode=DELETE");
            raw.pragma_update(None, "page_size", src_page)
                .expect("src page_size");
            raw.execute_batch("VACUUM").expect("src VACUUM");
            let actual: i64 = raw
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .expect("src page_size query");
            assert_eq!(actual, src_page as i64, "src page_size before bootstrap");
            drop(raw);
        }
        {
            let conn = bootstrap(&src_path, true).expect("bootstrap src");
            set_setting(&conn, "backup_v2_test_marker", &src_marker).expect("set src marker");
            drop(conn);
        }

        let entry = create_backup_v2(&src_path, PASS, &out_dir, CreateBackupOptions::default())
            .expect("create_backup_v2");
        let archive = Path::new(&entry.file_path).to_path_buf();
        assert!(archive.exists(), "archive must exist");

        // --- 復元先 DB: 別の page_size で作成し、bootstrap で WAL にする ---
        {
            let raw = rusqlite::Connection::open(&dst_path).expect("open dst raw");
            let _: String = raw
                .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
                .expect("dst journal_mode=DELETE");
            raw.pragma_update(None, "page_size", dst_page)
                .expect("dst page_size");
            raw.execute_batch("VACUUM").expect("dst VACUUM");
            let actual: i64 = raw
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .expect("dst page_size query");
            assert_eq!(actual, dst_page as i64, "dst page_size before bootstrap");
            drop(raw);
        }
        {
            let conn = bootstrap(&dst_path, true).expect("bootstrap dst");
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("dst journal_mode query");
            assert_eq!(
                mode.to_ascii_lowercase(),
                "wal",
                "bootstrap must put target in WAL"
            );
            set_setting(&conn, "backup_v2_test_marker", &dst_marker).expect("set dst marker");
            drop(conn);
        }
        // ここで復元先への接続は一つも開いていない

        restore_backup_v2(&archive, PASS, &dst_path).expect("restore_backup_v2");

        // --- 検証: 復元先の page_size 維持 + 復元元マーカー ---
        let conn = rusqlite::Connection::open(&dst_path).expect("open dst after restore");
        let page: i64 = conn
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .expect("page_size after restore");
        assert_eq!(
            page, dst_page as i64,
            "target page_size must be preserved ({} -> {})",
            src_page, dst_page
        );
        let marker: String = conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                ["backup_v2_test_marker"],
                |r| r.get(0),
            )
            .expect("marker after restore");
        assert_eq!(
            marker, src_marker,
            "source marker must be restored ({} -> {})",
            src_page, dst_page
        );
        drop(conn);
    }
}

#[test]
fn backup_v2_restore_refuses_nonexistent_target_with_leftover_sidecar() {
    let tmp = TempDir::new().expect("tempdir");
    let src_path = tmp.path().join("src.db");
    let out_dir = tmp.path().join("out");
    fs::create_dir_all(&out_dir).expect("create out_dir");

    // 通常の v2 アーカイブを作る
    {
        let conn = bootstrap(&src_path, true).expect("bootstrap src");
        set_setting(&conn, "backup_v2_test_marker", "sidecar-source").expect("set marker");
        drop(conn);
    }
    let entry = create_backup_v2(&src_path, PASS, &out_dir, CreateBackupOptions::default())
        .expect("create_backup_v2");
    let archive = Path::new(&entry.file_path).to_path_buf();
    assert!(archive.exists(), "archive must exist");

    let suffixes: [&str; 3] = ["-wal", "-shm", "-journal"];
    for suffix in suffixes.iter().copied() {
        let dst_path = tmp
            .path()
            .join(format!("dst{}.db", suffix.replace('-', "_")));
        assert!(!dst_path.exists(), "target must not exist before test");

        let mut sidecar_os = dst_path.clone().into_os_string();
        sidecar_os.push(suffix);
        let sidecar = std::path::PathBuf::from(sidecar_os);

        // 有効なジャーナルではない、無害なダミーの通常ファイル
        let dummy: Vec<u8> = format!("inert dummy sidecar {} 0123456789", suffix).into_bytes();
        fs::write(&sidecar, &dummy).expect("write dummy sidecar");

        let result = restore_backup_v2(&archive, PASS, &dst_path);
        assert!(
            result.is_err(),
            "restore must fail when {} sidecar exists for nonexistent target",
            suffix
        );
        assert!(
            !dst_path.exists(),
            "target must remain nonexistent when {} sidecar exists",
            suffix
        );
        assert!(sidecar.exists(), "{} dummy must still exist", suffix);
        let after = fs::read(&sidecar).expect("read dummy sidecar");
        assert_eq!(after, dummy, "{} dummy bytes must be untouched", suffix);

        fs::remove_file(&sidecar).expect("cleanup dummy sidecar");
    }
}
