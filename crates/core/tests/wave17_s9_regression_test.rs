use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
    services::backup::{create_backup_v2, restore_live_database, CreateBackupOptions},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Env {
    conn: Connection,
    ctx: RouterContext,
    _dir: TempDir,
}

impl Env {
    fn new(seed: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().canonicalize().unwrap();
        let db_file = data_dir.join("free-worker.sqlite");
        Self {
            conn: bootstrap(&db_file, seed).unwrap(),
            ctx: RouterContext { data_dir, db_file },
            _dir: dir,
        }
    }

    fn restore(&mut self) -> i64 {
        let out = TempDir::new().unwrap();
        let pass = "synthetic-passphrase-2026";
        let entry = create_backup_v2(
            &self.ctx.db_file,
            pass,
            out.path(),
            CreateBackupOptions::default(),
        )
        .unwrap();
        let result = restore_live_database(
            &mut self.conn,
            &self.ctx.db_file,
            entry.file_path.as_ref(),
            pass,
        )
        .unwrap();
        let verified = dispatch(&mut self.conn, &self.ctx, "GET", "/api/audit/verify", None);
        assert_eq!(verified.body["ok"], true, "{}", verified.body);
        result.pre_restore.id
    }

    fn post(&mut self, path: &str, body: Value) -> Value {
        let res = dispatch(&mut self.conn, &self.ctx, "POST", path, Some(body));
        assert_eq!(res.status, 201, "{path}: {}", res.body);
        res.body
    }

    fn scalar(&self, sql: &str) -> i64 {
        self.conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn sim(&mut self) -> Value {
        let res = dispatch(
            &mut self.conn,
            &self.ctx,
            "GET",
            "/api/tax-sim/invoice?year=2026&businessClass=1",
            None,
        );
        assert_eq!(res.status, 200, "{}", res.body);
        res.body
    }

    fn profile(&mut self, registration: &str) {
        self.post(
            "/api/profile",
            json!({
                "tradeName": "合成商店", "taxationMethod": "general",
                "invoiceRegistrationNumber": "T1234567890123", "invoiceRegisteredOn": registration
            }),
        );
    }

    fn sale(&mut self, date: &str) -> i64 {
        self.post(
            "/api/sales",
            json!({
                "orderNo": "S9-C1", "orderedAt": date, "channel": "direct",
                "subtotalTaxIncluded": 110000, "taxAmount": 10000
            }),
        )["id"]
            .as_i64()
            .unwrap()
    }

    fn refund(&self, order: i64, date: &str, cumulative: i64) {
        self.conn
            .execute(
                "INSERT INTO order_receivable_events
            (order_id, kind, effective_on, status, claim_reduction, cash_refund, legacy)
            VALUES (?1, 'refund', ?2, 'partial', 0, ?3, 0)",
                params![order, date, cumulative],
            )
            .unwrap();
    }
}

#[test]
fn b1_restore_replenishes_missing_bundled_packs() {
    let mut env = Env::new(false);
    let packs = "SELECT COUNT(*) FROM tax_rule_packs WHERE source_origin='bundled'";
    assert_eq!(env.scalar(packs), 0);
    env.restore();
    let expected = Env::new(true).scalar(packs);
    assert!(expected > 0);
    assert_eq!(env.scalar(packs), expected);
}

#[test]
fn b2_pre_restore_creation_is_audited_before_restore() {
    let mut env = Env::new(true);
    let before = env.scalar("SELECT COUNT(*) FROM audit_logs");
    let id = env.restore();
    let created: bool = env.conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_logs WHERE action='create' AND entity_type='backup' AND entity_id=?1)",
        [id.to_string()], |r| r.get(0)).unwrap();
    assert!(created);
    assert_eq!(env.scalar("SELECT COUNT(*) FROM audit_logs"), before + 2);
    let last: String = env
        .conn
        .query_row(
            "SELECT action FROM audit_logs ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(last, "restore");
}

#[test]
fn c1_return_uses_refund_year_without_carrying_sales_forward() {
    let mut env = Env::new(true);
    let order = env.sale("2025-12-20");
    env.refund(order, "2026-01-15", 11000);
    let sim = env.sim();
    assert_eq!(sim["sales"]["returnsStandard"], 11000);
    assert_eq!(sim["sales"]["nationalReturnTax"], 780);
    assert_eq!(sim["sales"]["grossStandard"], 0);
    assert!(sim["warnings"]
        .as_array()
        .unwrap()
        .contains(&json!("returns_exceed_output_tax")));
    env.refund(order, "2025-12-25", 4400);
    assert_eq!(env.sim()["sales"]["returnsStandard"], 6600);
    env.profile("2026-01-01");
    assert_eq!(env.sim()["sales"]["returnsStandard"], 0);
}

#[test]
fn c1_zero_refund_keeps_partial_warning() {
    let mut env = Env::new(true);
    let order = env.sale("2026-01-01");
    env.conn
        .execute(
            "UPDATE orders SET refund_status='partial' WHERE id=?1",
            [order],
        )
        .unwrap();
    env.refund(order, "2026-01-15", 0);
    assert!(env.sim()["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str().unwrap().contains("部分返金")));
}

#[test]
fn c2_unchanged_unqualified_receipt_does_not_consume_a_number() {
    let mut env = Env::new(true);
    env.profile("2026-04-01");
    let buyer = env.post("/api/customers", json!({"displayName":"合成顧客"}));
    let product = env.post(
        "/api/products",
        json!({"sku":"S9","title":"合成商品","productType":"service","priceTaxIncluded":11000}),
    );
    let order = env.post(
        "/api/sales",
        json!({
            "orderNo": "S9-C2", "orderedAt": "2026-01-01", "channel": "direct",
            "subtotalTaxIncluded": 11000, "taxAmount": 1000, "customerId": buyer["id"],
            "items": [{"productId": product["id"], "quantity": 1, "unitPriceTaxIncluded": 11000}]
        }),
    )["id"]
        .as_i64()
        .unwrap();
    env.post(
        "/api/payments",
        json!({
            "orderId": order, "paidOn": "2026-01-02", "amount": 11000,
            "method": "bank_transfer", "feeAmount": 0, "withholdingApplied": 0
        }),
    );
    env.post(
        &format!("/api/print/receipt/{order}"),
        json!({"issuedOn":"2026-01-03","deliveryChannel":"paper"}),
    );
    let id = env.scalar(
        "SELECT id FROM issued_documents WHERE doc_type='receipt'
         AND json_extract(snapshot_json,'$.qualifiedInvoice.qualified')=0
         AND json_extract(snapshot_json,'$.qualifiedInvoice.registrationNo') IS NOT NULL",
    );
    let seq = "SELECT COALESCE(SUM(last_no),0) FROM document_sequences";
    let before = env.scalar(seq);
    let res = dispatch(
        &mut env.conn,
        &env.ctx,
        "POST",
        "/api/corrected-invoices",
        Some(
            json!({"originalDocumentId":id,"issuedOn":"2026-01-04","deliveryChannel":"paper","reason":"宛名訂正"}),
        ),
    );
    assert_eq!(res.status, 409);
    assert_eq!(res.body["error"], "corrected_invoice_no_change");
    assert_eq!(env.scalar(seq), before);
}
