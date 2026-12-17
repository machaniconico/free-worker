//! Wave 9-1 (R3) 受け入れテスト: 稼働中 DB の復元(SPEC 2.1)。
//! 合成データのみ。実装より先に固定したもので、期待値は SPEC を正とする。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use free_worker_core::db::{bootstrap, open_db_readonly, MIGRATION_COUNT};
use free_worker_core::router::{dispatch, ApiResponse, RouterContext};
use free_worker_core::services::attachments::{
    ingest_attachment_file, Attachment, AttachmentInput,
};
use free_worker_core::services::backup::{
    create_backup, create_backup_v2, restore_live_database_with_failpoint, CreateBackupOptions,
    RestoreFailpoint,
};
use free_worker_core::settings::{get_setting, set_setting};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const PASS: &str = "synthetic-passphrase-2026";
const WRONG_PASS: &str = "totally-wrong-passphrase";
const RESTORE_PATH: &str = "/api/backup/restore";

// ---------------------------------------------------------------- 共通ヘルパー

struct Env {
    _tmp: TempDir,
    data_dir: PathBuf,
    db_file: PathBuf,
    ctx: RouterContext,
    conn: Connection,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let data_dir = fs::canonicalize(tmp.path()).expect("canonicalize data dir");
        Self::in_dir(tmp, data_dir)
    }

    fn in_dir(tmp: TempDir, data_dir: PathBuf) -> Self {
        let db_file = data_dir.join("free-worker.sqlite");
        let conn = bootstrap(&db_file, true).expect("bootstrap target");
        set_setting(&conn, "restore_marker", "TGT").expect("set target marker");
        let ctx = RouterContext {
            data_dir: data_dir.clone(),
            db_file: db_file.clone(),
        };
        Self {
            _tmp: tmp,
            data_dir,
            db_file,
            ctx,
            conn,
        }
    }

    fn call(&mut self, method: &str, path: &str, body: Option<Value>) -> ApiResponse {
        dispatch(&mut self.conn, &self.ctx, method, path, body)
    }

    fn restore(&mut self, backup: &Path, passphrase: &str) -> ApiResponse {
        let body = restore_body(backup, passphrase);
        self.call("POST", RESTORE_PATH, Some(body))
    }

    fn digest(&self) -> String {
        digest(&self.conn, &self.data_dir)
    }

    fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }
}

struct Source {
    _tmp: TempDir,
    db_file: PathBuf,
    out_dir: PathBuf,
    backup: PathBuf,
}

fn restore_body(backup: &Path, passphrase: &str) -> Value {
    json!({
        "filePath": backup.to_str().expect("utf8 path"),
        "passphrase": passphrase,
        "confirmOverwrite": true,
    })
}

/// marker=SRC の source DB を作り、`setup` 適用後に v2 バックアップを取る。
fn source_with(passphrase: &str, setup: impl FnOnce(&mut Connection, &Path)) -> Source {
    let tmp = TempDir::new().expect("tempdir");
    let dir = fs::canonicalize(tmp.path()).expect("canonicalize source dir");
    let db_file = dir.join("source.sqlite");
    let out_dir = dir.join("out");
    fs::create_dir_all(&out_dir).expect("create out dir");
    {
        let mut conn = bootstrap(&db_file, true).expect("bootstrap source");
        set_setting(&conn, "restore_marker", "SRC").expect("set source marker");
        setup(&mut conn, &dir);
    }
    let entry = create_backup_v2(
        &db_file,
        passphrase,
        &out_dir,
        CreateBackupOptions::default(),
    )
    .expect("create_backup_v2");
    Source {
        _tmp: tmp,
        db_file,
        out_dir,
        backup: PathBuf::from(entry.file_path),
    }
}

fn source() -> Source {
    source_with(PASS, |_, _| {})
}

/// 証憑の投入は backup_v2_test.rs と同じ手順。
fn ingest(conn: &mut Connection, dir: &Path, name: &str, bytes: &[u8]) -> Attachment {
    let file = dir.join(name);
    fs::write(&file, bytes).expect("write synthetic receipt pdf");
    let input = AttachmentInput {
        transaction_date: "2026-11-01".to_string(),
        amount_tax_included: 1_100,
        counterparty: "Synthetic Co".to_string(),
        doc_category: Some("receipt".to_string()),
        label: Some("test".to_string()),
    };
    ingest_attachment_file(conn, dir, &file, input, "tester").expect("ingest_attachment_file")
}

const RECEIPT_A: &[u8] = b"%PDF-1.4\nsynthetic receipt A\n%%EOF";
const RECEIPT_B: &[u8] = b"%PDF-1.4\nsynthetic receipt B\n%%EOF";

/// 証憑 2 件を持つ source と、そのうち管理パスが後順の 1 件(事前配置で衝突させる側)を返す。
/// パス順で後ろを衝突させることで、先に追加した側のロールバックも観測できる。
fn source_with_two_receipts() -> (Source, String) {
    let mut paths = Vec::new();
    let src = source_with(PASS, |conn, dir| {
        paths.push(ingest(conn, dir, "a.pdf", RECEIPT_A).file_path);
        paths.push(ingest(conn, dir, "b.pdf", RECEIPT_B).file_path);
    });
    paths.sort();
    let conflicting = paths.pop().expect("two receipts");
    (src, conflicting)
}

const PREPLACED: &[u8] = b"%PDF-1.4\npre-placed different content\n%%EOF";

fn preplace(env: &Env, relative: &str) -> PathBuf {
    let path = env.data_dir.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create attachment bucket");
    fs::write(&path, PREPLACED).expect("pre-place conflicting file");
    path
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn file_sha256(path: &Path) -> String {
    sha256_hex(&fs::read(path).expect("read file"))
}

/// ディレクトリ配下の全エントリ(ディレクトリを除く)を昇順で返す。存在しなければ空。
fn files_under(dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries {
        let entry = entry.expect("dir entry");
        if entry.file_type().expect("file type").is_dir() {
            out.extend(files_under(&entry.path()));
        } else {
            out.insert(entry.path());
        }
    }
    out
}

/// SPEC 1.2「原状維持」の論理ダイジェスト。
/// audit_logs / backup_history / app_settings の backup_v2:% を除く全テーブルと、証憑ファイルのバイト列。
fn digest(conn: &Connection, data_dir: &Path) -> String {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
               AND name NOT IN ('audit_logs', 'backup_history')
             ORDER BY name",
        )
        .expect("prepare table list")
        .query_map([], |r| r.get(0))
        .expect("query table list")
        .collect::<Result<_, _>>()
        .expect("table names");
    assert!(
        !tables.is_empty(),
        "live connection must expose the application schema"
    );

    let mut hasher = Sha256::new();
    for table in tables {
        let filter = if table == "app_settings" {
            " WHERE key NOT LIKE 'backup_v2:%'"
        } else {
            ""
        };
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM \"{table}\"{filter}"))
            .expect("prepare table dump");
        let columns = stmt.column_count();
        let mut rows: Vec<String> = stmt
            .query_map([], |row| {
                let mut values = Vec::with_capacity(columns);
                for i in 0..columns {
                    values.push(row.get::<_, rusqlite::types::Value>(i)?);
                }
                Ok(format!("{values:?}"))
            })
            .expect("dump table")
            .collect::<Result<_, _>>()
            .expect("rows");
        rows.sort();
        hasher.update(table.as_bytes());
        for row in rows {
            hasher.update(row.as_bytes());
        }
    }
    for file in files_under(&data_dir.join("attachments")) {
        hasher.update(file.to_string_lossy().as_bytes());
        hasher.update(file_sha256(&file).as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn marker(conn: &Connection) -> String {
    get_setting(conn, "restore_marker")
        .expect("read marker")
        .expect("marker present")
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect("count query")
}

fn pre_restore_rows(conn: &Connection) -> i64 {
    count(
        conn,
        "SELECT COUNT(*) FROM backup_history WHERE kind = 'pre_restore'",
    )
}

fn audit_rows(conn: &Connection) -> i64 {
    count(conn, "SELECT COUNT(*) FROM audit_logs")
}

fn audit_after(conn: &Connection, action: &str) -> Vec<Value> {
    conn.prepare(
        "SELECT after_json FROM audit_logs
         WHERE action = ?1 AND entity_type = 'backup' ORDER BY id",
    )
    .expect("prepare audit")
    .query_map([action], |r| r.get::<_, String>(0))
    .expect("query audit")
    .map(|raw| serde_json::from_str(&raw.expect("after_json")).expect("after_json is JSON"))
    .collect()
}

fn assert_ok(res: &ApiResponse) {
    assert_eq!(res.status, 200, "unexpected response: {}", res.body);
}

fn assert_error(res: &ApiResponse, status: u16, code: &str) {
    assert_eq!(res.status, status, "unexpected response: {}", res.body);
    assert_eq!(res.body["error"], code, "unexpected response: {}", res.body);
}

/// SPEC 2 の「保全確認」4 点。
fn assert_preserved(env: &mut Env, before: &str, res: &ApiResponse) {
    assert_eq!(res.body["originalPreserved"], true, "{}", res.body);
    assert_eq!(res.body["restartRequired"], false, "{}", res.body);
    assert_eq!(env.digest(), before, "logical digest must be unchanged");
    assert_eq!(marker(&env.conn), "TGT");
    let health = env.call("GET", "/api/health", None);
    assert_ok(&health);
    assert_eq!(health.body["migrations"], MIGRATION_COUNT);
}

fn pre_restore_path(res: &ApiResponse) -> PathBuf {
    PathBuf::from(
        res.body["preRestore"]["filePath"]
            .as_str()
            .unwrap_or_else(|| panic!("preRestore.filePath missing: {}", res.body)),
    )
}

// ---------------------------------------------------------------- 成功経路

#[test]
fn restore_route_replaces_live_db_and_reconnects() {
    let src = source();
    let mut env = Env::new();

    let res = env.restore(&src.backup, PASS);

    assert_ok(&res);
    assert_eq!(res.body["restored"], true);
    assert_eq!(res.body["formatVersion"], 2);
    assert_eq!(res.body["integrityCheck"], "ok");
    assert_eq!(res.body["migrations"], MIGRATION_COUNT);
    assert_eq!(res.body["backupSha256"], file_sha256(&src.backup));
    assert!(res.body["rowCounts"].is_object());
    assert!(res.body["restoredAt"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    // 同じ conn 変数が復元後 DB を指す。
    assert_eq!(marker(&env.conn), "SRC");
    let main_file: String = env
        .conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name = 'main'",
            [],
            |r| r.get(0),
        )
        .expect("database_list");
    assert_eq!(
        fs::canonicalize(main_file).expect("canonicalize main"),
        fs::canonicalize(&env.db_file).expect("canonicalize db_file"),
    );
    set_setting(&env.conn, "after_restore_probe", "written").expect("write after restore");
    let reader = open_db_readonly(&env.db_file).expect("open readonly");
    assert_eq!(
        get_setting(&reader, "after_restore_probe").expect("read probe"),
        Some("written".to_string())
    );
}

#[test]
fn restore_route_pre_restore_archive_recovers_original() {
    let src = source();
    let mut env = Env::new();
    let res = env.restore(&src.backup, PASS);
    assert_ok(&res);

    let archive = pre_restore_path(&res);
    assert_eq!(
        fs::canonicalize(archive.parent().expect("parent")).expect("canonicalize parent"),
        fs::canonicalize(env.backups_dir()).expect("canonicalize backups"),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&archive)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    assert_eq!(res.body["preRestore"]["kind"], "pre_restore");
    assert_eq!(res.body["preRestore"]["formatVersion"], 2);

    let test = env.call(
        "POST",
        "/api/backup/restore-test",
        Some(json!({ "filePath": archive.to_str(), "passphrase": PASS })),
    );
    assert_ok(&test);
    assert_eq!(test.body["success"], true, "{}", test.body);

    let again = env.restore(&archive, PASS);
    assert_ok(&again);
    assert_eq!(marker(&env.conn), "TGT");
}

#[test]
fn restore_route_pre_restore_listed_in_restored_history() {
    let src = source();
    let mut env = Env::new();
    let res = env.restore(&src.backup, PASS);
    assert_ok(&res);

    let history = env.call("GET", "/api/backup", None);
    assert_ok(&history);
    let rows: Vec<&Value> = history
        .body
        .as_array()
        .expect("history array")
        .iter()
        .filter(|row| row["kind"] == "pre_restore")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["filePath"], res.body["preRestore"]["filePath"]);
    assert_eq!(rows[0]["sha256"], res.body["preRestore"]["sha256"]);
    assert_eq!(rows[0]["id"], res.body["preRestore"]["id"]);
}

#[test]
fn restore_route_writes_restore_audit_in_restored_db() {
    let src = source();
    let mut env = Env::new();
    let res = env.restore(&src.backup, PASS);
    assert_ok(&res);

    let history = env.call("GET", "/api/backup", None);
    let pre_restore_id = history
        .body
        .as_array()
        .expect("history array")
        .iter()
        .find(|row| row["kind"] == "pre_restore")
        .expect("pre_restore history row")["id"]
        .clone();

    let audit = env.call("GET", "/api/audit?entityType=backup&action=restore", None);
    assert_ok(&audit);
    let latest = &audit.body.as_array().expect("audit array")[0];
    assert_eq!(latest["actor"], "local_user");
    let after: Value = serde_json::from_str(latest["afterJson"].as_str().expect("afterJson"))
        .expect("afterJson is JSON");
    assert_eq!(after["formatVersion"], 2);
    assert_eq!(after["preRestoreId"], pre_restore_id);
    assert_eq!(after["backupSha256"], file_sha256(&src.backup));
    // SPEC 1.4 の追加キー。
    assert!(after.get("backupFile").is_some(), "{after}");
    assert!(after.get("attachmentCount").is_some(), "{after}");
    assert!(!latest.to_string().contains(PASS));
}

#[test]
fn restore_route_v1_backup_reports_format_1() {
    let src = source();
    let entry = create_backup(
        &src.db_file,
        PASS,
        &src.out_dir,
        CreateBackupOptions::default(),
    )
    .expect("create_backup v1");
    let mut env = Env::new();

    let res = env.restore(Path::new(&entry.file_path), PASS);

    assert_ok(&res);
    assert_eq!(res.body["formatVersion"], 1);
    assert!(res.body["attachmentCount"].is_null(), "{}", res.body);
    assert_eq!(marker(&env.conn), "SRC");
    assert_eq!(res.body["preRestore"]["formatVersion"], 2);
}

#[test]
fn restore_route_restores_attachments_from_v2_backup() {
    let mut stored = None;
    let src = source_with(PASS, |conn, dir| {
        stored = Some(ingest(conn, dir, "a.pdf", RECEIPT_A).file_path);
    });
    let stored = stored.expect("stored path");
    let mut env = Env::new();

    let res = env.restore(&src.backup, PASS);

    assert_ok(&res);
    assert_eq!(res.body["attachmentCount"], 1);
    let restored = env.data_dir.join(stored);
    assert!(restored.is_file(), "attachment must exist at managed path");
    assert_eq!(file_sha256(&restored), sha256_hex(RECEIPT_A));
}

#[test]
fn restore_route_passphrase_not_trimmed() {
    const SPACED: &str = "  spaced pass 2026  ";
    let src = source_with(SPACED, |_, _| {});
    let mut env = Env::new();
    let before = env.digest();

    let trimmed = env.restore(&src.backup, SPACED.trim());
    assert_error(&trimmed, 400, "invalid_backup");
    assert_preserved(&mut env, &before, &trimmed);

    let exact = env.restore(&src.backup, SPACED);
    assert_ok(&exact);
    assert_eq!(marker(&env.conn), "SRC");
}

#[test]
fn restore_route_unicode_path_and_passphrase() {
    const UNICODE_PASS: &str = "合言葉🔑2026年";
    let tmp = TempDir::new().expect("tempdir");
    let base = fs::canonicalize(tmp.path())
        .expect("canonicalize")
        .join("復元 テスト");
    let data_dir = base.join("データ");
    let out_dir = base.join("バックアップ 保存先");
    fs::create_dir_all(&data_dir).expect("create data dir");
    fs::create_dir_all(&out_dir).expect("create out dir");

    let src_db = base.join("source.sqlite");
    {
        let conn = bootstrap(&src_db, true).expect("bootstrap source");
        set_setting(&conn, "restore_marker", "SRC").expect("set marker");
    }
    let entry = create_backup_v2(
        &src_db,
        UNICODE_PASS,
        &out_dir,
        CreateBackupOptions::default(),
    )
    .expect("create_backup_v2");
    let mut env = Env::in_dir(tmp, data_dir);

    let res = env.restore(Path::new(&entry.file_path), UNICODE_PASS);

    assert_ok(&res);
    assert_eq!(marker(&env.conn), "SRC");
}

#[test]
fn restore_route_twice_in_a_row_succeeds() {
    let src = source();
    let mut env = Env::new();
    let mut archives = Vec::new();

    for _ in 0..2 {
        let res = env.restore(&src.backup, PASS);
        assert_ok(&res);
        assert_eq!(marker(&env.conn), "SRC");
        // 復元後の履歴は「バックアップ時点 + 今回の pre_restore 行」(SPEC 3 復元後の状態)。
        assert_eq!(pre_restore_rows(&env.conn), 1);
        archives.push(pre_restore_path(&res));
    }

    // 2 回分の pre_restore 退避が別ファイルとして残る。
    assert_ne!(archives[0], archives[1]);
    assert!(archives.iter().all(|path| path.is_file()));
}

// ---------------------------------------------------------------- S0: 入力

#[test]
fn restore_route_rejects_invalid_payload() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let audits = audit_rows(&env.conn);
    let file = src.backup.to_str().expect("utf8 path").to_string();

    let cases = [
        ("null body", Some(Value::Null)),
        ("no body", None),
        (
            "filePath missing",
            Some(json!({ "passphrase": PASS, "confirmOverwrite": true })),
        ),
        (
            "filePath empty",
            Some(json!({ "filePath": "", "passphrase": PASS, "confirmOverwrite": true })),
        ),
        (
            "filePath relative",
            Some(
                json!({ "filePath": "backups/x.fwbak", "passphrase": PASS, "confirmOverwrite": true }),
            ),
        ),
        (
            "passphrase missing",
            Some(json!({ "filePath": file, "confirmOverwrite": true })),
        ),
        (
            "passphrase 7 chars",
            Some(json!({ "filePath": file, "passphrase": "1234567", "confirmOverwrite": true })),
        ),
        (
            "passphrase number",
            Some(json!({ "filePath": file, "passphrase": 123456789, "confirmOverwrite": true })),
        ),
        (
            "unknown field targetPath",
            Some(json!({
                "filePath": file,
                "passphrase": PASS,
                "confirmOverwrite": true,
                "targetPath": "/tmp/elsewhere.sqlite",
            })),
        ),
    ];

    for (label, body) in cases {
        let res = env.call("POST", RESTORE_PATH, body);
        assert_eq!(res.status, 400, "{label}: {}", res.body);
        assert_eq!(res.body["error"], "invalid_payload", "{label}");
        assert_eq!(res.body["stage"], "input", "{label}");
        assert_preserved(&mut env, &before, &res);
    }
    assert_eq!(pre_restore_rows(&env.conn), 0);
    assert_eq!(audit_rows(&env.conn), audits);
}

#[test]
fn restore_route_requires_confirm_overwrite_true() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let audits = audit_rows(&env.conn);

    for confirm in [
        None,
        Some(json!(false)),
        Some(json!("true")),
        Some(json!(1)),
    ] {
        let mut body = restore_body(&src.backup, PASS);
        let object = body.as_object_mut().expect("object");
        match &confirm {
            Some(value) => {
                object.insert("confirmOverwrite".into(), value.clone());
            }
            None => {
                object.remove("confirmOverwrite");
            }
        }
        let res = env.call("POST", RESTORE_PATH, Some(body));
        assert_error(&res, 400, "restore_confirmation_required");
        assert_preserved(&mut env, &before, &res);
    }
    assert_eq!(pre_restore_rows(&env.conn), 0);
    assert_eq!(audit_rows(&env.conn), audits);
    assert!(files_under(&env.backups_dir()).is_empty());
}

#[test]
fn restore_route_missing_file_is_backup_not_found() {
    let mut env = Env::new();
    let before = env.digest();
    let audits = audit_rows(&env.conn);
    let missing = env.data_dir.join("does-not-exist.fwbak");

    let res = env.restore(&missing, PASS);

    assert_error(&res, 404, "backup_not_found");
    assert_preserved(&mut env, &before, &res);
    assert_eq!(audit_rows(&env.conn), audits);
}

// ---------------------------------------------------------------- S1: 検証

#[test]
fn restore_route_wrong_passphrase_preserves_original() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let backups_before = files_under(&env.backups_dir());

    let res = env.restore(&src.backup, WRONG_PASS);

    assert_error(&res, 400, "invalid_backup");
    assert_eq!(res.body["stage"], "stage_backup");
    assert_preserved(&mut env, &before, &res);
    assert_eq!(pre_restore_rows(&env.conn), 0);
    assert_eq!(files_under(&env.backups_dir()), backups_before);

    let audits = audit_after(&env.conn, "restore_failed");
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["code"], "invalid_backup");
    assert_eq!(audits[0]["stage"], "stage_backup");
    assert_eq!(audits[0]["backupSha256"], file_sha256(&src.backup));
    for secret in [PASS, WRONG_PASS] {
        assert!(!res.body.to_string().contains(secret));
        assert!(!audits[0].to_string().contains(secret));
    }
}

#[test]
fn restore_route_corrupted_archive_variants_preserve_original() {
    let src = source();
    let good = fs::read(&src.backup).expect("read backup");
    let mut env = Env::new();
    let before = env.digest();

    let mut flipped = good.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 0x01;
    let mut appended = good.clone();
    appended.push(0);
    let mut bad_magic = good.clone();
    bad_magic[..8].copy_from_slice(b"BADMAGIC");

    let variants: [(&str, Vec<u8>); 6] = [
        ("middle byte flipped", flipped),
        ("last byte truncated", good[..good.len() - 1].to_vec()),
        ("one byte appended", appended),
        ("empty file", Vec::new()),
        ("only 8 bytes of bad magic", b"BADMAGIC".to_vec()),
        ("bad magic on valid body", bad_magic),
    ];
    let dir = TempDir::new().expect("tempdir");
    for (index, (label, bytes)) in variants.iter().enumerate() {
        let path = dir.path().join(format!("corrupt-{index}.fwbak"));
        fs::write(&path, bytes).expect("write variant");
        let res = env.restore(&path, PASS);
        assert_eq!(res.status, 400, "{label}: {}", res.body);
        assert_eq!(res.body["error"], "invalid_backup", "{label}");
        assert_preserved(&mut env, &before, &res);
    }
}

#[test]
fn restore_route_rejects_non_regular_backup_path() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let dir = TempDir::new().expect("tempdir");

    #[allow(unused_mut)]
    let mut paths = vec![dir.path().to_path_buf()];
    #[cfg(unix)]
    {
        let link = dir.path().join("link.fwbak");
        std::os::unix::fs::symlink(&src.backup, &link).expect("symlink");
        paths.push(link);
    }

    for path in paths {
        let res = env.restore(&path, PASS);
        assert_error(&res, 400, "invalid_backup");
        assert_preserved(&mut env, &before, &res);
    }
}

#[test]
fn restore_route_rejects_backup_with_newer_schema() {
    let src = source_with(PASS, |conn, _| {
        conn.execute(
            "INSERT INTO schema_migrations (name) VALUES (?1)",
            ["0099_future.sql"],
        )
        .expect("insert future migration");
    });
    let mut env = Env::new();
    let before = env.digest();

    let res = env.restore(&src.backup, PASS);

    assert_error(&res, 409, "backup_schema_too_new");
    assert_preserved(&mut env, &before, &res);
    assert_eq!(pre_restore_rows(&env.conn), 0);

    let test = env.call(
        "POST",
        "/api/backup/restore-test",
        Some(json!({ "filePath": src.backup.to_str(), "passphrase": PASS })),
    );
    assert_ok(&test);
    assert_eq!(test.body["success"], false, "{}", test.body);
    assert!(
        test.body["message"]
            .as_str()
            .is_some_and(|m| m.contains("backup_schema_too_new")),
        "{}",
        test.body
    );
}

#[test]
fn restore_route_rejects_backup_with_unexpected_trigger_or_view() {
    for ddl in [
        "CREATE TRIGGER rogue_trigger AFTER INSERT ON app_settings BEGIN SELECT 1; END;",
        "CREATE VIEW rogue_view AS SELECT 1 AS x;",
    ] {
        let src = source_with(PASS, |conn, _| {
            conn.execute_batch(ddl).expect("add unexpected object");
        });
        let mut env = Env::new();
        let before = env.digest();

        let res = env.restore(&src.backup, PASS);

        assert_error(&res, 400, "invalid_backup");
        assert_preserved(&mut env, &before, &res);
    }
}

// ---------------------------------------------------------------- S2: ロック

#[test]
fn restore_route_busy_when_restore_lock_held() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(env.data_dir.join(".free-worker-restore.lock"))
        .expect("open lock file");
    lock.try_lock().expect("hold restore lock");

    let res = env.restore(&src.backup, PASS);

    assert_error(&res, 409, "restore_busy");
    assert_preserved(&mut env, &before, &res);
    assert_eq!(pre_restore_rows(&env.conn), 0);
}

#[test]
fn restore_route_busy_when_other_connection_holds_write_lock() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let other = Connection::open(&env.db_file).expect("second connection");
    other.execute_batch("BEGIN IMMEDIATE").expect("begin");
    set_setting(&other, "busy_probe", "uncommitted").expect("uncommitted insert");

    let started = Instant::now();
    let res = env.restore(&src.backup, PASS);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "must give up within 10s"
    );
    assert_error(&res, 409, "restore_busy");
    assert_preserved(&mut env, &before, &res);

    other.execute_batch("ROLLBACK").expect("rollback");
    drop(other);
    let retry = env.restore(&src.backup, PASS);
    assert_ok(&retry);
    assert_eq!(marker(&env.conn), "SRC");
}

#[test]
fn restore_route_leftover_non_regular_sidecar_conflict() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let mut journal = env.db_file.clone().into_os_string();
    journal.push("-journal");
    let journal = PathBuf::from(journal);
    fs::create_dir(&journal).expect("create directory sidecar");

    let res = env.restore(&src.backup, PASS);

    assert_error(&res, 409, "restore_leftover_journal");
    assert!(journal.is_dir(), "sidecar must be left untouched");
    fs::remove_dir(&journal).expect("cleanup sidecar");
    assert_preserved(&mut env, &before, &res);
}

// ---------------------------------------------------------------- S6: 証憑

#[test]
fn restore_route_attachment_conflict_preserves_original_and_keeps_pre_restore() {
    let (src, conflicting) = source_with_two_receipts();
    let mut env = Env::new();
    let placed = preplace(&env, &conflicting);
    let before = env.digest();
    let attachments_before = files_under(&env.data_dir.join("attachments"));

    let res = env.restore(&src.backup, PASS);

    assert_error(&res, 409, "attachment_conflict");
    assert_eq!(res.body["stage"], "attachments");
    assert_preserved(&mut env, &before, &res);
    assert_eq!(fs::read(&placed).expect("read placed file"), PREPLACED);
    assert_eq!(
        files_under(&env.data_dir.join("attachments")),
        attachments_before
    );

    assert!(res.body["preRestore"].is_object(), "{}", res.body);
    let archive = pre_restore_path(&res);
    assert!(archive.is_file());
    let history_id: i64 = env
        .conn
        .query_row(
            "SELECT id FROM backup_history WHERE kind = 'pre_restore' AND file_path = ?1",
            [archive.to_str().expect("utf8 path")],
            |r| r.get(0),
        )
        .expect("pre_restore row in original db");

    let audits = audit_after(&env.conn, "restore_failed");
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0]["preRestoreId"], history_id);
}

#[test]
fn restore_route_failure_leaves_no_orphan_files_in_backups_dir() {
    let (src, conflicting) = source_with_two_receipts();
    let mut env = Env::new();
    preplace(&env, &conflicting);

    let wrong = env.restore(&src.backup, WRONG_PASS);
    assert_error(&wrong, 400, "invalid_backup");
    let conflict = env.restore(&src.backup, PASS);
    assert_error(&conflict, 409, "attachment_conflict");

    let recorded: BTreeSet<PathBuf> = env
        .conn
        .prepare("SELECT file_path FROM backup_history")
        .expect("prepare history")
        .query_map([], |r| r.get::<_, String>(0))
        .expect("query history")
        .map(|path| fs::canonicalize(path.expect("path")).expect("history file exists"))
        .collect();
    let entries: Vec<PathBuf> = fs::read_dir(env.backups_dir())
        .expect("backups dir")
        .map(|e| fs::canonicalize(e.expect("entry").path()).expect("canonicalize entry"))
        .collect();
    assert!(!entries.is_empty(), "verified pre_restore must be kept");
    for entry in entries {
        assert!(
            recorded.contains(&entry),
            "orphan file: {}",
            entry.display()
        );
    }
}

// ---------------------------------------------------------------- ルート契約

#[test]
fn restore_route_non_post_is_not_found() {
    let mut env = Env::new();
    let before = env.digest();
    let audits = audit_rows(&env.conn);

    let res = env.call("GET", RESTORE_PATH, None);

    assert_eq!(res.status, 404, "{}", res.body);
    assert_eq!(env.digest(), before);
    assert_eq!(audit_rows(&env.conn), audits);
    assert!(files_under(&env.backups_dir()).is_empty());
}

#[test]
fn restore_route_never_accepts_failpoint_from_body() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();
    let mut body = restore_body(&src.backup, PASS);
    body.as_object_mut()
        .expect("object")
        .insert("failpoint".into(), json!("AfterCommit"));

    let res = env.call("POST", RESTORE_PATH, Some(body));

    assert_error(&res, 400, "invalid_payload");
    assert_preserved(&mut env, &before, &res);
}

// ---------------------------------------------------------------- failpoint

#[test]
fn restore_live_failpoint_after_pre_restore_preserves_original() {
    let src = source();
    let mut env = Env::new();
    let before = env.digest();

    let failure = restore_live_database_with_failpoint(
        &mut env.conn,
        &env.db_file,
        &src.backup,
        PASS,
        RestoreFailpoint::AfterPreRestore,
    )
    .expect_err("failpoint must fail the restore");

    assert_eq!(failure.error, "restore_failed");
    assert_eq!(failure.stage, "pre_restore");
    assert!(failure.original_preserved);
    assert!(!failure.restart_required);
    let pre_restore = failure.pre_restore.expect("pre_restore entry");
    assert!(Path::new(&pre_restore.file_path).is_file());
    assert_eq!(env.digest(), before);
    assert_eq!(marker(&env.conn), "TGT");
}

#[test]
fn restore_live_failpoint_after_commit_rolls_back_to_original() {
    let src = source_with(PASS, |conn, dir| {
        ingest(conn, dir, "a.pdf", RECEIPT_A);
    });
    let mut env = Env::new();
    let before = env.digest();
    let attachments_before = files_under(&env.data_dir.join("attachments"));

    let failure = restore_live_database_with_failpoint(
        &mut env.conn,
        &env.db_file,
        &src.backup,
        PASS,
        RestoreFailpoint::AfterCommit,
    )
    .expect_err("failpoint must fail the restore");

    assert_eq!(failure.error, "restore_failed");
    assert_eq!(failure.stage, "verify");
    assert!(failure.original_preserved);
    assert!(!failure.restart_required);
    assert_eq!(marker(&env.conn), "TGT");
    assert_eq!(env.digest(), before);
    let integrity: String = env
        .conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .expect("integrity_check");
    assert_eq!(integrity, "ok");
    assert_eq!(audit_after(&env.conn, "restore").len(), 0);
    assert_eq!(audit_after(&env.conn, "restore_failed").len(), 1);
    assert_eq!(pre_restore_rows(&env.conn), 1);
    assert_eq!(
        files_under(&env.data_dir.join("attachments")),
        attachments_before
    );
}

#[test]
fn restore_live_failpoint_reconnect_requires_restart() {
    let src = source();
    let mut env = Env::new();

    let failure = restore_live_database_with_failpoint(
        &mut env.conn,
        &env.db_file,
        &src.backup,
        PASS,
        RestoreFailpoint::Reconnect,
    )
    .expect_err("failpoint must fail the reconnect");

    assert_eq!(failure.error, "restore_reconnect_failed");
    assert!(failure.restart_required);
    assert!(!failure.original_preserved);

    // ディスク上は復元済みで確定している。
    {
        let reader = open_db_readonly(&env.db_file).expect("open readonly");
        assert_eq!(marker(&reader), "SRC");
        let integrity: String = reader
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity_check");
        assert_eq!(integrity, "ok");
        assert_eq!(audit_after(&reader, "restore").len(), 1);
    }

    // プレースホルダ接続への操作は失敗し、db_file には書かれない。
    let wal = PathBuf::from(format!("{}-wal", env.db_file.display()));
    let snapshot = || {
        (
            fs::read(&env.db_file).expect("read db"),
            fs::read(&wal).ok(),
        )
    };
    let on_disk = snapshot();
    let res = dispatch(&mut env.conn, &env.ctx, "GET", "/api/backup", None);
    assert!(res.status >= 400, "{}", res.body);
    assert_eq!(snapshot(), on_disk);
}
