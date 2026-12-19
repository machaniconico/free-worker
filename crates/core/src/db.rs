use std::fs;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::rules::loader::seed_bundled_packs;
use crate::seed::seed_sources;

/// 既存 Node 版と同一のマイグレーション SQL をバイナリに埋め込む。
/// 配布時の外部ファイル欠落を防ぎつつ、スキーマ互換性を 100% 維持する。
const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_init.sql",
        include_str!("../../../packages/core/migrations/0001_init.sql"),
    ),
    (
        "0002_app_extensions.sql",
        include_str!("../../../packages/core/migrations/0002_app_extensions.sql"),
    ),
    (
        "0003_withholding_tax.sql",
        include_str!("../../../packages/core/migrations/0003_withholding_tax.sql"),
    ),
    (
        "0004_quotes.sql",
        include_str!("../../../packages/core/migrations/0004_quotes.sql"),
    ),
    (
        "0005_recurring_billings.sql",
        include_str!("../../../packages/core/migrations/0005_recurring_billings.sql"),
    ),
    (
        "0006_payment_records.sql",
        include_str!("../../../packages/core/migrations/0006_payment_records.sql"),
    ),
    (
        "0007_rule_packs.sql",
        include_str!("../../../packages/core/migrations/0007_rule_packs.sql"),
    ),
    (
        "0008_tax_calendar_deductions_reserves.sql",
        include_str!("../../../packages/core/migrations/0008_tax_calendar_deductions_reserves.sql"),
    ),
    (
        "0009_ebookkeeping_attachments.sql",
        include_str!("../../../packages/core/migrations/0009_ebookkeeping_attachments.sql"),
    ),
    (
        "0010_expense_tax_and_payment_fees.sql",
        include_str!("../../../packages/core/migrations/0010_expense_tax_and_payment_fees.sql"),
    ),
    (
        "0011_fixed_assets_and_documents.sql",
        include_str!("../../../packages/core/migrations/0011_fixed_assets_and_documents.sql"),
    ),
    (
        "0012_cashflow_and_subcontractors.sql",
        include_str!("../../../packages/core/migrations/0012_cashflow_and_subcontractors.sql"),
    ),
    (
        "0013_accounting_mappings.sql",
        include_str!("../../../packages/core/migrations/0013_accounting_mappings.sql"),
    ),
    (
        "0014_sidejob_and_payroll.sql",
        include_str!("../../../packages/core/migrations/0014_sidejob_and_payroll.sql"),
    ),
    (
        "0015_subcontract_terms.sql",
        include_str!("../../../packages/core/migrations/0015_subcontract_terms.sql"),
    ),
    (
        "0016_received_report_resolution.sql",
        include_str!("../../../packages/core/migrations/0016_received_report_resolution.sql"),
    ),
    (
        "0017_order_receivable_events.sql",
        include_str!("../migrations/0017_order_receivable_events.sql"),
    ),
    (
        "0018_csv_import.sql",
        include_str!("../migrations/0018_csv_import.sql"),
    ),
    (
        "0019_ledger_list_indexes.sql",
        include_str!("../migrations/0019_ledger_list_indexes.sql"),
    ),
    (
        "0020_bank_reconciliation_and_closing.sql",
        include_str!("../migrations/0020_bank_reconciliation_and_closing.sql"),
    ),
    ("0021_attachment_inbox.sql", include_str!("../migrations/0021_attachment_inbox.sql")),
    ("0022_wave13_workflows.sql", include_str!("../migrations/0022_wave13_workflows.sql")),
    ("0023_outbound_reconciliation_and_payouts.sql", include_str!("../migrations/0023_outbound_reconciliation_and_payouts.sql")),
];

pub const MIGRATION_COUNT: i64 = MIGRATIONS.len() as i64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationResult {
    pub applied: Vec<String>,
    /// 今回最後に適用した版。適用不要なら登録済みの件数。
    /// 中間の欠番だけを補修した場合は、DB 全体の登録件数とは異なる。
    pub already_at_version: usize,
}

/// ローカル SQLite ファイルを開く。WAL + foreign_keys + busy_timeout を設定。
pub fn open_db(path: &Path) -> CoreResult<Connection> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    configure_connection(&conn)?;
    Ok(conn)
}

/// 読み取り専用でローカル SQLite ファイルを開く。
pub fn open_db_readonly(path: &Path) -> CoreResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    Ok(conn)
}

/// インメモリ SQLite 接続を開く(テスト用)。
pub fn open_in_memory() -> CoreResult<Connection> {
    let conn = Connection::open_in_memory()?;
    configure_connection(&conn)?;
    Ok(conn)
}

fn configure_connection(conn: &Connection) -> CoreResult<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    Ok(())
}

/// 埋め込みマイグレーションを昇順に冪等適用する。
pub fn migrate(conn: &mut Connection) -> CoreResult<MigrationResult> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            name TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );",
    )?;

    let mut applied = Vec::new();
    let mut last_applied = None;
    for (index, (name, sql)) in MIGRATIONS.iter().enumerate() {
        let already: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE name = ?1)",
                [*name],
                |row| row.get(0),
            )?;
        if already {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute("INSERT INTO schema_migrations (name) VALUES (?1)", [*name])?;
        tx.commit()?;
        applied.push((*name).to_string());
        last_applied = Some(index + 1);
    }

    let version = match last_applied {
        Some(version) => version,
        None => conn.query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))?,
    };
    Ok(MigrationResult {
        applied,
        already_at_version: version,
    })
}

/// DBを開き、マイグレーションと出典シードを適用する。
pub fn bootstrap(path: &Path, seed: bool) -> CoreResult<Connection> {
    let mut conn = open_db(path)?;
    migrate(&mut conn)?;
    if seed {
        seed_sources(&mut conn)?;
        seed_bundled_packs(&mut conn)?;
    }
    Ok(conn)
}

/// インメモリ DB をブートストラップする(テスト用)。
pub fn bootstrap_in_memory(seed: bool) -> CoreResult<Connection> {
    let mut conn = open_in_memory()?;
    migrate(&mut conn)?;
    if seed {
        seed_sources(&mut conn)?;
        seed_bundled_packs(&mut conn)?;
    }
    Ok(conn)
}
