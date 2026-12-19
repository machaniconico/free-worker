use free_worker_core::{
    audit::write_audit,
    db,
    router::{dispatch, RouterContext},
    services::backup::{
        create_backup, create_backup_v2, restore_live_database, CreateBackupOptions,
    },
    util::csv::parse_csv,
};
use rusqlite::Connection;
use std::{fs, path::Path};
use tempfile::TempDir;

fn context(dir: &TempDir) -> RouterContext {
    RouterContext {
        data_dir: dir.path().into(),
        db_file: dir.path().join("app.sqlite"),
    }
}

fn legacy_db(ctx: &RouterContext, version: usize) -> Connection {
    let c = db::open_db(&ctx.db_file).unwrap();
    c.execute_batch("CREATE TABLE schema_migrations(name TEXT PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)").unwrap();
    let mut files =
        fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/core/migrations"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
    files.sort();
    for file in &files[..version] {
        c.execute_batch(&fs::read_to_string(file).unwrap()).unwrap();
        c.execute(
            "INSERT INTO schema_migrations(name) VALUES(?1)",
            [file.file_name().unwrap().to_str().unwrap()],
        )
        .unwrap();
    }
    // Before 0017 a partial refund had a status only, never an inferred yen amount.
    c.execute_batch("
        INSERT INTO orders(id,order_no,ordered_at,channel,subtotal_tax_included,tax_amount,refund_status)
        VALUES(1,'SYN-1','2026-05-01','direct',110011,10001,'partial');
        INSERT INTO payment_records(order_id,paid_on,amount,method) VALUES(1,'2026-05-02',40003,'bank_transfer');
        INSERT INTO expenses(spent_at,category,amount_tax_included,payment_method)
        VALUES('2026-05-03','通信費',8801,'bank_transfer');
        INSERT INTO audit_logs(action,entity_type,entity_id,created_at) VALUES('create','order','1','2026-05-01 12:00:00');
    ").unwrap();
    if version == 16 {
        c.execute_batch("
            INSERT INTO fixed_assets(asset_code,name,category,acquisition_date,in_service_date,cost_tax_included,method,useful_life_years)
            VALUES('SYN-A','合成設備','equipment','2026-04-01','2026-04-01',300000,'straight_line',4);
            INSERT INTO vendors(id,name) VALUES(1,'合成外注先');
            INSERT INTO subcontractor_orders(order_no,vendor_id,title,ordered_on,due_date,gross_amount,net_payable,status,paid_on)
            VALUES('SYN-B',1,'合成制作','2026-05-01','2026-05-31',22001,22001,'paid','2026-05-04');
        ").unwrap();
    }
    assert_eq!(migration_count(&c), version);
    c
}

fn migration_count(c: &Connection) -> usize {
    c.query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap()
}

fn upgrade(ctx: &RouterContext, version: usize) -> Connection {
    let mut c = legacy_db(ctx, version);
    assert_eq!(db::migrate(&mut c).unwrap().applied.len(), 24 - version);
    assert!(db::migrate(&mut c).unwrap().applied.is_empty());
    drop(c);
    let c = db::bootstrap(&ctx.db_file, true).unwrap();
    write_audit::<(), _>(
        &c,
        "synthetic",
        "upgrade",
        "schema",
        None,
        None,
        Some(&version),
    )
    .unwrap();
    c
}

fn check(c: &mut Connection, ctx: &RouterContext, version: usize) -> String {
    assert!(!c
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    assert_eq!(migration_count(c), 24);
    let mut get = |path| {
        let r = dispatch(c, ctx, "GET", path, None);
        assert_eq!(r.status, 200, "{path}: {}", r.body);
        r.body
    };
    let sales = get("/api/sales/summary?month=2026-05&asOf=2026-12-31");
    assert_eq!(sales[0]["salesTaxIncluded"], 110011);
    assert_eq!(sales[0]["taxAmount"], 10001);
    assert_eq!(sales[0]["uncollectedAmount"], 70008);
    assert_eq!(sales[0]["unknownRefundCount"], 1);
    assert_eq!(sales[0]["refundAmount"], 0);
    let payments = get("/api/payments?orderId=1&asOf=2026-12-31");
    assert_eq!(payments["summary"]["paidTotal"], 40003);
    assert_eq!(payments["summary"]["unpaidAmount"], 70008);
    assert_eq!(
        get("/api/expenses/summary?month=2026-05")[0]["amountTaxIncluded"],
        8801
    );
    let assets = get("/api/fixed-assets/depreciation?year=2026");
    let mut expected = vec![("sale", 110011), ("payment", 40003), ("expense", 8801)];
    if version == 16 {
        assert_eq!(assets["rows"][0]["deductibleDepreciation"], 56250);
        assert_eq!(assets["rows"][0]["closingBookValue"], 243750);
        expected.extend([("subcontract", 22001), ("depreciation", 56250)]);
    } else {
        assert_eq!(assets["rows"], serde_json::json!([]));
    }
    let csv = get("/api/accounting-export?year=2026&format=standard_journal&download=true");
    let csv = csv.as_str().unwrap();
    assert!(csv.starts_with("\u{feff}日付,伝票番号,行番号,借方科目,借方金額,貸方科目,貸方金額"));
    let rows = parse_csv(csv);
    assert_eq!(rows.len(), expected.len(), "{csv}");
    for (row, (source, amount)) in rows.iter().zip(expected) {
        assert_eq!(row["出典種別"], source, "{row:?}");
        for side in ["借方金額", "貸方金額"] {
            assert_eq!(row[side], amount.to_string(), "{row:?}");
        }
    }
    let legacy = get("/api/audit?entityType=order&action=create&from=2026-05-01&to=2026-05-02");
    assert_eq!(legacy.as_array().unwrap().len(), 1);
    assert_eq!(legacy[0]["entityId"], "1");
    assert_eq!(
        get("/api/audit?entityType=order&to=2026-04-30"),
        serde_json::json!([])
    );
    let audit = get("/api/audit/verify");
    assert_eq!(audit["ok"], true, "{audit}");
    assert_eq!(audit["legacyCount"], 1);
    assert!(audit["chainedCount"].as_u64().unwrap() >= 1);
    csv.to_owned()
}

#[test]
fn upgrade_0006_and_restore_v1() {
    roundtrip(6);
}

#[test]
fn upgrade_0016_and_restore_v2() {
    roundtrip(16);
}

fn roundtrip(version: usize) {
    let source = TempDir::new().unwrap();
    let ctx = context(&source);
    let mut c = upgrade(&ctx, version);
    let journal = check(&mut c, &ctx, version);
    let head = dispatch(&mut c, &ctx, "GET", "/api/audit/verify", None).body;
    let verify = format!(
        "/api/audit/verify?expectedHeadId={}&expectedHeadHash={}",
        head["headId"],
        head["headHash"].as_str().unwrap()
    );
    drop(c);
    let pass = "synthetic-passphrase-2026";
    let backup = if version == 6 {
        create_backup
    } else {
        create_backup_v2
    };
    let magic = if version == 6 {
        b"FWBKP001"
    } else {
        b"FWBKP002"
    };
    let entry = backup(
        &ctx.db_file,
        pass,
        source.path(),
        CreateBackupOptions::default(),
    )
    .unwrap();
    assert_eq!(&fs::read(&entry.file_path).unwrap()[..8], magic);
    let target = TempDir::new().unwrap();
    let dest = context(&target);
    let mut live = db::bootstrap(&dest.db_file, true).unwrap();
    restore_live_database(&mut live, &dest.db_file, Path::new(&entry.file_path), pass).unwrap();
    assert_eq!(check(&mut live, &dest, version), journal);
    let upgrades = dispatch(
        &mut live,
        &dest,
        "GET",
        "/api/audit?entityType=schema&action=upgrade",
        None,
    );
    assert_eq!(upgrades.body[0]["afterJson"], version.to_string());
    // A shorter, internally consistent chain must not pass the round trip.
    let verified = dispatch(&mut live, &dest, "GET", &verify, None);
    assert_eq!(verified.body["ok"], true, "{}", verified.body);
    check_tampering(&mut live, &dest, &verified.body);
}

fn check_tampering(live: &mut Connection, dest: &RouterContext, head: &serde_json::Value) {
    let id = head["headId"].as_i64().unwrap();
    let hash = head["headHash"].as_str().unwrap();
    let pinned = format!("/api/audit/verify?expectedHeadId={id}&expectedHeadHash={hash}");
    let verify = |db: &mut Connection, path: &str| {
        let r = dispatch(db, dest, "GET", path, None);
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    };
    assert_eq!(verify(live, &pinned)["ok"], true);
    live.execute_batch("SAVEPOINT truncate_tail").unwrap();
    assert_eq!(
        live.execute("DELETE FROM audit_logs WHERE id=?1", [id])
            .unwrap(),
        1
    );
    assert_eq!(verify(live, "/api/audit/verify")["ok"], true);
    let truncated = verify(live, &pinned);
    assert_eq!(truncated["ok"], false, "{truncated}");
    assert_eq!(truncated["firstBreak"]["kind"], "expected_head_missing");
    live.execute_batch("ROLLBACK TO truncate_tail; RELEASE truncate_tail")
        .unwrap();

    assert_eq!(
        live.execute(
            "UPDATE audit_logs SET after_json=?1 WHERE id=?2 AND entry_hash IS NOT NULL",
            ("{}", id)
        )
        .unwrap(),
        1
    );
    let edited = verify(live, "/api/audit/verify");
    assert_eq!(edited["ok"], false, "{edited}");
    assert_eq!(edited["firstBreak"]["kind"], "entry_hash_mismatch");
    assert_eq!(edited["firstBreak"]["id"], id);
}

// create_backup migrates during checkpoint_database. Use its v1 header with a
// fresh nonce to encrypt the closed, pre-checkpoint SQLite image as well.
fn legacy_archive(current: &Path, image: &[u8], pass: &str, output: &Path) {
    use aes_gcm::aead::Aead;
    use aes_gcm::{aead::Payload, AeadCore, Aes256Gcm, KeyInit};
    use base64::{engine::general_purpose::STANDARD, Engine};
    let bytes = fs::read(current).unwrap();
    assert_eq!(&bytes[..8], b"FWBKP001");
    let len = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let mut header: serde_json::Value = serde_json::from_slice(&bytes[12..12 + len]).unwrap();
    let nonce = Aes256Gcm::generate_nonce(&mut rand::thread_rng());
    header["iv"] = STANDARD.encode(nonce).into();
    let salt = STANDARD.decode(header["salt"].as_str().unwrap()).unwrap();
    let mut key = [0; 32];
    let params = scrypt::Params::new(14, 8, 1, key.len()).unwrap();
    scrypt::scrypt(pass.as_bytes(), &salt, &params, &mut key).unwrap();
    let aad = serde_json::to_vec(&header).unwrap();
    let encrypted = Aes256Gcm::new_from_slice(&key)
        .unwrap()
        .encrypt(
            &nonce,
            Payload {
                msg: image,
                aad: &aad,
            },
        )
        .unwrap();
    fs::write(
        output,
        [
            &bytes[..8],
            &(aad.len() as u32).to_be_bytes(),
            &aad,
            &encrypted,
        ]
        .concat(),
    )
    .unwrap();
}

// Compare every seeded column, including fields absent from the summaries.
fn legacy_rows(c: &Connection) -> Vec<Vec<rusqlite::types::Value>> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT id, order_no, ordered_at, channel, subtotal_tax_included, tax_amount, refund_status FROM orders ORDER BY id",
        "SELECT id, order_id, paid_on, amount, method FROM payment_records ORDER BY id",
        "SELECT id, spent_at, category, amount_tax_included, payment_method FROM expenses ORDER BY id",
        "SELECT id, action, entity_type, entity_id, created_at FROM audit_logs WHERE entity_type='order' ORDER BY id",
    ] {
        let mut stmt = c.prepare(sql).unwrap();
        let columns = stmt.column_count();
        let mut result = stmt.query([]).unwrap();
        while let Some(row) = result.next().unwrap() {
            rows.push((0..columns).map(|i| row.get(i).unwrap()).collect());
        }
    }
    rows
}

#[test]
fn restore_unmigrated_0006_v1() {
    let source = TempDir::new().unwrap();
    let ctx = context(&source);
    let c = legacy_db(&ctx, 6);
    let expected = legacy_rows(&c);
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    drop(c);
    let image = fs::read(&ctx.db_file).unwrap();
    let pass = "synthetic-passphrase-2026";
    let entry = create_backup(
        &ctx.db_file,
        pass,
        source.path(),
        CreateBackupOptions::default(),
    )
    .unwrap();
    let current = Path::new(&entry.file_path);
    let legacy = source.path().join("legacy.sqlite.fwbak");
    legacy_archive(current, &image, pass, &legacy);

    let restore = |archive: &Path| {
        let target = TempDir::new().unwrap();
        let dest = context(&target);
        let mut live = db::bootstrap(&dest.db_file, true).unwrap();
        assert_eq!(migration_count(&live), 24);
        restore_live_database(&mut live, &dest.db_file, archive, pass).unwrap();
        assert_eq!(legacy_rows(&live), expected);
        check(&mut live, &dest, 6)
    };
    assert_eq!(restore(&legacy), restore(current));
}

#[test]
fn duplicate_invoice_rolls_back_import_on_upgraded_db() {
    let dir = TempDir::new().unwrap();
    let ctx = context(&dir);
    let mut c = upgrade(&ctx, 16);
    let before = check(&mut c, &ctx, 16);
    let csv = "orderNo,orderedAt,channel,subtotalTaxIncluded,invoiceNo,invoiceIssuedAt\nSYN-2,2026-05-06,direct,701,SYN-INV,2026-05-06\nSYN-3,2026-05-06,direct,702,SYN-INV,2026-05-06";
    let r = dispatch(
        &mut c,
        &ctx,
        "POST",
        "/api/sales/import",
        Some(serde_json::json!({"csv":csv})),
    );
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.body["error"], "invalid_csv");
    assert!(
        r.body["message"]
            .as_str()
            .unwrap()
            .contains("invoices.invoice_no"),
        "{}",
        r.body
    );
    assert_eq!(check(&mut c, &ctx, 16), before);
    assert!(!c
        .prepare("SELECT 1 FROM invoices")
        .unwrap()
        .exists([])
        .unwrap());
}
