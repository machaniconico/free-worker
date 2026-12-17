use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::util::money::{
    tax_from_inclusive_percent, RoundMode, TAX_RATE_REDUCED_PERCENT, TAX_RATE_STANDARD_PERCENT,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceIssuer {
    pub name: Option<String>,
    pub invoice_registration_number: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceBuyer {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceOrder {
    pub id: i64,
    pub order_no: String,
    pub ordered_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceViewItem {
    pub id: i64,
    pub product_id: i64,
    pub product_title: String,
    pub quantity: i64,
    pub unit_price_tax_included: i64,
    pub subtotal_tax_included: i64,
    pub tax_rate: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceTaxRateBreakdown {
    pub tax_rate: i64,
    pub taxable_amount_tax_included: i64,
    pub tax_amount: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceView {
    pub qualified: bool,
    pub issuer: InvoiceIssuer,
    pub buyer: InvoiceBuyer,
    pub order: InvoiceOrder,
    pub items: Vec<InvoiceViewItem>,
    pub tax_rate_breakdown: Vec<InvoiceTaxRateBreakdown>,
    pub total_tax_included: i64,
}

const TAX_RATE_COLUMNS: &[&str] = &["tax_rate", "consumption_tax_rate", "invoice_tax_rate"];

pub fn build_invoice_view(conn: &Connection, order_id: i64) -> CoreResult<Option<InvoiceView>> {
    if order_id <= 0 {
        return Ok(None);
    }
    let Some((id, order_no, customer_id, ordered_at)) = conn
        .query_row(
            "SELECT id, order_no, customer_id, ordered_at FROM orders WHERE id = ?1",
            [order_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };

    let profile: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT trade_name, invoice_registration_number FROM business_profiles ORDER BY id ASC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let invoice_buyer: Option<Option<String>> = conn
        .query_row(
            "SELECT buyer_name FROM invoices WHERE order_id = ?1 ORDER BY id ASC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;

    let buyer_name = match invoice_buyer.flatten() {
        Some(name) => Some(name),
        None => match customer_id {
            Some(cid) => conn
                .query_row(
                    "SELECT display_name FROM customers WHERE id = ?1",
                    [cid],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten(),
            None => None,
        },
    };

    let items = list_invoice_items(conn, id)?;
    let breakdown = vec![
        build_breakdown(TAX_RATE_STANDARD_PERCENT, &items),
        build_breakdown(TAX_RATE_REDUCED_PERCENT, &items),
    ];
    let total_tax_included: i64 = items.iter().map(|i| i.subtotal_tax_included).sum();
    let (issuer_name, issuer_reg) = match profile {
        Some((n, r)) => (Some(n), r),
        None => (None, None),
    };

    Ok(Some(InvoiceView {
        qualified: issuer_reg.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        issuer: InvoiceIssuer {
            name: issuer_name,
            invoice_registration_number: issuer_reg,
        },
        buyer: InvoiceBuyer { name: buyer_name },
        order: InvoiceOrder {
            id,
            order_no,
            ordered_at,
        },
        items,
        tax_rate_breakdown: breakdown,
        total_tax_included,
    }))
}

fn list_invoice_items(conn: &Connection, order_id: i64) -> CoreResult<Vec<InvoiceViewItem>> {
    let tax_col = get_product_tax_rate_column(conn)?;
    let tax_select = match tax_col {
        Some(col) => format!("CAST(p.{col} AS TEXT)"),
        None => "NULL".to_string(),
    };
    let sql = format!(
        "SELECT oi.id, oi.product_id, p.title AS product_title, oi.quantity,
                oi.unit_price_tax_included, {tax_select} AS product_tax_rate
         FROM order_items oi
         JOIN products p ON p.id = oi.product_id
         WHERE oi.order_id = ?1
         ORDER BY oi.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([order_id], |r| {
        let qty: i64 = r.get(3)?;
        let unit_price: i64 = r.get(4)?;
        let raw_rate: Option<String> = r.get(5)?;
        let tax_rate = match raw_rate.as_deref() {
            Some("8") | Some("8.0") | Some("0.08") => TAX_RATE_REDUCED_PERCENT,
            _ => TAX_RATE_STANDARD_PERCENT,
        };
        Ok(InvoiceViewItem {
            id: r.get(0)?,
            product_id: r.get(1)?,
            product_title: r.get(2)?,
            quantity: qty,
            unit_price_tax_included: unit_price,
            subtotal_tax_included: unit_price * qty,
            tax_rate,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn get_product_tax_rate_column(conn: &Connection) -> CoreResult<Option<&'static str>> {
    let mut stmt = conn.prepare("PRAGMA table_info(products)")?;
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    for candidate in TAX_RATE_COLUMNS {
        if cols.iter().any(|c| c == candidate) {
            return Ok(Some(*candidate));
        }
    }
    Ok(None)
}

fn build_breakdown(tax_rate: i64, items: &[InvoiceViewItem]) -> InvoiceTaxRateBreakdown {
    let taxable: i64 = items
        .iter()
        .filter(|i| i.tax_rate == tax_rate)
        .map(|i| i.subtotal_tax_included)
        .sum();
    InvoiceTaxRateBreakdown {
        tax_rate,
        taxable_amount_tax_included: taxable,
        tax_amount: tax_from_inclusive_percent(taxable, tax_rate, RoundMode::Floor),
    }
}
