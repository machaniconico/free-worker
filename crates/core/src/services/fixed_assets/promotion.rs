use super::*;
use crate::{
    rules::schema::SmallAssetPeriod,
    services::records::{conflict, input, invalid},
};
use serde_json::{json, Value};

pub(super) struct Limits {
    rules: ResolvedAssetRules,
    year: i32,
    profile: Option<BusinessProfile>,
    used: i64,
}

impl Limits {
    pub(super) fn load(c: &Connection, year: i32, omit: Option<i64>) -> CoreResult<Self> {
        Ok(Self {
            rules: asset_rules(c, year)?,
            year,
            profile: list_profiles(c)?.into_iter().next(),
            used: blue_cost_used(c, year, omit)?,
        })
    }
    fn blue(&self) -> bool {
        self.profile.as_ref().is_some_and(|p| p.blue_return_enabled)
    }
    fn term(&self, day: &str) -> Option<&SmallAssetPeriod> {
        self.rules
            .assets
            .small_asset_special
            .iter()
            .find(|t| t.effective_from.as_str() <= day && day <= t.effective_until.as_str())
    }
    fn budget(&self, t: &SmallAssetPeriod) -> CoreResult<(i64, i64)> {
        let cap = opening_cap(self.profile.as_ref(), self.year, t.annual_cap_yen)?;
        Ok((
            cap,
            yen_total((i128::from(cap) - i128::from(self.used)).max(0))?,
        ))
    }
    fn reason(&self, day: &str, cost: i64) -> CoreResult<Option<&'static str>> {
        if !self.blue() {
            return Ok(Some("not_blue_filer"));
        }
        let Some(t) = self.term(day) else {
            return Ok(Some("no_applicable_term"));
        };
        if !(IMMEDIATE_EXPENSE_EXCLUSIVE_MAX_YEN..t.exclusive_max_cost_yen).contains(&cost) {
            return Ok(Some("cost_out_of_range"));
        }
        Ok((cost > self.budget(t)?.1).then_some("annual_cap_exceeded"))
    }
    pub(super) fn check(&self, day: &str, cost: i64) -> CoreResult<()> {
        match self.reason(day, cost)? {
            None => Ok(()),
            Some("not_blue_filer") => Err(CoreError::validation(
                "少額減価償却資産の特例には青色申告の設定が必要です。",
            )),
            Some("no_applicable_term") => Err(CoreError::validation(
                "取得日が少額減価償却資産の特例の期間外です。",
            )),
            Some("cost_out_of_range") => Err(CoreError::validation(format!(
                "取得日の特例対象は10万円以上{}円未満です。",
                self.term(day).unwrap().exclusive_max_cost_yen
            ))),
            Some(_) => Err(CoreError::conflict(
                "asset_annual_cap_exceeded",
                format!(
                    "{}年分の少額減価償却資産の上限{}円を超えます。",
                    self.year,
                    self.budget(self.term(day).unwrap())?.0
                ),
            )),
        }
    }
    fn metadata(&self) -> CoreResult<Value> {
        let rules = &self.rules;
        let terms = &rules.assets.small_asset_special;
        let start = format!("{}-01-01", self.year);
        let end = format!("{}-12-31", self.year);
        let (cap, left) = terms
            .iter()
            .find(|t| t.effective_from <= end && t.effective_until >= start)
            .map(|t| self.budget(t))
            .transpose()?
            .unwrap_or_default();
        Ok(
            json!({"year":self.year,"thresholds":{"immediateExpenseExclusiveMaxYen":IMMEDIATE_EXPENSE_EXCLUSIVE_MAX_YEN,
            "lumpSumExclusiveMaxYen":LUMP_SUM_EXCLUSIVE_MAX_YEN,"smallAssetTerms":terms},
            "blueSmallAsset":{"blueFiler":self.blue(),"annualCapYen":cap,"usedYen":self.used,"remainingYen":left},
            "sourceIds":["S18"],"sourcesCheckedOn":rules.checked_on,
            "rulePack":{"packId":rules.pack_id,"version":rules.version,"projected":rules.projected},
            "disclaimer":"実務メモです。資産計上・償却方法の最終判断はご自身（税理士等の専門家確認）で行ってください。"}),
        )
    }
    fn candidate(&self, e: &Purchase) -> CoreResult<Value> {
        let term = self.term(&e.spent_at);
        let lump = lump_sum_eligible(e.amount);
        let band = if lump {
            "lump_sum"
        } else if term.is_some_and(|t| e.amount < t.exclusive_max_cost_yen) {
            "small_asset"
        } else {
            "ordinary"
        };
        let option = |method: &str, reason: Option<&str>| {
            let mut v = json!({"method":method,"available":reason.is_none()});
            if let Some(r) = reason {
                v["unavailableReason"] = json!(r)
            }
            v
        };
        let blue = self.reason(&e.spent_at, e.amount)?;
        let options = [
            option("blue_small_asset", blue),
            option("lump_sum_3y", (!lump).then_some("cost_out_of_range")),
            option("straight_line", None),
        ];
        let default = if blue.is_none() {
            "blue_small_asset"
        } else if lump {
            "lump_sum_3y"
        } else {
            "straight_line"
        };
        Ok(
            json!({"expenseId":e.id,"spentAt":e.spent_at,"vendor":e.vendor,"category":e.category,"purpose":e.purpose,
            "amountTaxIncluded":e.amount,"businessUseRatioBps":e.ratio,"band":band,"appliedSmallAssetTerm":term,"options":options,"defaultMethod":default}),
        )
    }
}

struct Purchase {
    id: i64,
    spent_at: String,
    vendor: Option<String>,
    category: String,
    purpose: Option<String>,
    amount: i64,
    ratio: i64,
    attachment: Option<i64>,
    capitalized: bool,
    linked: bool,
}
impl Purchase {
    fn exclusion(&self) -> Option<&'static str> {
        if self.capitalized {
            Some("already_capitalized")
        } else if self.linked {
            Some("linked_to_other_record")
        } else if self.amount < IMMEDIATE_EXPENSE_EXCLUSIVE_MAX_YEN {
            Some("below_threshold")
        } else {
            None
        }
    }
}

fn purchases(c: &Connection, year: Option<i32>, id: Option<i64>) -> CoreResult<Vec<Purchase>> {
    let mut stmt=c.prepare("SELECT e.id,e.spent_at,e.vendor,e.category,e.purpose,e.amount_tax_included,e.business_use_ratio_bps,e.attachment_id,
      EXISTS(SELECT 1 FROM fixed_assets WHERE expense_id=e.id),
      EXISTS(SELECT 1 FROM subcontractor_orders WHERE expense_id=e.id) OR
      EXISTS(SELECT 1 FROM platform_payout_batches WHERE fee_expense_id=e.id AND status='confirmed') OR
      EXISTS(SELECT 1 FROM payment_records WHERE fee_expense_id=e.id) OR
      EXISTS(SELECT 1 FROM payroll_payments WHERE expense_id=e.id)
      FROM expenses e WHERE e.id=?1 OR (e.spent_at>=?2 AND e.spent_at<?3 AND e.amount_tax_included>=?4
        AND length(e.spent_at)=10 AND date(e.spent_at,'+0 days')=e.spent_at)
      ORDER BY e.spent_at,e.id")?;
    let result = stmt.query_map(
        params![
            id,
            year.map(|y| format!("{y}-01-01")),
            year.map(|y| format!("{}-01-01", y + 1)),
            IMMEDIATE_EXPENSE_EXCLUSIVE_MAX_YEN
        ],
        |r| {
            Ok(Purchase {
                id: r.get(0)?,
                spent_at: r.get(1)?,
                vendor: r.get(2)?,
                category: r.get(3)?,
                purpose: r.get(4)?,
                amount: r.get(5)?,
                ratio: r.get(6)?,
                attachment: r.get(7)?,
                capitalized: r.get(8)?,
                linked: r.get(9)?,
            })
        },
    )?;
    Ok(result.collect::<Result<_, _>>()?)
}
fn purchase(c: &Connection, id: i64) -> CoreResult<Purchase> {
    purchases(c, None, Some(id))?
        .pop()
        .ok_or_else(|| CoreError::not_found("経費がありません"))
}

pub(crate) fn list(c: &mut Connection, year: i32) -> CoreResult<Value> {
    let tx = c.transaction()?;
    let limits = Limits::load(&tx, year, None)?;
    let mut out = limits.metadata()?;
    let mut candidates = vec![];
    for e in purchases(&tx, Some(year), None)? {
        if e.exclusion().is_none() {
            candidates.push(limits.candidate(&e)?)
        }
    }
    out["candidates"] = Value::Array(candidates);
    Ok(out)
}
pub(crate) fn preview(c: &mut Connection, id: i64) -> CoreResult<Value> {
    let tx = c.transaction()?;
    let e = purchase(&tx, id)?;
    let day = check_date(&e.spent_at).ok();
    let exclusion = e.exclusion().or(day.is_none().then_some("invalid_spent_at"));
    let year = day.map(|d| d.year()).unwrap_or_else(|| {
        e.spent_at
            .get(..4)
            .and_then(|s| s.parse().ok())
            .filter(|&y| valid_year(y).is_ok())
            .unwrap_or_else(|| chrono::Local::now().year())
    });
    let limits = Limits::load(&tx, year, None)?;
    let mut out = limits.metadata()?;
    out["excludedReason"] = json!(exclusion);
    out["candidate"] = if exclusion.is_none() {
        limits.candidate(&e)?
    } else {
        Value::Null
    };
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Promote {
    method: String,
    asset_code: String,
    name: String,
    category: Option<String>,
    asset_kind: Option<AssetKind>,
    in_service_date: Option<String>,
    useful_life_years: Option<u32>,
    business_use_ratio_bps: Option<i64>,
    salvage_value: Option<i64>,
    depreciable_asset_tax_flag: Option<bool>,
    note: Option<String>,
}

pub(crate) fn promote(
    c: &mut Connection,
    id: i64,
    body: Value,
    actor: &str,
) -> CoreResult<FixedAsset> {
    let p: Promote = input(body)?;
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let e = purchase(&tx, id)?;
    match e.exclusion() {
        Some("already_capitalized") => return Err(conflict("expense_already_capitalized")),
        Some("linked_to_other_record") => return Err(conflict("expense_not_promotable")),
        Some(_) => return Err(invalid("below_asset_threshold")),
        None => {}
    }
    let method = match p.method.as_str() {
        "blue_small_asset" => DepreciationMethod::BlueSmallAsset,
        "lump_sum_3y" => DepreciationMethod::LumpSum3y,
        "straight_line" => DepreciationMethod::StraightLine,
        _ => return Err(invalid("invalid_promotion_method")),
    };
    let patch = AssetPatch {
        asset_code: Some(p.asset_code),
        name: Some(p.name),
        category: p.category.or(Some(e.category)),
        asset_kind: p.asset_kind,
        acquisition_date: Some(e.spent_at.clone()),
        in_service_date: p.in_service_date.or(Some(e.spent_at)),
        cost_tax_included: Some(e.amount),
        method: Some(method),
        useful_life_years: Some(p.useful_life_years),
        business_use_ratio_bps: p.business_use_ratio_bps.or(Some(e.ratio)),
        salvage_value: p.salvage_value,
        depreciable_asset_tax_flag: p.depreciable_asset_tax_flag,
        note: Some(p.note),
        expense_id: Some(Some(id)),
        attachment_id: Some(e.attachment),
        ..Default::default()
    };
    let asset = create_in_tx(&tx, patch, actor)?;
    tx.commit()?;
    Ok(asset)
}
