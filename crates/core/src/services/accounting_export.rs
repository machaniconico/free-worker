use std::collections::BTreeMap;

use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::schema::valid_year;
use crate::services::{
    apportionment::{backup_deleted_row, raw_expense_tax, yen_total},
    fixed_assets,
};
use crate::util::{
    csv::escape_cell,
    dates::{month_end_date, validate_exact_iso_date},
    money::{apply_bps, tax_from_inclusive_percent, RoundMode},
    validate::{deserialize_patch, nullable_text, require_text},
};

const MAPPINGS: &str = "accounting_account_mappings";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mapping {
    pub id: Option<i64>,
    pub fiscal_year: i32,
    pub source_category: String,
    pub account_name: String,
    pub sub_account: Option<String>,
    pub default_tax_category: String,
    pub updated_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MappingPatch {
    account_name: String,
    #[serde(default, deserialize_with = "deserialize_patch")]
    sub_account: Option<Option<String>>,
    default_tax_category: Option<String>,
}

const TAX_KEYS: &[&str] = &[
    "auto",
    "out_of_scope",
    "sales_10",
    "sales_8",
    "purchase_10",
    "purchase_8",
    "taxable_10",
    "taxable_8",
    "exempt",
];

fn mappings(conn: &Connection, year: i32) -> CoreResult<BTreeMap<String, Mapping>> {
    valid_year(year)?;
    let mut stmt = conn.prepare(
        "SELECT id,fiscal_year,source_category,account_name,sub_account,default_tax_category,updated_at
           FROM accounting_account_mappings WHERE fiscal_year IN (0,?1) ORDER BY fiscal_year",
    )?;
    let rows = stmt.query_map([year], |r| {
        let actual_year: i32 = r.get(1)?;
        Ok(Mapping {
            id: if actual_year == 0 {
                None
            } else {
                Some(r.get(0)?)
            },
            fiscal_year: year,
            source_category: r.get(2)?,
            account_name: r.get(3)?,
            sub_account: r.get(4)?,
            default_tax_category: r.get(5)?,
            updated_at: if actual_year == 0 {
                None
            } else {
                Some(r.get(6)?)
            },
        })
    })?;
    let mut by_category = BTreeMap::new();
    for result in rows {
        let entry = result?;
        by_category.insert(entry.source_category.clone(), entry);
    }
    let mut categories = conn.prepare(
        "SELECT DISTINCT category FROM expenses WHERE substr(spent_at,1,4)=?1 ORDER BY category",
    )?;
    let year_text = format!("{year:04}");
    let rows = categories.query_map([year_text], |r| r.get::<_, String>(0))?;
    for result in rows {
        let category = result?;
        let key = format!("expense:{category}");
        by_category.entry(key.clone()).or_insert(Mapping {
            id: None,
            fiscal_year: year,
            source_category: key,
            account_name: category,
            sub_account: None,
            default_tax_category: "auto".into(),
            updated_at: None,
        });
    }
    Ok(by_category)
}

pub fn list_mappings(conn: &Connection, year: i32) -> CoreResult<Vec<Mapping>> {
    Ok(mappings(conn, year)?.into_values().collect())
}

pub fn put_mapping(
    conn: &mut Connection,
    year: i32,
    category: &str,
    patch: MappingPatch,
    actor: &str,
) -> CoreResult<Mapping> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    use super::period_guard::{assert_writable, Touch};
    assert_writable(&tx, actor, Touch {
        entity: "accounting_mapping", entity_id: None, dates: &[], years: &[year],
    })?;
    let mut known = mappings(&tx, year)?;
    let old = known
        .remove(category)
        .ok_or_else(|| CoreError::not_found("勘定科目の区分が見つかりません"))?;
    let account_name = require_text(Some(&patch.account_name), "勘定科目名")?;
    let sub_account = patch
        .sub_account
        .map(|input| nullable_text(input.as_deref()))
        .unwrap_or(old.sub_account.clone());
    let tax_category = patch
        .default_tax_category
        .unwrap_or_else(|| old.default_tax_category.clone());
    if account_name.chars().count() > 30
        || sub_account
            .as_ref()
            .is_some_and(|name| name.chars().count() > 30)
        || !TAX_KEYS.contains(&tax_category.as_str())
    {
        return Err(CoreError::validation(
            "勘定科目・補助科目は30文字以内にし、税区分を確認してください",
        ));
    }
    let updated_at: String = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    let mut new = Mapping {
        source_category: category.into(),
        account_name,
        sub_account,
        default_tax_category: tax_category,
        fiscal_year: year,
        id: old.id,
        updated_at: Some(updated_at),
    };
    if let Some(row) = old.id {
        backup_deleted_row(&tx, actor, MAPPINGS, row, &old)?;
        write_audit(
            &tx,
            actor,
            "update",
            MAPPINGS,
            Some(row.to_string()),
            Some(&old),
            Some(&new),
        )?;
    }
    tx.execute(
        "INSERT INTO accounting_account_mappings(fiscal_year,source_category,account_name,sub_account,default_tax_category,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(fiscal_year,source_category) DO UPDATE SET
         account_name=excluded.account_name,sub_account=excluded.sub_account,
         default_tax_category=excluded.default_tax_category,updated_at=excluded.updated_at",
        params![year,category,new.account_name,new.sub_account,new.default_tax_category,new.updated_at],
    )?;
    if old.id.is_none() {
        let row = tx.last_insert_rowid();
        new.id = Some(row);
        write_audit(
            &tx,
            actor,
            "create",
            MAPPINGS,
            Some(row.to_string()),
            Some(&old),
            Some(&new),
        )?;
    }
    tx.commit()?;
    Ok(new)
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Freee,
    MfCloud,
    Yayoi,
    StandardJournal,
}

impl Format {
    pub fn parse(value: &str) -> CoreResult<Self> {
        match value {
            "freee" => Ok(Self::Freee),
            "mf_cloud" => Ok(Self::MfCloud),
            "yayoi" => Ok(Self::Yayoi),
            "standard_journal" => Ok(Self::StandardJournal),
            _ => Err(CoreError::validation("仕訳CSVの形式を確認してください")),
        }
    }
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Freee => "freee",
            Self::MfCloud => "mf_cloud",
            Self::Yayoi => "yayoi",
            Self::StandardJournal => "standard_journal",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Sale,
    Payment,
    Expense,
    Subcontract,
    Depreciation,
}

impl Source {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Sale => "sale",
            Self::Payment => "payment",
            Self::Expense => "expense",
            Self::Subcontract => "subcontract",
            Self::Depreciation => "depreciation",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaxClass {
    Outside,
    ExemptSales,
    ExemptPurchase,
    Sales(i64),
    Purchase(i64),
}

impl TaxClass {
    fn overridden(self, key: &str, sales: bool) -> Self {
        match key {
            "out_of_scope" => Self::Outside,
            "exempt" if sales => Self::ExemptSales,
            "exempt" => Self::ExemptPurchase,
            "sales_10" => Self::Sales(10),
            "sales_8" => Self::Sales(8),
            "purchase_10" => Self::Purchase(10),
            "purchase_8" => Self::Purchase(8),
            "taxable_10" => {
                if sales {
                    Self::Sales(10)
                } else {
                    Self::Purchase(10)
                }
            }
            "taxable_8" => {
                if sales {
                    Self::Sales(8)
                } else {
                    Self::Purchase(8)
                }
            }
            _ => self,
        }
    }

    fn rate(self) -> Option<i64> {
        match self {
            Self::Sales(rate) | Self::Purchase(rate) => Some(rate),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Tax {
    class: TaxClass,
    amount: Option<i64>,
    invoice_bps: Option<i64>,
}

impl Tax {
    const OUTSIDE: Self = Self {
        class: TaxClass::Outside,
        amount: Some(0),
        invoice_bps: None,
    };
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    account_name: String,
    sub_account: Option<String>,
    pub(super) amount: i64,
    tax_amount: Option<i64>,
    tax_category: String,
    counterparty: Option<String>,
    #[serde(skip)]
    tax: TaxClass,
    #[serde(skip)]
    invoice_bps: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    pub(super) date: String,
    pub(super) number: usize,
    pub(super) source: Source,
    pub(super) source_id: i64,
    pub(super) memo: String,
    pub(super) debit: Vec<Line>,
    pub(super) credit: Vec<Line>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    code: &'static str,
    source: Source,
    source_id: i64,
    pub(super) message: String,
}

pub(super) struct JournalBook {
    pub(super) journal: Vec<Journal>,
    pub(super) warnings: Vec<Warning>,
    mappings: BTreeMap<String, Mapping>,
}

impl JournalBook {
    fn warn(
        &mut self,
        code: &'static str,
        source: Source,
        source_id: i64,
        message: impl Into<String>,
    ) {
        self.warnings.push(Warning {
            code,
            source,
            source_id,
            message: message.into(),
        });
    }

    fn date(&mut self, value: &str, source: Source, id: i64) -> Option<String> {
        if let Some(day) = value
            .get(..10)
            .filter(|day| validate_exact_iso_date(day).is_ok())
        {
            return Some(day.to_owned());
        }
        if value.len() == 7 {
            if let Ok(day) = month_end_date(value) {
                self.warn(
                    "month_only_date",
                    source,
                    id,
                    "日付が年月のみのため、月末日を出力します。",
                );
                return Some(day);
            }
        }
        self.warn(
            "invalid_ledger_date",
            source,
            id,
            "日付を確認できない明細は出力できません。",
        );
        None
    }

    fn line(&self, key: &str, value: i64, tax: Tax, party: Option<&str>) -> CoreResult<Line> {
        let mapping = self
            .mappings
            .get(key)
            .or_else(|| self.mappings.get("expense:default"))
            .ok_or_else(|| CoreError::Internal("勘定科目の初期値がありません".into()))?;
        let class = tax
            .class
            .overridden(&mapping.default_tax_category, key == "revenue");
        let tax_amount = if class == tax.class {
            tax.amount
        } else {
            Some(class.rate().map_or(0, |rate| {
                tax_from_inclusive_percent(value, rate, RoundMode::Floor)
            }))
        };
        let invoice_bps = matches!(class, TaxClass::Purchase(_))
            .then_some(tax.invoice_bps)
            .flatten();
        Ok(Line {
            account_name: mapping.account_name.clone(),
            sub_account: mapping.sub_account.clone(),
            amount: value,
            tax_amount,
            tax_category: format_tax(class, Format::StandardJournal, invoice_bps),
            counterparty: party.map(str::to_owned),
            tax: class,
            invoice_bps,
        })
    }

    fn post(
        &mut self,
        date: String,
        source: Source,
        source_id: i64,
        memo: String,
        mut debit: Vec<Line>,
        mut credit: Vec<Line>,
        reverse: bool,
    ) -> CoreResult<()> {
        debit.retain(|l| l.amount != 0);
        credit.retain(|l| l.amount != 0);
        if debit.is_empty() && credit.is_empty() {
            return Ok(());
        }
        let sum = |lines: &[Line]| lines.iter().map(|l| i128::from(l.amount)).sum::<i128>();
        if sum(&debit) != sum(&credit) || debit.iter().chain(&credit).any(|l| l.amount < 0) {
            return Err(CoreError::Internal(
                "仕訳の貸借または符号に整合性エラーがあります".into(),
            ));
        }
        if reverse {
            std::mem::swap(&mut debit, &mut credit);
        }
        self.journal.push(Journal {
            date,
            number: 0,
            source,
            source_id,
            memo,
            debit,
            credit,
        });
        Ok(())
    }
}

fn account_for_method(method: Option<&str>, outgoing: bool) -> &'static str {
    match method {
        Some("cash") => "cash",
        Some("credit_card" | "card") if outgoing => "credit_card",
        Some("personal" | "owner") if outgoing => "owner_fund",
        _ => "bank",
    }
}

fn abs_yen(signed: i64) -> CoreResult<i64> {
    yen_total(i128::from(signed).abs())
}

fn tax_fits(amount: i64, tax: i64, rate: i64) -> bool {
    tax >= tax_from_inclusive_percent(amount, rate, RoundMode::Floor)
        && tax <= tax_from_inclusive_percent(amount, rate, RoundMode::Ceil)
}

fn indicated_sales_tax(amount: i64, raw: Option<i64>) -> Tax {
    let mut rates = [8, 10]
        .into_iter()
        .filter(|&rate| raw.is_some_and(|tax| tax > 0 && tax_fits(amount, tax, rate)));
    let class = match (rates.next(), rates.next()) {
        (Some(rate), None) => TaxClass::Sales(rate),
        _ => TaxClass::Outside,
    };
    Tax {
        class,
        amount: raw,
        invoice_bps: None,
    }
}

fn sales_entries(conn: &Connection, book: &mut JournalBook, year: &str) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT o.id,o.order_no,o.ordered_at,o.subtotal_tax_included,o.tax_amount,
                o.refund_status,o.payment_status,c.display_name
           FROM orders o LEFT JOIN customers c ON c.id=o.customer_id
          WHERE substr(o.ordered_at,1,4)=?1 ORDER BY o.id",
    )?;
    let mut rows = stmt.query([year])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let no: String = row.get(1)?;
        let dated: String = row.get(2)?;
        let amount: i64 = row.get(3)?;
        let tax: Option<i64> = row.get(4)?;
        let refund: String = row.get(5)?;
        let status: String = row.get(6)?;
        let party: Option<String> = row.get(7)?;
        let source = Source::Sale;
        if matches!(refund.as_str(), "refunded" | "partial") || status == "cancelled" {
            book.warn(
                "refund_without_amount",
                source,
                id,
                "取消・返金の日付と金額を記録した明細がないため、既存の売上を示します。",
            );
        }
        let Some(date) = book.date(&dated, source, id) else {
            continue;
        };
        if amount == 0 {
            continue;
        }
        let gross = abs_yen(amount)?;
        let known_tax = tax.map(abs_yen).transpose()?;
        let party = party.as_deref();
        let mut credit = Vec::new();
        if amount > 0 {
            let invoice = super::invoice_view::build_invoice_view(conn, id)?;
            if let Some(invoice) = invoice.filter(|view| {
                view.total_tax_included == gross
                    && view
                        .tax_rate_breakdown
                        .iter()
                        .any(|group| group.taxable_amount_tax_included > 0)
                    && view
                        .tax_rate_breakdown
                        .iter()
                        .all(|group| group.taxable_amount_tax_included >= 0)
            }) {
                let parts: Vec<_> = invoice
                    .tax_rate_breakdown
                    .into_iter()
                    .filter(|part| part.taxable_amount_tax_included > 0)
                    .collect();
                let computed = parts
                    .iter()
                    .map(|part| i128::from(part.tax_amount))
                    .sum::<i128>();
                let exact = if parts.len() == 1 {
                    known_tax.is_none_or(|tax| tax_fits(gross, tax, parts[0].tax_rate))
                } else {
                    known_tax.is_none_or(|tax| i128::from(tax) == computed)
                };
                if exact {
                    let single_rate = parts.len() == 1;
                    for part in parts {
                        let tax = Tax {
                            class: TaxClass::Sales(part.tax_rate),
                            amount: if single_rate {
                                known_tax.or(Some(part.tax_amount))
                            } else {
                                Some(part.tax_amount)
                            },
                            invoice_bps: None,
                        };
                        credit.push(book.line(
                            "revenue",
                            part.taxable_amount_tax_included,
                            tax,
                            party,
                        )?);
                    }
                } else {
                    book.warn("sales_tax_split_needs_review",source,id,"登録した税額と税率別明細の合計が異なるため、登録額を保持します。税率別内訳を確認してください。");
                    credit.push(book.line(
                        "revenue",
                        gross,
                        indicated_sales_tax(gross, known_tax),
                        party,
                    )?);
                }
            }
        }
        if credit.is_empty() {
            let tax = indicated_sales_tax(gross, known_tax);
            if tax.class == TaxClass::Outside && known_tax != Some(0) {
                book.warn(
                    "sales_tax_needs_review",
                    source,
                    id,
                    "税率を特定できない売上です。税区分を確認してください。",
                );
            }
            credit.push(book.line("revenue", gross, tax, party)?);
        }
        let debit = vec![book.line("receivable", gross, Tax::OUTSIDE, party)?];
        book.post(
            date,
            source,
            id,
            format!("売上 {no}"),
            debit,
            credit,
            amount < 0,
        )?;
    }
    Ok(())
}

fn expense_tax(
    conn: &Connection,
    date: &str,
    rate_bps: i64,
    status: &str,
    amount: i64,
    tax: i64,
) -> CoreResult<Tax> {
    let class = if rate_bps == 0 || status == "tax_exempt_or_out_of_scope" {
        TaxClass::Outside
    } else {
        TaxClass::Purchase(rate_bps / 100)
    };
    let invoice_bps = if !matches!(class, TaxClass::Purchase(_)) || date < "2023-10-01" {
        None
    } else if status == "qualified" {
        Some(10_000)
    } else {
        let day = validate_exact_iso_date(date)?;
        use chrono::Datelike;
        let packs = crate::rules::loader::list_packs(conn, None)?;
        let active = packs
            .iter()
            .filter(|pack| pack.is_active)
            .map(|pack| pack.fiscal_year);
        let reference = active
            .clone()
            .filter(|&year| year <= day.year())
            .max()
            .or_else(|| active.min())
            .ok_or_else(|| {
                CoreError::validation("非適格仕入の経過措置率を確認できるルールパックがありません")
            })?;
        let rules = crate::rules::resolver::resolve_rules_on(conn, reference, date)?;
        let rules: crate::rules::schema::RulesV1 = serde_json::from_value(rules.rules)?;
        Some(super::invoice_tax_sim::transition_rate(
            &rules.consumption_tax,
            date,
        ))
    };
    Ok(Tax {
        class,
        amount: Some(tax.min(amount)),
        invoice_bps,
    })
}

fn payment_entries(conn: &Connection, book: &mut JournalBook, year: &str) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT p.id,p.paid_on,p.amount,p.fee_amount,p.withholding_applied,p.method,
                o.order_no,c.display_name,e.invoice_status,e.tax_rate_bps,e.tax_amount
           FROM payment_records p JOIN orders o ON o.id=p.order_id
           LEFT JOIN customers c ON c.id=o.customer_id
           LEFT JOIN expenses e ON p.fee_expense_id=e.id
          WHERE substr(p.paid_on,1,4)=?1 ORDER BY p.id",
    )?;
    let mut rows = stmt.query([year])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let day: String = row.get(1)?;
        let net: i64 = row.get(2)?;
        let fee: i64 = row.get(3)?;
        let withheld: i64 = row.get(4)?;
        let method: Option<String> = row.get(5)?;
        let order: String = row.get(6)?;
        let party: Option<String> = row.get(7)?;
        let source = Source::Payment;
        let Some(date) = book.date(&day, source, id) else {
            continue;
        };
        let collected = yen_total(i128::from(net) + i128::from(fee) + i128::from(withheld))?;
        let party = party.as_deref();
        let mut debit = vec![
            book.line(
                account_for_method(method.as_deref(), false),
                net,
                Tax::OUTSIDE,
                party,
            )?,
            book.line("withheld_income", withheld, Tax::OUTSIDE, party)?,
        ];
        if fee > 0 {
            let status: Option<String> = row.get(8)?;
            let rate: Option<i64> = row.get(9)?;
            let fee_tax = if let (Some(status), Some(rate)) = (status, rate) {
                expense_tax(
                    conn,
                    &date,
                    rate,
                    &status,
                    fee,
                    raw_expense_tax(fee, &status, row.get(10)?, rate),
                )?
            } else {
                book.warn(
                    "payment_fee_tax_needs_review",
                    source,
                    id,
                    "手数料の課税区分を確認してください。",
                );
                Tax::OUTSIDE
            };
            debit.insert(1, book.line("payment_fee", fee, fee_tax, party)?);
        }
        let credit = vec![book.line("receivable", collected, Tax::OUTSIDE, party)?];
        book.post(
            date,
            source,
            id,
            format!("入金 {order}"),
            debit,
            credit,
            false,
        )?;
    }
    Ok(())
}

fn linked_costs(conn: &Connection) -> CoreResult<(BTreeMap<i64, i128>, BTreeMap<i64, i128>)> {
    let mut capitalized = BTreeMap::new();
    let mut subcontract = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT expense_id,cost_tax_included FROM fixed_assets WHERE expense_id IS NOT NULL",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        *capitalized.entry(row.get(0)?).or_insert(0) += i128::from(row.get::<_, i64>(1)?);
    }
    let mut stmt = conn.prepare("SELECT expense_id,gross_amount FROM subcontractor_orders WHERE status='paid' AND paid_on IS NOT NULL AND expense_id IS NOT NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        *subcontract.entry(row.get(0)?).or_insert(0) += i128::from(row.get::<_, i64>(1)?);
    }
    Ok((capitalized, subcontract))
}

fn expense_entries(conn: &Connection, book: &mut JournalBook, year: &str) -> CoreResult<()> {
    let (capitalized, subcontract) = linked_costs(conn)?;
    let mut stmt = conn.prepare(
        "SELECT e.id,e.spent_at,e.amount_tax_included,e.tax_amount,e.tax_rate_bps,e.invoice_status,
                e.business_use_ratio_bps,e.vendor,e.category,e.payment_method,e.purpose
           FROM expenses e
          WHERE substr(e.spent_at,1,4)=?1 AND NOT EXISTS
                (SELECT 1 FROM payment_records p WHERE p.fee_expense_id=e.id) ORDER BY e.id",
    )?;
    let mut rows = stmt.query([year])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let date: String = row.get(1)?;
        let amount: i64 = row.get(2)?;
        if amount == 0 {
            continue;
        }
        let original = abs_yen(amount)?;
        let source = Source::Expense;
        let Some(date) = book.date(&date, source, id) else {
            continue;
        };
        let mut gross = original;
        let asset_cost = if amount > 0 {
            yen_total(
                capitalized
                    .get(&id)
                    .copied()
                    .unwrap_or(0)
                    .min(i128::from(gross)),
            )?
        } else {
            0
        };
        if amount > 0 {
            let handled = subcontract.get(&id).copied().unwrap_or(0);
            if handled > i128::from(gross - asset_cost) {
                book.warn(
                    "linked_expense_overlap",
                    source,
                    id,
                    "外注と固定資産の紐付けが経費額を超えています。仕訳を確認してください。",
                );
            }
            gross -= yen_total(handled.min(i128::from(gross - asset_cost)))?;
        }
        if gross == 0 {
            continue;
        }
        let status: String = row.get(5)?;
        let rate: i64 = row.get(4)?;
        let ratio: i64 = row.get(6)?;
        let party: Option<String> = row.get(7)?;
        let party = party.as_deref();
        let category: String = row.get(8)?;
        let method: Option<String> = row.get(9)?;
        let purpose: Option<String> = row.get(10)?;
        let ordinary = gross - asset_cost;
        let business = apply_bps(ordinary, ratio, RoundMode::Floor)?;
        let personal = ordinary - business;
        let full_tax = raw_expense_tax(
            original,
            &status,
            row.get::<_, Option<i64>>(3)?.map(abs_yen).transpose()?,
            rate,
        );
        let divide_tax = |part: i64| -> i64 {
            crate::util::money::div_round(
                i128::from(full_tax) * i128::from(part),
                i128::from(original),
                RoundMode::Floor,
            )
        };
        let mut debit = vec![
            book.line(
                &format!("expense:{category}"),
                business,
                expense_tax(conn, &date, rate, &status, business, divide_tax(business))?,
                party,
            )?,
            book.line("owner_draw", personal, Tax::OUTSIDE, party)?,
        ];
        if asset_cost > 0 {
            debit.push(book.line(
                "fixed_asset",
                asset_cost,
                expense_tax(
                    conn,
                    &date,
                    rate,
                    &status,
                    asset_cost,
                    divide_tax(asset_cost),
                )?,
                party,
            )?);
        }
        let credit = vec![book.line(
            account_for_method(method.as_deref(), true),
            gross,
            Tax::OUTSIDE,
            party,
        )?];
        book.post(
            date,
            source,
            id,
            purpose.filter(|v| !v.trim().is_empty()).unwrap_or(category),
            debit,
            credit,
            amount < 0,
        )?;
    }
    Ok(())
}

fn subcontract_entries(conn: &Connection, book: &mut JournalBook, year: &str) -> CoreResult<()> {
    let mut stmt = conn.prepare(
        "SELECT o.id,o.paid_on,o.order_no,o.title,o.gross_amount,o.tax_amount,o.withholding_tax,
                o.net_payable,o.payment_method,v.name,
                e.invoice_status,e.tax_rate_bps,e.tax_amount,e.payment_method,e.spent_at
           FROM subcontractor_orders o JOIN vendors v ON v.id=o.vendor_id
           LEFT JOIN expenses e ON e.id=o.expense_id AND e.amount_tax_included=o.gross_amount
          WHERE o.status='paid' AND substr(o.paid_on,1,4)=?1 ORDER BY o.id",
    )?;
    let mut rows = stmt.query([year])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let day: String = row.get(1)?;
        let number: String = row.get(2)?;
        let title: String = row.get(3)?;
        let gross: i64 = row.get(4)?;
        let order_tax: Option<i64> = row.get(5)?;
        let withheld: i64 = row.get(6)?;
        let net: i64 = row.get(7)?;
        let method: Option<String> = row.get(8)?;
        let party: String = row.get(9)?;
        let source = Source::Subcontract;
        let Some(date) = book.date(&day, source, id) else {
            continue;
        };
        let linked_status: Option<String> = row.get(10)?;
        let linked_rate: Option<i64> = row.get(11)?;
        let linked_tax: Option<i64> = row.get(12)?;
        let linked_method: Option<String> = row.get(13)?;
        let spent_date: Option<String> = row.get(14)?;
        let purchase_day = spent_date
            .as_deref()
            .and_then(|value| book.date(value, source, id));
        let tax = if let (Some(status), Some(rate)) = (linked_status, linked_rate) {
            if let (Some(expense_tax), Some(order_tax)) = (linked_tax, order_tax) {
                if expense_tax != order_tax {
                    book.warn("subcontract_tax_amount_mismatch", source, id, "発注と関連経費の消費税額が異なります。税区分は関連経費、消費税額は発注の記録を使用しています。");
                }
            }
            expense_tax(
                conn,
                purchase_day.as_deref().unwrap_or(&date),
                rate,
                &status,
                gross,
                raw_expense_tax(gross, &status, order_tax.or(linked_tax), rate),
            )?
        } else {
            if order_tax != Some(0) {
                book.warn("subcontract_invoice_needs_review",source,id,"外注報酬の税区分は関連経費から確認できます。インボイス区分が未確認のため仕入控除は設定していません。");
            }
            Tax {
                class: TaxClass::Outside,
                amount: order_tax,
                invoice_bps: None,
            }
        };
        let party = Some(party.as_str());
        let debit = vec![book.line("subcontract", gross, tax, party)?];
        let credit = vec![
            book.line(
                account_for_method(method.as_deref().or(linked_method.as_deref()), true),
                net,
                Tax::OUTSIDE,
                party,
            )?,
            book.line("withholding_deposit", withheld, Tax::OUTSIDE, party)?,
        ];
        book.post(
            date,
            source,
            id,
            format!("外注支払 {number} {title}"),
            debit,
            credit,
            false,
        )?;
    }
    Ok(())
}

fn depreciation_entries(conn: &Connection, book: &mut JournalBook, year: i32, as_of: Option<&str>) -> CoreResult<()> {
    let has_assets: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM fixed_assets)", [], |r| {
            r.get(0)
        })?;
    if !has_assets {
        return Ok(());
    }
    let annual = fixed_assets::depreciation_year_on(conn, year, as_of)?;
    for warning in annual.warnings {
        book.warn("depreciation_review", Source::Depreciation, 0, warning);
    }
    let year_end = format!("{year:04}-12-31");
    for row in annual.rows {
        let Some(amount) = row.deductible_depreciation.filter(|value| *value > 0) else {
            continue;
        };
        let source = Source::Depreciation;
        let date = row
            .disposed_date
            .filter(|date| date.starts_with(&format!("{year:04}-")))
            .unwrap_or_else(|| year_end.clone());
        let debit = vec![book.line("depreciation", amount, Tax::OUTSIDE, None)?];
        let credit = vec![book.line("fixed_asset", amount, Tax::OUTSIDE, None)?];
        book.post(
            date,
            source,
            row.asset_id,
            format!("減価償却 {} {}", row.asset_code, row.name),
            debit,
            credit,
            false,
        )?;
    }
    Ok(())
}

const FREEE: &[&str] = &[
    "[表題行]",
    "日付",
    "伝票番号",
    "決算整理仕訳",
    "借方勘定科目",
    "借方補助科目",
    "借方取引先",
    "借方税区分",
    "借方金額",
    "借方税額",
    "貸方勘定科目",
    "貸方補助科目",
    "貸方取引先",
    "貸方税区分",
    "貸方金額",
    "貸方税額",
    "摘要",
];
const MF: &[&str] = &[
    "取引No",
    "取引日",
    "借方勘定科目",
    "借方補助科目",
    "借方部門",
    "借方取引先",
    "借方税区分",
    "借方インボイス",
    "借方金額(円)",
    "借方税額",
    "貸方勘定科目",
    "貸方補助科目",
    "貸方部門",
    "貸方取引先",
    "貸方税区分",
    "貸方インボイス",
    "貸方金額(円)",
    "貸方税額",
    "摘要",
];
const YAYOI: &[&str] = &[
    "識別フラグ",
    "伝票No.",
    "決算",
    "取引日付",
    "借方勘定科目",
    "借方補助科目",
    "借方部門",
    "借方税区分",
    "借方金額",
    "借方税金額",
    "貸方勘定科目",
    "貸方補助科目",
    "貸方部門",
    "貸方税区分",
    "貸方金額",
    "貸方税金額",
    "摘要",
    "番号",
    "期日",
    "タイプ",
    "生成元",
    "仕訳メモ",
    "付箋1",
    "付箋2",
    "調整",
];
const STANDARD: &[&str] = &[
    "日付",
    "伝票番号",
    "行番号",
    "借方科目",
    "借方金額",
    "貸方科目",
    "貸方金額",
    "税区分",
    "摘要",
    "出典種別",
    "出典ID",
    "警告",
];

fn columns(format: Format) -> &'static [&'static str] {
    match format {
        Format::Freee => FREEE,
        Format::MfCloud => MF,
        Format::Yayoi => YAYOI,
        Format::StandardJournal => STANDARD,
    }
}

fn format_tax(tax: TaxClass, format: Format, credit_bps: Option<i64>) -> String {
    let rate = |rate| match (format, rate) {
        (Format::Freee, 8) => "8%（軽）".into(),
        (Format::MfCloud, 8) => "(軽)8%".into(),
        (Format::Yayoi, 8) => "軽減8%".into(),
        _ => format!("{rate}%"),
    };
    match (tax, format) {
        (TaxClass::Outside, _) => "対象外".into(),
        (TaxClass::ExemptSales, Format::MfCloud) => "非売".into(),
        (TaxClass::ExemptPurchase, Format::MfCloud) => "非仕".into(),
        (TaxClass::ExemptSales, Format::Freee | Format::Yayoi) => "非課売上".into(),
        (TaxClass::ExemptPurchase, Format::Freee | Format::Yayoi) => "非課仕入".into(),
        (TaxClass::ExemptSales, _) => "非課税売上".into(),
        (TaxClass::ExemptPurchase, _) => "非課税仕入".into(),
        (TaxClass::Sales(r), Format::Yayoi) => format!("課税売上内{}", rate(r)),
        (TaxClass::Sales(r), Format::MfCloud) => format!("課売 {}", rate(r)),
        (TaxClass::Sales(r), _) => format!("課税売上{}", rate(r)),
        (TaxClass::Purchase(r), Format::Freee) => match credit_bps {
            Some(0) => "対象外".into(),
            Some(bps) if bps < 10_000 => format!("課対仕入（控{}）{}", bps / 100, rate(r)),
            _ => format!("課対仕入{}", rate(r)),
        },
        (TaxClass::Purchase(r), Format::Yayoi) => {
            let deduction = match credit_bps {
                Some(10_000) => "適格".into(),
                Some(0) => "区分控不".into(),
                Some(bps) => format!("区分{}%", bps / 100),
                _ => String::new(),
            };
            format!("課対仕入内{}{deduction}", rate(r))
        }
        (TaxClass::Purchase(r), Format::MfCloud) => format!("課仕 {}", rate(r)),
        (TaxClass::Purchase(r), Format::StandardJournal) => match credit_bps {
            Some(bps) if bps < 10_000 => format!("課対仕入{}（控除{}%）", rate(r), bps / 100),
            _ => format!("課対仕入{}", rate(r)),
        },
    }
}

fn invoice_label(line: Option<&Line>) -> String {
    line.and_then(|line| line.invoice_bps)
        .map(|bps| match bps {
            10_000 => "適格".into(),
            0 => "控除なし".into(),
            _ => format!("{}％控除", bps / 100),
        })
        .unwrap_or_default()
}

struct CsvSide {
    name: String,
    sub: String,
    party: String,
    tax: String,
    amount: String,
    tax_amount: String,
}

impl CsvSide {
    fn from_line(line: Option<&Line>, format: Format) -> Self {
        let absent = if format == Format::Yayoi { "0" } else { "" };
        match line {
            Some(line) => Self {
                name: line.account_name.clone(),
                sub: line.sub_account.clone().unwrap_or_default(),
                party: line.counterparty.clone().unwrap_or_default(),
                tax: format_tax(line.tax, format, line.invoice_bps),
                amount: line.amount.to_string(),
                tax_amount: if format == Format::MfCloud {
                    String::new()
                } else {
                    if format == Format::Freee
                        && matches!(line.tax, TaxClass::Purchase(_))
                        && line.invoice_bps == Some(0)
                    {
                        "0".into()
                    } else {
                        line.tax_amount.unwrap_or(0).to_string()
                    }
                },
            },
            None => Self {
                name: String::new(),
                sub: String::new(),
                party: String::new(),
                tax: if format == Format::Yayoi {
                    "対象外".into()
                } else {
                    String::new()
                },
                amount: absent.into(),
                tax_amount: absent.into(),
            },
        }
    }
}

fn render_rows(book: &JournalBook, format: Format) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut warnings: BTreeMap<(Source, i64), Vec<&str>> = BTreeMap::new();
    for entry in &book.warnings {
        warnings
            .entry((entry.source, entry.source_id))
            .or_default()
            .push(entry.code);
    }
    let blank = String::new();
    for entry in &book.journal {
        let count = entry.debit.len().max(entry.credit.len());
        let date = entry.date.replace('-', "/");
        let no = entry.number.to_string();
        for index in 0..count {
            let d = entry.debit.get(index);
            let c = entry.credit.get(index);
            let dr = CsvSide::from_line(d, format);
            let cr = CsvSide::from_line(c, format);
            let row = match format {
                Format::Freee => vec![
                    "[明細行]".into(),
                    date.clone(),
                    no.clone(),
                    if entry.source == Source::Depreciation && entry.date.ends_with("-12-31") {
                        "1".into()
                    } else {
                        blank.clone()
                    },
                    dr.name,
                    dr.sub,
                    dr.party,
                    dr.tax,
                    dr.amount,
                    dr.tax_amount,
                    cr.name,
                    cr.sub,
                    cr.party,
                    cr.tax,
                    cr.amount,
                    cr.tax_amount,
                    entry.memo.clone(),
                ],
                Format::MfCloud => vec![
                    no.clone(),
                    date.clone(),
                    dr.name,
                    dr.sub,
                    blank.clone(),
                    dr.party,
                    dr.tax,
                    invoice_label(d),
                    dr.amount,
                    dr.tax_amount,
                    cr.name,
                    cr.sub,
                    blank.clone(),
                    cr.party,
                    cr.tax,
                    invoice_label(c),
                    cr.amount,
                    cr.tax_amount,
                    entry.memo.clone(),
                ],
                Format::Yayoi => {
                    let flag = if count == 1 {
                        "2000"
                    } else if index == 0 {
                        "2110"
                    } else if index + 1 == count {
                        "2101"
                    } else {
                        "2100"
                    };
                    vec![
                        flag.into(),
                        no.clone(),
                        blank.clone(),
                        date.clone(),
                        dr.name,
                        dr.sub,
                        blank.clone(),
                        dr.tax,
                        dr.amount,
                        dr.tax_amount,
                        cr.name,
                        cr.sub,
                        blank.clone(),
                        cr.tax,
                        cr.amount,
                        cr.tax_amount,
                        entry.memo.clone(),
                        blank.clone(),
                        blank.clone(),
                        if count == 1 { "0".into() } else { "3".into() },
                        blank.clone(),
                        blank.clone(),
                        "0".into(),
                        "0".into(),
                        "no".into(),
                    ]
                }
                Format::StandardJournal => vec![
                    date.clone(),
                    no.clone(),
                    (index + 1).to_string(),
                    dr.name,
                    dr.amount,
                    cr.name,
                    cr.amount,
                    [dr.tax, cr.tax]
                        .into_iter()
                        .filter(|tax| !tax.is_empty())
                        .collect::<Vec<_>>()
                        .join(" / "),
                    entry.memo.clone(),
                    entry.source.key().into(),
                    entry.source_id.to_string(),
                    warnings
                        .get(&(entry.source, entry.source_id))
                        .map_or_else(String::new, |codes| codes.join(" / ")),
                ],
            };
            rows.push(row);
        }
    }
    rows
}

#[derive(Serialize)]
pub struct Totals {
    pub(super) debit: i64,
    pub(super) credit: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingPreview {
    pub year: i32,
    pub format: Format,
    pub filename: String,
    pub columns: &'static [&'static str],
    pub rows: Vec<Vec<String>>,
    pub warnings: Vec<Warning>,
    pub totals: Totals,
    pub journals: Vec<Journal>,
}

impl AccountingPreview {
    pub fn csv(&self) -> String {
        let mut lines = Vec::with_capacity(self.rows.len() + 1);
        if self.format != Format::Yayoi {
            lines.push(
                self.columns
                    .iter()
                    .map(|v| escape_cell(v))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        for row in &self.rows {
            lines.push(
                row.iter()
                    .map(|v| escape_cell(v))
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        format!("\u{feff}{}", lines.join("\r\n"))
    }
}

pub fn preview(conn: &Connection, year: i32, format: Format) -> CoreResult<AccountingPreview> {
    let tx = conn.unchecked_transaction()?;
    let book = journals(&tx, year)?;
    tx.commit()?;
    render(book, year, format)
}

pub(super) fn journals(tx: &Connection, year: i32) -> CoreResult<JournalBook> {
    journals_on(tx, year, None)
}

pub(super) fn journals_on(tx: &Connection, year: i32, as_of: Option<&str>) -> CoreResult<JournalBook> {
    let mut book = JournalBook {
        journal: Vec::new(),
        warnings: Vec::new(),
        mappings: mappings(tx, year)?,
    };
    let key = format!("{year:04}");
    sales_entries(tx, &mut book, &key)?;
    payment_entries(tx, &mut book, &key)?;
    expense_entries(tx, &mut book, &key)?;
    subcontract_entries(tx, &mut book, &key)?;
    depreciation_entries(tx, &mut book, year, as_of)?;
    book.journal
        .sort_by(|a, b| (&a.date, a.source, a.source_id).cmp(&(&b.date, b.source, b.source_id)));
    Ok(book)
}

pub(super) fn render(mut book: JournalBook, year: i32, format: Format) -> CoreResult<AccountingPreview> {
    for (index, entry) in book.journal.iter_mut().enumerate() {
        entry.number = index + 1;
    }
    let debit = book
        .journal
        .iter()
        .flat_map(|entry| &entry.debit)
        .map(|row| i128::from(row.amount))
        .sum::<i128>();
    let credit = book
        .journal
        .iter()
        .flat_map(|entry| &entry.credit)
        .map(|row| i128::from(row.amount))
        .sum::<i128>();
    let rows = render_rows(&book, format);
    Ok(AccountingPreview {
        year,
        format,
        filename: format!("journal_{}_{year}.csv", format.key()),
        columns: columns(format),
        rows,
        warnings: book.warnings,
        totals: Totals {
            debit: yen_total(debit)?,
            credit: yen_total(credit)?,
        },
        journals: book.journal,
    })
}
