//! Bank imports and proposals never post payments. Only an explicit, fresh
//! confirmation may transfer staged allocations to the receivables ledger.
use super::{
    apportionment::yen_total,
    classification_rules as rules, csv_import, payments, period_guard,
    receivables::{self, Receivable},
    records::*,
};
use crate::{
    error::{CoreError, CoreResult},
    router::ApiResponse,
    util::{
        bank_text::normalize,
        csv::visit_csv_strict,
        dates::diff_days,
        encoding::{decode_text, TextEncoding},
        hash,
        money::parse_yen_cell,
    },
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Columns {
    booked_on: String,
    description: String,
    deposit: Option<String>,
    withdrawal: Option<String>,
    signed_amount: Option<String>,
    balance: Option<String>,
}
impl Columns {
    fn names(&self) -> [Option<&str>; 6] {
        [
            Some(&self.booked_on),
            Some(&self.description),
            self.deposit.as_deref(),
            self.withdrawal.as_deref(),
            self.signed_amount.as_deref(),
            self.balance.as_deref(),
        ]
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Profile {
    header_row: usize,
    #[serde(default)]
    encoding: TextEncoding,
    columns: Columns,
}
impl Profile {
    fn validate(&self) -> CoreResult<()> {
        let c = &self.columns;
        let mut used = HashSet::new();
        if !(1..=100).contains(&self.header_row)
            || c.signed_amount.is_some() == (c.deposit.is_some() || c.withdrawal.is_some())
            || c.names()
                .into_iter()
                .flatten()
                .any(|s| s.trim().is_empty() || !used.insert(s))
        {
            return Err(CoreError::validation("CSVの列指定を確認してください"));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Account {
    name: String,
    bank_name: Option<String>,
    branch_name: Option<String>,
    account_type: Option<String>,
    account_last4: Option<String>,
    csv_profile: Profile,
    archived: Option<bool>,
}

fn accounts(c: &Connection, key: Option<i64>) -> CoreResult<Vec<Value>> {
    let mut result = rows(
        c,
        "SELECT * FROM bank_accounts WHERE ?1 IS NULL OR id=?1 ORDER BY id",
        [key],
    )?;
    for item in &mut result {
        item["archived"] = json!(!item["archivedAt"].is_null());
        item["csvProfile"] = serde_json::from_str(item["csvProfileJson"].as_str().unwrap())?;
        item.as_object_mut().unwrap().remove("csvProfileJson");
    }
    Ok(result)
}

fn account(c: &Connection, id: i64) -> CoreResult<Value> {
    accounts(c, Some(id))?
        .pop()
        .ok_or_else(|| CoreError::not_found("bank_account"))
}

fn save_account(c: &Connection, actor: &str, key: Option<i64>, a: Account) -> CoreResult<Value> {
    a.csv_profile.validate()?;
    if a.name.trim().is_empty()
        || a.account_last4
            .as_ref()
            .is_some_and(|s| s.len() != 4 || !s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid("invalid_payload"));
    }
    let old = key.map(|id| account(c, id)).transpose()?;
    let archive = a
        .archived
        .unwrap_or_else(|| old.as_ref().is_some_and(|v| v["archived"] == true));
    c.execute(
        "INSERT INTO bank_accounts(id,name,bank_name,branch_name,account_type,account_last4,
            csv_profile_json,archived_at)
        VALUES(?1,?2,?3,?4,?5,?6,?7,CASE WHEN ?8 THEN CURRENT_TIMESTAMP END)
        ON CONFLICT(id) DO UPDATE SET name=excluded.name,bank_name=excluded.bank_name,
            branch_name=excluded.branch_name,
        account_type=excluded.account_type,account_last4=excluded.account_last4,
            csv_profile_json=excluded.csv_profile_json,
        archived_at=CASE WHEN ?8 THEN coalesce(archived_at,CURRENT_TIMESTAMP) END,
            updated_at=CURRENT_TIMESTAMP",
        params![
            key,
            a.name.trim(),
            a.bank_name,
            a.branch_name,
            a.account_type.as_deref().unwrap_or("ordinary"),
            a.account_last4,
            serde_json::to_string(&a.csv_profile)?,
            archive,
        ],
    )?;
    let id = key.unwrap_or_else(|| c.last_insert_rowid());
    let out = account(c, id)?;
    audit(
        c,
        actor,
        "bank_account",
        if key.is_some() { "update" } else { "create" },
        id,
        old.as_ref(),
        Some(&out),
    )?;
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Import {
    file_name: String,
    content_base64: String,
    encoding: Option<TextEncoding>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    allow_duplicate_file: bool,
}
struct BankRow<'a> {
    day: String,
    description: &'a str,
    direction: &'static str,
    amount: i64,
    balance: Option<i64>,
}

fn read_row<'a>(fields: [&'a str; 6], cp932: bool) -> Result<BankRow<'a>, &'static str> {
    let [date, description, deposit, withdrawal, signed, balance] = fields;
    let day = csv_import::date(date.trim()).ok_or("bookedOn")?;
    let parse = |s: &str| parse_yen_cell(s, cp932).map_err(|_| "amount");
    let (direction, amount) = if !signed.trim().is_empty() {
        let n = parse(signed)?;
        (
            if n < 0 { "out" } else { "in" },
            n.checked_abs().ok_or("amount")?,
        )
    } else {
        match (deposit.trim().is_empty(), withdrawal.trim().is_empty()) {
            (false, true) => ("in", parse(deposit)?),
            (true, false) => ("out", parse(withdrawal)?),
            _ => return Err("amount"),
        }
    };
    if amount <= 0 {
        return Err("amount");
    }
    let balance = if balance.trim().is_empty() {
        None
    } else {
        Some(parse(balance).map_err(|_| "balance")?)
    };
    Ok(BankRow {
        day,
        description,
        direction,
        amount,
        balance,
    })
}

fn import(c: &Connection, id: i64, req: Import, actor: &str) -> CoreResult<Value> {
    let profile: Profile = input(account(c, id)?["csvProfile"].clone())?;
    profile.validate()?;
    let (bytes, sha) = csv_import::decode_file(&req.content_base64)?;
    if !req.allow_duplicate_file
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM bank_transactions WHERE bank_account_id=?1 AND
            source_file_sha256=?2)",
            params![id, sha],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(conflict("duplicate_file"));
    }
    let decoded = decode_text(&bytes, req.encoding.unwrap_or(profile.encoding))?;
    let mut indices = [None; 6];
    let mut seen = HashMap::new();
    let mut errors = vec![];
    let mut preview = vec![];
    let mut inserted = 0;
    let mut duplicates = 0;
    let mut header = false;
    visit_csv_strict(&decoded.text, |no, row| {
        if no < profile.header_row {
            return Ok(());
        }
        if no == profile.header_row {
            header = true;
            for (index, name) in profile.columns.names().into_iter().enumerate() {
                if let Some(name) = name {
                    let mut hits = row
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| s.trim() == name.trim());
                    let pos = hits.next().map(|(i, _)| i);
                    if pos.is_none() || hits.next().is_some() {
                        errors.push(json!({"rowNo":no,"field":name,"code":"invalid_header"}))
                    }
                    indices[index] = pos;
                }
            }
            return Ok(());
        }
        if row.len() == 1 && row[0].trim().is_empty() {
            return Ok(());
        }
        let fields = indices.map(|i| i.and_then(|i| row.get(i)).map(String::as_str).unwrap_or(""));
        let BankRow {
            day,
            description,
            direction,
            amount,
            balance,
        } = match read_row(fields, decoded.encoding == "cp932") {
            Ok(r) => r,
            Err(field) => {
                errors.push(json!({"rowNo":no,"field":field,"code":"invalid_value"}));
                return Ok(());
            }
        };
        let norm = normalize(description);
        let n = seen
            .entry((day.clone(), direction, amount, norm.clone()))
            .or_insert(0);
        *n += 1;
        let key = hash(&(id, &day, direction, amount, &norm, *n))?;
        let duplicate = if req.dry_run {
            let exists: bool = c
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM bank_transactions WHERE bank_account_id=?1 AND dedupe_key=?2)")?
                .query_row(params![id, key], |r| r.get(0))?;
            preview.push(json!({"rowNo":no,"bookedOn":day,"direction":direction,"amount":amount,"description":description,"balanceAfter":balance,"duplicate":exists}));
            exists
        } else {
            c.prepare_cached(
                "INSERT INTO bank_transactions(bank_account_id,booked_on,direction,amount,description,
            description_norm,balance_after,source_file_sha256,source_file_name,source_row_no,dedupe_key)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11) ON CONFLICT(bank_account_id,
            dedupe_key) DO NOTHING",
            )?
            .execute(params![id, day, direction, amount, description, norm, balance, sha, req.file_name, no, key,])?
                == 0
        };
        if duplicate {
            duplicates += 1
        } else {
            inserted += 1
        }
        Ok(())
    })?;
    if !header {
        errors.push(json!({"rowNo":profile.header_row,"field":"header","code":"missing_header"}))
    }
    if !errors.is_empty() {
        return Err(CoreError::Details {
            status: 400,
            body: json!({"error":"bank_csv_has_errors","errors":errors}),
        });
    }
    let mut out = json!({"inserted":inserted,"duplicates":duplicates,"sourceFileSha256":sha});
    if req.dry_run {
        out["rows"] = Value::Array(preview)
    } else {
        audit(
            c,
            actor,
            "bank_account",
            "bank_import",
            id,
            None,
            Some(&json!({"accountId":id,"sha":sha,"inserted":inserted,"duplicates":duplicates})),
        )?;
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Discard {
    source_file_sha256: String,
    confirm: bool,
}

fn discard_file(c: &Connection, id: i64, req: Discard, actor: &str) -> CoreResult<()> {
    if !req.confirm {
        return Err(invalid("invalid_payload"));
    }
    account(c, id)?;
    let args = params![id, req.source_file_sha256];
    if c.query_row(
        "SELECT EXISTS(SELECT 1 FROM bank_transactions t JOIN reconciliations r ON
            r.bank_transaction_id=t.id WHERE t.bank_account_id=?1 AND t.source_file_sha256=?2
            UNION ALL SELECT 1 FROM bank_transactions t JOIN platform_payout_batches b
            ON b.bank_transaction_id=t.id WHERE t.bank_account_id=?1 AND t.source_file_sha256=?2)",
        args,
        |r| r.get::<_, bool>(0),
    )? {
        return Err(conflict("bank_transaction_in_use"));
    }
    for t in rows(
        c,
        "SELECT * FROM bank_transactions WHERE bank_account_id=?1 AND source_file_sha256=?2",
        args,
    )? {
        deleting(c, actor, "bank_transaction", &t)?;
    }
    c.execute(
        "DELETE FROM bank_transactions WHERE bank_account_id=?1 AND source_file_sha256=?2",
        args,
    )?;
    Ok(())
}

type Query = HashMap<String, String>;

fn number(q: &Query, k: &str, default: usize, max: usize) -> CoreResult<usize> {
    match q.get(k) {
        None => Ok(default),
        Some(v) => v
            .parse()
            .ok()
            .filter(|x| *x <= max)
            .ok_or_else(|| invalid("invalid_payload")),
    }
}

fn transactions(c: &Connection, key: Option<i64>, q: &Query) -> CoreResult<Value> {
    let limit = number(q, "limit", 100, 500)?;
    let offset = number(q, "offset", 0, i64::MAX as usize)?;
    let aid = q.get("accountId").map(|s| id(s)).transpose()?;
    // Page IDs first so descriptions and other long fields stay out of the count.
    let mut items = rows(
        c,
        "WITH matched AS (
            SELECT b.id,b.booked_on,
                CASE WHEN b.excluded_at IS NOT NULL THEN 'excluded'
                     WHEN r.status='confirmed' THEN 'reconciled'
                     WHEN r.status='staged' THEN 'staged' ELSE 'unmatched' END AS match_status
            FROM bank_transactions b LEFT JOIN reconciliations r
                ON r.bank_transaction_id=b.id AND r.status IN ('staged','confirmed')
            WHERE (?1 IS NULL OR b.id=?1) AND (?2 IS NULL OR b.bank_account_id=?2)
                AND (?3 IS NULL OR b.booked_on>=?3) AND (?4 IS NULL OR b.booked_on<=?4)
                AND (?5 IS NULL OR b.direction=?5)
        ), filtered AS (SELECT * FROM matched WHERE ?6 IS NULL OR match_status=?6),
        page AS (SELECT * FROM filtered ORDER BY booked_on DESC,id DESC LIMIT ?7 OFFSET ?8)
        SELECT totals.total, b.*, page.match_status FROM (SELECT count(*) AS total FROM
            filtered) totals
        LEFT JOIN page ON true LEFT JOIN bank_transactions b ON b.id=page.id
        ORDER BY page.booked_on DESC,page.id DESC",
        params![
            key,
            aid,
            q.get("from"),
            q.get("to"),
            q.get("direction"),
            q.get("status"),
            limit,
            offset,
        ],
    )?;
    let total = items[0]["total"].clone();
    items.retain(|item| !item["id"].is_null());
    for item in &mut items {
        item.as_object_mut().unwrap().remove("total");
    }
    let rules = rules::list(c)?;
    for t in &mut items {
        t["suggestion"] = rules::suggest(&rules, t);
    }
    Ok(json!({"total":total,"items":items}))
}

pub(super) fn transaction(c: &Connection, id: i64) -> CoreResult<Value> {
    transactions(c, Some(id), &Query::new())?["items"]
        .as_array_mut()
        .and_then(Vec::pop)
        .ok_or_else(|| CoreError::not_found("bank_transaction"))
}

fn edit(c: &Connection, id: i64, action: &str, body: Value, actor: &str) -> CoreResult<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Memo {
        memo: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Exclude {
        reason: String,
        note: Option<String>,
    }
    let old = transaction(c, id)?;
    if action == "update" {
        let req: Memo = input(body)?;
        c.execute(
            "UPDATE bank_transactions SET memo=?2 WHERE id=?1",
            params![id, req.memo],
        )?;
    } else {
        if matches!(old["matchStatus"].as_str(), Some("staged" | "reconciled")) {
            return Err(conflict("bank_transaction_in_use"));
        }
        let req: Exclude = input(body)?;
        if !rules::valid_reason(&req.reason)
            || req.reason == "other" && req.note.as_deref().unwrap_or_default().trim().is_empty()
        {
            return Err(invalid("invalid_payload"));
        }
        if action == "include" {
            c.execute(
                "UPDATE bank_transactions SET excluded_at=NULL,exclude_reason=NULL,exclude_note=NULL
            WHERE id=?1",
                [id],
            )?;
        } else {
            c.execute(
                "UPDATE bank_transactions SET excluded_at=CURRENT_TIMESTAMP,exclude_reason=?2,
            exclude_note=?3 WHERE id=?1",
                params![id, req.reason, req.note],
            )?;
        }
    }
    let out = transaction(c, id)?;
    audit(
        c,
        actor,
        "bank_transaction",
        action,
        id,
        Some(&old),
        Some(&out),
    )?;
    Ok(out)
}

pub(super) fn linked(c: &Connection, order: Option<i64>, payment: Option<i64>) -> CoreResult<bool> {
    Ok(c.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM payment_allocations a JOIN reconciliations r ON
            r.id=a.reconciliation_id
        WHERE r.status='confirmed' AND (a.order_id=?1 OR a.payment_id=?2)
        UNION ALL SELECT 1 FROM platform_payout_lines l JOIN platform_payout_batches b ON b.id=l.batch_id
        WHERE b.status='confirmed' AND (l.order_id=?1 OR l.payment_id=?2))",
    )?
    .query_row(params![order, payment], |r| r.get(0))?)
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Line {
    kind: String,
    order_id: i64,
    amount: i64,
    #[serde(default)]
    allow_overpayment: bool,
}
impl Line {
    fn new(kind: &str, order_id: i64, amount: i64) -> Self {
        Self {
            kind: kind.into(),
            order_id,
            amount,
            allow_overpayment: false,
        }
    }
}

#[derive(Serialize)]
struct Candidate {
    rank: usize,
    score: i64,
    band: &'static str,
    reasons: Vec<&'static str>,
    orders: Vec<Value>,
    lines: Vec<Line>,
}

fn score(t: &Value, group: &[&Receivable], withholding: i64) -> CoreResult<Option<Candidate>> {
    let first = group[0];
    let single = group.len() == 1;
    let amount = t["amount"].as_i64().unwrap();
    let gap = group
        .iter()
        .map(|r| i128::from(r.outstanding_amount))
        .sum::<i128>()
        - i128::from(amount);
    if gap < 0 {
        return Ok(None);
    }
    if !single && gap > 880 {
        return Ok(None);
    }
    let desc = t["descriptionNorm"].as_str().unwrap();
    let matches = |s: &str, n| {
        let text = normalize(s);
        text.chars().count() >= n && desc.contains(&text)
    };
    let name = first.customer_name.as_ref().is_some_and(|s| matches(s, 2));
    let number = group.iter().any(|r| matches(&r.order_no, 4));
    let rule =
        first.customer_id.is_some() && t["suggestion"]["customerId"].as_i64() == first.customer_id;
    let tax = if single { i128::from(withholding) } else { 0 };
    let (mut score, reason, fee, held) = if gap == 0 {
        (60, "amount_exact", 0, 0)
    } else if gap == tax {
        (55, "amount_withholding", 0, withholding)
    } else if gap <= 880 && gap < i128::from(first.outstanding_amount) {
        (45, "amount_transfer_fee", yen_total(gap)?, 0)
    } else if tax > 0 && (1..=880).contains(&(gap - tax)) {
        (
            40,
            "amount_withholding_fee",
            yen_total(gap - tax)?,
            withholding,
        )
    } else if single && (name || number) {
        (10, "amount_partial", 0, 0)
    } else {
        return Ok(None);
    };
    let mut reasons = vec![reason];
    if rule {
        score += 30;
        reasons.push("rule_customer")
    } else if name {
        score += 20;
        reasons.push("name_in_description")
    }
    if number {
        score += 25;
        reasons.push("order_no_in_description")
    }
    match diff_days(
        t["bookedOn"].as_str().unwrap(),
        &group.last().unwrap().ordered_on,
    )? {
        0..=45 => {
            score += 10;
            reasons.push("date_within_45")
        }
        46..=90 => {
            score += 5;
            reasons.push("date_within_90")
        }
        _ => (),
    }
    score -= 5 * (group.len() as i64 - 1);
    let mut lines = vec![];
    let mut orders = vec![];
    for r in group {
        let cash = if single {
            amount
        } else if first.id == r.id {
            r.outstanding_amount - fee
        } else {
            r.outstanding_amount
        };
        lines.push(Line::new("receipt", r.id, cash));
        orders.push(json!({"orderId":r.id,"orderNo":r.order_no,"customerId":r.customer_id,"customerName":r.customer_name,"orderedOn":r.ordered_on,"outstandingAmount":r.outstanding_amount}));
    }
    if fee > 0 {
        lines.push(Line::new("transfer_fee", first.id, fee))
    }
    if held > 0 {
        lines.push(Line::new("withholding", first.id, held))
    }
    let band = if score >= 80 {
        "high"
    } else if score >= 50 {
        "medium"
    } else {
        "low"
    };
    Ok(Some(Candidate {
        rank: 0,
        score,
        band,
        reasons,
        orders,
        lines,
    }))
}

pub(super) fn deposit(t: &Value) -> CoreResult<()> {
    if t["direction"] != "in" {
        return Err(invalid("not_deposit"));
    }
    if t["matchStatus"] == "excluded" {
        return Err(conflict("bank_transaction_excluded"));
    }
    Ok(())
}

fn ranked(c: &Connection, t: &Value, limit: usize) -> CoreResult<Vec<Candidate>> {
    deposit(t)?;
    let mut orders = receivables::list(
        c,
        chrono::NaiveDate::from_ymd_opt(9999, 12, 31).unwrap(),
        receivables::ReceivableScope::All,
    )?;
    orders.retain(|r| {
        r.included
            && r.outstanding_amount > 0
            && !r.manual
            && r.payment_status != "cancelled"
            && r.refund_status != "refunded"
            && r.ordered_on.as_str() <= t["bookedOn"].as_str().unwrap()
    });
    orders.sort_by(|a, b| (&a.ordered_on, a.id).cmp(&(&b.ordered_on, b.id)));
    let taxes = c
        .prepare("SELECT id,withholding_tax FROM orders WHERE withholding_tax>0")?
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<Result<HashMap<_, _>, _>>()?;
    let mut groups = BTreeMap::<i64, Vec<&Receivable>>::new();
    let mut out = vec![];
    for r in &orders {
        if let Some(x) = score(t, &[r], *taxes.get(&r.id).unwrap_or(&0))? {
            out.push(x)
        }
        if let Some(id) = r.customer_id {
            let g = groups.entry(id).or_default();
            if g.len() < 12 {
                g.push(r)
            }
        }
    }
    for g in groups.values() {
        for bits in 1u32..(1 << g.len()) {
            if !(2..=4).contains(&bits.count_ones()) {
                continue;
            }
            let set: Vec<_> = g
                .iter()
                .enumerate()
                .filter(|(i, _)| bits & (1 << i) != 0)
                .map(|(_, r)| *r)
                .collect();
            if let Some(x) = score(t, &set, 0)? {
                out.push(x)
            }
        }
    }
    out.sort_by_key(|x| {
        (
            -x.score,
            x.orders.len(),
            x.lines.iter().map(|l| l.order_id).min(),
        )
    });
    out.truncate(limit);
    for (i, x) in out.iter_mut().enumerate() {
        x.rank = i + 1
    }
    Ok(out)
}

fn candidates(c: &Connection, id: i64, limit: usize) -> CoreResult<Value> {
    let t = transaction(c, id)?;
    let ranked = ranked(c, &t, limit)?;
    let duplicates = rows(
        c,
        "SELECT p.id,p.order_id,p.paid_on,p.amount FROM payment_records p WHERE p.amount=?1
        AND p.paid_on BETWEEN date(?2,'-3 days') AND date(?2,'+3 days') AND NOT EXISTS(
        SELECT 1 FROM payment_allocations a JOIN reconciliations r ON
            r.id=a.reconciliation_id WHERE a.payment_id=p.id AND r.status='confirmed') ORDER BY p.id",
        params![t["amount"].as_i64(), t["bookedOn"].as_str()],
    )?;
    Ok(
        json!({"transaction":t,"ruleSuggestion":t["suggestion"],"candidates":ranked,"possibleDuplicates":duplicates}),
    )
}

#[derive(Default)]
struct Allocation {
    cash: i64,
    fee: i64,
    tax: i64,
    allow: bool,
}
struct Plan {
    digest: String,
    allocations: BTreeMap<i64, Allocation>,
    warnings: Vec<&'static str>,
}

fn plan(c: &Connection, id: i64, t: &Value, lines: &[Line]) -> CoreResult<Plan> {
    deposit(t)?;
    let mut allocations = BTreeMap::<i64, Allocation>::new();
    for l in lines {
        let a = allocations.entry(l.order_id).or_default();
        let field = match l.kind.as_str() {
            "receipt" => &mut a.cash,
            "transfer_fee" => &mut a.fee,
            "withholding" => &mut a.tax,
            _ => return Err(invalid("unsupported_allocation_kind")),
        };
        if l.amount <= 0 || *field != 0 {
            return Err(invalid("invalid_payload"));
        }
        *field = l.amount;
        a.allow |= l.allow_overpayment;
    }
    if allocations.values().any(|a| a.cash == 0) {
        return Err(invalid("allocation_without_receipt"));
    }
    let cash = yen_total(allocations.values().map(|a| i128::from(a.cash)).sum())?;
    if t["amount"] != cash {
        return Err(invalid("allocation_sum_mismatch"));
    }
    let mut snapshot = vec![];
    let mut warnings = vec![];
    for (&oid, a) in &allocations {
        let r = receivables::current(c, oid)?;
        if !r.included || r.ordered_on.as_str() > t["bookedOn"].as_str().unwrap() {
            return Err(invalid("allocation_before_order_date"));
        }
        let total = yen_total(i128::from(a.cash) + i128::from(a.fee) + i128::from(a.tax))?;
        if total > r.outstanding_amount && !a.allow {
            return Err(conflict("allocation_exceeds_outstanding"));
        }
        let tax: i64 = c.query_row(
            "SELECT coalesce(withholding_tax,0) FROM orders WHERE id=?1",
            [oid],
            |r| r.get(0),
        )?;
        if a.tax > 0 && a.tax != tax {
            warnings.push("withholding_differs_from_order")
        }
        snapshot.push((
            r.order_no,
            r.ordered_on,
            r.subtotal_tax_included,
            r.outstanding_amount,
            r.payment_status,
            r.refund_status,
            tax,
        ));
    }
    let digest = hash(&(id, &t["id"], &t["amount"], &t["bookedOn"], lines, snapshot))?;
    Ok(Plan {
        digest,
        allocations,
        warnings,
    })
}

fn reconciliation(c: &Connection, id: i64) -> CoreResult<Value> {
    let mut out = one(c, "SELECT * FROM reconciliations WHERE id=?1", id)?;
    if out["sourceKind"] != "bank_transaction" {
        return Err(conflict("reconciliation_kind_mismatch"));
    }
    out.as_object_mut().unwrap().remove("payoutBatchId");
    out["digest"] = out
        .as_object_mut()
        .unwrap()
        .remove("stageDigest")
        .unwrap_or_default();
    let mut lines = rows(
        c,
        "SELECT kind,order_id,amount,allow_overpayment,payment_id
         FROM payment_allocations WHERE reconciliation_id=?1 ORDER BY line_no",
        [id],
    )?;
    for l in &mut lines {
        l["allowOverpayment"] = json!(l["allowOverpayment"] == 1);
    }
    out["lines"] = Value::Array(lines);
    Ok(out)
}

fn staged(c: &Connection, id: i64) -> CoreResult<Value> {
    let old = reconciliation(c, id)?;
    if old["status"] != "staged" {
        return Err(conflict("reconciliation_not_staged"));
    }
    Ok(old)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Stage {
    bank_transaction_id: Option<i64>,
    lines: Vec<Line>,
    note: Option<String>,
}

fn stage(
    c: &Connection,
    key: Option<i64>,
    req: Stage,
    origin: &str,
    actor: &str,
) -> CoreResult<Value> {
    let old = key.map(|i| staged(c, i)).transpose()?;
    let tid = old
        .as_ref()
        .and_then(|r| r["bankTransactionId"].as_i64())
        .or(req.bank_transaction_id)
        .ok_or_else(|| invalid("invalid_payload"))?;
    if req.bank_transaction_id.is_some_and(|v| v != tid) {
        return Err(invalid("invalid_payload"));
    }
    let t = transaction(c, tid)?;
    deposit(&t)?;
    let id = if let Some(id) = key {
        id
    } else {
        if t["matchStatus"] != "unmatched" {
            return Err(conflict("bank_transaction_in_use"));
        }
        c.execute(
            "INSERT INTO reconciliations(bank_transaction_id,origin,stage_digest) VALUES(?1,?2,?3)",
            params![tid, origin, "0".repeat(64)],
        )?;
        c.last_insert_rowid()
    };
    let plan = plan(c, id, &t, &req.lines)?;
    if old.is_some() {
        for row in rows(
            c,
            "SELECT * FROM payment_allocations WHERE reconciliation_id=?1",
            [id],
        )? {
            deleting(c, actor, "payment_allocation", &row)?;
        }
        c.execute(
            "DELETE FROM payment_allocations WHERE reconciliation_id=?1",
            [id],
        )?;
    }
    c.execute("UPDATE reconciliations SET stage_digest=?2,note=?3,staged_at=CURRENT_TIMESTAMP WHERE id=?1", params![id, plan.digest, req.note])?;
    for (i, l) in req.lines.iter().enumerate() {
        c.execute(
            "INSERT INTO payment_allocations(reconciliation_id,line_no,kind,order_id,amount,
            allow_overpayment) VALUES(?1,?2,?3,?4,?5,?6)",
            params![id, i + 1, l.kind, l.order_id, l.amount, l.allow_overpayment],
        )?;
    }
    let mut out = reconciliation(c, id)?;
    out["warnings"] = json!(plan.warnings);
    audit(
        c,
        actor,
        "reconciliation",
        if key.is_some() { "update" } else { "stage" },
        id,
        old.as_ref(),
        Some(&out),
    )?;
    Ok(out)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Suggested {
    transaction_ids: Vec<i64>,
    min_score: Option<i64>,
}

fn suggest(c: &Connection, req: Suggested, actor: &str) -> CoreResult<Value> {
    if req.transaction_ids.len() > 200 {
        return Err(invalid("invalid_payload"));
    }
    let mut staged = vec![];
    let mut skipped = vec![];
    for id in req.transaction_ids {
        let t = transaction(c, id)?;
        let code = if t["direction"] != "in" {
            "not_deposit"
        } else if t["matchStatus"] == "excluded" {
            "excluded"
        } else if t["matchStatus"] != "unmatched" {
            "already_active"
        } else {
            let top = ranked(c, &t, 2)?;
            match top.as_slice() {
                [] => "no_candidate",
                [a, b] if a.score == b.score => "ambiguous_top",
                [a, ..] if a.score < req.min_score.unwrap_or(80) => "below_min_score",
                [a, ..] => {
                    staged.push(stage(
                        c,
                        None,
                        Stage {
                            bank_transaction_id: Some(id),
                            lines: a.lines.clone(),
                            note: None,
                        },
                        "suggested",
                        actor,
                    )?);
                    continue;
                }
            }
        };
        skipped.push(json!({"transactionId":id,"code":code}));
    }
    Ok(json!({"staged":staged,"skipped":skipped}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: i64,
    digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    confirm: Option<bool>,
    items: Vec<Item>,
}

fn confirm_item(c: &Connection, id: i64, digest: &str, actor: &str) -> CoreResult<Value> {
    let old = staged(c, id)?;
    let stale = || conflict("reconciliation_stale");
    if old["digest"] != digest {
        return Err(stale());
    }
    let tid = old["bankTransactionId"].as_i64().ok_or_else(stale)?;
    let t = transaction(c, tid)?;
    let mut lines = old["lines"].clone();
    for line in lines.as_array_mut().ok_or_else(stale)? {
        if !line["paymentId"].is_null() {
            return Err(stale());
        }
        line.as_object_mut().ok_or_else(stale)?.remove("paymentId");
    }
    let lines: Vec<Line> = input(lines).map_err(|_| stale())?;
    let plan = plan(c, id, &t, &lines).map_err(|e| match e {
        CoreError::Validation { .. } | CoreError::Conflict { .. } | CoreError::NotFound(_) => {
            stale()
        }
        _ => e,
    })?;
    if plan.digest != digest {
        return Err(stale());
    }
    let day = t["bookedOn"].as_str().unwrap();
    period_guard::dates(c, actor, "reconciliation", Some(id), &[day])?;
    let mut pids = vec![];
    for (order_id, a) in plan.allocations {
        let payment = payments::RecordPaymentInput {
            order_id,
            paid_on: day.into(),
            amount: a.cash,
            method: Some("bank_transfer".into()),
            note: Some(format!("銀行消込 recon={id} txn={tid}")),
        };
        let p = payments::record_payment_with_fees_in_tx(
            c,
            payments::RecordPaymentWithFeesInput {
                payment,
                fee_amount: a.fee,
                withholding_applied: a.tax,
            },
            actor,
        )?;
        c.execute("UPDATE payment_allocations SET payment_id=?3 WHERE reconciliation_id=?1 AND order_id=?2", params![id, order_id, p.id])?;
        pids.push(p.id);
    }
    c.execute(
        "UPDATE reconciliations SET status='confirmed',confirmed_at=CURRENT_TIMESTAMP WHERE id=?1",
        [id],
    )?;
    audit(
        c,
        actor,
        "reconciliation",
        "confirm",
        id,
        Some(&old),
        Some(&reconciliation(c, id)?),
    )?;
    Ok(json!({"id":id,"paymentIds":pids}))
}

fn confirm(c: &Connection, req: Confirm, actor: &str) -> CoreResult<Value> {
    if req.confirm != Some(true)
        || !(1..=200).contains(&req.items.len())
        || req
            .items
            .iter()
            .any(|i| i.digest.as_deref().unwrap_or("").is_empty())
    {
        return Err(invalid("reconciliation_confirmation_required"));
    }
    let mut confirmed = vec![];
    for item in req.items {
        match confirm_item(c, item.id, item.digest.as_deref().unwrap(), actor) {
            Ok(v) => confirmed.push(v),
            Err(e) => {
                let mut failure = ApiResponse::from_error(e).body;
                failure["id"] = json!(item.id);
                failure["code"] = failure["error"].take();
                return Err(CoreError::Details {
                    status: 409,
                    body: json!({"error":"reconciliation_confirm_failed","failures":[failure]}),
                });
            }
        }
    }
    Ok(json!({"confirmed":confirmed}))
}

fn cancel(c: &Connection, id: i64, action: &str, body: Value, actor: &str) -> CoreResult<Value> {
    let old = if action == "discard" {
        staged(c, id)?
    } else {
        reconciliation(c, id)?
    };
    if action == "discard" {
        c.execute("UPDATE reconciliations SET status='discarded',discarded_at=CURRENT_TIMESTAMP WHERE id=?1", [id])?;
    } else {
        let reason = void_reason(body)?;
        if old["status"] != "confirmed" {
            return Err(conflict("reconciliation_not_confirmed"));
        }
        let day: String = c.query_row(
            "SELECT booked_on FROM bank_transactions WHERE id=?1",
            [old["bankTransactionId"].as_i64()],
            |r| r.get(0),
        )?;
        period_guard::dates(c, actor, "reconciliation", Some(id), &[&day])?;
        for row in rows(
            c,
            "SELECT DISTINCT payment_id FROM payment_allocations WHERE reconciliation_id=?1",
            [id],
        )? {
            let pid = row["paymentId"]
                .as_i64()
                .ok_or_else(|| CoreError::Internal("missing payment id".into()))?;
            if !payments::delete_payment_in_tx(c, pid, actor)? {
                return Err(CoreError::not_found("payment"));
            }
        }
        c.execute(
            "UPDATE reconciliations SET status='voided',voided_at=CURRENT_TIMESTAMP,void_reason=?2
            WHERE id=?1",
            params![id, reason],
        )?;
    }
    let out = reconciliation(c, id)?;
    audit(
        c,
        actor,
        "reconciliation",
        action,
        id,
        Some(&old),
        Some(&out),
    )?;
    Ok(out)
}

pub(crate) fn route(
    conn: &mut Connection,
    m: &str,
    path: &[&str],
    q: &Query,
    body: Value,
    actor: &str,
) -> CoreResult<ApiResponse> {
    let tx = conn.transaction_with_behavior(if m == "GET" {
        TransactionBehavior::Deferred
    } else {
        TransactionBehavior::Immediate
    })?;
    let c = &tx;
    let out = match (m, path) {
        (_, ["withdrawals" | "withdrawal-reconciliations", ..]) =>
            super::bank_withdrawals::route(c, m, path, q, body, actor)?,
        (_, ["rules", rest @ ..]) => rules::route(c, m, rest, body, actor)?,
        ("GET", ["accounts"]) => ApiResponse::ok(accounts(c, None)?),
        ("GET", ["accounts", s]) => ApiResponse::ok(account(c, id(s)?)?),
        ("POST", ["accounts"]) => ApiResponse::created(save_account(c, actor, None, input(body)?)?),
        ("PUT", ["accounts", s]) => ApiResponse::ok(save_account(c, actor, Some(id(s)?), input(body)?)?),
        ("DELETE", ["accounts", s]) => {
            let id = id(s)?;
            let old = account(c, id)?;
            if c.query_row("SELECT EXISTS(SELECT 1 FROM bank_transactions WHERE bank_account_id=?1)", [id], |r| r.get::<_, bool>(0))? {
                return Err(conflict("bank_account_in_use"));
            }
            rules::delete_scoped_rules(c, None, Some(id), actor)?;
            deleting(c, actor, "bank_account", &old)?;
            c.execute("DELETE FROM bank_accounts WHERE id=?1", [id])?;
            ApiResponse::no_content()
        }
        ("POST", ["accounts", s, "import"]) => ApiResponse::created(import(c, id(s)?, input(body)?, actor)?),
        ("POST", ["accounts", s, "discard-file"]) => {
            discard_file(c, id(s)?, input(body)?, actor)?;
            ApiResponse::no_content()
        }
        ("GET", ["transactions"]) => ApiResponse::ok(transactions(c, None, q)?),
        ("GET", ["transactions", s]) => ApiResponse::ok(transaction(c, id(s)?)?),
        ("PUT", ["transactions", s]) => ApiResponse::ok(edit(c, id(s)?, "update", body, actor)?),
        ("POST", ["transactions", s, action @ ("exclude" | "include")]) => ApiResponse::ok(edit(c, id(s)?, action, body, actor)?),
        ("GET", ["transactions", s, "candidates"]) => ApiResponse::ok(candidates(c, id(s)?, number(q, "limit", 10, 50)?)?),
        ("GET", ["reconciliations"]) => ApiResponse::ok(rows(
            c,
            "SELECT id,source_kind,bank_transaction_id,status,origin,stage_digest,note,staged_at,
            confirmed_at,discarded_at,voided_at,void_reason,stage_digest AS digest FROM reconciliations
            WHERE source_kind='bank_transaction' AND (?1 IS NULL OR status=?1) ORDER
            BY id DESC",
            [q.get("status")],
        )?),
        ("GET", ["reconciliations", s]) => ApiResponse::ok(reconciliation(c, id(s)?).map_err(|e| match e {
            CoreError::Conflict { .. } => CoreError::not_found("reconciliation"), other => other
        })?),
        ("POST", ["reconciliations"]) => ApiResponse::created(stage(c, None, input(body)?, "manual", actor)?),
        ("PUT", ["reconciliations", s]) => ApiResponse::ok(stage(c, Some(id(s)?), input(body)?, "manual", actor)?),
        ("POST", ["reconciliations", "stage-suggested"]) => ApiResponse::ok(suggest(c, input(body)?, actor)?),
        ("POST", ["reconciliations", "confirm"]) => ApiResponse::ok(confirm(c, input(body)?, actor)?),
        ("POST", ["reconciliations", s, action @ ("discard" | "void")]) => ApiResponse::ok(cancel(c, id(s)?, action, body, actor)?),
        _ => return Err(CoreError::not_found("bank")),
    };
    tx.commit()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};

    #[test]
    fn signed_amounts_header_offset_and_empty_page() -> CoreResult<()> {
        let mut db = crate::db::bootstrap_in_memory(false)?;
        let profile = json!({"headerRow":2,"columns":{"bookedOn":"日付","description":"摘要","signedAmount":"金額"}});
        let account = route(
            &mut db,
            "POST",
            &["accounts"],
            &Query::new(),
            json!({"name":"合成口座","csvProfile":profile}),
            "test",
        )?;
        let id = account.body["id"].to_string();
        let csv = "合成データ\n金額,摘要,日付\n-440,手数料,2025/3/1\n1000,入金,2025/3/2\n";
        route(
            &mut db,
            "POST",
            &["accounts", &id, "import"],
            &Query::new(),
            json!({"fileName":"synthetic.csv","contentBase64":STANDARD.encode(csv)}),
            "test",
        )?;
        let mut q = Query::from([("direction".into(), "out".into())]);
        let out = transactions(&db, None, &q)?;
        assert_eq!(out["total"], 1);
        assert_eq!(out["items"][0]["amount"], 440);
        q.insert("offset".into(), "1".into());
        assert_eq!(transactions(&db, None, &q)?, json!({"total":1,"items":[]}));
        assert!(matches!(transaction(&db, 999), Err(CoreError::NotFound(_))));
        Ok(())
    }
}
