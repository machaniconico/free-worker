use free_worker_core::{
    db::bootstrap,
    router::{dispatch, RouterContext},
};
use serde_json::{json, Value};
use tempfile::TempDir;

macro_rules! setup {
    () => {{
        let dir = TempDir::new().unwrap();
        let ctx = RouterContext {
            data_dir: dir.path().to_path_buf(),
            db_file: dir.path().join("app.db"),
        };
        let conn = bootstrap(&ctx.db_file, true).unwrap();
        (dir, ctx, conn)
    }};
}

// ---- compact fixture helpers ----

fn merge(mut base: Value, overrides: Value) -> Value {
    if let (Value::Object(base_map), Value::Object(over_map)) = (&mut base, overrides) {
        for (k, v) in over_map {
            base_map.insert(k, v);
        }
    }
    base
}

fn default_asset_body() -> Value {
    json!({
        "assetCode": "A-0001",
        "name": "ノートPC",
        "category": "equipment",
        "assetKind": "tangible",
        "acquisitionDate": "2026-07-15",
        "inServiceDate": "2026-07-15",
        "method": "straight_line",
        "costTaxIncluded": 480000,
        "usefulLifeYears": 4,
        "businessUseRatioBps": 10000,
        "depreciableAssetTaxFlag": true
    })
}

fn asset_body(overrides: Value) -> Value {
    merge(default_asset_body(), overrides)
}

fn post(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let resp = dispatch(conn, ctx, "POST", path, Some(body));
    (resp.status, resp.body)
}

fn get(conn: &mut rusqlite::Connection, ctx: &RouterContext, path: &str) -> (u16, Value) {
    let resp = dispatch(conn, ctx, "GET", path, None);
    (resp.status, resp.body)
}

fn put(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let resp = dispatch(conn, ctx, "PUT", path, Some(body));
    (resp.status, resp.body)
}

fn delete(conn: &mut rusqlite::Connection, ctx: &RouterContext, path: &str) -> (u16, Value) {
    let resp = dispatch(conn, ctx, "DELETE", path, None);
    (resp.status, resp.body)
}

fn id_of(body: &Value) -> i64 {
    body["id"]
        .as_i64()
        .expect("response body must contain integer id")
}

fn create_profile(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    blue_return_enabled: bool,
    business_start_date: Option<&str>,
) -> (u16, Value) {
    let mut body = json!({
        "tradeName": "テスト商店",
        "blueReturnEnabled": blue_return_enabled
    });
    if let Some(d) = business_start_date {
        body["businessStartDate"] = json!(d);
    }
    post(conn, ctx, "/api/profile", body)
}

fn create_expense(
    conn: &mut rusqlite::Connection,
    ctx: &RouterContext,
    spent_at: &str,
    amount_tax_included: i64,
    business_use_ratio_bps: i64,
) -> (u16, Value) {
    post(
        conn,
        ctx,
        "/api/expenses",
        json!({
            "spentAt": spent_at,
            "category": "equipment",
            "amountTaxIncluded": amount_tax_included,
            "businessUseRatioBps": business_use_ratio_bps
        }),
    )
}

fn find_row<'a>(rows: &'a Value, asset_id: i64) -> Option<&'a Value> {
    rows.as_array()?
        .iter()
        .find(|r| r["assetId"].as_i64() == Some(asset_id))
}

// ---- tests ----

#[test]
fn fixed_assets_create_get_update_delete_lifecycle() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = post(&mut conn, &ctx, "/api/fixed-assets", default_asset_body());
    assert_eq!(status, 201);
    let id = id_of(&body);

    let (status, body) = get(&mut conn, &ctx, &format!("/api/fixed-assets/{}", id));
    assert_eq!(status, 200);
    assert_eq!(body["assetCode"], json!("A-0001"));
    assert_eq!(body["costTaxIncluded"], json!(480000));

    let updated = asset_body(json!({ "name": "ノートPC(更新)" }));
    let (status, body) = put(
        &mut conn,
        &ctx,
        &format!("/api/fixed-assets/{}", id),
        updated,
    );
    assert_eq!(status, 200);
    assert_eq!(body["name"], json!("ノートPC(更新)"));

    let (status, _) = delete(&mut conn, &ctx, &format!("/api/fixed-assets/{}", id));
    assert_eq!(status, 204);

    let (status, _) = get(&mut conn, &ctx, &format!("/api/fixed-assets/{}", id));
    assert_eq!(status, 404);
}

#[test]
fn fixed_assets_list_returns_array() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({ "assetCode": "A-0001" })),
    );
    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({ "assetCode": "A-0002" })),
    );

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets");
    assert_eq!(status, 200);
    let arr = body.as_array().expect("expected array");
    assert!(arr.len() >= 2);
}

#[test]
fn fixed_assets_invalid_method_and_negative_cost_rejected_400() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({ "method": "not_a_real_method" })),
    );
    assert_eq!(status, 400);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({ "costTaxIncluded": -1000 })),
    );
    assert_eq!(status, 400);
}

#[test]
fn fixed_assets_blue_small_asset_amount_and_rule_year_boundaries() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    // FY2025 rule (acquisition in March 2026) caps blue_small_asset below 350,000
    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-01",
            "method": "blue_small_asset",
            "costTaxIncluded": 350000,
            "acquisitionDate": "2026-03-31",
            "inServiceDate": "2026-03-31"
        })),
    );
    assert_eq!(status, 400);

    // FY2026 rule (acquisition April 2026 onward) allows 350,000
    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-02",
            "method": "blue_small_asset",
            "costTaxIncluded": 350000,
            "acquisitionDate": "2026-04-01",
            "inServiceDate": "2026-04-01"
        })),
    );
    assert_eq!(status, 201);

    // 400,000 is above both FY2025 and FY2026 caps, always invalid
    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-03",
            "method": "blue_small_asset",
            "costTaxIncluded": 400000,
            "acquisitionDate": "2026-03-31",
            "inServiceDate": "2026-03-31"
        })),
    );
    assert_eq!(status, 400);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-04",
            "method": "blue_small_asset",
            "costTaxIncluded": 400000,
            "acquisitionDate": "2026-04-05",
            "inServiceDate": "2026-04-05"
        })),
    );
    assert_eq!(status, 400);
}

#[test]
fn fixed_assets_blue_small_asset_sunset_date_boundary() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-SUNSET-01",
            "method": "blue_small_asset",
            "costTaxIncluded": 300000,
            "acquisitionDate": "2029-03-31",
            "inServiceDate": "2029-03-31"
        })),
    );
    assert_eq!(status, 201);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-SUNSET-02",
            "method": "blue_small_asset",
            "costTaxIncluded": 300000,
            "acquisitionDate": "2029-04-01",
            "inServiceDate": "2029-04-01"
        })),
    );
    assert_eq!(status, 400);
}

#[test]
fn fixed_assets_blue_small_asset_requires_blue_return_enabled() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, false, None);

    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-NOBLUE",
            "method": "blue_small_asset",
            "costTaxIncluded": 300000,
            "acquisitionDate": "2026-04-10",
            "inServiceDate": "2026-04-10"
        })),
    );
    assert_eq!(status, 400);
}

#[test]
fn fixed_assets_blue_small_asset_annual_cap_prorated_409() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, Some("2026-08-01"));

    for i in 0..4 {
        let (status, _) = post(
            &mut conn,
            &ctx,
            "/api/fixed-assets",
            asset_body(json!({
                "assetCode": format!("BLU-CAP-{}", i),
                "method": "blue_small_asset",
                "costTaxIncluded": 300000,
                "acquisitionDate": "2026-08-10",
                "inServiceDate": "2026-08-10"
            })),
        );
        assert_eq!(status, 201);
    }

    // 5th asset pushes cumulative total to 1,500,000, over the prorated 1,250,000 cap
    let (status, _) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLU-CAP-OVER",
            "method": "blue_small_asset",
            "costTaxIncluded": 300000,
            "acquisitionDate": "2026-08-10",
            "inServiceDate": "2026-08-10"
        })),
    );
    assert_eq!(status, 409);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2026");
    assert_eq!(status, 200);
    assert_eq!(body["blueSmallAssetAnnualCap"], json!(1250000));
    assert_eq!(body["blueSmallAssetUsed"], json!(1200000));
}

#[test]
fn fixed_assets_straight_line_depreciation_schedule_across_years() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "SL-01",
            "method": "straight_line",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 7000,
            "acquisitionDate": "2026-07-15",
            "inServiceDate": "2026-07-15"
        })),
    );
    assert_eq!(status, 201);
    let id_disposed = id_of(&body);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2026");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id_disposed).expect("row for 2026");
    assert_eq!(row["rawDepreciation"], json!(60000));
    assert_eq!(row["deductibleDepreciation"], json!(42000));
    assert_eq!(row["openingBookValue"], json!(480000));
    assert_eq!(row["closingBookValue"], json!(420000));
    assert_eq!(row["rateBps"], json!(2500));
    assert_eq!(row["months"], json!(6));

    let disposed_body = asset_body(json!({
        "assetCode": "SL-01",
        "method": "straight_line",
        "costTaxIncluded": 480000,
        "usefulLifeYears": 4,
        "businessUseRatioBps": 7000,
        "acquisitionDate": "2026-07-15",
        "inServiceDate": "2026-07-15",
        "disposedDate": "2027-03-31"
    }));
    let (status, _) = put(
        &mut conn,
        &ctx,
        &format!("/api/fixed-assets/{}", id_disposed),
        disposed_body,
    );
    assert_eq!(status, 200);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2027");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id_disposed).expect("row for 2027 disposal");
    assert_eq!(row["rawDepreciation"], json!(30000));
    assert_eq!(row["months"], json!(3));

    // separate, never-disposed asset to check the 1-yen residual floor
    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "SL-02",
            "method": "straight_line",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 10000,
            "acquisitionDate": "2026-07-15",
            "inServiceDate": "2026-07-15"
        })),
    );
    assert_eq!(status, 201);
    let id_residual = id_of(&body);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2030");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id_residual).expect("row for 2030");
    assert_eq!(row["rawDepreciation"], json!(59999));
    assert_eq!(row["closingBookValue"], json!(1));

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2031");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id_residual).expect("row for 2031");
    assert_eq!(row["rawDepreciation"], json!(0));
    assert_eq!(row["closingBookValue"], json!(1));
}

#[test]
fn fixed_assets_lump_sum_3y_equal_thirds_with_remainder() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "LUMP-01",
            "method": "lump_sum_3y",
            "costTaxIncluded": 160000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 10000,
            "acquisitionDate": "2026-05-01",
            "inServiceDate": "2026-05-01"
        })),
    );
    assert_eq!(status, 201);
    let id = id_of(&body);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2026");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id).expect("row for 2026");
    assert_eq!(row["rawDepreciation"], json!(53333));

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2027");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id).expect("row for 2027");
    assert_eq!(row["rawDepreciation"], json!(53333));

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2028");
    assert_eq!(status, 200);
    let row = find_row(&body["rows"], id).expect("row for 2028");
    assert_eq!(row["rawDepreciation"], json!(53334));
}

#[test]
fn fixed_assets_depreciable_tax_assessment_rules() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-INCLUDED",
            "assetKind": "tangible",
            "method": "straight_line",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 10000,
            "acquisitionDate": "2025-06-01",
            "inServiceDate": "2025-06-01",
            "depreciableAssetTaxFlag": true
        })),
    );
    assert_eq!(status, 201);
    let included_id = id_of(&body);

    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-SOFTWARE",
            "assetKind": "software",
            "method": "straight_line",
            "acquisitionDate": "2025-06-01",
            "inServiceDate": "2025-06-01"
        })),
    );
    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-VEHICLE",
            "assetKind": "vehicle",
            "method": "straight_line",
            "acquisitionDate": "2025-06-01",
            "inServiceDate": "2025-06-01"
        })),
    );
    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-LUMP",
            "assetKind": "tangible",
            "method": "lump_sum_3y",
            "acquisitionDate": "2025-06-01",
            "inServiceDate": "2025-06-01"
        })),
    );
    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-DISPOSED",
            "assetKind": "tangible",
            "method": "straight_line",
            "acquisitionDate": "2024-06-01",
            "inServiceDate": "2024-06-01",
            "disposedDate": "2025-12-31"
        })),
    );
    post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "TAX-TOO-NEW",
            "assetKind": "tangible",
            "method": "straight_line",
            "acquisitionDate": "2026-01-02",
            "inServiceDate": "2026-01-02"
        })),
    );

    let (status, body) = get(
        &mut conn,
        &ctx,
        "/api/fixed-assets/depreciable-tax?year=2026",
    );
    assert_eq!(status, 200);
    let rows = body["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["assetId"], json!(included_id));
    assert_eq!(rows[0]["estimatedAssessedValue"], json!(374880));
    assert_eq!(body["exemptionThresholdYen"], json!(1500000));
}

#[test]
fn fixed_assets_tax_reserve_depreciation_integration() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = create_expense(&mut conn, &ctx, "2026-07-15", 480000, 10000);
    assert_eq!(status, 201);
    let expense_id = id_of(&body);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "RESERVE-01",
            "method": "straight_line",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "businessUseRatioBps": 10000,
            "acquisitionDate": "2026-07-15",
            "inServiceDate": "2026-07-15",
            "expenseId": expense_id
        })),
    );
    assert_eq!(status, 201, "{body}");

    let (status, body) = get(&mut conn, &ctx, "/api/tax-reserve/estimate?year=2026");
    assert_eq!(status, 200);
    assert_eq!(body["exactFields"]["depreciationTotal"], json!(60000));
    assert_eq!(body["exactFields"]["projectedExpenses"], json!(0));
    assert_eq!(body["exactFields"]["profitBeforeBlue"], json!(-60000));

    let (status, body) = get(
        &mut conn,
        &ctx,
        "/api/tax-reserve/estimate?year=2026&depreciationTotal=50000",
    );
    assert_eq!(status, 200);
    assert_eq!(body["exactFields"]["depreciationTotal"], json!(50000));
    assert_eq!(body["exactFields"]["profitBeforeBlue"], json!(-50000));
}

#[test]
fn fixed_assets_local_tax_prior_year_acquisition_listed_with_half_year_rate() {
    let (_dir, ctx, mut conn) = setup!();

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "LT-PRIOR-01",
            "assetKind": "tangible",
            "acquisitionDate": "2025-12-20",
            "inServiceDate": "2026-01-05",
            "costTaxIncluded": 480000,
            "usefulLifeYears": 4,
            "depreciableAssetTaxFlag": true
        })),
    );
    assert_eq!(status, 201, "{body}");
    let asset_id = id_of(&body);

    let (status, body) = get(
        &mut conn,
        &ctx,
        "/api/fixed-assets/depreciable-tax?year=2026",
    );
    assert_eq!(status, 200, "{body}");
    let row = find_row(&body["rows"], asset_id).expect("municipal assessment row");
    // 480000 × (1 − 0.438 / 2) = 374880(前年取得・半年償却率)
    assert_eq!(row["estimatedAssessedValue"], json!(374880));
}

#[test]
fn fixed_assets_blue_small_asset_threshold_by_acquisition_cap_by_use_year() {
    let (_dir, ctx, mut conn) = setup!();
    create_profile(&mut conn, &ctx, true, None);

    let (status, body) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "BLUE-SMALL-01",
            "method": "blue_small_asset",
            "acquisitionDate": "2029-03-31",
            "inServiceDate": "2030-01-01",
            "costTaxIncluded": 350000
        })),
    );
    assert_eq!(status, 201, "{body}");
    let asset_id = id_of(&body);

    let (status, body) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2030");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["projected"], json!(true));
    let row = find_row(&body["rows"], asset_id).expect("depreciation row");
    assert_eq!(row["rawDepreciation"], json!(350000));
    assert_eq!(body["blueSmallAssetAnnualCap"], json!(3000000));
    assert_eq!(body["blueSmallAssetUsed"], json!(350000));
}

#[test]
fn fixed_assets_concurrent_creates_share_december_cap() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, body) = create_profile(&mut conn, &ctx, true, Some("2026-12-01"));
    assert_eq!(status, 201, "{body}");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers = ["RACE-A", "RACE-B"].map(|code| {
        let ctx = ctx.clone();
        let barrier = barrier.clone();
        let mut writer = free_worker_core::db::open_db(&ctx.db_file).unwrap();
        std::thread::spawn(move || {
            barrier.wait();
            post(
                &mut writer,
                &ctx,
                "/api/fixed-assets",
                asset_body(json!({
                    "assetCode": code, "method": "blue_small_asset", "costTaxIncluded": 150000,
                    "acquisitionDate": "2026-12-01", "inServiceDate": "2026-12-01"
                })),
            )
        })
    });
    let mut results = workers.map(|worker| worker.join().unwrap());
    results.sort_by_key(|(status, _)| *status);
    assert_eq!(results[0].0, 201, "{results:?}");
    assert_eq!(results[1].0, 409, "{results:?}");
    assert_eq!(results[1].1["error"], json!("asset_annual_cap_exceeded"));
    let (status, schedule) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2026");
    assert_eq!(status, 200, "{schedule}");
    assert_eq!(schedule["blueSmallAssetAnnualCap"], json!(250000));
    assert_eq!(schedule["blueSmallAssetUsed"], json!(150000));
    assert_eq!(schedule["rows"].as_array().unwrap().len(), 1);
}

#[test]
fn fixed_assets_updates_and_deletes_persist_preimages() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, created) = post(&mut conn, &ctx, "/api/fixed-assets", default_asset_body());
    assert_eq!(status, 201, "{created}");
    let id = id_of(&created);
    let path = format!("/api/fixed-assets/{id}");
    let (status, updated) = put(&mut conn, &ctx, &path, json!({"name": "監査テスト更新"}));
    assert_eq!(status, 200, "{updated}");
    assert_eq!(delete(&mut conn, &ctx, &path).0, 204);
    drop(conn);
    let conn = free_worker_core::db::open_db(&ctx.db_file).unwrap();
    let decode = |raw: Option<String>| raw.map(|v| serde_json::from_str::<Value>(&v).unwrap());
    let mut stmt = conn
        .prepare(
            "SELECT action, before_json, after_json FROM audit_logs
        WHERE entity_type = ?1 AND entity_id = ?2 ORDER BY id",
        )
        .unwrap();
    let audits = stmt
        .query_map(rusqlite::params!["fixed_assets", id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                decode(row.get(1)?),
                decode(row.get(2)?),
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        audits,
        vec![
            ("create".into(), None, Some(created.clone())),
            (
                "update".into(),
                Some(created.clone()),
                Some(updated.clone())
            ),
            ("delete".into(), Some(updated.clone()), None),
        ]
    );
    let mut stmt = conn
        .prepare(
            "SELECT s.value FROM audit_logs a JOIN app_settings s ON s.key = a.entity_id
        WHERE a.entity_type = ?1 AND s.key LIKE ?2 ORDER BY a.id",
        )
        .unwrap();
    let backups = stmt
        .query_map(
            rusqlite::params!["row_backup", format!("row_backup:fixed_assets:{id}:%")],
            |row| Ok(decode(Some(row.get(0)?)).unwrap()),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(backups, vec![created, updated]);
}

#[test]
fn fixed_assets_municipal_exemption_threshold_changes_in_2027() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, asset) = post(
        &mut conn,
        &ctx,
        "/api/fixed-assets",
        asset_body(json!({
            "assetCode": "MUNI-2027", "acquisitionDate": "2026-06-01",
            "inServiceDate": "2026-06-01", "costTaxIncluded": 2100000,
            "usefulLifeYears": 4
        })),
    );
    assert_eq!(status, 201, "{asset}");
    let (status, tax) = get(
        &mut conn,
        &ctx,
        "/api/fixed-assets/depreciable-tax?year=2027",
    );
    assert_eq!(status, 200, "{tax}");
    let row = find_row(&tax["rows"], id_of(&asset)).expect("municipal assessment row");
    assert_eq!(row["estimatedAssessedValue"], json!(1640100));
    assert_eq!(tax["estimatedAssessedTotal"], json!(1640100));
    assert_eq!(tax["exemptionThresholdYen"], json!(1800000));
    assert_eq!(tax["belowExemptionEstimate"], json!(true));
}

#[test]
fn fixed_assets_same_year_disposal_rounds_calendar_duration_once() {
    let (_dir, ctx, mut conn) = setup!();
    let cases = [
        ("SHORT-CROSS-MONTH", "2026-01-31", "2026-02-01", 1),
        ("EXACT-MONTH", "2026-01-15", "2026-02-14", 1),
        ("MONTH-PLUS-DAY", "2026-01-15", "2026-02-15", 2),
    ];
    let expected = cases.map(|(code, service, disposal, months)| {
        let (status, asset) = post(
            &mut conn,
            &ctx,
            "/api/fixed-assets",
            asset_body(json!({
                "assetCode": code, "acquisitionDate": service, "inServiceDate": service,
                "disposedDate": disposal, "costTaxIncluded": 480000, "usefulLifeYears": 4
            })),
        );
        assert_eq!(status, 201, "{asset}");
        (id_of(&asset), months)
    });
    let (status, schedule) = get(&mut conn, &ctx, "/api/fixed-assets/depreciation?year=2026");
    assert_eq!(status, 200, "{schedule}");
    for (id, months) in expected {
        let row = find_row(&schedule["rows"], id).expect("depreciation row");
        assert_eq!(row["months"], json!(months));
        assert_eq!(row["rawDepreciation"], json!(10000 * months));
    }
}

#[test]
fn fixed_assets_reserve_keeps_unlinked_part_of_shared_expense() {
    let (_dir, ctx, mut conn) = setup!();
    let (status, expense) = create_expense(&mut conn, &ctx, "2026-07-15", 500000, 7000);
    assert_eq!(status, 201, "{expense}");
    for code in ["SHARED-EXPENSE-A", "SHARED-EXPENSE-B"] {
        let (status, asset) = post(
            &mut conn,
            &ctx,
            "/api/fixed-assets",
            asset_body(json!({
                "assetCode": code, "costTaxIncluded": 200000, "expenseId": id_of(&expense)
            })),
        );
        assert_eq!(status, 201, "{asset}");
    }
    let (status, estimate) = get(
        &mut conn,
        &ctx,
        "/api/tax-reserve/estimate?year=2026&depreciationTotal=0",
    );
    assert_eq!(status, 200, "{estimate}");
    assert_eq!(estimate["exactFields"]["projectedExpenses"], json!(70000));
    assert_eq!(estimate["exactFields"]["profitBeforeBlue"], json!(-70000));
}
