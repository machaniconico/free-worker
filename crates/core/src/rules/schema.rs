use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{CoreError, CoreResult};
use crate::util::dates::validate_exact_iso_date;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RulePackV1 {
    pub schema_version: i64,
    pub pack_id: String,
    pub fiscal_year: i32,
    pub version: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub checked_on: String,
    pub sources: Vec<String>,
    pub sha256: String,
    pub rules: RulesV1,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provisional: Vec<ProvisionalItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProvisionalItem {
    pub path: String,
    pub reason: String,
    pub basis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RulesV1 {
    pub consumption_tax: ConsumptionTaxRules,
    pub income_tax: IncomeTaxRules,
    pub withholding: WithholdingRules,
    pub assets: AssetRules,
    pub stamp_duty: StampDutyRules,
    pub freelance_act: FreelanceActRules,
    pub calendar: CalendarRules,
    pub transitions: Vec<Transition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumptionTaxRules {
    pub standard_rate_bps: i64,
    pub reduced_rate_bps: i64,
    pub invoice_transitional_schedule: Vec<RatePeriod>,
    pub two_tenths_special: ConsumptionSpecial,
    pub three_tenths_special: ConsumptionSpecial,
    pub transitional_supplier_annual_caps: Vec<SupplierAnnualCap>,
    pub simplified_deemed_purchase_bps: [i64; 6],
    pub simplified_sales_limit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RatePeriod {
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub rate_bps: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConsumptionSpecial {
    pub effective_from: String,
    pub effective_until: String,
    pub sole_proprietor_first_fiscal_year: i32,
    pub sole_proprietor_final_fiscal_year: i32,
    pub tax_burden_bps: i64,
    pub base_period_sales_limit: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SupplierAnnualCap {
    pub period_starting_from: String,
    pub cap_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncomeTaxRules {
    pub income_tax_brackets: Vec<IncomeBracket>,
    pub reconstruction_surtax_bps: i64,
    pub reconstruction_surtax_effective_until: String,
    pub defense_surtax_bps: i64,
    pub basic_deduction_national_schedule: Vec<DeductionTier>,
    pub basic_deduction_resident: i64,
    pub blue_return_deductions: Vec<i64>,
    pub salary_deduction_brackets: Vec<SalaryBand>,
    pub salary_income_fixed_bands: Vec<SalaryFixedBand>,
    pub salary_income_rounding_from: i64,
    pub salary_income_rounding_until: i64,
    pub salary_income_rounding_unit: i64,
    pub resident_tax_rate_bps: i64,
    pub per_capita_yen: i64,
    pub business_tax_owner_deduction: i64,
    pub kokuho_default_params: Vec<KokuhoComponent>,
    pub kokuho_example_municipality: String,
    pub side_job_filing_threshold_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncomeBracket {
    pub min_income_yen: i64,
    pub rate_bps: i64,
    pub quick_deduction_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeductionTier {
    pub max_income_yen: Option<i64>,
    pub deduction_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SalaryBand {
    pub max_gross_yen: Option<i64>,
    pub deduction_rate_bps: i64,
    pub deduction_offset_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SalaryFixedBand {
    pub min_gross_yen: i64,
    pub max_gross_yen: i64,
    pub income_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KokuhoComponent {
    pub key: String,
    pub income_rate_bps: i64,
    pub per_person_yen: i64,
    pub cap_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WithholdingRules {
    pub remuneration_brackets: Vec<IncomeBracket>,
    pub shiharai_chosho_threshold_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AssetRules {
    pub small_asset_special: Vec<SmallAssetPeriod>,
    pub straight_line_rate_bps_by_life: BTreeMap<u32, i64>,
    pub depreciable_asset_tax_exemption_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SmallAssetPeriod {
    pub effective_from: String,
    pub effective_until: String,
    pub exclusive_max_cost_yen: i64,
    pub annual_cap_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StampDutyRules {
    pub stamp_duty_receipt_tiers: Vec<StampDutyTier>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StampDutyTier {
    pub min_amount_yen: i64,
    pub duty_yen: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FreelanceActRules {
    pub freelance_act_max_payment_days: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalendarRules {
    pub holidays: Vec<String>,
    pub templates: Vec<CalendarTemplate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CalendarTemplate {
    pub key: String,
    pub title: String,
    pub year_offset: i32,
    pub month: u32,
    pub day: u32,
    pub shift_to_business_day: bool,
    pub source_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Transition {
    pub key: String,
    pub title: String,
    pub date: String,
    pub source_id: String,
}

pub fn valid_year(year: i32) -> CoreResult<()> {
    if !(2000..=2100).contains(&year) {
        return Err(CoreError::validation("年度は2000〜2100で指定してください"));
    }
    Ok(())
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn date_range(from: Option<&str>, until: Option<&str>) -> CoreResult<()> {
    let from = from.map(validate_exact_iso_date).transpose()?;
    let until = until.map(validate_exact_iso_date).transpose()?;
    if let (Some(from), Some(until)) = (from, until) {
        if from > until {
            return Err(CoreError::validation("開始日は終了日以前にしてください"));
        }
    }
    Ok(())
}

pub(super) fn is_source(s: &str) -> bool {
    crate::seed::SOURCES.iter().any(|source| source.id == s)
}

fn unique_keys<'a>(keys: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = BTreeSet::new();
    keys.into_iter()
        .all(|key| valid_key(key) && seen.insert(key))
}

fn validate_numbers(value: &Value, field: &str) -> CoreResult<()> {
    match value {
        Value::Object(map) => {
            for (name, value) in map {
                validate_numbers(
                    value,
                    if name.bytes().all(|b| b.is_ascii_digit()) {
                        field
                    } else {
                        name
                    },
                )?;
            }
        }
        Value::Array(items) => {
            for value in items {
                validate_numbers(value, field)?;
            }
        }
        Value::Number(n) => {
            let n = n
                .as_i64()
                .ok_or_else(|| CoreError::validation("ルールの数値は整数で指定してください"))?;
            if (field.ends_with("Bps") || field == "straightLineRateBpsByLife")
                && !(0..=10_000).contains(&n)
            {
                return Err(CoreError::validation(format!(
                    "{field} は0〜10000で指定してください"
                )));
            }
            if n < 0 && field != "yearOffset" {
                return Err(CoreError::validation(format!(
                    "{field} は非負整数で指定してください"
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

impl RulePackV1 {
    pub fn validate(&self) -> CoreResult<()> {
        valid_year(self.fiscal_year)?;
        let starts = validate_exact_iso_date(&self.effective_from)?;
        validate_exact_iso_date(&self.checked_on)?;
        date_range(Some(&self.effective_from), self.effective_until.as_deref())?;
        if self.schema_version != 1
            || !valid_key(&self.pack_id)
            || self.pack_id == "overrides"
            || !valid_key(&self.version)
            || starts.year() != self.fiscal_year
            || self.sources.is_empty()
            || !self.sources.iter().all(|s| is_source(s))
            || !unique_keys(self.sources.iter().map(String::as_str))
        {
            return Err(CoreError::validation("ルールパックのメタデータが無効です"));
        }
        self.rules.validate(self.fiscal_year)
    }
}

impl RulesV1 {
    pub fn validate(&self, year: i32) -> CoreResult<()> {
        validate_numbers(&serde_json::to_value(self)?, "")?;
        let tax = &self.consumption_tax;
        for special in [&tax.two_tenths_special, &tax.three_tenths_special] {
            date_range(
                Some(&special.effective_from),
                Some(&special.effective_until),
            )?;
            valid_year(special.sole_proprietor_first_fiscal_year)?;
            valid_year(special.sole_proprietor_final_fiscal_year)?;
            if special.sole_proprietor_first_fiscal_year > special.sole_proprietor_final_fiscal_year
            {
                return Err(CoreError::validation("消費税特例の年分が逆転しています"));
            }
        }
        validate_ranges(
            tax.invoice_transitional_schedule
                .iter()
                .map(|p| (p.effective_from.as_str(), p.effective_until.as_deref())),
        )?;
        validate_ranges(
            self.assets
                .small_asset_special
                .iter()
                .map(|p| (p.effective_from.as_str(), Some(p.effective_until.as_str()))),
        )?;
        for cap in &tax.transitional_supplier_annual_caps {
            validate_exact_iso_date(&cap.period_starting_from)?;
        }
        let income = &self.income_tax;
        validate_exact_iso_date(&income.reconstruction_surtax_effective_until)?;
        if tax.transitional_supplier_annual_caps.is_empty()
            || !strictly_ascending(
                tax.transitional_supplier_annual_caps
                    .iter()
                    .map(|cap| &cap.period_starting_from),
            )
            || income.income_tax_brackets.len() != 7
            || !ascending_from_zero(
                income
                    .income_tax_brackets
                    .iter()
                    .map(|tier| tier.min_income_yen),
            )
            || !ascending_from_zero(
                self.withholding
                    .remuneration_brackets
                    .iter()
                    .map(|tier| tier.min_income_yen),
            )
            || !ascending_from_zero(
                self.stamp_duty
                    .stamp_duty_receipt_tiers
                    .iter()
                    .map(|tier| tier.min_amount_yen),
            )
            || !ascending_open_end(
                income
                    .basic_deduction_national_schedule
                    .iter()
                    .map(|tier| tier.max_income_yen),
            )
            || !ascending_open_end(
                income
                    .salary_deduction_brackets
                    .iter()
                    .map(|tier| tier.max_gross_yen),
            )
            || income.salary_income_rounding_unit == 0
            || income.salary_income_rounding_from >= income.salary_income_rounding_until
            || income.blue_return_deductions.is_empty()
            || income.kokuho_default_params.is_empty()
            || !unique_keys(income.kokuho_default_params.iter().map(|c| c.key.as_str()))
            || !self
                .assets
                .straight_line_rate_bps_by_life
                .keys()
                .copied()
                .eq(2..=50)
            || self.freelance_act.freelance_act_max_payment_days == 0
        {
            return Err(CoreError::validation("ルールの閾値または区分が無効です"));
        }
        let salary_bands = &income.salary_income_fixed_bands;
        if salary_bands.iter().any(|band| {
            band.min_gross_yen > band.max_gross_yen || band.income_yen > band.min_gross_yen
        }) || salary_bands
            .windows(2)
            .any(|bands| bands[0].max_gross_yen >= bands[1].min_gross_yen)
        {
            return Err(CoreError::validation(
                "給与所得の固定区間に逆転または重複があります",
            ));
        }
        if !self
            .calendar
            .holidays
            .iter()
            .all(|d| validate_exact_iso_date(d).is_ok())
            || !strictly_ascending(self.calendar.holidays.iter())
            || !unique_keys(self.calendar.templates.iter().map(|t| t.key.as_str()))
            || !unique_keys(self.transitions.iter().map(|t| t.key.as_str()))
        {
            return Err(CoreError::validation("祝日または期限の一覧が無効です"));
        }
        for template in &self.calendar.templates {
            if !(-1..=1).contains(&template.year_offset)
                || NaiveDate::from_ymd_opt(
                    year + template.year_offset,
                    template.month,
                    template.day,
                )
                .is_none()
                || template.title.trim().is_empty()
                || !is_source(&template.source_id)
            {
                return Err(CoreError::validation(
                    "年間カレンダーのテンプレートが無効です",
                ));
            }
        }
        for transition in &self.transitions {
            validate_exact_iso_date(&transition.date)?;
            if transition.title.trim().is_empty() || !is_source(&transition.source_id) {
                return Err(CoreError::validation("法改正の期限が無効です"));
            }
        }
        Ok(())
    }
}

fn strictly_ascending<T: Ord>(values: impl Iterator<Item = T>) -> bool {
    let mut values = values.peekable();
    while let Some(value) = values.next() {
        if values.peek().is_some_and(|next| value >= *next) {
            return false;
        }
    }
    true
}

fn ascending_from_zero(mut values: impl Iterator<Item = i64> + Clone) -> bool {
    values.next() == Some(0) && strictly_ascending(std::iter::once(0).chain(values))
}

fn ascending_open_end(values: impl Iterator<Item = Option<i64>>) -> bool {
    let mut values: Vec<_> = values.collect();
    values.pop() == Some(None)
        && values.iter().all(Option::is_some)
        && strictly_ascending(values.into_iter().flatten())
}

fn validate_ranges<'a>(ranges: impl Iterator<Item = (&'a str, Option<&'a str>)>) -> CoreResult<()> {
    let mut previous = Some("");
    let mut seen = false;
    for (from, until) in ranges {
        date_range(Some(from), until)?;
        if previous.is_none_or(|date| date >= from) {
            return Err(CoreError::validation("適用期間が重複しています"));
        }
        seen = true;
        previous = until;
    }
    if !seen {
        return Err(CoreError::validation("適用期間を1件以上指定してください"));
    }
    Ok(())
}
