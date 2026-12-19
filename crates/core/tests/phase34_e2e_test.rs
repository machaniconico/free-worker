use std::{fs, path::Path};

use free_worker_core::{
    db::{bootstrap, migrate, MIGRATION_COUNT},
    router::{dispatch, ApiResponse, RouterContext},
    services::{
        attachments::{ingest_attachment_file, AttachmentInput},
        backup::restore_backup_v2,
    },
    util::csv::parse_csv_raw,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;

struct Desk {
    ctx: RouterContext,
    conn: Connection,
}

impl Desk {
    fn open(dir: &TempDir, seed: bool) -> Self {
        let ctx = RouterContext {
            data_dir: dir.path().to_path_buf(),
            db_file: dir.path().join("app.db"),
        };
        let conn = bootstrap(&ctx.db_file, seed).unwrap();
        Self { ctx, conn }
    }

    fn request(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        status: u16,
    ) -> ApiResponse {
        let response = dispatch(&mut self.conn, &self.ctx, method, path, body);
        assert_eq!(
            response.status, status,
            "{method} {path}: {}",
            response.body
        );
        response
    }

    fn get(&mut self, path: &str) -> Value {
        self.request("GET", path, None, 200).body
    }

    fn create(&mut self, path: &str, body: Value) -> Value {
        self.request("POST", path, Some(body), 201).body
    }
}

fn id(value: &Value) -> i64 {
    value["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("Missing id: {value}"))
}

#[test]
fn phase34_offline_business_workflow() {
    let dir = TempDir::new().unwrap();
    let mut desk = Desk::open(&dir, true);

    let health = desk.get("/api/health");
    assert_eq!(health["migrations"], MIGRATION_COUNT);
    assert_eq!(health["offline"], true);
    let migrations = migrate(&mut desk.conn).unwrap();
    assert_eq!(migrations.already_at_version, MIGRATION_COUNT as usize);
    assert!(migrations.applied.is_empty());
    let packs = desk.get("/api/rule-packs");
    let mut active_years: Vec<_> = packs
        .as_array()
        .unwrap()
        .iter()
        .filter(|pack| pack["isActive"] == true)
        .map(|pack| pack["fiscalYear"].as_i64().unwrap())
        .collect();
    active_years.sort_unstable();
    assert_eq!(active_years, [2025, 2026, 2027]);
    let resolved = desk.get("/api/rule-packs/active?year=2026");
    assert_eq!(resolved["pack"]["packId"], "jp-sole-2026-v1");

    let calendar_route = "/api/tax-calendar/generate";
    let year = json!({"fiscalYear": 2026});
    let calendar = desk
        .request("POST", calendar_route, Some(year.clone()), 200)
        .body;
    assert_eq!(calendar["inserted"], 6);
    let items = calendar["items"].as_array().unwrap();
    assert_eq!(items.len(), 6);
    assert_eq!(items.first().unwrap()["dueDate"], "2026-07-31");
    assert_eq!(items.last().unwrap()["dueDate"], "2027-03-31");
    assert_eq!(items[4]["ruleKey"], "income_tax_return");
    assert_eq!(items[4]["dueDate"], "2027-03-15");
    assert_eq!(items[5]["ruleKey"], "consumption_tax_return");
    let repeated = desk.request("POST", calendar_route, Some(year), 200).body;
    assert_eq!(repeated["inserted"], 0);
    assert_eq!(repeated["unchanged"], 6);
    assert_eq!(repeated["items"], calendar["items"]);

    let profile = desk.create(
        "/api/profile",
        json!({
            "tradeName": "Synthetic Studio",
            "blueReturnEnabled": true,
            "taxationMethod": "general",
            "invoiceRegisteredOn": "2025-01-01",
            "basePeriodTaxableSales": 3000000
        }),
    );
    let customer = desk.create(
        "/api/customers",
        json!({"displayName": "Synthetic Customer"}),
    );
    let product = desk.create(
        "/api/products",
        json!({
            "sku": "SYN-PH34",
            "title": "Synthetic service",
            "productType": "other",
            "priceTaxIncluded": 110000
        }),
    );
    let quote = desk.create(
        "/api/quotes",
        json!({
            "quoteNo": "SYN-Q-2026",
            "customerId": id(&customer),
            "issuedAt": "2026-06-01",
            "items": [{"productId": id(&product), "quantity": 1, "unitPriceTaxIncluded": 110000}],
            "taxAmount": 10000
        }),
    );
    let quote_id = id(&quote);
    assert_eq!(quote["subtotalTaxIncluded"], 110000);
    let accepted = desk
        .request(
            "PATCH",
            &format!("/api/quotes/{quote_id}/status"),
            Some(json!({
                "status": "accepted"
            })),
            200,
        )
        .body;
    assert_eq!(accepted["status"], "accepted");
    let conversion = desk
        .request(
            "POST",
            &format!("/api/quotes/{quote_id}/convert"),
            None,
            200,
        )
        .body;
    let order_id = id(&conversion["order"]);
    assert_eq!(conversion["quote"]["status"], "converted");
    assert_eq!(conversion["order"]["customerId"], id(&customer));
    assert_eq!(conversion["order"]["subtotalTaxIncluded"], 110000);

    let receipt_route = format!("/api/print/receipt/{order_id}");
    let receipt_preview = format!("{receipt_route}?deliveryChannel=electronic&issuedOn=2026-06-11");
    assert_eq!(desk.get(&receipt_preview)["canIssueReceipt"], false);
    let payment = desk.create(
        "/api/payments",
        json!({
            "orderId": order_id,
            "paidOn": "2026-06-10",
            "amount": 99350,
            "feeAmount": 440,
            "withholdingApplied": 10210,
            "method": "bank_transfer"
        }),
    );
    assert_eq!(payment["amount"], 99350);
    assert_eq!(payment["feeAmount"], 440);
    assert_eq!(payment["withholdingApplied"], 10210);
    let fee = desk.get(&format!("/api/expenses/{}", payment["feeExpenseId"]));
    assert_eq!(fee["amountTaxIncluded"], 440);
    let order_route = format!("/api/sales/{order_id}");
    assert_eq!(desk.get(&order_route)["paymentStatus"], "paid");
    let settlement = desk.get(&format!("/api/payments?orderId={order_id}"));
    assert_eq!(settlement["summary"]["paidTotal"], 99350);
    assert_eq!(settlement["summary"]["settledTotal"], 110000);
    assert_eq!(settlement["summary"]["unpaidAmount"], 0);
    let preview = desk.get(&receipt_preview);
    assert_eq!(preview["canIssueReceipt"], true);
    assert_eq!(preview["receiptAmount"], 110000);
    assert_eq!(preview["stampDuty"]["required"], false);
    let receipt = desk.create(
        &receipt_route,
        json!({
            "deliveryChannel": "electronic", "issuedOn": "2026-06-11"
        }),
    );
    assert_eq!(receipt["issued"], true);
    assert_eq!(receipt["docNo"], "R-2026-000001");

    let source = dir.path().join("synthetic.pdf");
    let original_bytes = b"%PDF-1.4\nsynthetic Phase 3-4 evidence\n%%EOF";
    fs::write(&source, original_bytes).unwrap();
    let attachment = ingest_attachment_file(
        &mut desk.conn,
        &desk.ctx.data_dir,
        &source,
        AttachmentInput {
            transaction_date: "2026-06-30".into(),
            amount_tax_included: 8800,
            counterparty: "Synthetic ISP".into(),
            doc_category: Some("receipt".into()),
            label: Some("Synthetic expense receipt".into()),
        },
        "phase34-test",
    )
    .unwrap();
    let matches = desk.get("/api/attachments?from=2026-06-30&to=2026-06-30&minAmount=8800&maxAmount=8800&counterparty=Synthetic%20ISP");
    assert_eq!(matches.as_array().unwrap().len(), 1);
    assert_eq!(matches[0]["id"], attachment.id);
    assert_eq!(matches[0]["managed"], true);
    let verify_route = format!("/api/attachments/{}/verify", attachment.id);
    let stored = desk.ctx.data_dir.join(&attachment.file_path);
    assert_eq!(fs::read(&stored).unwrap(), original_bytes);
    assert_eq!(desk.get(&verify_route)["status"], "ok");
    fs::write(&stored, b"changed synthetic evidence").unwrap();
    assert_eq!(desk.get(&verify_route)["status"], "mismatch");
    fs::write(&stored, original_bytes).unwrap();
    assert_eq!(desk.get(&verify_route)["status"], "ok");

    let expense = desk.create(
        "/api/expenses",
        json!({
            "spentAt": "2026-06-30",
            "vendor": "Synthetic ISP",
            "category": "通信費",
            "amountTaxIncluded": 8800,
            "taxAmount": 800,
            "invoiceStatus": "qualified",
            "businessUseRatioBps": 6000,
            "paymentMethod": "bank_transfer"
        }),
    );
    assert_eq!(expense["deductibleAmountTaxIncluded"], 5280);
    let asset = desk.create(
        "/api/fixed-assets",
        json!({
            "assetCode": "SYN-ASSET-2026",
            "name": "Synthetic equipment",
            "category": "equipment",
            "assetKind": "tangible",
            "acquisitionDate": "2026-07-15",
            "inServiceDate": "2026-07-15",
            "method": "straight_line",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 10000
        }),
    );
    let depreciation = desk.get("/api/fixed-assets/depreciation?year=2026");
    let row = &depreciation["rows"][0];
    assert_eq!(row["assetId"], id(&asset));
    assert_eq!(row["months"], 6);
    assert_eq!(row["deductibleDepreciation"], 60000);
    assert_eq!(row["closingBookValue"], 420000);

    let vendor = desk.create(
        "/api/vendors",
        json!({
            "name": "Synthetic Contractor",
            "isIndividual": true,
            "withholdingRequired": true,
            "withholdingCategory": "professional_tokurei"
        }),
    );
    let subcontract = desk.create(
        "/api/subcontract-orders",
        json!({
            "orderNo": "SYN-SUB-2026",
            "vendorId": id(&vendor),
            "title": "Synthetic design",
            "orderedOn": "2026-01-01",
            "deliveredOn": "2026-01-01",
            "dueDate": "2026-03-03",
            "grossAmount": 100000,
            "withholdingTax": 9189,
            "obligationConfirmedOn": "2026-01-01",
            "reportableReward": 90000,
            "status": "paid",
            "paidOn": "2026-03-03"
        }),
    );
    let warnings = subcontract["warnings"].as_array().unwrap();
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| **warning == "payment_due_exceeds_60_days")
            .count(),
        1
    );
    let statement = desk.get("/api/subcontract-orders/shiharai-chosho?year=2026&basis=confirmed&asOf=2026-12-31&preparedOn=2026-12-31");
    assert_eq!(statement["rows"].as_array().unwrap().len(), 1);
    assert_eq!(statement["rows"][0]["vendorId"], id(&vendor));
    assert_eq!(statement["rows"][0]["subject"], true);
    assert_eq!(statement["rows"][0]["totalAmount"], 90000);
    assert_eq!(statement["rows"][0]["withholdingTax"], 9189);

    let reserve = desk.create(
        "/api/tax-reserve/snapshots",
        json!({
            "fiscalYear": 2026, "asOf": "2026-12-01", "priorAssessmentBasis": 0,
            "prepaymentPaid": 0, "kokuhoMode": "exempt_or_other", "consumptionTaxManual": 12000
        }),
    );
    let tax = &reserve["breakdown"]["exactFields"];
    assert_eq!(tax["incomeTaxPaymentDue"], 0);
    assert_eq!(reserve["estConsumptionTax"], 12000);
    assert_eq!(reserve["totalTaxReserveNeeded"], 12000);
    let comparison = desk.get("/api/tax-sim/invoice?year=2026&businessClass=1");
    assert_eq!(comparison["sales"]["grossStandard"], 110000);
    let general = comparison["general"]["totalTax"].as_i64().unwrap();
    let simplified = comparison["simplified"]["amount"]["totalTax"]
        .as_i64()
        .unwrap();
    assert!(general > simplified, "{comparison}");

    let account = desk.create(
        "/api/cashflow/accounts",
        json!({
            "name": "Synthetic bank", "accountType": "bank", "openingBalance": 200000,
            "balanceAsOf": "2026-12-01", "isActive": true
        }),
    );
    let schedule = desk.create(
        "/api/cashflow/schedules",
        json!({
            "cashAccountId": id(&account), "direction": "outflow", "category": "rent",
            "title": "Synthetic rent", "expectedDate": "2026-12-15",
            "amount": 8800, "recurrence": "once", "status": "planned"
        }),
    );
    let cashflow = desk.get("/api/cashflow/summary?from=2026-12&months=4&asOf=2026-12-01");
    assert_eq!(cashflow["cashOnHand"], 200000);
    assert_eq!(
        cashflow["taxReserveNeeded"],
        reserve["totalTaxReserveNeeded"]
    );
    assert_eq!(cashflow["taxReserveFiscalYear"], 2026);
    // December includes the planned rent and the subcontract's unremitted withholding.
    let december = &cashflow["months"][0];
    assert_eq!(december["month"], "2026-12");
    assert_eq!(december["outflow"], 17989);
    assert_eq!(december["closingBalance"], 182011, "{cashflow}");
    let march = &cashflow["months"][3];
    assert_eq!(march["month"], "2027-03");
    assert_eq!(march["outflow"], 12000);
    assert_eq!(march["closingBalance"], 170011);
    let forecast = cashflow["entries"].as_array().unwrap();
    assert!(
        forecast.iter().any(|entry| {
            entry["source"] == "tax_calendar"
                && entry["referenceId"] == items[5]["id"]
                && entry["amount"] == 12000
                && entry["expectedDate"] == "2027-03-31"
        }),
        "{forecast:?}"
    );

    assert_accounting_csv(&mut desk);

    assert_optional_payroll(&mut desk, &profile);

    let passphrase = "synthetic-phase34-passphrase";
    let backup = desk.create(
        "/api/backup",
        json!({"passphrase": passphrase, "kind": "manual"}),
    );
    assert_eq!(backup["encrypted"], true);
    assert_eq!(backup["attachmentCount"], 1);
    let file = Path::new(backup["filePath"].as_str().unwrap());
    assert!(fs::read(file).unwrap().starts_with(b"FWBKP002"));
    let restore_test = desk
        .request(
            "POST",
            "/api/backup/restore-test",
            Some(json!({
                "filePath": file, "passphrase": passphrase
            })),
            200,
        )
        .body;
    assert_eq!(restore_test["success"], true, "{restore_test}");
    assert_eq!(restore_test["integrityCheck"], "ok");
    assert_eq!(restore_test["restoredRowCounts"]["orders"], 1);
    assert_eq!(restore_test["restoredRowCounts"]["attachment_files"], 1);

    let target = TempDir::new().unwrap();
    let target_db = target.path().join("app.db");
    assert_ne!(target_db, desk.ctx.db_file);
    restore_backup_v2(file, passphrase, &target_db).unwrap();
    let mut restored = Desk::open(&target, false);
    let customers = desk.get("/api/customers");
    assert_eq!(customers.as_array().unwrap().len(), 1);
    assert_eq!(restored.get("/api/customers"), customers);
    assert_eq!(
        restored.get(&order_route)["subtotalTaxIncluded"],
        desk.get(&order_route)["subtotalTaxIncluded"]
    );
    assert_eq!(
        fs::read(target.path().join(&attachment.file_path)).unwrap(),
        original_bytes
    );
    assert_eq!(restored.get(&verify_route)["status"], "ok");

    let sale_summary = "/api/sales/summary?month=2026-06";
    let original_sales = desk.get(sale_summary);
    assert_eq!(
        original_sales[0]["salesTaxIncluded"], 110000,
        "{original_sales}"
    );
    assert_eq!(restored.get(sale_summary), original_sales);

    let audit = assert_workflow_audit(&mut desk, &mut restored, quote_id, order_id, id(&backup));
    let stages = [
        ("tax_calendar", "generate", 2026),
        ("quote", "convert", quote_id),
        ("payment_record", "create", id(&payment)),
        ("attachment", "create", attachment.id),
        ("expense", "create", id(&expense)),
        ("fixed_assets", "create", id(&asset)),
        ("subcontractor_orders", "create", id(&subcontract)),
        ("tax_reserve_snapshot", "create", id(&reserve)),
        ("cashflow_schedules", "create", id(&schedule)),
        ("backup", "create", id(&backup)),
    ];
    let stage_ids: Vec<_> = stages
        .into_iter()
        .map(|(entity, action, entity_id)| {
            id(find_audit(&audit, entity, action, &entity_id.to_string()))
        })
        .collect();
    assert!(stage_ids.windows(2).all(|pair| pair[0] < pair[1]));
}

fn assert_optional_payroll(desk: &mut Desk, profile: &Value) {
    let slip_route = "/api/salary-withholding-slips";
    let worker_route = "/api/payroll-workers";
    let slip =
        json!({"fiscalYear": 2026, "employerName": "Synthetic Employer", "grossSalary": 1000000});
    let worker = json!({
        "name": "Synthetic Family Worker", "workerType": "blue_family", "hiredOn": "2026-01-01",
        "blueFamilyNotificationFiledOn": "2026-02-01", "blueFamilyEligibilityConfirmed": true
    });
    assert_eq!(profile["sideJobEnabled"], false);
    assert_eq!(profile["payrollEnabled"], false);
    for (route, body) in [(slip_route, &slip), (worker_route, &worker)] {
        assert_eq!(desk.get(route), json!([]));
        desk.request("POST", route, Some(body.clone()), 409);
    }
    let profile_route = format!("/api/profile/{}", id(profile));
    let updated = desk
        .request(
            "PUT",
            &profile_route,
            Some(json!({
                "sideJobEnabled": true, "payrollEnabled": true
            })),
            200,
        )
        .body;
    assert_eq!(updated["sideJobEnabled"], true);
    assert_eq!(updated["payrollEnabled"], true);
    let slip = desk.create(slip_route, slip);
    assert_eq!(slip["grossSalary"], 1000000);
    let worker = desk.create(worker_route, worker);
    let payroll_payment = desk.create(
        "/api/payroll-payments",
        json!({
            "workerId": id(&worker), "fiscalYear": 2026,
            "paidOn": "2026-12-25", "payMonth": "2026-12", "grossPay": 100000
        }),
    );
    assert_eq!(payroll_payment["grossPay"], 100000);
    let summary_route = "/api/sidejob-payroll/summary?year=2026&asOf=2026-12-31";
    let reserve_route = "/api/tax-reserve/estimate?year=2026&asOf=2026-12-31&kokuhoMode=exempt_or_other&consumptionTaxManual=12000";
    let summary = desk.get(summary_route);
    assert_eq!(summary["salaryGross"], 1000000);
    assert_eq!(summary["salaryIncome"], 260000);
    assert_eq!(summary["eligibleFamilySalary"], 100000);
    assert_eq!(summary["payrollPaidGross"], 100000);
    let enabled_reserve = desk.get(reserve_route);
    assert_eq!(enabled_reserve["exactFields"]["salaryIncome"], 260000);
    assert_eq!(enabled_reserve["exactFields"]["senjushaSalary"], 100000);

    desk.request(
        "PUT",
        &profile_route,
        Some(json!({
            "sideJobEnabled": false, "payrollEnabled": false
        })),
        200,
    );
    let payments_route = "/api/payroll-payments";
    for route in [slip_route, worker_route, payments_route] {
        assert_eq!(desk.get(route), json!([]));
    }
    let disabled_summary = desk.get(summary_route);
    assert_eq!(disabled_summary["salaryGross"], 0);
    assert_eq!(disabled_summary["eligibleFamilySalary"], 0);
    let disabled_reserve = desk.get(reserve_route);
    assert_eq!(disabled_reserve["exactFields"]["salaryIncome"], 0);
    assert_eq!(disabled_reserve["exactFields"]["senjushaSalary"], 0);
    assert_eq!(
        disabled_reserve["exactFields"]["profitBeforeBlue"]
            .as_i64()
            .unwrap()
            - enabled_reserve["exactFields"]["profitBeforeBlue"]
                .as_i64()
                .unwrap(),
        100000
    );

    desk.request(
        "PUT",
        &profile_route,
        Some(json!({
            "sideJobEnabled": true, "payrollEnabled": true
        })),
        200,
    );
    for (route, record) in [
        (slip_route, slip),
        (worker_route, worker),
        (payments_route, payroll_payment),
    ] {
        assert_eq!(desk.get(route), json!([record]), "{route}");
    }
    assert_eq!(desk.get(reserve_route), enabled_reserve);
}

fn assert_accounting_csv(desk: &mut Desk) {
    let formats = [
        ("freee", 17, Some("[表題行],日付,伝票番号,決算整理仕訳,借方勘定科目,借方補助科目,借方取引先,借方税区分,借方金額,借方税額,貸方勘定科目,貸方補助科目,貸方取引先,貸方税区分,貸方金額,貸方税額,摘要"), 8, 14),
        ("mf_cloud", 19, Some("取引No,取引日,借方勘定科目,借方補助科目,借方部門,借方取引先,借方税区分,借方インボイス,借方金額(円),借方税額,貸方勘定科目,貸方補助科目,貸方部門,貸方取引先,貸方税区分,貸方インボイス,貸方金額(円),貸方税額,摘要"), 8, 16),
        ("yayoi", 25, None, 8, 14),
    ];
    for (format, width, header, debit, credit) in formats {
        let path = format!("/api/accounting-export?year=2026&format={format}");
        let preview = desk.get(&path);
        let response = desk.request("GET", &format!("{path}&download=true"), None, 200);
        assert_eq!(response.content_type, "text/csv; charset=utf-8");
        let csv = response
            .body
            .as_str()
            .unwrap()
            .strip_prefix('\u{feff}')
            .unwrap();
        let records = parse_csv_raw(csv);
        assert!(
            records.iter().all(|record| record.len() == width),
            "{format}"
        );
        let detail = match header {
            Some(header) => {
                assert_eq!(records[0].join(","), header);
                &records[1..]
            }
            None => {
                assert_eq!(records[0][0], "2110", "Yayoi starts with a detail record");
                &records[..]
            }
        };
        assert_eq!(detail.len(), 9, "{format}: {records:?}");
        assert_eq!(json!(detail), preview["rows"], "{format}");
        let total = |column: usize| -> i64 {
            detail
                .iter()
                .map(|row| {
                    if row[column].is_empty() {
                        0
                    } else {
                        row[column].parse::<i64>().unwrap()
                    }
                })
                .sum()
        };
        assert_eq!(
            preview["totals"],
            json!({"debit": 388800, "credit": 388800}),
            "{format}"
        );
        assert_eq!((total(debit), total(credit)), (388800, 388800), "{format}");
    }
}

fn find_audit<'a>(entries: &'a [Value], entity: &str, action: &str, entity_id: &str) -> &'a Value {
    entries
        .iter()
        .rev()
        .find(|entry| {
            entry["entityType"] == entity
                && entry["entityId"] == entity_id
                && entry["action"] == action
        })
        .unwrap_or_else(|| panic!("Missing {action} audit for {entity} {entity_id}"))
}

fn assert_workflow_audit(
    desk: &mut Desk,
    restored: &mut Desk,
    quote_id: i64,
    order_id: i64,
    backup_id: i64,
) -> Vec<Value> {
    let Value::Array(entries) = desk.get("/api/audit") else {
        panic!("Expected an array of audit records");
    };
    assert!(entries.len() >= 12);
    assert!(entries.windows(2).all(|pair| id(&pair[0]) > id(&pair[1])));
    let quote_id = quote_id.to_string();
    let created = find_audit(&entries, "quote", "create", &quote_id);
    let accepted = find_audit(&entries, "quote", "update", &quote_id);
    let converted = find_audit(&entries, "quote", "convert", &quote_id);
    let snapshot = |entry: &Value, field: &str| -> Value {
        serde_json::from_str(entry[field].as_str().unwrap()).unwrap()
    };
    assert!(id(created) < id(accepted) && id(accepted) < id(converted));
    assert_eq!(created["beforeJson"], Value::Null);
    assert_eq!(
        snapshot(created, "afterJson"),
        snapshot(accepted, "beforeJson")
    );
    assert_eq!(snapshot(accepted, "afterJson")["status"], "accepted");
    assert_eq!(snapshot(converted, "afterJson")["order_id"], order_id);

    let order_id = order_id.to_string();
    let order_created = find_audit(&entries, "order", "create", &order_id);
    let order_settled = find_audit(&entries, "order", "update", &order_id);
    assert!(id(order_created) < id(converted) && id(converted) < id(order_settled));
    let order_after_create = snapshot(order_created, "afterJson");
    let before_settlement = snapshot(order_settled, "beforeJson");
    let after_settlement = snapshot(order_settled, "afterJson");
    for field in ["id", "subtotalTaxIncluded", "refundStatus", "paymentStatus"] {
        assert_eq!(
            order_after_create[field], before_settlement[field],
            "{field}"
        );
    }
    assert_eq!(before_settlement["paymentStatus"], "pending");
    assert_eq!(after_settlement["paymentStatus"], "paid");
    assert_eq!(after_settlement["subtotalTaxIncluded"], 110000);

    let backup_id = backup_id.to_string();
    let backup = entries
        .iter()
        .find(|entry| {
            entry["entityType"] == "backup"
                && entry["action"] == "create"
                && entry["entityId"] == backup_id
        })
        .unwrap();
    let restore_test = entries
        .iter()
        .find(|entry| {
            entry["entityType"] == "backup_restore_test" && entry["action"] == "restore_test"
        })
        .unwrap();
    assert!(id(converted) < id(backup) && id(backup) < id(restore_test));
    assert_eq!(snapshot(backup, "afterJson")["attachmentCount"], 1);
    assert_eq!(snapshot(restore_test, "afterJson")["success"], true);

    let audit_restored = restored.get("/api/audit");
    let restored_entries = audit_restored.as_array().unwrap();
    let restored_event = restored_entries
        .iter()
        .find(|entry| entry["entityType"] == "backup" && entry["action"] == "restore")
        .unwrap();
    assert_eq!(snapshot(restored_event, "afterJson")["formatVersion"], 2);
    let original_before_backup: Vec<_> = entries
        .iter()
        .filter(|entry| id(entry) < id(backup))
        .collect();
    let restored_before_backup: Vec<_> = restored_entries
        .iter()
        .filter(|entry| id(entry) < id(backup))
        .collect();
    assert_eq!(restored_before_backup, original_before_backup);
    entries
}

#[test]
fn phase34_tauri_connection_and_capability_allowlists() {
    let config: Value =
        serde_json::from_str(include_str!("../../../src-tauri/tauri.conf.json")).unwrap();
    assert_eq!(config["build"]["devUrl"], "http://127.0.0.1:5173");
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let directives: Vec<_> = csp
        .split(';')
        .map(str::split_whitespace)
        .map(|tokens| tokens.collect::<Vec<_>>())
        .filter(|tokens| tokens.first() == Some(&"connect-src"))
        .collect();
    assert_eq!(
        directives,
        [vec![
            "connect-src",
            "'self'",
            "ipc:",
            "http://ipc.localhost"
        ]]
    );

    let capability: Value =
        serde_json::from_str(include_str!("../../../src-tauri/capabilities/default.json")).unwrap();
    assert_eq!(capability["identifier"], "default");
    assert_eq!(capability["windows"], json!(["main"]));
    assert_eq!(
        capability["permissions"],
        json!(["core:default", "dialog:default", "notification:default"])
    );
}
