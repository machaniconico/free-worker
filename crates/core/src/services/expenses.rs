use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::services::apportionment::{backup_deleted_row, default_ratio, yen_total};
use crate::util::csv::{parse_csv, serialize_csv, CsvRow};
use crate::util::dates::year_month;
use crate::util::money::{apply_bps, RoundMode};
use crate::util::validate::{
    cell_to_int, cell_to_nullable_int, deserialize_patch, nullable_text, require_text,
};

const ENTITY: &str = "expense";
const CSV_COLUMNS: &[&str] = &[
    "id",
    "spentAt",
    "vendor",
    "category",
    "amountTaxIncluded",
    "taxAmount",
    "paymentMethod",
    "purpose",
    "attachmentId",
    "invoiceStatus",
    "supplierInvoiceNo",
    "taxRateBps",
    "businessUseRatioBps",
    "deductibleAmountTaxIncluded",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Expense {
    pub id: i64,
    pub spent_at: String,
    pub vendor: Option<String>,
    pub category: String,
    pub amount_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub payment_method: Option<String>,
    pub purpose: Option<String>,
    pub attachment_id: Option<i64>,
    pub created_at: String,
    pub invoice_status: String,
    pub supplier_invoice_no: Option<String>,
    pub tax_rate_bps: i64,
    pub business_use_ratio_bps: i64,
    pub deductible_amount_tax_included: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateExpenseInput {
    pub spent_at: String,
    pub vendor: Option<String>,
    pub category: String,
    pub amount_tax_included: i64,
    pub tax_amount: Option<i64>,
    pub payment_method: Option<String>,
    pub purpose: Option<String>,
    pub attachment_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateExpenseInput {
    pub spent_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub vendor: Option<Option<String>>,
    pub category: Option<String>,
    pub amount_tax_included: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub tax_amount: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub payment_method: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub purpose: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub attachment_id: Option<Option<i64>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpenseTaxPatch {
    pub invoice_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    pub supplier_invoice_no: Option<Option<String>>,
    pub tax_rate_bps: Option<i64>,
    pub business_use_ratio_bps: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CreateExpenseWithTaxInput {
    #[serde(flatten)]
    pub expense: CreateExpenseInput,
    #[serde(flatten)]
    pub tax: ExpenseTaxPatch,
}

#[derive(Debug, Deserialize)]
pub struct UpdateExpenseWithTaxInput {
    #[serde(flatten)]
    pub expense: UpdateExpenseInput,
    #[serde(flatten)]
    pub tax: ExpenseTaxPatch,
}

struct ExpenseTaxValues {
    invoice_status: String,
    supplier_invoice_no: Option<String>,
    tax_rate_bps: i64,
    business_use_ratio_bps: i64,
    deductible_amount_tax_included: Option<i64>,
}

fn expense_tax_values(
    patch: ExpenseTaxPatch,
    before: Option<&Expense>,
    default_ratio: i64,
    amount: i64,
) -> CoreResult<ExpenseTaxValues> {
    let invoice_status = patch
        .invoice_status
        .or_else(|| before.map(|e| e.invoice_status.clone()))
        .unwrap_or_else(|| "qualified".to_owned());
    if !matches!(
        invoice_status.as_str(),
        "qualified" | "non_qualified" | "tax_exempt_or_out_of_scope"
    ) {
        return Err(CoreError::validation("インボイス区分が無効です"));
    }
    let supplier_invoice_no = match patch.supplier_invoice_no {
        Some(value) => nullable_text(value.as_deref()),
        None => before.and_then(|e| e.supplier_invoice_no.clone()),
    };
    if supplier_invoice_no.as_ref().is_some_and(|value| {
        value.len() != 14
            || !value.starts_with('T')
            || !value.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    }) {
        return Err(CoreError::validation(
            "登録番号はTと13桁の数字で入力してください",
        ));
    }
    let tax_rate_bps = patch
        .tax_rate_bps
        .or_else(|| before.map(|e| e.tax_rate_bps))
        .unwrap_or(1000);
    if !matches!(tax_rate_bps, 0 | 800 | 1000) {
        return Err(CoreError::validation(
            "消費税率は0%、8%、10%のいずれかを選択してください",
        ));
    }
    let business_use_ratio_bps = patch
        .business_use_ratio_bps
        .or_else(|| before.map(|e| e.business_use_ratio_bps))
        .unwrap_or(default_ratio);
    let deductible = apply_bps(amount, business_use_ratio_bps, RoundMode::Floor)?;
    Ok(ExpenseTaxValues {
        invoice_status,
        supplier_invoice_no,
        tax_rate_bps,
        business_use_ratio_bps,
        // Legacy credits remain signed. The migration only permits nonnegative materialized amounts.
        deductible_amount_tax_included: (deductible >= 0).then_some(deductible),
    })
}

fn sanitize_for_audit(expense: &Expense) -> CoreResult<serde_json::Value> {
    let serde_json::Value::Object(mut snapshot) = serde_json::to_value(expense)? else {
        return Err(CoreError::Internal("expected expense audit object".into()));
    };
    let digest = expense
        .supplier_invoice_no
        .as_ref()
        .map(|value| hex::encode(Sha256::digest(value.as_bytes())));
    snapshot.remove("supplierInvoiceNo");
    snapshot.insert(
        "supplierInvoiceNoSha256".into(),
        serde_json::to_value(digest)?,
    );
    Ok(snapshot.into())
}

fn fee_link_exists(conn: &Connection, id: i64) -> CoreResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id = ?1
         UNION ALL SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=?1 AND status='confirmed')",
        [id],
        |row| row.get(0),
    )?)
}

fn guard_withdrawal(conn: &Connection, id: i64) -> CoreResult<()> {
    if conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM withdrawal_allocations a JOIN reconciliations r
        ON r.id=a.reconciliation_id WHERE a.expense_id=?1 AND r.status='confirmed')",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(super::records::conflict("expense_reconciled"));
    }
    Ok(())
}

fn linked_fee_error() -> CoreError {
    CoreError::conflict(
        "linked_fee_expense",
        "入金に紐づく支払手数料です。入金記録から変更してください",
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportExpensesCsvResult {
    pub imported: usize,
    pub created: usize,
    pub updated: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthlyExpenseSummary {
    pub month: String,
    pub amount_tax_included: i64,
    pub tax_amount: i64,
    pub expense_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryExpenseSummary {
    pub category: String,
    pub amount_tax_included: i64,
    pub tax_amount: i64,
    pub expense_count: usize,
}

pub fn create_expense(
    conn: &mut Connection,
    input: CreateExpenseInput,
    actor: &str,
) -> CoreResult<Expense> {
    create_expense_with_tax(
        conn,
        CreateExpenseWithTaxInput {
            expense: input,
            tax: ExpenseTaxPatch::default(),
        },
        actor,
    )
}

pub fn create_expense_with_tax(
    conn: &mut Connection,
    request: CreateExpenseWithTaxInput,
    actor: &str,
) -> CoreResult<Expense> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = create_with_attachment_check(&tx, request, actor)?;
    tx.commit()?;
    Ok(created)
}

pub(super) fn create_with_attachment_check(conn: &Connection, request: CreateExpenseWithTaxInput, actor: &str) -> CoreResult<Expense> {
    super::attachments::require_filed(conn, request.expense.attachment_id)?;
    create_expense_in_tx(conn, request.expense, request.tax, actor)
}

pub(crate) fn create_expense_in_tx(
    conn: &Connection,
    input: CreateExpenseInput,
    patch: ExpenseTaxPatch,
    actor: &str,
) -> CoreResult<Expense> {
    let spent_at = require_text(Some(&input.spent_at), "spentAt")?;
    let vendor = nullable_text(input.vendor.as_deref());
    let category = require_text(Some(&input.category), "category")?;
    let payment_method = nullable_text(input.payment_method.as_deref());
    let purpose = nullable_text(input.purpose.as_deref());
    let ratio = default_ratio(conn, &category)?;
    let tax = expense_tax_values(patch, None, ratio, input.amount_tax_included)?;
    super::period_guard::dates(conn, actor, ENTITY, None, &[&spent_at])?;

    conn.execute(
        "INSERT INTO expenses
          (spent_at, vendor, category, amount_tax_included, tax_amount, payment_method, purpose, attachment_id,
           invoice_status, supplier_invoice_no, tax_rate_bps, business_use_ratio_bps, deductible_amount_tax_included)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            spent_at,
            vendor,
            category,
            input.amount_tax_included,
            input.tax_amount,
            payment_method,
            purpose,
            input.attachment_id,
            tax.invoice_status, tax.supplier_invoice_no, tax.tax_rate_bps, tax.business_use_ratio_bps,
            tax.deductible_amount_tax_included
        ],
    )?;
    let id = conn.last_insert_rowid();
    let created = get_expense(conn, id)?
        .ok_or_else(|| CoreError::Internal(format!("expense not found: {id}")))?;
    write_audit::<(), _>(
        conn,
        actor,
        "create",
        ENTITY,
        Some(created.id.to_string()),
        None,
        Some(&sanitize_for_audit(&created)?),
    )?;
    Ok(created)
}

pub fn get_expense(conn: &Connection, id: i64) -> CoreResult<Option<Expense>> {
    conn.query_row(
        "SELECT id, spent_at, vendor, category, amount_tax_included, tax_amount, payment_method, purpose, attachment_id, created_at,
                invoice_status, supplier_invoice_no, tax_rate_bps, business_use_ratio_bps,
                deductible_amount_tax_included
         FROM expenses WHERE id = ?1",
        [id],
        map_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn list_expenses(conn: &Connection) -> CoreResult<Vec<Expense>> {
    let mut stmt = conn.prepare(
        "SELECT id, spent_at, vendor, category, amount_tax_included, tax_amount, payment_method, purpose, attachment_id, created_at,
                invoice_status, supplier_invoice_no, tax_rate_bps, business_use_ratio_bps,
                deductible_amount_tax_included
         FROM expenses ORDER BY spent_at ASC, id ASC",
    )?;
    let rows = stmt.query_map([], map_row)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

pub fn update_expense(
    conn: &mut Connection,
    id: i64,
    input: UpdateExpenseInput,
    actor: &str,
) -> CoreResult<Option<Expense>> {
    update_expense_with_tax(
        conn,
        id,
        UpdateExpenseWithTaxInput {
            expense: input,
            tax: ExpenseTaxPatch::default(),
        },
        actor,
    )
}

pub fn update_expense_with_tax(
    conn: &mut Connection,
    id: i64,
    request: UpdateExpenseWithTaxInput,
    actor: &str,
) -> CoreResult<Option<Expense>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::attachments::require_filed(&tx, request.expense.attachment_id.flatten())?;
    let updated = update_expense_in_tx(&tx, id, request.expense, request.tax, actor)?;
    tx.commit()?;
    Ok(updated)
}

pub(super) fn linked_expense_dates(
    conn: &Connection,
    old: Option<i64>,
    new: Option<i64>,
) -> CoreResult<Vec<String>> {
    if old.is_none() && new.is_none() {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare("SELECT spent_at FROM expenses WHERE id IN (?1, ?2)")?;
    let rows = stmt.query_map(params![old, new], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// 経費と紐づく固定資産・外注支払・給与支払の期間を集める(紐付け先の帳簿にも効くため)。
pub(super) fn linked_periods(conn: &Connection, id: i64, dates: &mut Vec<String>, years: &mut Vec<i32>) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT acquisition_date, in_service_date, disposed_date FROM fixed_assets WHERE expense_id = ?1",
    )?;
    let assets = stmt
        .query_map([id], |r| Ok([r.get::<_, Option<String>>(0)?, r.get(1)?, r.get(2)?]))?
        .collect::<Result<Vec<_>, _>>()?;
    for asset in assets {
        let asset: Vec<String> = asset.into_iter().flatten().collect();
        let (months, closed_years) =
            super::fixed_assets::affected_periods(conn, &asset.iter().map(String::as_str).collect::<Vec<_>>())?;
        dates.extend(asset.into_iter().chain(months));
        years.extend(closed_years);
    }
    let mut stmt = conn.prepare(
        "SELECT paid_on FROM subcontractor_orders WHERE expense_id = ?1 AND paid_on IS NOT NULL",
    )?;
    for day in stmt.query_map([id], |r| r.get(0))? {
        dates.push(day?);
    }
    let mut stmt = conn.prepare(
        "SELECT paid_on FROM payment_records WHERE fee_expense_id = ?1
         UNION ALL SELECT paid_on FROM platform_payout_batches WHERE fee_expense_id=?1 AND status='confirmed'",
    )?;
    for day in stmt.query_map([id], |r| r.get(0))? {
        dates.push(day?);
    }
    let mut stmt = conn.prepare("SELECT paid_on, fiscal_year FROM payroll_payments WHERE expense_id = ?1")?;
    for row in stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i32>(1)?)))? {
        let (day, year) = row?;
        dates.push(day);
        years.push(year);
    }
    Ok(())
}

fn guard_expenses(conn: &Connection, actor: &str, id: Option<i64>, items: &[(i64, &[&str])]) -> CoreResult<()> {
    let mut linked = Vec::new();
    let mut years = Vec::new();
    for (expense, _) in items {
        linked_periods(conn, *expense, &mut linked, &mut years)?;
    }
    let mut touched: Vec<&str> = items.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    touched.extend(linked.iter().map(String::as_str));
    super::period_guard::assert_writable(
        conn,
        actor,
        super::period_guard::Touch { entity: ENTITY, entity_id: id, dates: &touched, years: &years },
    )
}

pub(super) fn guard_expense(conn: &Connection, actor: &str, id: i64, dates: &[&str]) -> CoreResult<()> {
    guard_expenses(conn, actor, Some(id), &[(id, dates)])
}

pub(crate) fn update_expense_in_tx(
    conn: &Connection,
    id: i64,
    input: UpdateExpenseInput,
    patch: ExpenseTaxPatch,
    actor: &str,
) -> CoreResult<Option<Expense>> {
    let Some(before) = get_expense(conn, id)? else {
        return Ok(None);
    };
    let spent_at = match input.spent_at {
        Some(v) => require_text(Some(&v), "spentAt")?,
        None => before.spent_at.clone(),
    };
    if spent_at != before.spent_at {
        let inconsistent: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM payroll_payments
              WHERE expense_id = ?1 AND printf('%04d', fiscal_year) <> substr(?2, 1, 4))",
            params![id, spent_at],
            |row| row.get(0),
        )?;
        if inconsistent {
            return Err(super::sidejob_payroll::payroll_expense_year_error());
        }
    }
    let vendor = match input.vendor {
        Some(v) => nullable_text(v.as_deref()),
        None => before.vendor.clone(),
    };
    let category = match input.category {
        Some(v) => require_text(Some(&v), "category")?,
        None => before.category.clone(),
    };
    let amount = input
        .amount_tax_included
        .unwrap_or(before.amount_tax_included);
    if amount != before.amount_tax_included {
        guard_withdrawal(conn, id)?;
    }
    if amount != before.amount_tax_included && fee_link_exists(conn, id)? {
        return Err(linked_fee_error());
    }
    let tax = expense_tax_values(patch, Some(&before), before.business_use_ratio_bps, amount)?;
    let tax_amount = match input.tax_amount {
        Some(v) => v,
        None => before.tax_amount,
    };
    let payment_method = match input.payment_method {
        Some(v) => nullable_text(v.as_deref()),
        None => before.payment_method.clone(),
    };
    let purpose = match input.purpose {
        Some(v) => nullable_text(v.as_deref()),
        None => before.purpose.clone(),
    };
    let attachment_id = match input.attachment_id {
        Some(v) => v,
        None => before.attachment_id,
    };

    if spent_at != before.spent_at || vendor != before.vendor || category != before.category
        || amount != before.amount_tax_included || tax_amount != before.tax_amount
        || payment_method != before.payment_method || purpose != before.purpose
        || tax.invoice_status != before.invoice_status || tax.supplier_invoice_no != before.supplier_invoice_no
        || tax.tax_rate_bps != before.tax_rate_bps || tax.business_use_ratio_bps != before.business_use_ratio_bps
    {
        guard_expense(conn, actor, id, &[&before.spent_at, &spent_at])?;
    }
    conn.execute(
        "UPDATE expenses SET
           spent_at = ?1, vendor = ?2, category = ?3, amount_tax_included = ?4,
           tax_amount = ?5, payment_method = ?6, purpose = ?7, attachment_id = ?8,
           invoice_status = ?9, supplier_invoice_no = ?10, tax_rate_bps = ?11,
           business_use_ratio_bps = ?12, deductible_amount_tax_included = ?13
         WHERE id = ?14",
        params![
            spent_at,
            vendor,
            category,
            amount,
            tax_amount,
            payment_method,
            purpose,
            attachment_id,
            tax.invoice_status,
            tax.supplier_invoice_no,
            tax.tax_rate_bps,
            tax.business_use_ratio_bps,
            tax.deductible_amount_tax_included,
            id
        ],
    )?;
    let after = get_expense(conn, id)?
        .ok_or_else(|| CoreError::Internal(format!("expense not found: {id}")))?;
    write_audit(
        conn,
        actor,
        "update",
        ENTITY,
        Some(id.to_string()),
        Some(&sanitize_for_audit(&before)?),
        Some(&sanitize_for_audit(&after)?),
    )?;
    Ok(Some(after))
}

pub fn delete_expense(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let deleted = delete_expense_in_tx(&tx, id, actor)?;
    tx.commit()?;
    Ok(deleted)
}

pub(super) fn check_delete(conn: &Connection, actor: &str, before: &Expense) -> CoreResult<()> {
    let id = before.id;
    guard_withdrawal(conn, id)?;
    if fee_link_exists(conn, id)? {
        return Err(linked_fee_error());
    }
    guard_expense(conn, actor, id, &[&before.spent_at])?;
    Ok(())
}

pub(crate) fn delete_expense_in_tx(conn: &Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let Some(before) = get_expense(conn, id)? else {
        return Ok(false);
    };
    check_delete(conn, actor, &before)?;
    backup_deleted_row(conn, actor, ENTITY, id, &before)?;
    write_audit::<_, ()>(
        conn,
        actor,
        "delete",
        ENTITY,
        Some(id.to_string()),
        Some(&sanitize_for_audit(&before)?),
        None,
    )?;
    conn.execute("DELETE FROM expenses WHERE id = ?1", [id])?;
    Ok(true)
}

#[derive(Default)]
struct Totals {
    amount: i128,
    tax: i128,
    count: usize,
}

impl Totals {
    fn add(&mut self, expense: &Expense) {
        self.amount += i128::from(expense.amount_tax_included);
        self.tax += i128::from(expense.tax_amount.unwrap_or(0));
        self.count += 1;
    }
}

pub fn summarize_expenses_by_month(
    conn: &Connection,
    month: Option<&str>,
) -> CoreResult<Vec<MonthlyExpenseSummary>> {
    let mut groups = BTreeMap::<String, Totals>::new();
    // This summary is requested alongside each ledger. Only read the month and money columns.
    let (lo, hi) = month.map_or_else(
        || (String::new(), "\u{10ffff}".to_owned()),
        |m| (m.to_owned(), format!("{m}~")),
    );
    let mut stmt = conn.prepare(
        "SELECT spent_at, amount_tax_included, tax_amount FROM expenses
         WHERE spent_at >= ?1 AND spent_at < ?2",
    )?;
    let mut rows = stmt.query(params![lo, hi])?;
    while let Some(row) = rows.next()? {
        let key = year_month(&row.get::<_, String>(0)?)?;
        if month.is_none_or(|selected| selected == key) {
            let group = groups.entry(key).or_default();
            group.amount += i128::from(row.get::<_, i64>(1)?);
            group.tax += i128::from(row.get::<_, Option<i64>>(2)?.unwrap_or_default());
            group.count += 1;
        }
    }
    groups
        .into_iter()
        .map(|(month, totals)| {
            Ok(MonthlyExpenseSummary {
                month,
                amount_tax_included: yen_total(totals.amount)?,
                tax_amount: yen_total(totals.tax)?,
                expense_count: totals.count,
            })
        })
        .collect()
}

pub fn summarize_expenses_by_category(
    conn: &Connection,
    month: Option<&str>,
) -> CoreResult<Vec<CategoryExpenseSummary>> {
    let mut groups = BTreeMap::<String, Totals>::new();
    for exp in list_expenses(conn)? {
        if let Some(selected) = month {
            if year_month(&exp.spent_at)? != selected {
                continue;
            }
        }
        groups.entry(exp.category.clone()).or_default().add(&exp);
    }
    groups
        .into_iter()
        .map(|(category, totals)| {
            Ok(CategoryExpenseSummary {
                category,
                amount_tax_included: yen_total(totals.amount)?,
                tax_amount: yen_total(totals.tax)?,
                expense_count: totals.count,
            })
        })
        .collect()
}

pub fn export_expenses_csv(conn: &Connection) -> CoreResult<String> {
    let rows: Vec<CsvRow> = list_expenses(conn)?
        .into_iter()
        .map(|e| {
            let mut m = HashMap::new();
            m.insert("id".into(), e.id.to_string());
            m.insert("spentAt".into(), e.spent_at);
            m.insert("vendor".into(), e.vendor.unwrap_or_default());
            m.insert("category".into(), e.category);
            m.insert(
                "amountTaxIncluded".into(),
                e.amount_tax_included.to_string(),
            );
            m.insert(
                "taxAmount".into(),
                e.tax_amount.map(|v| v.to_string()).unwrap_or_default(),
            );
            m.insert("paymentMethod".into(), e.payment_method.unwrap_or_default());
            m.insert("purpose".into(), e.purpose.unwrap_or_default());
            m.insert(
                "attachmentId".into(),
                e.attachment_id.map(|v| v.to_string()).unwrap_or_default(),
            );
            m.insert("invoiceStatus".into(), e.invoice_status);
            m.insert(
                "supplierInvoiceNo".into(),
                e.supplier_invoice_no.unwrap_or_default(),
            );
            m.insert("taxRateBps".into(), e.tax_rate_bps.to_string());
            m.insert(
                "businessUseRatioBps".into(),
                e.business_use_ratio_bps.to_string(),
            );
            m.insert(
                "deductibleAmountTaxIncluded".into(),
                e.deductible_amount_tax_included
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
            );
            m
        })
        .collect();
    Ok(serialize_csv(&rows, Some(CSV_COLUMNS), false))
}

pub fn import_expenses_csv(
    conn: &mut Connection,
    text: &str,
    actor: &str,
) -> CoreResult<ImportExpensesCsvResult> {
    let rows = parse_csv(text);
    let mut result = ImportExpensesCsvResult {
        imported: 0,
        created: 0,
        updated: 0,
    };
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for row in &rows {
        let input = CreateExpenseInput {
            spent_at: require_text(row.get("spentAt").map(String::as_str), "spentAt")?,
            vendor: nullable_text(row.get("vendor").map(String::as_str)),
            category: require_text(row.get("category").map(String::as_str), "category")?,
            amount_tax_included: cell_to_int(
                row.get("amountTaxIncluded").map(String::as_str),
                "amountTaxIncluded",
            )?,
            tax_amount: cell_to_nullable_int(
                row.get("taxAmount").map(String::as_str),
                "taxAmount",
            )?,
            payment_method: nullable_text(row.get("paymentMethod").map(String::as_str)),
            purpose: nullable_text(row.get("purpose").map(String::as_str)),
            attachment_id: cell_to_nullable_int(
                row.get("attachmentId").map(String::as_str),
                "attachmentId",
            )?,
        };
        super::attachments::require_filed(&tx, input.attachment_id)?;
        let tax = ExpenseTaxPatch {
            invoice_status: nullable_text(row.get("invoiceStatus").map(String::as_str)),
            supplier_invoice_no: row
                .get("supplierInvoiceNo")
                .map(|value| nullable_text(Some(value))),
            tax_rate_bps: cell_to_nullable_int(
                row.get("taxRateBps").map(String::as_str),
                "taxRateBps",
            )?,
            business_use_ratio_bps: cell_to_nullable_int(
                row.get("businessUseRatioBps").map(String::as_str),
                "businessUseRatioBps",
            )?,
        };
        let id = cell_to_nullable_int(row.get("id").map(String::as_str), "id")?;
        if let Some(existing_id) = id {
            if get_expense(&tx, existing_id)?.is_some() {
                update_expense_in_tx(
                    &tx,
                    existing_id,
                    UpdateExpenseInput {
                        spent_at: Some(input.spent_at),
                        vendor: Some(input.vendor),
                        category: Some(input.category),
                        amount_tax_included: Some(input.amount_tax_included),
                        tax_amount: Some(input.tax_amount),
                        payment_method: Some(input.payment_method),
                        purpose: Some(input.purpose),
                        attachment_id: Some(input.attachment_id),
                    },
                    tax,
                    actor,
                )?;
                result.updated += 1;
                result.imported += 1;
                continue;
            }
        }
        create_expense_in_tx(&tx, input, tax, actor)?;
        result.created += 1;
        result.imported += 1;
    }
    tx.commit()?;
    Ok(result)
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Expense> {
    Ok(Expense {
        id: row.get(0)?,
        spent_at: row.get(1)?,
        vendor: row.get(2)?,
        category: row.get(3)?,
        amount_tax_included: row.get(4)?,
        tax_amount: row.get(5)?,
        payment_method: row.get(6)?,
        purpose: row.get(7)?,
        attachment_id: row.get(8)?,
        created_at: row.get(9)?,
        invoice_status: row.get(10)?,
        supplier_invoice_no: row.get(11)?,
        tax_rate_bps: row.get(12)?,
        business_use_ratio_bps: row.get(13)?,
        deductible_amount_tax_included: row.get(14)?,
    })
}

#[derive(Deserialize)]
pub struct CategoryBatch {
    items: Vec<CategoryChange>,
    category: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CategoryChange {
    id: i64,
    expected_category: String,
}

pub fn bulk_category(
    conn: &mut Connection,
    input: CategoryBatch,
    actor: &str,
) -> CoreResult<serde_json::Value> {
    let category = input.category.trim();
    let mut ids = std::collections::HashSet::new();
    if !(1..=100).contains(&category.chars().count())
        || !(1..=200).contains(&input.items.len())
        || input.items.iter().any(|item| {
            item.id <= 0
                || !ids.insert(item.id)
                || !(1..=100).contains(&item.expected_category.trim().chars().count())
        })
    {
        return Err(CoreError::validation(
            "対象は重複なしで1〜200件、カテゴリは1〜100文字です",
        ));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut changes = Vec::new();
    for item in &input.items {
        let before = get_expense(&tx, item.id)?
            .ok_or_else(|| CoreError::not_found("経費が見つかりません"))?;
        if before.category == category {
            continue;
        }
        if before.category != item.expected_category {
            return Err(CoreError::conflict(
                "category_changed",
                "カテゴリが変更されています。再読み込みしてください",
            ));
        }
        changes.push(before);
    }
    // 全件まとめて 1 回判定する。紐づく固定資産・外注・給与の期間も各経費ごとに含める。
    let days: Vec<[&str; 1]> = changes.iter().map(|r| [r.spent_at.as_str()]).collect();
    guard_expenses(&tx, actor, None,
        &changes.iter().zip(&days).map(|(r, d)| (r.id, &d[..])).collect::<Vec<_>>())?;
    for before in &changes {
        backup_deleted_row(&tx, actor, ENTITY, before.id, before)?;
        let mut after = before.clone();
        after.category = category.to_owned();
        write_audit(
            &tx,
            actor,
            "update",
            ENTITY,
            Some(before.id.to_string()),
            Some(&sanitize_for_audit(before)?),
            Some(&sanitize_for_audit(&after)?),
        )?;
    }
    for before in &changes {
        if tx.execute(
            "UPDATE expenses SET category=?1 WHERE id=?2 AND category=?3",
            params![category, before.id, before.category],
        )? != 1
        {
            return Err(CoreError::conflict(
                "category_changed",
                "カテゴリを変更できませんでした",
            ));
        }
    }
    tx.commit()?;
    Ok(
        serde_json::json!({"updatedCount":changes.len(),"unchangedCount":input.items.len()-changes.len()}),
    )
}
