pub(crate) mod proposal;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use rusqlite::{params, Connection, Row, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::rules::{
    calendar,
    loader::list_packs,
    resolver::resolve_rules_on,
    schema::{CalendarTemplate, RulesV1},
};
use crate::services::{
    agenda::AgendaAlert,
    apportionment::{backup_deleted_row, yen_total},
};
use crate::util::{
    csv::{serialize_csv, CsvRow},
    dates::{
        diff_days, due_status, format_iso_date, today_iso, validate_exact_iso_date, DueStatus,
    },
    validate::{deserialize_patch, nullable_text, require_text},
};

const GENERAL: &str = "general_204";
const PROFESSIONAL: &str = "professional_tokurei";
const VENDORS: &str = "vendors";
const ORDERS: &str = "subcontractor_orders";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Vendor {
    pub id: i64,
    pub name: String,
    pub is_individual: bool,
    pub invoice_reg_no: Option<String>,
    pub withholding_required: bool,
    pub withholding_category: String,
    pub payment_terms_days: i64,
    pub my_number_collected: bool,
    pub my_number_collected_on: Option<String>,
    pub bank_note: Option<String>,
    pub is_active: bool,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VendorPatch {
    name: Option<String>,
    is_individual: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    invoice_reg_no: Option<Option<String>>,
    withholding_required: Option<bool>,
    withholding_category: Option<String>,
    payment_terms_days: Option<i64>,
    my_number_collected: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    my_number_collected_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    bank_note: Option<Option<String>>,
    is_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    note: Option<Option<String>>,
}

fn audit_vendor(vendor: &Vendor) -> Vendor {
    let mut snapshot = vendor.clone();
    snapshot.invoice_reg_no = vendor
        .invoice_reg_no
        .as_ref()
        .map(|number| hex::encode(Sha256::digest(number.as_bytes())));
    snapshot
}

fn backup_vendor(conn: &Connection, actor: &str, vendor: &Vendor) -> CoreResult<()> {
    let encrypted: Option<String> = conn.query_row(
        "SELECT email_encrypted FROM vendors WHERE id=?1",
        [vendor.id],
        |row| row.get(0),
    )?;
    let mut preimage = serde_json::to_value(vendor)?;
    preimage["emailEncrypted"] = json!(encrypted);
    backup_deleted_row(conn, actor, VENDORS, vendor.id, &preimage)
}

pub(crate) fn contains_personal_number(text: &str) -> bool {
    let mut digits = 0;
    for c in text.chars() {
        if c.is_ascii_digit() || ('０'..='９').contains(&c) {
            digits += 1;
            if digits == 12 {
                return true;
            }
        } else if !matches!(c, ' ' | '　' | '-' | '‐' | '－') {
            digits = 0;
        }
    }
    false
}

fn input_text(text: Option<String>) -> Option<String> {
    nullable_text(text.as_deref())
}

fn input_day(value: Option<String>) -> CoreResult<Option<String>> {
    input_text(value)
        .map(|value| validate_day(&value).map(|_| value))
        .transpose()
}

fn validate_day(value: &str) -> CoreResult<NaiveDate> {
    let day = validate_exact_iso_date(value)?;
    if !(2000..=2100).contains(&day.year()) {
        return Err(CoreError::validation(
            "日付は2000年から2100年の間で入力してください",
        ));
    }
    Ok(day)
}

fn vendor_rows(conn: &Connection, id: Option<i64>) -> CoreResult<Vec<Vendor>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, is_individual, invoice_reg_no, withholding_required, withholding_category,
                payment_terms_days, my_number_collected, my_number_collected_on, bank_note, is_active,
                note, created_at, updated_at
         FROM vendors WHERE (?1 IS NULL OR id = ?1) ORDER BY is_active DESC, name, id",
    )?;
    let rows = stmt.query_map([id], |r| {
        Ok(Vendor {
            id: r.get(0)?,
            name: r.get(1)?,
            is_individual: r.get(2)?,
            invoice_reg_no: r.get(3)?,
            withholding_required: r.get(4)?,
            withholding_category: r.get(5)?,
            payment_terms_days: r.get(6)?,
            my_number_collected: r.get(7)?,
            my_number_collected_on: r.get(8)?,
            bank_note: r.get(9)?,
            is_active: r.get(10)?,
            note: r.get(11)?,
            created_at: r.get(12)?,
            updated_at: r.get(13)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn list_vendors(conn: &Connection) -> CoreResult<Vec<Vendor>> {
    vendor_rows(conn, None)
}

pub fn get_vendor(conn: &Connection, id: i64) -> CoreResult<Option<Vendor>> {
    Ok(vendor_rows(conn, Some(id))?.pop())
}

pub fn save_vendor(
    conn: &mut Connection,
    id: Option<i64>,
    p: VendorPatch,
    actor: &str,
) -> CoreResult<Vendor> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = id
        .map(|id| get_vendor(&tx, id)?.ok_or_else(|| CoreError::not_found("外注先がありません")))
        .transpose()?;
    let name = require_text(
        p.name
            .as_deref()
            .or_else(|| old.as_ref().map(|v| v.name.as_str())),
        "外注先名",
    )?;
    let individual = p
        .is_individual
        .or_else(|| old.as_ref().map(|v| v.is_individual))
        .unwrap_or(true);
    let number = input_text(
        p.invoice_reg_no
            .unwrap_or_else(|| old.as_ref().and_then(|v| v.invoice_reg_no.clone())),
    );
    let required = p
        .withholding_required
        .or_else(|| old.as_ref().map(|v| v.withholding_required))
        .unwrap_or(false);
    let category = p
        .withholding_category
        .as_deref()
        .or_else(|| old.as_ref().map(|v| v.withholding_category.as_str()))
        .unwrap_or(GENERAL);
    let terms = p
        .payment_terms_days
        .or_else(|| old.as_ref().map(|v| v.payment_terms_days))
        .unwrap_or(30);
    let collected = p
        .my_number_collected
        .or_else(|| old.as_ref().map(|v| v.my_number_collected))
        .unwrap_or(false);
    let collected_on = input_day(
        p.my_number_collected_on
            .unwrap_or_else(|| old.as_ref().and_then(|v| v.my_number_collected_on.clone())),
    )?;
    let bank_note = input_text(
        p.bank_note
            .unwrap_or_else(|| old.as_ref().and_then(|v| v.bank_note.clone())),
    );
    let active = p
        .is_active
        .or_else(|| old.as_ref().map(|v| v.is_active))
        .unwrap_or(true);
    let note = input_text(
        p.note
            .unwrap_or_else(|| old.as_ref().and_then(|v| v.note.clone())),
    );
    if [Some(name.as_str()), bank_note.as_deref(), note.as_deref()]
        .into_iter()
        .flatten()
        .any(contains_personal_number)
    {
        return Err(CoreError::validation(
            "個人番号は入力できません。収集状況だけを記録してください",
        ));
    }
    if !matches!(category, GENERAL | PROFESSIONAL)
        || !(1..=60).contains(&terms)
        || (!collected && collected_on.is_some())
        || number.as_deref().is_some_and(|n| {
            n.len() != 14
                || !n.starts_with('T')
                || !n.as_bytes().iter().skip(1).all(u8::is_ascii_digit)
        })
    {
        return Err(CoreError::validation(
            "外注先の登録番号・支払条件・個人番号の収集状況を確認してください",
        ));
    }
    let updated_at: String = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |row| row.get(0))?;
    let data = params![
        name,
        individual,
        number,
        required,
        category,
        terms,
        collected,
        collected_on,
        bank_note,
        active,
        note,
        id,
        updated_at
    ];
    let saved_id = match &old {
        Some(old) => {
            if old.is_individual != individual {
                let has_orders: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM subcontractor_orders WHERE vendor_id=?1)",
                    [old.id],
                    |r| r.get(0),
                )?;
                if has_orders {
                    return Err(CoreError::conflict(
                        "vendor_has_orders",
                        "発注履歴のある外注先の個人・法人区分は変更できません",
                    ));
                }
            }
            backup_vendor(&tx, actor, old)?;
            let after = Vendor {
                id: old.id,
                name: name.clone(),
                is_individual: individual,
                invoice_reg_no: number.clone(),
                withholding_required: required,
                withholding_category: category.into(),
                payment_terms_days: terms,
                my_number_collected: collected,
                my_number_collected_on: collected_on.clone(),
                bank_note: bank_note.clone(),
                is_active: active,
                note: note.clone(),
                created_at: old.created_at.clone(),
                updated_at: updated_at.clone(),
            };
            write_audit(
                &tx,
                actor,
                "update",
                VENDORS,
                Some(old.id.to_string()),
                Some(&audit_vendor(old)),
                Some(&audit_vendor(&after)),
            )?;
            tx.execute(
                "UPDATE vendors SET name=?1, is_individual=?2, invoice_reg_no=?3, withholding_required=?4,
                 withholding_category=?5, payment_terms_days=?6, my_number_collected=?7, my_number_collected_on=?8,
                 bank_note=?9, is_active=?10, note=?11, updated_at=?13 WHERE id=?12", data,
            )?;
            old.id
        }
        None => {
            tx.execute(
                "INSERT INTO vendors (name,is_individual,invoice_reg_no,withholding_required,withholding_category,
                 payment_terms_days,my_number_collected,my_number_collected_on,bank_note,is_active,note,id,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)", data,
            )?;
            tx.last_insert_rowid()
        }
    };
    let saved =
        get_vendor(&tx, saved_id)?.ok_or_else(|| CoreError::not_found("外注先がありません"))?;
    if old.is_none() {
        write_audit::<(), _>(
            &tx,
            actor,
            "create",
            VENDORS,
            Some(saved_id.to_string()),
            None,
            Some(&audit_vendor(&saved)),
        )?;
    }
    tx.commit()?;
    Ok(saved)
}

pub fn delete_vendor(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_vendor(&tx, id)? else {
        return Ok(false);
    };
    let has_orders: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM subcontractor_orders WHERE vendor_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    if has_orders {
        return Err(CoreError::conflict(
            "vendor_has_orders",
            "発注履歴があるため、外注先を無効にしてください",
        ));
    }
    backup_vendor(&tx, actor, &old)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        VENDORS,
        Some(id.to_string()),
        Some(&audit_vendor(&old)),
        None,
    )?;
    tx.execute("DELETE FROM vendors WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Subcontract {
    pub id: i64,
    pub order_no: String,
    pub vendor_id: i64,
    pub vendor_name: String,
    pub title: String,
    pub ordered_on: String,
    pub terms_notified_on: Option<String>,
    pub delivered_on: Option<String>,
    pub accepted_on: Option<String>,
    pub due_date: String,
    pub gross_amount: i64,
    pub tax_amount: Option<i64>,
    pub withholding_tax: i64,
    pub net_payable: i64,
    pub status: String,
    pub paid_on: Option<String>,
    pub withholding_remitted_on: Option<String>,
    pub payment_record_note: Option<String>,
    pub expense_id: Option<i64>,
    pub expense_link_origin: Option<String>,
    pub terms_attachment_id: Option<i64>,
    pub shiharai_chosho_issued: bool,
    pub expected_delivery_on: Option<String>,
    pub delivery_place: Option<String>,
    pub inspection_required: bool,
    pub inspection_due_on: Option<String>,
    pub payment_method: Option<String>,
    pub withholding_special_approved: bool,
    pub obligation_confirmed_on: Option<String>,
    pub reportable_reward: Option<i64>,
    pub withholding_category: String,
    pub is_individual: bool,
    pub created_at: String,
    pub updated_at: String,
    pub warnings: Vec<&'static str>,
    pub deadline_is_estimated: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubcontractPatch {
    order_no: Option<String>,
    vendor_id: Option<i64>,
    title: Option<String>,
    ordered_on: Option<String>,
    due_date: Option<String>,
    gross_amount: Option<i64>,
    withholding_tax: Option<i64>,
    net_payable: Option<i64>,
    status: Option<String>,
    inspection_required: Option<bool>,
    withholding_special_approved: Option<bool>,
    shiharai_chosho_issued: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    terms_notified_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    delivered_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    accepted_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    tax_amount: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    paid_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    withholding_remitted_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    payment_record_note: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    expense_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    terms_attachment_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    expected_delivery_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    delivery_place: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    inspection_due_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    payment_method: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    obligation_confirmed_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    reportable_reward: Option<Option<i64>>,
}

fn read_order(r: &Row<'_>) -> rusqlite::Result<Subcontract> {
    Ok(Subcontract {
        id: r.get(0)?,
        order_no: r.get(1)?,
        vendor_id: r.get(2)?,
        vendor_name: r.get(3)?,
        title: r.get(4)?,
        ordered_on: r.get(5)?,
        terms_notified_on: r.get(6)?,
        delivered_on: r.get(7)?,
        accepted_on: r.get(8)?,
        due_date: r.get(9)?,
        gross_amount: r.get(10)?,
        tax_amount: r.get(11)?,
        withholding_tax: r.get(12)?,
        net_payable: r.get(13)?,
        status: r.get(14)?,
        paid_on: r.get(15)?,
        withholding_remitted_on: r.get(16)?,
        payment_record_note: r.get(17)?,
        expense_id: r.get(18)?,
        terms_attachment_id: r.get(19)?,
        shiharai_chosho_issued: r.get(20)?,
        expected_delivery_on: r.get(21)?,
        delivery_place: r.get(22)?,
        inspection_required: r.get(23)?,
        inspection_due_on: r.get(24)?,
        payment_method: r.get(25)?,
        withholding_special_approved: r.get(26)?,
        obligation_confirmed_on: r.get(27)?,
        reportable_reward: r.get(28)?,
        withholding_category: r.get(29)?,
        is_individual: r.get(30)?,
        created_at: r.get(31)?,
        updated_at: r.get(32)?,
        expense_link_origin: r.get(33)?,
        ..Subcontract::default()
    })
}

fn order_rows(conn: &Connection, id: Option<i64>) -> CoreResult<Vec<Subcontract>> {
    let mut stmt = conn.prepare(
        "SELECT o.id, o.order_no, o.vendor_id, v.name, o.title, o.ordered_on, o.terms_notified_on,
                o.delivered_on, o.accepted_on, o.due_date, o.gross_amount, o.tax_amount,
                o.withholding_tax, o.net_payable, o.status, o.paid_on, o.withholding_remitted_on,
                o.payment_record_note, o.expense_id, o.terms_attachment_id, o.shiharai_chosho_issued,
                o.expected_delivery_on, o.delivery_place, o.inspection_required, o.inspection_due_on,
                o.payment_method, o.withholding_special_approved, o.obligation_confirmed_on, o.reportable_reward,
                COALESCE(o.withholding_category_at_order,v.withholding_category), v.is_individual, o.created_at, o.updated_at,
                CASE WHEN o.expense_id IS NOT NULL THEN o.expense_link_origin END
         FROM subcontractor_orders o JOIN vendors v ON o.vendor_id=v.id
         WHERE (?1 IS NULL OR o.id=?1) ORDER BY o.ordered_on DESC, o.id DESC",
    )?;
    let rows = stmt.query_map([id], read_order)?;
    rows.map(|row| {
        let mut order = row?;
        order.check_terms()?;
        Ok(order)
    })
    .collect()
}

impl Subcontract {
    fn check_terms(&mut self) -> CoreResult<()> {
        let delivery = self
            .delivered_on
            .as_deref()
            .or(self.expected_delivery_on.as_deref());
        self.deadline_is_estimated =
            self.is_individual && self.delivered_on.is_none() && delivery.is_some();
        if self.status == "cancelled" {
            return Ok(());
        }
        if self.terms_notified_on.is_none() {
            self.warnings.push("terms_not_notified");
        }
        if let Some(delivery) = delivery.filter(|_| self.is_individual) {
            if diff_days(&self.due_date, delivery)? >= 60 {
                self.warnings.push("payment_due_exceeds_60_days");
            }
            if let Some(paid) = self.paid_on.as_deref() {
                if diff_days(paid, delivery)? >= 60 {
                    self.warnings.push("payment_late_beyond_60_days");
                }
            }
        }
        if self
            .paid_on
            .as_ref()
            .is_some_and(|day| day > &self.due_date)
        {
            self.warnings.push("payment_after_due_date");
        }
        Ok(())
    }

    fn apply(mut self, p: SubcontractPatch) -> CoreResult<Self> {
        self.order_no = require_text(Some(&p.order_no.unwrap_or(self.order_no)), "発注番号")?;
        self.vendor_id = p.vendor_id.unwrap_or(self.vendor_id);
        self.title = require_text(Some(&p.title.unwrap_or(self.title)), "委託内容")?;
        self.ordered_on = p.ordered_on.unwrap_or(self.ordered_on);
        self.due_date = p.due_date.unwrap_or(self.due_date);
        self.gross_amount = p.gross_amount.unwrap_or(self.gross_amount);
        self.withholding_tax = p.withholding_tax.unwrap_or(self.withholding_tax);
        self.status = p.status.unwrap_or(self.status);
        self.inspection_required = p.inspection_required.unwrap_or(self.inspection_required);
        self.withholding_special_approved = p
            .withholding_special_approved
            .unwrap_or(self.withholding_special_approved);
        self.shiharai_chosho_issued = p
            .shiharai_chosho_issued
            .unwrap_or(self.shiharai_chosho_issued);
        self.terms_notified_on = input_day(p.terms_notified_on.unwrap_or(self.terms_notified_on))?;
        self.delivered_on = input_day(p.delivered_on.unwrap_or(self.delivered_on))?;
        self.accepted_on = input_day(p.accepted_on.unwrap_or(self.accepted_on))?;
        self.paid_on = input_day(p.paid_on.unwrap_or(self.paid_on))?;
        self.withholding_remitted_on = input_day(
            p.withholding_remitted_on
                .unwrap_or(self.withholding_remitted_on),
        )?;
        self.expected_delivery_on =
            input_day(p.expected_delivery_on.unwrap_or(self.expected_delivery_on))?;
        self.obligation_confirmed_on = input_day(
            p.obligation_confirmed_on
                .unwrap_or(self.obligation_confirmed_on),
        )?;
        self.inspection_due_on = input_day(p.inspection_due_on.unwrap_or(self.inspection_due_on))?;
        self.delivery_place = input_text(p.delivery_place.unwrap_or(self.delivery_place));
        self.payment_record_note =
            input_text(p.payment_record_note.unwrap_or(self.payment_record_note));
        self.payment_method = input_text(p.payment_method.unwrap_or(self.payment_method));
        self.tax_amount = p.tax_amount.unwrap_or(self.tax_amount);
        self.expense_id = p.expense_id.unwrap_or(self.expense_id);
        self.terms_attachment_id = p.terms_attachment_id.unwrap_or(self.terms_attachment_id);
        self.reportable_reward = p.reportable_reward.unwrap_or(self.reportable_reward);
        validate_day(&self.ordered_on)?;
        validate_day(&self.due_date)?;
        if self.gross_amount <= 0
            || self.withholding_tax < 0
            || self.withholding_tax > self.gross_amount
            || [self.tax_amount, self.reportable_reward]
                .into_iter()
                .flatten()
                .any(|amount| amount < 0 || amount > self.gross_amount)
        {
            return Err(CoreError::validation(
                "報酬額・消費税・源泉徴収額を確認してください",
            ));
        }
        self.net_payable = self.gross_amount - self.withholding_tax;
        if p.net_payable
            .is_some_and(|amount| amount != self.net_payable)
        {
            return Err(CoreError::validation(
                "差引支払額は報酬額から源泉徴収額を引いた金額です",
            ));
        }
        if self.inspection_required && self.inspection_due_on.is_none() {
            return Err(CoreError::validation(
                "検査を行う場合は検査完了期日を入力してください",
            ));
        }
        if !self.inspection_required {
            self.inspection_due_on = None;
        }
        if self
            .payment_method
            .as_deref()
            .is_some_and(|method| !matches!(method, "bank_transfer" | "cash"))
        {
            return Err(CoreError::validation(
                "支払方法は銀行振込・現金から選択してください",
            ));
        }
        if !matches!(
            self.status.as_str(),
            "draft" | "ordered" | "delivered" | "accepted" | "paid" | "cancelled"
        ) || (self.status == "paid") != self.paid_on.is_some()
            || (self.status == "delivered" && self.delivered_on.is_none())
            || (self.status == "accepted"
                && (self.delivered_on.is_none() || self.accepted_on.is_none()))
            || self.due_date < self.ordered_on
            || self.paid_on.as_ref().is_some_and(|d| d < &self.ordered_on)
            || self
                .expected_delivery_on
                .as_ref()
                .is_some_and(|d| d < &self.ordered_on)
            || self
                .delivered_on
                .as_ref()
                .is_some_and(|d| d < &self.ordered_on)
            || self
                .obligation_confirmed_on
                .as_ref()
                .is_some_and(|d| d < &self.ordered_on)
            || self.accepted_on.as_ref().is_some_and(|d| {
                self.delivered_on
                    .as_ref()
                    .is_none_or(|delivered| d < delivered)
            })
            || self.withholding_remitted_on.as_ref().is_some_and(|d| {
                self.withholding_tax == 0 || self.paid_on.as_ref().is_none_or(|paid| d < paid)
            })
        {
            return Err(CoreError::validation(
                "発注の状態と日付の順序を確認してください",
            ));
        }
        if [
            Some(self.order_no.as_str()),
            Some(self.title.as_str()),
            self.delivery_place.as_deref(),
            self.payment_record_note.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(contains_personal_number)
        {
            return Err(CoreError::validation("発注情報に個人番号は入力できません"));
        }
        Ok(self)
    }
}

pub fn list_orders(conn: &Connection) -> CoreResult<Vec<Subcontract>> {
    order_rows(conn, None)
}

pub fn get_order(conn: &Connection, id: i64) -> CoreResult<Option<Subcontract>> {
    Ok(order_rows(conn, Some(id))?.pop())
}

fn ensure_expense_unlinked(conn: &Connection, expense: i64) -> CoreResult<()> {
    let linked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM subcontractor_orders WHERE expense_id=?1)
             OR EXISTS(SELECT 1 FROM withdrawal_allocations WHERE expense_id=?1 AND active=1)
             OR EXISTS(SELECT 1 FROM fixed_assets WHERE expense_id=?1)
             OR EXISTS(SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=?1 AND status='confirmed')
             OR EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id=?1)
             OR EXISTS(SELECT 1 FROM payroll_payments WHERE expense_id=?1)",
        [expense],
        |r| r.get(0),
    )?;
    if linked {
        return Err(super::records::conflict("expense_already_linked"));
    }
    Ok(())
}

fn guard_order(
    conn: &Connection,
    actor: &str,
    id: Option<i64>,
    old: Option<&Subcontract>,
    new: Option<&Subcontract>,
) -> CoreResult<()> {
    let before = old.and_then(|o| o.expense_id);
    let after = new.and_then(|o| o.expense_id);
    let mut linked = super::expenses::linked_expense_dates(conn, before, after)?;
    let mut years = Vec::new();
    for expense in before.into_iter().chain(after.filter(|_| after != before)) {
        super::expenses::linked_periods(conn, expense, &mut linked, &mut years)?;
    }
    let dates: Vec<_> = old.into_iter().chain(new)
        .filter_map(|o| o.paid_on.as_deref())
        .chain(linked.iter().map(String::as_str))
        .collect();
    super::period_guard::assert_writable(
        conn,
        actor,
        super::period_guard::Touch { entity: ORDERS, entity_id: id, dates: &dates, years: &years },
    )
}

pub fn save_order(
    conn: &mut Connection,
    id: Option<i64>,
    p: SubcontractPatch,
    actor: &str,
) -> CoreResult<Subcontract> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = save_order_in_tx(&tx, id, p, actor, false)?;
    tx.commit()?;
    Ok(saved)
}

fn check_reconciled(c: &Connection, id: i64) -> CoreResult<()> {
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM withdrawal_allocations WHERE subcontract_order_id=?1
        AND active=1 AND applied=1)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(super::records::conflict("subcontract_payment_reconciled"));
    }
    Ok(())
}

pub(crate) fn reconcile_order(
    c: &Connection,
    id: i64,
    patch: serde_json::Value,
    actor: &str,
) -> CoreResult<()> {
    save_order_in_tx(c, Some(id), super::records::input(patch)?, actor, true)?;
    Ok(())
}

fn save_order_in_tx(
    tx: &Connection,
    id: Option<i64>,
    p: SubcontractPatch,
    actor: &str,
    reconciling: bool,
) -> CoreResult<Subcontract> {
    let old = id
        .map(|id| get_order(tx, id)?.ok_or_else(|| CoreError::not_found("外注発注がありません")))
        .transpose()?;
    if !reconciling {
        if let Some(o) = &old {
            if p.status.as_ref().is_some_and(|s| *s != o.status)
                || p.paid_on.as_ref().is_some_and(|v| *v != o.paid_on)
                || p.gross_amount.is_some_and(|v| v != o.gross_amount)
                || p.withholding_tax.is_some_and(|v| v != o.withholding_tax)
            {
                check_reconciled(tx, o.id)?;
            }
        }
    }
    let mut o = old
        .clone()
        .unwrap_or_else(|| Subcontract {
            status: "ordered".into(),
            ..Subcontract::default()
        })
        .apply(p)?;
    if old.as_ref().and_then(|x| x.expense_id) != o.expense_id {
        if let Some(expense) = o.expense_id {
            ensure_expense_unlinked(tx, expense)?;
        }
        o.expense_link_origin = o.expense_id.map(|_| "manual".into());
    }
    guard_order(tx, actor, id, old.as_ref(), Some(&o))?;
    let vendor = get_vendor(tx, o.vendor_id)?
        .ok_or_else(|| CoreError::validation("外注先を選択してください"))?;
    let same_vendor = old.as_ref().filter(|old| old.vendor_id == vendor.id);
    if !vendor.is_active && same_vendor.is_none() {
        return Err(CoreError::validation("有効な外注先を選択してください"));
    }
    o.withholding_category = same_vendor.map_or(vendor.withholding_category, |old| {
        old.withholding_category.clone()
    });
    o.vendor_name = vendor.name;
    o.is_individual = vendor.is_individual;
    o.updated_at = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |row| row.get(0))?;
    o.warnings.clear();
    o.check_terms()?;
    let (duplicate, expense_exists, terms_exist): (bool, bool, bool) = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM subcontractor_orders WHERE order_no=?1 AND (?2 IS NULL OR id<>?2)),
                (?3 IS NULL OR EXISTS(SELECT 1 FROM expenses WHERE id=?3)),
                (?4 IS NULL OR EXISTS(SELECT 1 FROM attachments WHERE id=?4 AND deleted_at IS NULL))",
        params![o.order_no, id, o.expense_id, o.terms_attachment_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if duplicate {
        return Err(CoreError::conflict(
            "duplicate_order_no",
            "同じ発注番号が使われています",
        ));
    }
    if !expense_exists || !terms_exist {
        return Err(CoreError::validation(
            "関連する経費または証憑が見つかりません",
        ));
    }
    let data = params![
        o.order_no,
        o.vendor_id,
        o.title,
        o.ordered_on,
        o.terms_notified_on,
        o.delivered_on,
        o.accepted_on,
        o.due_date,
        o.gross_amount,
        o.tax_amount,
        o.withholding_tax,
        o.net_payable,
        o.status,
        o.paid_on,
        o.withholding_remitted_on,
        o.payment_record_note,
        o.expense_id,
        o.terms_attachment_id,
        o.shiharai_chosho_issued,
        o.expected_delivery_on,
        o.delivery_place,
        o.inspection_required,
        o.inspection_due_on,
        o.payment_method,
        o.withholding_special_approved,
        o.obligation_confirmed_on,
        o.reportable_reward,
        o.withholding_category,
        id,
        o.updated_at,
        o.expense_link_origin
    ];
    let saved_id = match &old {
        Some(old) => {
            backup_deleted_row(tx, actor, ORDERS, old.id, old)?;
            write_audit(
                tx,
                actor,
                "update",
                ORDERS,
                Some(old.id.to_string()),
                Some(old),
                Some(&o),
            )?;
            tx.execute(
                "UPDATE subcontractor_orders SET order_no=?1,vendor_id=?2,title=?3,ordered_on=?4,
                 terms_notified_on=?5,delivered_on=?6,accepted_on=?7,due_date=?8,gross_amount=?9,
                 tax_amount=?10,withholding_tax=?11,net_payable=?12,status=?13,paid_on=?14,
                 withholding_remitted_on=?15,payment_record_note=?16,expense_id=?17,terms_attachment_id=?18,
                 shiharai_chosho_issued=?19,expected_delivery_on=?20,delivery_place=?21,inspection_required=?22,
                 inspection_due_on=?23,payment_method=?24,withholding_special_approved=?25,obligation_confirmed_on=?26,
                 reportable_reward=?27,withholding_category_at_order=?28,updated_at=?30,expense_link_origin=?31 WHERE id=?29", data,
            )?;
            old.id
        }
        None => {
            tx.execute(
                "INSERT INTO subcontractor_orders (order_no,vendor_id,title,ordered_on,terms_notified_on,
                 delivered_on,accepted_on,due_date,gross_amount,tax_amount,withholding_tax,net_payable,status,
                 paid_on,withholding_remitted_on,payment_record_note,expense_id,terms_attachment_id,shiharai_chosho_issued,
                 expected_delivery_on,delivery_place,inspection_required,inspection_due_on,payment_method,
                 withholding_special_approved,obligation_confirmed_on,reportable_reward,withholding_category_at_order,id,updated_at,expense_link_origin)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,
                         ?23,?24,?25,?26,?27,?28,?29,?30,?31)", data,
            )?;
            tx.last_insert_rowid()
        }
    };
    let saved =
        get_order(tx, saved_id)?.ok_or_else(|| CoreError::not_found("外注発注がありません"))?;
    if old.is_none() {
        write_audit::<(), _>(
            tx,
            actor,
            "create",
            ORDERS,
            Some(saved_id.to_string()),
            None,
            Some(&saved),
        )?;
    }
    Ok(saved)
}

pub fn delete_order(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = get_order(&tx, id)? else {
        return Ok(false);
    };
    check_reconciled(&tx, id)?;
    let has_documents: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM issued_documents WHERE subcontractor_order_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    if has_documents {
        return Err(CoreError::conflict(
            "subcontract_has_issued_document",
            "発行済みの外注書類があるため削除できません",
        ));
    }
    guard_order(&tx, actor, Some(id), Some(&old), None)?;
    backup_deleted_row(&tx, actor, ORDERS, id, &old)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        ORDERS,
        Some(id.to_string()),
        Some(&old),
        None,
    )?;
    tx.execute("DELETE FROM subcontractor_orders WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}

pub(crate) struct WithholdingDue {
    pub order_id: i64,
    pub vendor_id: i64,
    pub title: String,
    pub due_date: String,
    pub amount: i64,
}

fn withholding_deadline(paid: NaiveDate, special: bool) -> (i32, u32, u32) {
    match (special, paid.month()) {
        (true, 1..=6) => (paid.year(), 7, 10),
        (true, _) => (paid.year() + 1, 1, 20),
        (false, 12) => (paid.year() + 1, 1, 10),
        (false, month) => (paid.year(), month + 1, 10),
    }
}

pub(super) fn withholding_dates(
    conn: &Connection,
) -> CoreResult<impl FnMut(NaiveDate, bool, &str) -> CoreResult<String> + '_> {
    let mut local_holidays = BTreeMap::<(i32, u32, u32), BTreeSet<String>>::new();
    let packs = list_packs(conn, None)?;
    Ok(move |paid, approved, category: &str| {
        let special = approved && category == PROFESSIONAL;
        let (year, month, day) = withholding_deadline(paid, special);
        if let std::collections::btree_map::Entry::Vacant(entry) =
            local_holidays.entry((year, month, day))
        {
            let mut dates = BTreeSet::new();
            if let Some(pack) = packs
                .iter()
                .filter(|p| p.is_active && p.fiscal_year <= year)
                .max_by_key(|p| p.fiscal_year)
            {
                let resolved = resolve_rules_on(
                    conn,
                    pack.fiscal_year,
                    &format!("{year:04}-{month:02}-{day:02}"),
                )?;
                let rules: RulesV1 = serde_json::from_value(resolved.rules)?;
                dates.extend(rules.calendar.holidays);
            }
            entry.insert(dates);
        }
        let template = CalendarTemplate {
            key: "subcontract_withholding".into(),
            title: String::new(),
            year_offset: 0,
            month,
            day,
            shift_to_business_day: true,
            source_id: "S7".into(),
        };
        let holidays = local_holidays[&(year, month, day)]
            .iter()
            .map(String::as_str)
            .collect();
        calendar::due_date(&template, year, &holidays)
    })
}

pub(crate) fn outstanding_withholding(
    conn: &Connection,
    as_of: &str,
    include_future: bool,
) -> CoreResult<Vec<WithholdingDue>> {
    let mut stmt = conn.prepare(
        "SELECT o.id,o.vendor_id,o.title,o.paid_on,o.withholding_tax,o.withholding_special_approved,
                COALESCE(o.withholding_category_at_order,v.withholding_category)
           FROM subcontractor_orders o JOIN vendors v ON v.id=o.vendor_id
          WHERE o.status='paid' AND o.withholding_tax>0 AND o.paid_on IS NOT NULL
            AND (?2 OR o.paid_on<=?1) AND (o.withholding_remitted_on IS NULL OR o.withholding_remitted_on>?1)
          ORDER BY o.paid_on,o.id",
    )?;
    let mut rows = stmt.query(params![as_of, include_future])?;
    let mut result = Vec::new();
    let mut due_date = withholding_dates(conn)?;
    while let Some(row) = rows.next()? {
        let paid = validate_day(&row.get::<_, String>(3)?)?;
        result.push(WithholdingDue {
            order_id: row.get(0)?,
            vendor_id: row.get(1)?,
            title: row.get(2)?,
            due_date: due_date(paid, row.get(5)?, &row.get::<_, String>(6)?)?,
            amount: row.get(4)?,
        });
    }
    Ok(result)
}

pub fn agenda_alerts(
    conn: &Connection,
    today: &str,
    soon_days: i64,
) -> CoreResult<Vec<AgendaAlert>> {
    let today = format_iso_date(validate_day(today.get(..10).unwrap_or_default())?);
    let mut alerts = Vec::new();
    for due in outstanding_withholding(conn, &today, false)? {
        let severity = match due_status(Some(&due.due_date), &today, soon_days)? {
            DueStatus::Overdue => "overdue",
            DueStatus::DueSoon => "due_soon",
            _ => continue,
        };
        alerts.push(AgendaAlert {
            kind: "subcontract_withholding".into(),
            severity: severity.into(),
            title: format!("外注の源泉所得税・復興特別所得税の納付・{}", due.title),
            due_date: Some(due.due_date),
            reference: BTreeMap::from([
                ("orderId".into(), json!(due.order_id)),
                ("vendorId".into(), json!(due.vendor_id)),
                ("amount".into(), json!(due.amount)),
            ]),
        });
    }
    for order in list_orders(conn)? {
        if matches!(order.status.as_str(), "draft" | "cancelled") || order.ordered_on > today {
            continue;
        }
        for &warning in &order.warnings {
            let (kind, text) = match warning {
                "terms_not_notified" => ("subcontract_terms_missing", "取引条件の明示日を確認"),
                "payment_due_exceeds_60_days" => (
                    "subcontract_payment_terms",
                    "受領日を含む60日以内に支払期日を設定",
                ),
                "payment_late_beyond_60_days" => (
                    "subcontract_payment_terms",
                    "実支払が受領日を含む60日を超過",
                ),
                "payment_after_due_date" => {
                    ("subcontract_payment_terms", "実支払が設定した期日を超過")
                }
                _ => continue,
            };
            alerts.push(AgendaAlert {
                kind: kind.into(),
                severity: if order.deadline_is_estimated {
                    "info"
                } else {
                    "due_soon"
                }
                .into(),
                title: format!("{text}・{}", order.title),
                due_date: Some(if kind == "subcontract_terms_missing" {
                    order.ordered_on.clone()
                } else {
                    order.due_date.clone()
                }),
                reference: BTreeMap::from([
                    ("orderId".into(), json!(order.id)),
                    ("vendorId".into(), json!(order.vendor_id)),
                ]),
            });
        }
    }
    Ok(alerts)
}

const REPORT_GUIDANCE: &str =
    "提出準備用です。報酬の区分と支払者の源泉徴収義務等を確認し、必要に応じて税理士等に確認してください。";
const REPORTS: &str = "received_withholding_reports";
const REPORT_THRESHOLD: i64 = 50_000;

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReportBasis {
    Confirmed,
    Cash,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissingReportData {
    pub confirmed_on_null: usize,
    pub reportable_reward_null: usize,
}

#[derive(Default)]
struct OutgoingAmounts {
    order_count: usize,
    amount: i128,
    unpaid: i128,
    withholding: i128,
    uncollected: i128,
    threshold_amount: i128,
    consumption_tax: i128,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingReportRow {
    pub vendor_id: i64,
    pub vendor_name: String,
    pub withholding_category: String,
    pub order_count: usize,
    pub total_amount: i64,
    pub unpaid_amount: i64,
    pub withholding_tax: i64,
    pub uncollected_tax: i64,
    pub threshold_amount: i64,
    pub consumption_tax: i64,
    pub threshold: Option<i64>,
    pub subject: Option<bool>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingReportTotals {
    total_amount: i64,
    unpaid_amount: i64,
    withholding_tax: i64,
    uncollected_tax: i64,
    subject_count: Option<usize>,
    below_threshold_count: Option<usize>,
    unclassified_count: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TotalsTableAmounts {
    recipient_count: usize,
    total_amount: i64,
    withholding_tax: i64,
}

impl TotalsTableAmounts {
    fn include(&mut self, row: &OutgoingReportRow) -> CoreResult<()> {
        self.recipient_count += 1;
        self.total_amount =
            yen_total(i128::from(self.total_amount) + i128::from(row.total_amount))?;
        self.withholding_tax =
            yen_total(i128::from(self.withholding_tax) + i128::from(row.withholding_tax))?;
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TotalsTableRow {
    withholding_category: String,
    overall: TotalsTableAmounts,
    above_threshold: TotalsTableAmounts,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingReport {
    pub year: i32,
    pub as_of: String,
    pub prepared_on: String,
    pub basis: ReportBasis,
    pub label: &'static str,
    pub guidance: &'static str,
    pub tax_excluded: bool,
    pub rows: Vec<OutgoingReportRow>,
    pub missing: MissingReportData,
    pub totals: OutgoingReportTotals,
    pub totals_table: Option<Vec<TotalsTableRow>>,
}

fn report_year(year: i32) -> CoreResult<i32> {
    crate::rules::schema::valid_year(year)?;
    Ok(year)
}

pub fn outgoing_report(
    conn: &Connection,
    year: i32,
    basis: ReportBasis,
    as_of: Option<&str>,
    prepared_on: Option<&str>,
    tax_excluded: bool,
) -> CoreResult<OutgoingReport> {
    report_year(year)?;
    let start = format!("{year:04}-01-01");
    let default_end = format!("{year:04}-12-31");
    let as_of = as_of.unwrap_or(&default_end);
    let prepared_on = prepared_on.unwrap_or(as_of);
    if validate_day(as_of)?.year() != year
        || validate_exact_iso_date(prepared_on)? < validate_day(as_of)?
    {
        return Err(CoreError::validation(
            "集計基準日と作成日を確認してください",
        ));
    }

    let mut stmt = conn.prepare(
        "SELECT o.vendor_id,v.name,COALESCE(o.withholding_category_at_order,v.withholding_category),
                o.status,o.obligation_confirmed_on,o.paid_on,o.reportable_reward,
                o.gross_amount,o.tax_amount,o.withholding_tax
           FROM subcontractor_orders o JOIN vendors v ON v.id=o.vendor_id
          WHERE v.is_individual=1 AND o.status NOT IN ('draft','cancelled')
            AND ((o.obligation_confirmed_on BETWEEN ?1 AND ?2)
              OR (o.paid_on BETWEEN ?1 AND ?2)
              OR (o.obligation_confirmed_on IS NULL AND o.ordered_on BETWEEN ?1 AND ?2))
          ORDER BY v.name,o.vendor_id,o.id",
    )?;
    let mut records = stmt.query(params![start, as_of])?;
    let mut amounts = BTreeMap::<(String, i64, String), OutgoingAmounts>::new();
    let mut missing = MissingReportData::default();
    let mut unclassified_count = 0;
    let in_period = |date: &str| date >= start.as_str() && date <= as_of;
    while let Some(row) = records.next()? {
        let confirmed: Option<String> = row.get(4)?;
        let paid: Option<String> = row.get(5)?;
        let status: String = row.get(3)?;
        let cash_day = paid.as_deref().filter(|_| status == "paid");
        let recognized = match basis {
            ReportBasis::Confirmed => confirmed.as_deref(),
            ReportBasis::Cash => cash_day,
        };
        let reward: Option<i64> = row.get(6)?;
        if basis == ReportBasis::Confirmed && recognized.is_none() && reward != Some(0) {
            missing.confirmed_on_null += 1;
            missing.reportable_reward_null += usize::from(reward.is_none());
            unclassified_count += 1;
        }
        if !recognized.is_some_and(in_period) {
            continue;
        }
        let Some(reward) = reward else {
            missing.reportable_reward_null += 1;
            unclassified_count += 1;
            continue;
        };
        if reward == 0 {
            continue;
        }
        let gross: i64 = row.get(7)?;
        let recorded_tax: Option<i64> = row.get(8)?;
        let withholding: i64 = row.get(9)?;
        // Use an explicit, arithmetically consistent tax split when the reporter entered it.
        let tax = recorded_tax
            .filter(|tax| *tax <= gross && (reward == gross || reward == gross - tax))
            .unwrap_or(0);
        let inclusive = if tax > 0 { gross } else { reward };
        let amount = if tax_excluded {
            inclusive - tax
        } else {
            inclusive
        };
        let key = (row.get(1)?, row.get(0)?, row.get(2)?);
        let a = amounts.entry(key).or_default();
        a.order_count += 1;
        a.amount += i128::from(amount);
        a.withholding += i128::from(withholding);
        a.threshold_amount += i128::from(inclusive);
        a.consumption_tax += i128::from(tax);
        if cash_day.is_none_or(|date| date > prepared_on) {
            a.unpaid += i128::from(amount);
            a.uncollected += i128::from(withholding);
        }
    }

    let mut totals = OutgoingAmounts::default();
    let mut rows = Vec::with_capacity(amounts.len());
    for ((vendor_name, vendor_id, withholding_category), a) in amounts {
        totals.amount += a.amount;
        totals.unpaid += a.unpaid;
        totals.withholding += a.withholding;
        totals.uncollected += a.uncollected;
        rows.push(OutgoingReportRow {
            vendor_id,
            vendor_name,
            withholding_category,
            order_count: a.order_count,
            total_amount: yen_total(a.amount)?,
            unpaid_amount: yen_total(a.unpaid)?,
            withholding_tax: yen_total(a.withholding)?,
            uncollected_tax: yen_total(a.uncollected)?,
            threshold_amount: yen_total(a.threshold_amount)?,
            consumption_tax: yen_total(a.consumption_tax)?,
            threshold: (basis == ReportBasis::Confirmed).then_some(REPORT_THRESHOLD),
            subject: (basis == ReportBasis::Confirmed)
                .then_some(a.threshold_amount > i128::from(REPORT_THRESHOLD)),
        });
    }
    let subjects = rows.iter().filter(|row| row.subject == Some(true)).count();
    let below_threshold_count = rows.len() - subjects;
    let mut categories = BTreeMap::<String, TotalsTableRow>::new();
    if basis == ReportBasis::Confirmed {
        for row in &rows {
            let item = categories
                .entry(row.withholding_category.clone())
                .or_insert_with(|| TotalsTableRow {
                    withholding_category: row.withholding_category.clone(),
                    overall: TotalsTableAmounts::default(),
                    above_threshold: TotalsTableAmounts::default(),
                });
            item.overall.include(row)?;
            if row.subject == Some(true) {
                item.above_threshold.include(row)?;
            }
        }
    }
    Ok(OutgoingReport {
        year,
        as_of: as_of.into(),
        prepared_on: prepared_on.into(),
        basis,
        label: if basis == ReportBasis::Confirmed {
            "支払調書集計（支払確定日基準）"
        } else {
            "参考（支払日基準）"
        },
        guidance: REPORT_GUIDANCE,
        tax_excluded,
        rows,
        missing,
        totals_table: (basis == ReportBasis::Confirmed).then(|| categories.into_values().collect()),
        totals: OutgoingReportTotals {
            total_amount: yen_total(totals.amount)?,
            unpaid_amount: yen_total(totals.unpaid)?,
            withholding_tax: yen_total(totals.withholding)?,
            uncollected_tax: yen_total(totals.uncollected)?,
            subject_count: (basis == ReportBasis::Confirmed).then_some(subjects),
            below_threshold_count: (basis == ReportBasis::Confirmed)
                .then_some(below_threshold_count),
            unclassified_count,
        },
    })
}

impl OutgoingReport {
    pub fn csv(&self) -> String {
        const COLUMNS: &[&str] = &[
            "年分",
            "集計区分",
            "支払先",
            "報酬区分",
            "件数",
            "支払金額",
            "うち未払額",
            "源泉徴収税額",
            "うち未徴収額",
            "区分記載の消費税額",
            "税込判定額",
            "提出金額基準",
            "用途（提出準備用・支払者の源泉徴収義務等を確認）",
        ];
        let rows: Vec<CsvRow> = self
            .rows
            .iter()
            .map(|row| {
                let category = if row.withholding_category == PROFESSIONAL {
                    "士業等"
                } else {
                    "原稿料・デザイン料等"
                };
                let subject = match row.subject {
                    Some(true) => "金額基準超",
                    Some(false) => "金額基準以下",
                    None => "",
                };
                let values = [
                    self.year.to_string(),
                    self.label.into(),
                    row.vendor_name.clone(),
                    category.into(),
                    row.order_count.to_string(),
                    row.total_amount.to_string(),
                    row.unpaid_amount.to_string(),
                    row.withholding_tax.to_string(),
                    row.uncollected_tax.to_string(),
                    row.consumption_tax.to_string(),
                    row.threshold_amount.to_string(),
                    subject.into(),
                    self.guidance.into(),
                ];
                COLUMNS
                    .iter()
                    .map(|&name| name.to_owned())
                    .zip(values)
                    .collect()
            })
            .collect();
        serialize_csv(&rows, Some(COLUMNS), true)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComparedAmounts {
    pub gross: i64,
    pub withholding: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Comparison {
    accrual: Option<ComparedAmounts>,
    cash: Option<ComparedAmounts>,
    live_status: &'static str,
    cash_incomplete: bool,
    reasons: Vec<&'static str>,
    limitations: Vec<&'static str>,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReceivedRecord {
    id: i64,
    fiscal_year: i32,
    customer_id: Option<i64>,
    payer_name: String,
    reported_gross_amount: i64,
    reported_withholding_tax: i64,
    received_on: Option<String>,
    reconciliation_status: String,
    attachment_id: Option<i64>,
    note: Option<String>,
    created_at: String,
    updated_at: String,
    resolved_at: Option<String>,
    #[serde(skip_serializing)]
    resolved_comparison_json: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivedWithholdingReport {
    #[serde(flatten)]
    record: ReceivedRecord,
    #[serde(flatten)]
    comparison: Comparison,
    stale_resolution: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceivedReportPatch {
    fiscal_year: Option<i32>,
    payer_name: Option<String>,
    reported_gross_amount: Option<i64>,
    reported_withholding_tax: Option<i64>,
    reconciliation_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    customer_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    received_on: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    attachment_id: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch")]
    note: Option<Option<String>>,
}

fn received_records(
    conn: &Connection,
    id: Option<i64>,
    year: Option<i32>,
) -> CoreResult<Vec<ReceivedRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id,fiscal_year,customer_id,payer_name,reported_gross_amount,reported_withholding_tax,
                received_on,reconciliation_status,attachment_id,note,created_at,COALESCE(updated_at,created_at),
                resolved_at,resolved_comparison_json
           FROM received_withholding_reports
          WHERE (?1 IS NULL OR id=?1) AND (?2 IS NULL OR fiscal_year=?2)
          ORDER BY fiscal_year DESC,payer_name,id",
    )?;
    let rows = stmt.query_map(params![id, year], |r| {
        Ok(ReceivedRecord {
            id: r.get(0)?,
            fiscal_year: r.get(1)?,
            customer_id: r.get(2)?,
            payer_name: r.get(3)?,
            reported_gross_amount: r.get(4)?,
            reported_withholding_tax: r.get(5)?,
            received_on: r.get(6)?,
            reconciliation_status: r.get(7)?,
            attachment_id: r.get(8)?,
            note: r.get(9)?,
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
            resolved_at: r.get(12)?,
            resolved_comparison_json: r.get(13)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn amount_pair(gross: i128, withholding: i128) -> CoreResult<ComparedAmounts> {
    Ok(ComparedAmounts {
        gross: yen_total(gross)?,
        withholding: yen_total(withholding)?,
    })
}

fn compare_report(conn: &Connection, r: &ReceivedRecord) -> CoreResult<Comparison> {
    let mut comparison = Comparison {
        accrual: None,
        cash: None,
        live_status: "pending",
        cash_incomplete: false,
        reasons: Vec::new(),
        limitations: Vec::new(),
    };
    let Some(customer) = r.customer_id else {
        comparison.reasons.push("customer_unlinked");
        return Ok(comparison);
    };
    let year = format!("{:04}", r.fiscal_year);
    // Keep the two dates independent: accrued orders and posted collections cross tax years.
    let mut orders = conn.prepare(
        "SELECT ordered_at,subtotal_tax_included,withholding_tax,tax_amount,refund_status FROM orders
          WHERE customer_id=?1 AND substr(ordered_at,1,4)=?2 AND payment_status<>'cancelled'",
    )?;
    let mut rows = orders.query(params![customer, year])?;
    let (mut accrued, mut accrued_tax, mut sales_tax) = (0i128, 0i128, 0i128);
    let mut refunds_netted = false;
    let mut refunds_unquantified = false;
    let mut accrual_incomplete = false;
    while let Some(row) = rows.next()? {
        let date: String = row.get(0)?;
        if !date
            .get(..10)
            .is_some_and(|day| validate_exact_iso_date(day).is_ok())
        {
            accrual_incomplete = true;
            continue;
        }
        let refund: String = row.get(4)?;
        refunds_unquantified |= matches!(refund.as_str(), "partial" | "refunded");
        accrued += i128::from(row.get::<_, i64>(1)?);
        accrued_tax += i128::from(row.get::<_, Option<i64>>(2)?.unwrap_or(0));
        sales_tax += i128::from(row.get::<_, Option<i64>>(3)?.unwrap_or(0));
    }
    let actual_accrual = amount_pair(accrued, accrued_tax)?;
    let mut cash_log = conn.prepare(
        "SELECT p.paid_on,p.amount,p.fee_amount,p.withholding_applied,o.refund_status,o.payment_status
           FROM payment_records p JOIN orders o ON o.id=p.order_id
          WHERE o.customer_id=?1 AND substr(p.paid_on,1,4)=?2",
    )?;
    let mut rows = cash_log.query(params![customer, year])?;
    let (mut cash, mut cash_tax) = (0i128, 0i128);
    let mut posted = 0;
    let mut cancelled_with_payment = false;
    while let Some(row) = rows.next()? {
        let date: String = row.get(0)?;
        let refund: String = row.get(4)?;
        refunds_unquantified |= matches!(refund.as_str(), "partial" | "refunded");
        cancelled_with_payment |= row.get::<_, String>(5)? == "cancelled";
        let fee: Option<i64> = row.get(2)?;
        let withholding: Option<i64> = row.get(3)?;
        if !date
            .get(..10)
            .is_some_and(|day| validate_exact_iso_date(day).is_ok())
            || fee.is_none()
            || withholding.is_none()
        {
            comparison.cash_incomplete = true;
            continue;
        }
        let received: i64 = row.get(1)?;
        refunds_netted |= received < 0;
        cash += i128::from(received)
            + i128::from(fee.unwrap_or_default())
            + i128::from(withholding.unwrap_or_default());
        cash_tax += i128::from(withholding.unwrap_or_default());
        posted += 1;
    }
    let reported = ComparedAmounts {
        gross: r.reported_gross_amount,
        withholding: r.reported_withholding_tax,
    };
    let actual_cash = (!comparison.cash_incomplete)
        .then(|| amount_pair(cash, cash_tax))
        .transpose()?;

    if posted == 0 && accrued > 0 && !comparison.cash_incomplete {
        comparison.reasons.push("cash_missing");
    }
    if comparison.cash_incomplete {
        comparison.reasons.push("cash_incomplete");
    }
    if sales_tax > 0 && accrued - i128::from(reported.gross) == sales_tax {
        comparison.reasons.push("tax_excluded_likely");
    }
    if accrual_incomplete {
        comparison.reasons.push("ordered_date_incomplete");
    }
    if cancelled_with_payment {
        comparison.limitations.push("cancelled_with_posted_payment");
    }
    let incomplete = refunds_unquantified || accrual_incomplete || cancelled_with_payment;
    if refunds_netted {
        comparison.limitations.push("refunds_netted");
    }
    if refunds_unquantified {
        comparison.limitations.push("refunds_unquantified");
    }
    comparison.live_status = if actual_accrual == reported && !incomplete {
        "matched"
    } else if posted > 0 && actual_cash.as_ref() == Some(&reported) && !incomplete {
        "timing_diff_likely"
    } else {
        "discrepancy"
    };
    comparison.accrual = Some(actual_accrual);
    comparison.cash = actual_cash;
    Ok(comparison)
}

fn with_comparison(
    conn: &Connection,
    mut record: ReceivedRecord,
) -> CoreResult<ReceivedWithholdingReport> {
    let comparison = compare_report(conn, &record)?;
    let resolved = record.reconciliation_status == "resolved";
    let stale_resolution = resolved
        && record.resolved_comparison_json.as_deref()
            != Some(serde_json::to_string(&comparison)?.as_str());
    if !resolved {
        record.reconciliation_status = comparison.live_status.into();
    }
    Ok(ReceivedWithholdingReport {
        record,
        comparison,
        stale_resolution,
    })
}

pub fn list_received_reports(
    conn: &Connection,
    year: Option<i32>,
) -> CoreResult<Vec<ReceivedWithholdingReport>> {
    year.map(report_year).transpose()?;
    let tx = conn.unchecked_transaction()?;
    let result = received_reports_in_tx(&tx, year)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn received_reports_in_tx(
    tx: &Connection, year: Option<i32>,
) -> CoreResult<Vec<ReceivedWithholdingReport>> {
    received_records(tx, None, year)?
        .into_iter()
        .map(|row| with_comparison(tx, row))
        .collect()
}

pub fn get_received_report(
    conn: &Connection,
    id: i64,
) -> CoreResult<Option<ReceivedWithholdingReport>> {
    let tx = conn.unchecked_transaction()?;
    let result = received_records(&tx, Some(id), None)?
        .pop()
        .map(|row| with_comparison(&tx, row))
        .transpose()?;
    tx.commit()?;
    Ok(result)
}

fn received_preimage(record: &ReceivedRecord) -> CoreResult<serde_json::Value> {
    let mut value = serde_json::to_value(record)?;
    value["resolvedComparisonJson"] = json!(record.resolved_comparison_json);
    Ok(value)
}

pub fn save_received_report(
    conn: &mut Connection,
    id: Option<i64>,
    p: ReceivedReportPatch,
    actor: &str,
) -> CoreResult<ReceivedWithholdingReport> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = id
        .map(|id| {
            received_records(&tx, Some(id), None)?
                .pop()
                .ok_or_else(|| CoreError::not_found("受領調書がありません"))
        })
        .transpose()?;
    let mut report = old.clone().unwrap_or_default();
    report.fiscal_year = report_year(p.fiscal_year.unwrap_or(report.fiscal_year))?;
    report.payer_name = require_text(
        p.payer_name.as_deref().or(Some(&report.payer_name)),
        "支払者名",
    )?;
    report.reported_gross_amount = p
        .reported_gross_amount
        .or_else(|| old.as_ref().map(|r| r.reported_gross_amount))
        .ok_or_else(|| CoreError::validation("記載された支払金額を入力してください"))?;
    report.reported_withholding_tax = p
        .reported_withholding_tax
        .or_else(|| old.as_ref().map(|r| r.reported_withholding_tax))
        .ok_or_else(|| CoreError::validation("記載された源泉徴収税額を入力してください"))?;
    report.customer_id = p.customer_id.unwrap_or(report.customer_id);
    report.attachment_id = p.attachment_id.unwrap_or(report.attachment_id);
    report.received_on = input_day(p.received_on.unwrap_or(report.received_on))?;
    report.note = input_text(p.note.unwrap_or(report.note));
    if report.reported_gross_amount < 0
        || report.reported_withholding_tax < 0
        || report.reported_withholding_tax > report.reported_gross_amount
        || report
            .received_on
            .as_ref()
            .is_some_and(|day| day > &today_iso())
    {
        return Err(CoreError::validation(
            "支払金額・源泉徴収税額・受領日を確認してください",
        ));
    }
    if contains_personal_number(&report.payer_name)
        || report.note.as_deref().is_some_and(contains_personal_number)
    {
        return Err(CoreError::validation("調書情報に個人番号は入力できません"));
    }
    let (customer_exists,attachment_exists): (bool,bool) = tx.query_row(
        "SELECT (?1 IS NULL OR EXISTS(SELECT 1 FROM customers WHERE id=?1)),
                (?2 IS NULL OR EXISTS(SELECT 1 FROM attachments WHERE id=?2 AND deleted_at IS NULL))",
        params![report.customer_id, report.attachment_id],
        |r| Ok((r.get(0)?,r.get(1)?)),
    )?;
    if !customer_exists
        || (!attachment_exists
            && old
                .as_ref()
                .is_none_or(|old| old.attachment_id != report.attachment_id))
    {
        return Err(CoreError::validation(
            "照合先の顧客または証憑が見つかりません",
        ));
    }
    let inputs_changed = old.as_ref().is_none_or(|r| {
        r.fiscal_year != report.fiscal_year
            || r.customer_id != report.customer_id
            || r.reported_gross_amount != report.reported_gross_amount
            || r.reported_withholding_tax != report.reported_withholding_tax
    });
    let status = p.reconciliation_status.as_deref();
    if status.is_some_and(|status| !matches!(status, "pending" | "resolved")) {
        return Err(CoreError::validation(
            "照合区分は自動照合または確認済みを指定してください",
        ));
    }
    report.updated_at = tx.query_row("SELECT CURRENT_TIMESTAMP", [], |r| r.get(0))?;
    if status == Some("resolved") {
        if report.note.is_none() {
            return Err(CoreError::validation(
                "確認済みにする場合は確認内容を入力してください",
            ));
        }
        report.reconciliation_status = "resolved".into();
        report.resolved_at = Some(report.updated_at.clone());
        report.resolved_comparison_json =
            Some(serde_json::to_string(&compare_report(&tx, &report)?)?);
    } else if inputs_changed || status == Some("pending") {
        report.reconciliation_status = "pending".into();
        report.resolved_at = None;
        report.resolved_comparison_json = None;
    } else if report.reconciliation_status == "resolved" && report.note.is_none() {
        return Err(CoreError::validation(
            "確認済みの調書には確認内容が必要です",
        ));
    }
    let data = params![
        report.fiscal_year,
        report.customer_id,
        report.payer_name,
        report.reported_gross_amount,
        report.reported_withholding_tax,
        report.received_on,
        report.reconciliation_status,
        report.attachment_id,
        report.note,
        report.updated_at,
        report.resolved_at,
        report.resolved_comparison_json,
        id
    ];
    let saved_id = if let Some(old) = &old {
        backup_deleted_row(&tx, actor, REPORTS, old.id, &received_preimage(old)?)?;
        write_audit(
            &tx,
            actor,
            "update",
            REPORTS,
            Some(old.id.to_string()),
            Some(&received_preimage(old)?),
            Some(&received_preimage(&report)?),
        )?;
        tx.execute(
            "UPDATE received_withholding_reports SET fiscal_year=?1,customer_id=?2,payer_name=?3,
             reported_gross_amount=?4,reported_withholding_tax=?5,received_on=?6,reconciliation_status=?7,
             attachment_id=?8,note=?9,updated_at=?10,resolved_at=?11,resolved_comparison_json=?12 WHERE id=?13", data,
        )?;
        old.id
    } else {
        tx.execute(
            "INSERT INTO received_withholding_reports (fiscal_year,customer_id,payer_name,reported_gross_amount,
             reported_withholding_tax,received_on,reconciliation_status,attachment_id,note,updated_at,resolved_at,
             resolved_comparison_json,id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)", data,
        )?;
        tx.last_insert_rowid()
    };
    let saved = received_records(&tx, Some(saved_id), None)?
        .pop()
        .ok_or_else(|| CoreError::not_found("受領調書がありません"))?;
    if old.is_none() {
        write_audit::<(), _>(
            &tx,
            actor,
            "create",
            REPORTS,
            Some(saved_id.to_string()),
            None,
            Some(&received_preimage(&saved)?),
        )?;
    }
    let result = with_comparison(&tx, saved)?;
    tx.commit()?;
    Ok(result)
}

pub fn delete_received_report(conn: &mut Connection, id: i64, actor: &str) -> CoreResult<bool> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some(old) = received_records(&tx, Some(id), None)?.pop() else {
        return Ok(false);
    };
    backup_deleted_row(&tx, actor, REPORTS, id, &received_preimage(&old)?)?;
    write_audit::<_, ()>(
        &tx,
        actor,
        "delete",
        REPORTS,
        Some(id.to_string()),
        Some(&received_preimage(&old)?),
        None,
    )?;
    tx.execute("DELETE FROM received_withholding_reports WHERE id=?1", [id])?;
    tx.commit()?;
    Ok(true)
}
