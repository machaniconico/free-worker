use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::validate::{
    deserialize_patch, has_text, nullable_text, require_positive_int, require_text,
};

const PRODUCT_TYPES: &[&str] = &[
    "download",
    "course",
    "membership",
    "template",
    "service",
    "other",
];
const BILLING_PERIODS: &[&str] = &["monthly", "yearly", "one_time", "other"];
const MAX_PRICE_TAX_INCLUDED: i64 = 1_000_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Product {
    pub id: i64,
    pub sku: String,
    pub title: String,
    pub product_type: String,
    pub price_tax_included: i64,
    pub tax_rate_bps: Option<i64>,
    pub currency: String,
    pub license_summary: Option<String>,
    pub operating_environment: Option<String>,
    pub refund_policy: Option<String>,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionPlan {
    pub id: i64,
    pub product_id: i64,
    pub plan_name: String,
    pub billing_period: String,
    pub renewal_policy: Option<String>,
    pub cancellation_policy: Option<String>,
    pub trial_policy: Option<String>,
    pub post_cancel_access_policy: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCompletenessWarning {
    pub field: String,
    pub message: String,
    pub source_ids: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCompletenessResult {
    pub complete: bool,
    pub warnings: Vec<ProductCompletenessWarning>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProductInput {
    pub sku: String,
    pub title: String,
    pub product_type: String,
    pub price_tax_included: i64,
    pub tax_rate_bps: Option<i64>,
    pub currency: Option<String>,
    pub license_summary: Option<String>,
    pub operating_environment: Option<String>,
    pub refund_policy: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProductInput {
    pub sku: Option<String>,
    pub title: Option<String>,
    pub product_type: Option<String>,
    pub price_tax_included: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_rate_bps: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub currency: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub license_summary: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub operating_environment: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub refund_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub status: Option<Option<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSubscriptionPlanInput {
    pub product_id: i64,
    pub plan_name: String,
    pub billing_period: String,
    pub renewal_policy: String,
    pub cancellation_policy: String,
    pub trial_policy: Option<String>,
    pub post_cancel_access_policy: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSubscriptionPlanInput {
    pub product_id: Option<i64>,
    pub plan_name: Option<String>,
    pub billing_period: Option<String>,
    pub renewal_policy: Option<String>,
    pub cancellation_policy: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub trial_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub post_cancel_access_policy: Option<Option<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeletedProductSnapshot {
    #[serde(flatten)]
    product: Product,
    plans: Vec<SubscriptionPlan>,
}

pub fn list_products(conn: &Connection) -> CoreResult<Vec<Product>> {
    let mut stmt = conn.prepare(
        "SELECT id, sku, title, product_type, price_tax_included, currency, license_summary,
                operating_environment, refund_policy, status, created_at, tax_rate_bps
         FROM products ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([], map_product)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_product(conn: &Connection, id: i64) -> CoreResult<Option<Product>> {
    conn.query_row(
        "SELECT id, sku, title, product_type, price_tax_included, currency, license_summary,
                operating_environment, refund_policy, status, created_at, tax_rate_bps
         FROM products WHERE id = ?1",
        [id],
        map_product,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_product(
    conn: &mut Connection,
    input: CreateProductInput,
    actor: &str,
) -> CoreResult<Product> {
    let sku = require_text(Some(&input.sku), "sku")?;
    let title = require_text(Some(&input.title), "title")?;
    let product_type = require_product_type(&input.product_type)?;
    let price = require_price(input.price_tax_included)?;
    let currency = nullable_text(input.currency.as_deref()).unwrap_or_else(|| "JPY".to_string());
    let license_summary = nullable_text(input.license_summary.as_deref());
    let operating_environment = nullable_text(input.operating_environment.as_deref());
    let refund_policy = nullable_text(input.refund_policy.as_deref());
    let status = nullable_text(input.status.as_deref()).unwrap_or_else(|| "draft".to_string());

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO products
          (sku, title, product_type, price_tax_included, currency, license_summary,
           operating_environment, refund_policy, status, tax_rate_bps)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            sku,
            title,
            product_type,
            price,
            currency,
            license_summary,
            operating_environment,
            refund_policy,
            status,
            validate_rate(input.tax_rate_bps)?
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_product(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("product not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        "product",
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_product(
    conn: &mut Connection,
    id: i64,
    input: UpdateProductInput,
    actor: &str,
) -> CoreResult<Option<Product>> {
    let Some(before) = get_product(conn, id)? else {
        return Ok(None);
    };
    let sku = match input.sku {
        Some(v) => require_text(Some(&v), "sku")?,
        None => before.sku.clone(),
    };
    let title = match input.title {
        Some(v) => require_text(Some(&v), "title")?,
        None => before.title.clone(),
    };
    let product_type = match input.product_type {
        Some(v) => require_product_type(&v)?,
        None => before.product_type.clone(),
    };
    let price = match input.price_tax_included {
        Some(v) => require_price(v)?,
        None => before.price_tax_included,
    };
    let currency = match input.currency {
        Some(v) => nullable_text(v.as_deref()).unwrap_or_else(|| "JPY".to_string()),
        None => before.currency.clone(),
    };
    let license_summary = match input.license_summary {
        Some(v) => nullable_text(v.as_deref()),
        None => before.license_summary.clone(),
    };
    let operating_environment = match input.operating_environment {
        Some(v) => nullable_text(v.as_deref()),
        None => before.operating_environment.clone(),
    };
    let refund_policy = match input.refund_policy {
        Some(v) => nullable_text(v.as_deref()),
        None => before.refund_policy.clone(),
    };
    let status = match input.status {
        Some(v) => nullable_text(v.as_deref()).unwrap_or_else(|| "draft".to_string()),
        None => before.status.clone(),
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE products SET
           sku = ?1, title = ?2, product_type = ?3, price_tax_included = ?4, currency = ?5,
           license_summary = ?6, operating_environment = ?7, refund_policy = ?8, status = ?9, tax_rate_bps = ?11
         WHERE id = ?10",
        params![
            sku,
            title,
            product_type,
            price,
            currency,
            license_summary,
            operating_environment,
            refund_policy,
            status,
            id,
            validate_rate(input.tax_rate_bps.unwrap_or(before.tax_rate_bps))?
        ],
    )?;
    let after = get_product(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("product not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        "product",
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_product(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_product(conn, id)? else {
        return Ok(false);
    };
    let plans = list_subscription_plans_for_product(conn, id)?;
    let snapshot = DeletedProductSnapshot {
        product: before,
        plans,
    };
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        "product",
        Some(id.to_string()),
        Some(&snapshot),
        None,
    )?;
    tx.execute("DELETE FROM products WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn list_subscription_plans(conn: &Connection) -> CoreResult<Vec<SubscriptionPlan>> {
    let mut stmt = conn.prepare(
        "SELECT id, product_id, plan_name, billing_period, renewal_policy, cancellation_policy,
                trial_policy, post_cancel_access_policy, created_at
         FROM subscription_plans ORDER BY product_id ASC, id ASC",
    )?;
    let rows = stmt.query_map([], map_plan)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn list_subscription_plans_for_product(
    conn: &Connection,
    product_id: i64,
) -> CoreResult<Vec<SubscriptionPlan>> {
    let mut stmt = conn.prepare(
        "SELECT id, product_id, plan_name, billing_period, renewal_policy, cancellation_policy,
                trial_policy, post_cancel_access_policy, created_at
         FROM subscription_plans WHERE product_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map([product_id], map_plan)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn get_subscription_plan(conn: &Connection, id: i64) -> CoreResult<Option<SubscriptionPlan>> {
    conn.query_row(
        "SELECT id, product_id, plan_name, billing_period, renewal_policy, cancellation_policy,
                trial_policy, post_cancel_access_policy, created_at
         FROM subscription_plans WHERE id = ?1",
        [id],
        map_plan,
    )
    .optional()
    .map_err(Into::into)
}

pub fn create_subscription_plan(
    conn: &mut Connection,
    input: CreateSubscriptionPlanInput,
    actor: &str,
) -> CoreResult<SubscriptionPlan> {
    let product_id = require_positive_int(input.product_id, "productId")?;
    let plan_name = require_text(Some(&input.plan_name), "planName")?;
    let billing_period = require_billing_period(&input.billing_period)?;
    let renewal_policy = require_text(Some(&input.renewal_policy), "renewalPolicy")?;
    let cancellation_policy = require_text(Some(&input.cancellation_policy), "cancellationPolicy")?;
    let trial_policy = nullable_text(input.trial_policy.as_deref());
    let post_cancel = nullable_text(input.post_cancel_access_policy.as_deref());

    if get_product(conn, product_id)?.is_none() {
        return Err(CoreError::validation(format!(
            "product not found: {product_id}"
        )));
    }

    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO subscription_plans
          (product_id, plan_name, billing_period, renewal_policy, cancellation_policy,
           trial_policy, post_cancel_access_policy)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            product_id,
            plan_name,
            billing_period,
            renewal_policy,
            cancellation_policy,
            trial_policy,
            post_cancel
        ],
    )?;
    let id = tx.last_insert_rowid();
    let created = get_subscription_plan(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("subscription plan not found: {id}")))?;
    write_audit::<(), _>(
        &tx,
        actor,
        "create",
        "subscription_plan",
        Some(created.id.to_string()),
        None,
        Some(&created),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_subscription_plan(
    conn: &mut Connection,
    id: i64,
    input: UpdateSubscriptionPlanInput,
    actor: &str,
) -> CoreResult<Option<SubscriptionPlan>> {
    let Some(before) = get_subscription_plan(conn, id)? else {
        return Ok(None);
    };
    let product_id = match input.product_id {
        Some(v) => require_positive_int(v, "productId")?,
        None => before.product_id,
    };
    if get_product(conn, product_id)?.is_none() {
        return Err(CoreError::validation(format!(
            "product not found: {product_id}"
        )));
    }
    let plan_name = match input.plan_name {
        Some(v) => require_text(Some(&v), "planName")?,
        None => before.plan_name.clone(),
    };
    let billing_period = match input.billing_period {
        Some(v) => require_billing_period(&v)?,
        None => before.billing_period.clone(),
    };
    let renewal_policy = match input.renewal_policy {
        Some(v) => Some(require_text(Some(&v), "renewalPolicy")?),
        None => before.renewal_policy.clone(),
    };
    let cancellation_policy = match input.cancellation_policy {
        Some(v) => Some(require_text(Some(&v), "cancellationPolicy")?),
        None => before.cancellation_policy.clone(),
    };
    let trial_policy = match input.trial_policy {
        Some(v) => nullable_text(v.as_deref()),
        None => before.trial_policy.clone(),
    };
    let post_cancel = match input.post_cancel_access_policy {
        Some(v) => nullable_text(v.as_deref()),
        None => before.post_cancel_access_policy.clone(),
    };

    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE subscription_plans SET
           product_id = ?1, plan_name = ?2, billing_period = ?3, renewal_policy = ?4,
           cancellation_policy = ?5, trial_policy = ?6, post_cancel_access_policy = ?7
         WHERE id = ?8",
        params![
            product_id,
            plan_name,
            billing_period,
            renewal_policy,
            cancellation_policy,
            trial_policy,
            post_cancel,
            id
        ],
    )?;
    let after = get_subscription_plan(&tx, id)?
        .ok_or_else(|| CoreError::Internal(format!("subscription plan not found: {id}")))?;
    write_audit(
        &tx,
        actor,
        "update",
        "subscription_plan",
        Some(id.to_string()),
        Some(&before),
        Some(&after),
    )?;
    tx.commit()?;
    Ok(Some(after))
}

pub fn delete_subscription_plan(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_subscription_plan(conn, id)? else {
        return Ok(false);
    };
    let tx = conn.transaction()?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        "subscription_plan",
        Some(id.to_string()),
        Some(&before),
        None,
    )?;
    tx.execute("DELETE FROM subscription_plans WHERE id = ?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub fn check_product_completeness(
    product: &Product,
    plans: &[SubscriptionPlan],
) -> ProductCompletenessResult {
    let mut warnings = Vec::new();
    if !(0..=MAX_PRICE_TAX_INCLUDED).contains(&product.price_tax_included) {
        warnings.push(ProductCompletenessWarning {
            field: "priceTaxIncluded".into(),
            message: "税込販売価格を整数の円で設定してください。".into(),
            source_ids: vec!["S5".into(), "S6".into()],
            reason: "S5は消費者向け価格の税込総額表示、S6は通信販売広告の販売価格表示を求めるため。".into(),
        });
    }
    if !has_text(product.operating_environment.as_deref()) {
        warnings.push(ProductCompletenessWarning {
            field: "operatingEnvironment".into(),
            message: "商品ページに動作環境を記載してください。".into(),
            source_ids: vec!["S6".into()],
            reason: "S6は通信販売広告で商品の提供条件を明確に表示する必要があるため。".into(),
        });
    }
    if !has_text(product.license_summary.as_deref()) {
        warnings.push(ProductCompletenessWarning {
            field: "licenseSummary".into(),
            message: "利用許諾や使用範囲の要約を記載してください。".into(),
            source_ids: vec!["S6".into()],
            reason: "S6は購入前に契約条件や解除条件を確認できる表示を求めるため。".into(),
        });
    }
    if !has_text(product.refund_policy.as_deref()) {
        warnings.push(ProductCompletenessWarning {
            field: "refundPolicy".into(),
            message: "返品・解除・返金条件を記載してください。".into(),
            source_ids: vec!["S6".into()],
            reason: "S6は返品特約や契約解除に関する事項の表示を求めるため。".into(),
        });
    }

    let sub_plans: Vec<(usize, &SubscriptionPlan)> = plans
        .iter()
        .enumerate()
        .filter(|(_, p)| p.billing_period != "one_time")
        .collect();

    if product.product_type == "membership" && sub_plans.is_empty() {
        warnings.push(ProductCompletenessWarning {
            field: "subscriptionPlans".into(),
            message: "継続課金商品のプラン条件を登録してください。".into(),
            source_ids: vec!["S6".into()],
            reason: "S6は通信販売の申込み前に支払時期、契約期間、解除条件を明確にする必要があるため。".into(),
        });
    }

    for (index, plan) in sub_plans {
        if !has_text(plan.renewal_policy.as_deref()) {
            warnings.push(ProductCompletenessWarning {
                field: format!("plans[{index}].renewalPolicy"),
                message: "サブスクの更新日・更新価格・請求タイミングを記載してください。".into(),
                source_ids: vec!["S6".into()],
                reason: "S6は継続課金の支払時期や契約条件を購入前に確認できる表示を求めるため。".into(),
            });
        }
        if !has_text(plan.cancellation_policy.as_deref()) {
            warnings.push(ProductCompletenessWarning {
                field: format!("plans[{index}].cancellationPolicy"),
                message: "サブスクの解約方法と期限を記載してください。".into(),
                source_ids: vec!["S6".into()],
                reason: "S6は契約解除に関する事項を通信販売広告や最終確認で明確にする必要があるため。".into(),
            });
        }
        if !has_text(plan.post_cancel_access_policy.as_deref()) {
            warnings.push(ProductCompletenessWarning {
                field: format!("plans[{index}].postCancelAccessPolicy"),
                message: "解約後の閲覧・利用可否を記載してください。".into(),
                source_ids: vec!["S6".into()],
                reason: "S6は解除後の提供条件を含め、顧客が契約条件を誤認しない表示を求めるため。".into(),
            });
        }
    }

    ProductCompletenessResult {
        complete: warnings.is_empty(),
        warnings,
    }
}

fn require_product_type(value: &str) -> CoreResult<String> {
    if !PRODUCT_TYPES.contains(&value) {
        return Err(CoreError::validation("productType is invalid"));
    }
    Ok(value.to_string())
}

fn require_billing_period(value: &str) -> CoreResult<String> {
    if !BILLING_PERIODS.contains(&value) {
        return Err(CoreError::validation("billingPeriod is invalid"));
    }
    Ok(value.to_string())
}

fn require_price(value: i64) -> CoreResult<i64> {
    if !(0..=MAX_PRICE_TAX_INCLUDED).contains(&value) {
        return Err(CoreError::validation(
            "priceTaxIncluded must be a non-negative integer yen amount",
        ));
    }
    Ok(value)
}

fn map_product(row: &rusqlite::Row<'_>) -> rusqlite::Result<Product> {
    Ok(Product {
        id: row.get(0)?,
        sku: row.get(1)?,
        title: row.get(2)?,
        product_type: row.get(3)?,
        price_tax_included: row.get(4)?,
        currency: row.get(5)?,
        license_summary: row.get(6)?,
        operating_environment: row.get(7)?,
        refund_policy: row.get(8)?,
        status: row.get(9)?,
        created_at: row.get(10)?,
        tax_rate_bps: row.get(11)?,
    })
}

fn map_plan(row: &rusqlite::Row<'_>) -> rusqlite::Result<SubscriptionPlan> {
    Ok(SubscriptionPlan {
        id: row.get(0)?,
        product_id: row.get(1)?,
        plan_name: row.get(2)?,
        billing_period: row.get(3)?,
        renewal_policy: row.get(4)?,
        cancellation_policy: row.get(5)?,
        trial_policy: row.get(6)?,
        post_cancel_access_policy: row.get(7)?,
        created_at: row.get(8)?,
    })
}

fn validate_rate(rate: Option<i64>) -> CoreResult<Option<i64>> {
    match rate {
        None | Some(0 | 800 | 1000) => Ok(rate),
        _ => Err(super::records::invalid("invalid_tax_rate_bps")),
    }
}

pub(super) fn item_values(
    conn: &Connection,
    product_id: Option<i64>,
    price: Option<i64>,
    rate: Option<i64>,
) -> CoreResult<(i64, Option<i64>)> {
    let product = product_id
        .filter(|_| price.is_none() || rate.is_none())
        .map(|id| get_product(conn, id))
        .transpose()?
        .flatten();
    let price = price
        .or_else(|| product.as_ref().map(|p| p.price_tax_included))
        .ok_or_else(|| super::records::invalid("unit_price_required"))?;
    Ok((
        crate::util::validate::require_non_negative_int(price, "unitPriceTaxIncluded")?,
        validate_rate(rate.or_else(|| product.and_then(|p| p.tax_rate_bps)))?,
    ))
}
