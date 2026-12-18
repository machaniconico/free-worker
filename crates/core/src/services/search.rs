use crate::error::{CoreError, CoreResult};
use rusqlite::{functions::FunctionFlags, params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

pub type Query = HashMap<String, String>;

fn normalize(input: &str) -> String {
    let normalized = icu_normalizer::ComposingNormalizer::new_nfkc().normalize(input);
    let mut out = String::with_capacity(normalized.len());
    let mut space = false;
    for c in normalized.chars().flat_map(char::to_lowercase) {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        match c {
            'ァ'..='ヶ' | 'ヽ' | 'ヾ' => out.push(char::from_u32(c as u32 - 0x60).unwrap()),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn keyword(conn: &Connection, q: &Query) -> CoreResult<String> {
    let s = normalize(q.get("q").map_or("", String::as_str));
    if s.chars().count() > 100 {
        return Err(CoreError::validation("検索語は100文字以内です"));
    }
    conn.create_scalar_function(
        "normalize",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            Ok(match ctx.get_raw(0) {
                rusqlite::types::ValueRef::Text(s) => normalize(&String::from_utf8_lossy(s)),
                _ => String::new(),
            })
        },
    )?;
    Ok(s)
}

pub(super) fn limit(q: &Query, key: &str, default: usize, max: usize) -> CoreResult<usize> {
    match q.get(key) {
        None => Ok(default),
        Some(raw) => raw
            .parse()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| CoreError::validation(format!("{key} は1〜{max}です"))),
    }
}

// Compile-time SQL only. An order matches once even when several lines match.
macro_rules! sales_match {
    () => {
        "(instr(normalize(o.order_no),?1) OR instr(normalize(c.display_name),?1)
    OR EXISTS(SELECT 1 FROM order_items i JOIN products p ON p.id=i.product_id
      WHERE i.order_id=o.id AND instr(normalize(p.title),?1)))"
    };
}
pub(super) use sales_match;

// Each field competes independently for the best rank of its record.
macro_rules! ranked {
    ($sql:expr) => {concat!("WITH hits AS (",$sql,")
      SELECT id,label,subtitle FROM hits GROUP BY id
      ORDER BY min(CASE WHEN field=?1 THEN 0 WHEN instr(field,?1)=1 THEN 1 ELSE 2 END),id LIMIT ?2")}
}
const GROUPS:[(&str,&str);6]=[
 ("order",ranked!(concat!("WITH matched AS MATERIALIZED (
    SELECT o.id,o.order_no AS label,coalesce(c.display_name,'') AS subtitle
    FROM orders o LEFT JOIN customers c ON c.id=o.customer_id WHERE ",sales_match!(),")
    SELECT *,normalize(label) AS field FROM matched UNION ALL
    SELECT *,normalize(subtitle) FROM matched UNION ALL
    SELECT m.*,normalize(p.title) FROM matched m JOIN order_items i ON i.order_id=m.id JOIN products p ON p.id=i.product_id"))),
 ("expense",ranked!("SELECT id,coalesce(vendor,category) label,category subtitle,normalize(vendor) field FROM expenses WHERE instr(normalize(vendor),?1)
    UNION ALL SELECT id,coalesce(vendor,category),category,normalize(category) FROM expenses WHERE instr(normalize(category),?1)")),
 ("customer",ranked!("SELECT id,display_name label,'' subtitle,normalize(display_name) field FROM customers WHERE instr(normalize(display_name),?1)")),
 ("vendor",ranked!("SELECT id,name label,'' subtitle,normalize(name) field FROM vendors WHERE instr(normalize(name),?1)")),
 ("attachment",ranked!("WITH active AS (SELECT id,coalesce(label,original_filename,counterparty,'証憑') AS title,coalesce(counterparty,'') AS sub,label,original_filename FROM attachments WHERE deleted_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM attachment_inbox i WHERE i.attachment_id=attachments.id AND i.status!='filed'))
    SELECT id,title label,sub subtitle,normalize(label) field FROM active WHERE instr(normalize(label),?1)
    UNION ALL SELECT id,title,sub,normalize(sub) FROM active WHERE instr(normalize(sub),?1)
    UNION ALL SELECT id,title,sub,normalize(original_filename) FROM active WHERE instr(normalize(original_filename),?1)")),
 ("obligation",ranked!("SELECT id,title label,category subtitle,normalize(title) field FROM obligations WHERE instr(normalize(title),?1)
    UNION ALL SELECT id,title,category,normalize(category) FROM obligations WHERE instr(normalize(category),?1)"))
];

pub fn search(conn: &mut Connection, q: &Query) -> CoreResult<Value> {
    let needle = keyword(conn, q)?;
    let n = limit(q, "limitPerType", 5, 20)?;
    let tx = conn.transaction()?;
    let mut groups = json!({});
    for (kind, sql) in GROUPS {
        let mut items = vec![];
        if !needle.is_empty() {
            let mut stmt = tx.prepare(sql)?;
            let mut rows = stmt.query(params![needle, n])?;
            while let Some(row) = rows.next()? {
                items.push(json!({"type":kind,"id":row.get::<_,i64>(0)?,"label":row.get::<_,String>(1)?,"subtitle":row.get::<_,String>(2)?}));
            }
        }
        groups[kind] = json!(items);
    }
    tx.commit()?;
    Ok(json!({"groups":groups}))
}
