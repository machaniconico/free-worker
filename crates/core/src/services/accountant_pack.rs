//! 税理士渡しパック。読み取りトランザクションの結果だけを出力段へ渡す。
use super::{
    accounting_export::{self, Format},
    apportionment::yen_total,
    attachments::{self, AttachmentFilter},
    backup::{
        self,
        v2::{self, Fingerprint},
    },
    fixed_assets, profile, receivables,
    records::{conflict, invalid},
    subcontracts::{self, ReportBasis},
    tax_report,
    year_end_close::{self as closing, NOTICE},
};
use crate::{
    audit::write_audit,
    error::{CoreError, CoreResult},
    router::RouterContext,
    rules::canonical::sha256_text,
    util::csv::{parse_csv_raw, serialize_csv, visit_csv_strict, CsvRow},
};
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackRequest {
    pub year: i32,
    pub format: String,
    pub expected_digest: String,
    #[serde(default)]
    pub include_encrypted_evidence: bool,
    pub passphrase: Option<String>,
    pub as_of: Option<String>,
}

impl PackRequest {
    pub fn validate(&self, default_day: &str) -> CoreResult<Format> {
        closing::validate_year(self.year)?;
        let format = closing::parse_format(&self.format)?;
        receivables::resolve_as_of(Some(self.as_of.as_deref().unwrap_or(default_day)))?;
        match (self.include_encrypted_evidence, self.passphrase.as_deref()) {
            (true, None | Some("")) => return Err(invalid("pack_passphrase_required")),
            (true, Some(pass)) => backup::assert_usable_passphrase(pass)?,
            (false, Some(_)) => return Err(invalid("pack_passphrase_unexpected")),
            _ => {}
        }
        if self.expected_digest.is_empty() {
            return Err(invalid("invalid_payload"));
        }
        Ok(format)
    }
}

pub struct PackOutcome {
    pub dir: PathBuf,
    pub dir_name: String,
    pub pack_digest: String,
    pub manifest_sha256: String,
    pub file_count: usize,
    pub is_provisional_draft: bool,
}

fn pretty(v: &Value) -> CoreResult<String> {
    let mut s = serde_json::to_string_pretty(v)?;
    s.push('\n');
    Ok(s)
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(cell).collect::<Vec<_>>().join("|"),
        _ => v.to_string(),
    }
}

fn csv(data: &[Value], cols: &[&str]) -> String {
    let records: Vec<CsvRow> = data
        .iter()
        .map(|row| {
            cols.iter()
                .map(|&k| (k.to_owned(), cell(&row[k])))
                .collect()
        })
        .collect();
    serialize_csv(&records, Some(cols), true)
}

struct DataFile {
    role: &'static str,
    text: String,
    row_count: Option<usize>,
    sha: String,
}

type Originals = BTreeMap<String, Fingerprint>;
struct Snapshot {
    files: BTreeMap<String, DataFile>,
    preview: Value,
    originals: Originals,
    attachment_hashes: BTreeSet<String>,
    tax_ids: Vec<String>,
}

fn sum(data: &[Value], key: &str) -> CoreResult<i64> {
    let mut total = 0i128;
    for row in data {
        total += i128::from(
            row[key]
                .as_i64()
                .ok_or_else(|| CoreError::Internal("invalid amount".into()))?,
        );
    }
    yen_total(total)
}

fn remittances(conn: &Connection, year: i32) -> CoreResult<Vec<serde_json::Value>> {
    let mut due_date = subcontracts::withholding_dates(conn)?;
    let mut records = super::records::rows(conn,
        "SELECT o.paid_on,v.name AS payee,COALESCE(o.withholding_category_at_order,v.withholding_category) AS withholding_category,
                o.gross_amount,o.withholding_tax,o.withholding_remitted_on AS remitted_on,o.withholding_special_approved AS special
           FROM subcontractor_orders o JOIN vendors v ON o.vendor_id=v.id
          WHERE o.status='paid' AND o.withholding_tax>0 AND o.paid_on BETWEEN ?1 AND ?2
          ORDER BY o.paid_on,o.id", [format!("{year}-01-01"),format!("{year}-12-31")])?;
    for row in &mut records {
        let paid = crate::util::dates::validate_exact_iso_date(
            row["paidOn"].as_str().unwrap_or_default(),
        )?;
        let special = row["special"] == 1;
        row["source"] = json!("subcontract");
        row["dueDate"] = json!(due_date(
            paid,
            special,
            row["withholdingCategory"].as_str().unwrap_or_default()
        )?);
        row["status"] = json!(if row["remittedOn"].is_null() {
            "unremitted"
        } else {
            "remitted"
        });
    }
    Ok(records)
}

pub fn preview(
    conn: &mut Connection,
    _ctx: &RouterContext,
    year: i32,
    format: &str,
    as_of: &str,
    include_encrypted_evidence: bool,
) -> CoreResult<Value> {
    closing::validate_year(year)?;
    Ok(collect(
        conn,
        year,
        closing::parse_format(format)?,
        as_of,
        include_encrypted_evidence,
    )?
    .preview)
}

fn collect(
    conn: &mut Connection,
    year: i32,
    format: Format,
    as_of: &str,
    include: bool,
) -> CoreResult<Snapshot> {
    let tx = conn.transaction()?;
    let pf = closing::collect(&tx, year, None, as_of)?;
    let draft = pf["closure"]["hardLocked"] != true;
    let issues = pf["items"].as_array().unwrap();
    let short: Vec<_> = issues
        .iter()
        .map(|i| json!({"key":i["key"],"severity":i["severity"],"count":i["count"]}))
        .collect();
    let mut preflight =
        json!({"blockers":pf["summary"]["blockers"],"warnings":pf["summary"]["warnings"]});
    let unresolved = preflight.clone();
    preflight["items"] = json!(short);
    let annual = tax_report::annual_report(&tx, Some(year))?;
    let sheet = tax_report::filing_sheet_in_tx(&tx, year, Some(as_of))?;
    let mut sheet_rows = sheet["rows"].as_array().unwrap().clone();
    for row in &mut sheet_rows {
        row["year"] = json!(year);
        row["rulePackId"] = sheet["rulePackId"].clone();
    }
    let journal = accounting_export::render(
        accounting_export::journals_on(&tx, year, Some(as_of))?,
        year,
        format,
    )?;
    let dep = fixed_assets::depreciation_year_on(&tx, year, Some(as_of))?;
    let mut assets = dep
        .rows
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()?;
    for row in &mut assets {
        row["year"] = json!(year);
    }
    let outgoing =
        subcontracts::outgoing_report(&tx, year, ReportBasis::Confirmed, None, None, false)?;
    let totals = serde_json::to_value(&outgoing.totals)?;
    let mut received = closing::received(&tx, year)?;
    for r in &mut received {
        for basis in ["accrual", "cash"] {
            r[format!("{basis}Gross")] = r[basis]["gross"].clone();
            r[format!("{basis}Withholding")] = r[basis]["withholding"].clone();
        }
    }
    let filter = AttachmentFilter {
        from: Some(format!("{year}-01-01")),
        to: Some(format!("{year}-12-31")),
        ..Default::default()
    };
    let remits = remittances(&tx, year)?;
    let index = attachments::list_attachments(&tx, &filter)?;
    let mut originals = Originals::new();
    let skipped = index.iter().filter(|a| !a.managed).count();
    if include {
        for a in &index {
            if !a.managed {
                continue;
            }
            let spec = Fingerprint {
                sha256: a.sha256.clone().ok_or_else(integrity)?,
                size_bytes: a
                    .size_bytes
                    .and_then(|n| n.try_into().ok())
                    .ok_or_else(integrity)?,
            };
            validate_entry(&a.file_path, &spec)?;
            if originals
                .insert(a.file_path.clone(), spec.clone())
                .is_some_and(|old| old != spec)
            {
                return Err(integrity());
            }
        }
    }
    let attachment_hashes = tx
        .prepare(
            "SELECT DISTINCT sha256 FROM attachments WHERE sha256 IS NOT NULL ORDER BY sha256",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let tax_ids = profile::list_profiles(&tx)?
        .into_iter()
        .filter_map(|p| p.invoice_registration_number)
        .filter(|id| !id.is_empty())
        .collect();
    let mut files = BTreeMap::new();
    let mut add = |name: &str, role: &'static str, text: String| {
        let row_count = if role == "journal_csv" {
            Some(journal.rows.len())
        } else if name.ends_with(".csv") {
            Some(parse_csv_raw(&text).len().saturating_sub(1))
        } else {
            None
        };
        files.insert(
            name.to_owned(),
            DataFile {
                role,
                sha: sha256_text(&text),
                text,
                row_count,
            },
        );
    };
    add(
        "01_filing_sheet.csv",
        "filing_sheet_csv",
        csv(
            &sheet_rows,
            &[
                "year",
                "section",
                "label",
                "amount",
                "status",
                "sourceId",
                "checkedOn",
                "rulePackId",
            ],
        ),
    );
    add("01_filing_sheet.json", "filing_sheet_json", pretty(&sheet)?);
    add(
        "02_monthly_trend.csv",
        "monthly_trend_csv",
        tax_report::export_annual_report_csv(&tx, Some(year))?,
    );
    let fmt = format.key();
    add(
        &format!("03_journal_{fmt}.csv"),
        "journal_csv",
        journal.csv(),
    );
    add(
        "04_fixed_assets_depreciation.csv",
        "depreciation_csv",
        csv(
            &assets,
            &[
                "year",
                "assetCode",
                "name",
                "method",
                "months",
                "rateBps",
                "openingBookValue",
                "rawDepreciation",
                "deductibleDepreciation",
                "closingBookValue",
                "disposedDate",
            ],
        ),
    );
    add(
        "05_withholding_outgoing_report.csv",
        "outgoing_report_csv",
        outgoing.csv(),
    );
    add(
        "06_withholding_received_reconciliation.csv",
        "received_reconciliation_csv",
        csv(
            &received,
            &[
                "fiscalYear",
                "payerName",
                "reportedGrossAmount",
                "reportedWithholdingTax",
                "receivedOn",
                "reconciliationStatus",
                "liveStatus",
                "staleResolution",
                "accrualGross",
                "accrualWithholding",
                "cashGross",
                "cashWithholding",
                "cashIncomplete",
                "reasons",
                "limitations",
                "note",
            ],
        ),
    );
    add(
        "07_withholding_remittances.csv",
        "withholding_remittances_csv",
        csv(
            &remits,
            &[
                "source",
                "paidOn",
                "payee",
                "withholdingCategory",
                "grossAmount",
                "withholdingTax",
                "dueDate",
                "remittedOn",
                "status",
            ],
        ),
    );
    add(
        "08_evidence_index.csv",
        "evidence_index_csv",
        attachments::export_attachments(&tx, &filter)?,
    );
    add(
        "09_unresolved_issues.csv",
        "unresolved_csv",
        csv(
            issues,
            &["key", "severity", "count", "scope", "sourceId", "checkedOn"],
        ),
    );
    add("09_unresolved_issues.json", "unresolved_json", pretty(&pf)?);
    let edition = if draft {
        "未確定版（DRAFT）"
    } else {
        "確定版"
    };
    let evidence_note = if include {
        "evidence/ 内の暗号化バンドルに管理対象の証憑原本を収録しています。パスフレーズは別途お伝えください。"
    } else {
        "証憑原本は同梱していません。"
    };
    add(
        "README.txt",
        "readme",
        format!(
            "税理士渡しパック　{year}年分　{edition}　仕訳形式 {fmt}

01 申告準備シート（CSV と警告を含む JSON）
02 売上・経費の月次推移
03 仕訳帳
04 固定資産と減価償却費
05 外注先別の支払調書集計
06 受領した支払調書と帳簿との照合
07 外注費の源泉徴収税額・納期限・納付状況（給与源泉は対象外）
08 証憑索引
09 未解決事項（CSV と診断詳細の JSON）
MANIFEST.json ファイル一覧・集計・検査結果

{evidence_note}
{NOTICE}
"
        ),
    );
    let mut digest = String::from("fwpack-v1\n");
    let mut metadata = vec![];
    for (name, f) in &files {
        digest.push_str(&format!("{name}\t{}\n", f.sha));
        metadata.push(json!({
            "name": name,
            "role": f.role,
            "bytes": f.text.len(),
            "rows": f.row_count,
            "sha256": f.sha,
            "bom": f.text.starts_with('\u{feff}')
        }));
    }
    digest.push_str(&format!("evidence\t{}\n", u8::from(include)));
    for (path, spec) in &originals {
        digest.push_str(&format!("{path}\t{}\n", spec.sha256));
    }
    let summary = json!({
        "sales": {
            "totalTaxIncluded": annual.sales_total,
            "taxAmount": annual.tax_amount_total,
            "withholdingTax": annual.withholding_total
        },
        "expenses": {"totalTaxIncluded":annual.expense_total},
        "grossProfit": annual.gross_profit,
        "journal": {
            "count": journal.journals.len(),
            "debitTotal": journal.totals.debit,
            "creditTotal": journal.totals.credit,
            "warningCount": journal.warnings.len()
        },
        "depreciation": {
            "assetCount": dep.rows.len(),
            "rawTotal": dep.raw_total,
            "businessTotal": dep.business_total
        },
        "withholdingOutgoing": {
            "recipientCount": outgoing.rows.len(),
            "totalAmount": totals["totalAmount"],
            "withholdingTax": totals["withholdingTax"]
        },
        "withholdingReceived": {
            "reportCount": received.len(),
            "reportedGross": sum(&received,"reportedGrossAmount")?,
            "reportedWithholding": sum(&received,"reportedWithholdingTax")?,
            "discrepancyCount": issues[3]["count"]
        },
        "withholdingRemittances": {
            "count": remits.len(),
            "withholdingTax": sum(&remits,"withholdingTax")?,
            "unremittedCount": remits.iter().filter(|r|r["status"]=="unremitted").count(),
            "scope": "subcontract_only"
        },
        "evidenceIndex": {"count":index.len()},
        "unresolved": unresolved
    });
    let mut warnings: Vec<String> = if pf["rulePack"]["status"] == "ok" {
        crate::rules::resolver::resolve_rules_on(&tx, year, as_of)?
            .provisional
            .iter()
            .filter(|p| !p.overridden)
            .map(|p| p.warning())
            .collect()
    } else {
        Vec::new()
    };
    warnings.extend(sheet["warnings"].as_array().unwrap().iter().map(cell));
    warnings.extend(journal.warnings.iter().map(|w| w.message.clone()));
    warnings.extend(dep.warnings);
    let mut seen = BTreeSet::new();
    warnings.retain(|w| seen.insert(w.clone()));
    let preview = json!({
        "year": year,
        "format": fmt,
        "asOf": as_of,
        "isProvisionalDraft": draft,
        "closure": pf["closure"],
        "rulePack": pf["rulePack"],
        "packDigest": sha256_text(&digest),
        "files": metadata,
        "summary": summary,
        "preflight": preflight,
        "warnings": warnings,
        "notice": NOTICE,
        "evidence": {
            "requested": include,
            "indexRows": index.len(),
            "bundleFileCount": originals.len(),
            "bundleTotalBytes": originals.values().map(|s|s.size_bytes).sum::<u64>(),
            "skippedUnmanaged": skipped
        }
    });
    tx.commit()?;
    Ok(Snapshot {
        preview,
        files,
        originals,
        attachment_hashes,
        tax_ids,
    })
}

const MAGIC: &[u8; 8] = b"FWEVD001";
const KIND: &str = "accountant_pack_evidence";

fn integrity() -> CoreError {
    conflict("pack_evidence_integrity_failed")
}
fn confidential() -> CoreError {
    conflict("pack_confidentiality_check_failed")
}
fn validate_entry(path: &str, spec: &Fingerprint) -> CoreResult<()> {
    let (_, _, _, sha) = attachments::managed_parts(path).map_err(|_| integrity())?;
    if sha != spec.sha256 || spec.size_bytes > attachments::MAX_ATTACHMENT_BYTES {
        return Err(integrity());
    }
    Ok(())
}

fn private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.create_new(true).write(true).open(path)
}

fn write_text(path: &Path, text: &str) -> CoreResult<()> {
    let mut file = create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

fn bundle(
    snapshot: &Snapshot,
    data_dir: &Path,
    stage: &Path,
    pass: &str,
    year: i32,
    at: &str,
) -> CoreResult<(Value, Value)> {
    let name = format!("evidence/evidence-{year}.fwevd");
    private_dir(&stage.join("evidence"))?;
    let path = stage.join(&name);
    let inner = pretty(&json!({"version":1,"kind":KIND,"year":year,"files":snapshot.originals}))?;
    if inner.len() as u64 > v2::MAX_MANIFEST_BYTES {
        return Err(integrity());
    }
    let stream = v2::start_container(create(&path)?, pass, MAGIC, at, Some((KIND, year)))?;
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        stream,
        flate2::Compression::default(),
    ));
    tar.append_data(
        &mut v2::entry_header(inner.len() as u64),
        "manifest.json",
        inner.as_bytes(),
    )?;
    for (rel, spec) in &snapshot.originals {
        let src = attachments::resolve_confined_attachment_path(data_dir, rel)
            .map_err(|_| integrity())?;
        v2::append_file(&mut tar, rel, &src, spec).map_err(|_| integrity())?;
    }
    tar.into_inner()?.finish()?.finish()?.sync_all()?;
    let fp = v2::fingerprint(&path)?;
    let meta = json!({
        "name": name,
        "role": "evidence_bundle",
        "bytes": fp.size_bytes,
        "rows": null,
        "sha256": fp.sha256,
        "bom": false,
        "deterministic": false
    });
    let info = json!({
        "name": name,
        "container": "FWEVD001",
        "algorithm": v2::ALGORITHM,
        "kdf": "scrypt",
        "fileCount": snapshot.originals.len(),
        "totalBytes": snapshot.preview["evidence"]["bundleTotalBytes"],
        "sha256": fp.sha256,
        "contentManifestSha256": sha256_text(&inner)
    });
    Ok((meta, info))
}

pub fn extract_evidence_bundle(
    bundle: &Path,
    passphrase: &str,
    dest_dir: &Path,
) -> CoreResult<Value> {
    backup::assert_usable_passphrase(passphrase)?;
    #[cfg(windows)]
    {
        crate::rules::loader::validate_local_path(bundle)?;
        crate::rules::loader::validate_local_path(dest_dir)?;
    }
    if !fs::symlink_metadata(dest_dir)?.is_dir() || fs::read_dir(dest_dir)?.next().is_some() {
        return Err(invalid("pack_output_invalid"));
    }
    let stage = tempfile::tempdir_in(dest_dir)?;
    let (stream, year) = v2::open_container(File::open(bundle)?, passphrase, MAGIC, Some(KIND))?;
    let year = year.ok_or_else(integrity)?;
    closing::validate_year(year)?;
    let mut archive = tar::Archive::new(flate2::bufread::GzDecoder::new(BufReader::new(stream)));
    let manifest: Value;
    {
        let mut entries = archive.entries()?.raw(true);
        let mut first = entries.next().ok_or_else(integrity)??;
        if first.path_bytes().as_ref() != b"manifest.json"
            || !first.header().entry_type().is_file()
            || first.size() > v2::MAX_MANIFEST_BYTES
        {
            return Err(integrity());
        }
        let mut data = Vec::new();
        first.read_to_end(&mut data)?;
        manifest = serde_json::from_slice(&data)?;
        if manifest["kind"] != KIND || manifest["year"] != year || manifest["version"] != 1 {
            return Err(integrity());
        }
        let files: Originals = serde_json::from_value(manifest["files"].clone())?;
        for (name, spec) in files {
            validate_entry(&name, &spec)?;
            let mut entry = entries.next().ok_or_else(integrity)??;
            if entry.path_bytes().as_ref() != name.as_bytes()
                || !entry.header().entry_type().is_file()
                || entry.size() != spec.size_bytes
            {
                return Err(integrity());
            }
            let path = stage.path().join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            let mut output = create(&path)?;
            io::copy(&mut entry, &mut output)?;
            output.sync_all()?;
            if v2::fingerprint(&path)? != spec {
                return Err(integrity());
            }
        }
        if entries.next().is_some() {
            return Err(integrity());
        }
    }
    // Consume the second tar terminator, gzip footer and authenticated final frame.
    let mut decoder = archive.into_inner();
    let mut end = [0; 512];
    decoder.read_exact(&mut end)?;
    if end != [0; 512]
        || decoder.read(&mut [0])? != 0
        || !decoder.into_inner().fill_buf()?.is_empty()
    {
        return Err(integrity());
    }
    let dir = stage.path().join("attachments");
    if dir.exists() {
        publish_dir(&dir, &dest_dir.join("attachments"))?;
    }
    Ok(manifest)
}

fn check_text(snapshot: &Snapshot, text: &str, sha: &str, forbidden: &[String]) -> CoreResult<()> {
    if snapshot.attachment_hashes.contains(sha) || forbidden.iter().any(|s| text.contains(s)) {
        return Err(confidential());
    }
    Ok(())
}

fn check_csv(text: &str, forbidden: &[String]) -> CoreResult<()> {
    // parse_csv_raw unguards cells. Preserve the leading apostrophe for the security check.
    visit_csv_strict(text.trim_start_matches('\u{feff}'), |_, cells| {
        if cells.iter().any(|c| {
            forbidden.iter().any(|s| c.contains(s))
                || c.starts_with(['\t', '\r'])
                || c.trim_start_matches([' ', '\t', '\r'])
                    .starts_with(['=', '+', '-', '@'])
        }) {
            return Err(confidential());
        }
        Ok(())
    })
    .map_err(|_| confidential())
}

// Ordinary Unix rename can replace an empty directory created after the existence check.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_dir(source: &Path, target: &Path) -> io::Result<()> {
    use std::{
        ffi::{c_char, c_int, c_uint, CString},
        os::unix::ffi::OsStrExt,
    };
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let result = {
        unsafe extern "C" {
            fn renameat2(
                old_fd: c_int,
                old: *const c_char,
                new_fd: c_int,
                new: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        const AT_FDCWD: c_int = -100;
        const RENAME_NOREPLACE: c_uint = 1;
        // SAFETY: both NUL-terminated path buffers live for the entire call.
        unsafe {
            renameat2(
                AT_FDCWD,
                from.as_ptr(),
                AT_FDCWD,
                to.as_ptr(),
                RENAME_NOREPLACE,
            )
        }
    };
    #[cfg(target_os = "macos")]
    let result = {
        unsafe extern "C" {
            fn renamex_np(old: *const c_char, new: *const c_char, flags: c_uint) -> c_int;
        }
        const RENAME_EXCL: c_uint = 4;
        // SAFETY: both NUL-terminated path buffers live for the entire call.
        unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_EXCL) }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn publish_dir(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

struct PendingDir(Option<PathBuf>);
impl Drop for PendingDir {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_dir_all(path);
        }
    }
}

pub fn generate(
    conn: &mut Connection,
    ctx: &RouterContext,
    request: PackRequest,
    out_parent: &Path,
    as_of_default: &str,
    generated_at: &str,
    actor: &str,
) -> CoreResult<PackOutcome> {
    let format = request.validate(as_of_default)?;
    if actor != "local_user" {
        return Err(invalid("invalid_payload"));
    }
    let year = request.year;
    let as_of = request.as_of.as_deref().unwrap_or(as_of_default);
    let at = chrono::NaiveDateTime::parse_from_str(generated_at, "%Y-%m-%dT%H:%M:%SZ")
        .map_err(|_| invalid("invalid_payload"))?;
    if at.format("%Y-%m-%dT%H:%M:%SZ").to_string() != generated_at || generated_at.len() != 20 {
        return Err(invalid("invalid_payload"));
    }
    let bad_dir = || invalid("pack_output_invalid");
    #[cfg(windows)]
    crate::rules::loader::validate_local_path(out_parent).map_err(|_| bad_dir())?;
    let parent = out_parent.canonicalize().map_err(|_| bad_dir())?;
    let data = ctx.data_dir.canonicalize().map_err(|_| bad_dir())?;
    let store = data.join("attachments");
    if !parent.is_dir()
        || parent.starts_with(&store)
        || store.canonicalize().is_ok_and(|p| parent.starts_with(p))
    {
        return Err(bad_dir());
    }
    let include = request.include_encrypted_evidence;
    let snapshot = collect(conn, year, format, as_of, include)?;
    let p = &snapshot.preview;
    let digest = cell(&p["packDigest"]);
    if digest != request.expected_digest {
        return Err(conflict("pack_preview_stale"));
    }
    let mut forbidden: Vec<_> = [&data, &parent, &ctx.data_dir, out_parent]
        .into_iter()
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if let Some(pass) = &request.passphrase {
        forbidden.push(pass.clone());
    }
    for (name, f) in &snapshot.files {
        check_text(&snapshot, &f.text, &f.sha, &forbidden)?;
        if name.ends_with(".csv") {
            check_csv(&f.text, &forbidden)?;
        }
    }
    let draft = p["isProvisionalDraft"] == true;
    let dir_name = format!(
        "accountant-pack-{year}-{}{}-{}",
        format.key(),
        if draft { "-DRAFT" } else { "" },
        at.format("%Y%m%dT%H%M%SZ")
    );
    let dir = parent.join(&dir_name);
    let ensure_new = || match fs::symlink_metadata(&dir) {
        Ok(_) => Err(conflict("pack_output_exists")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    };
    ensure_new()?;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let stage = parent.join(format!(
        ".free-worker-pack-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    private_dir(&stage)?;
    let mut pending = PendingDir(Some(stage.clone()));
    for (name, f) in &snapshot.files {
        write_text(&stage.join(name), &f.text)?;
    }
    let mut files = p["files"].as_array().unwrap().clone();
    for f in &mut files {
        f["deterministic"] = json!(true);
    }
    let mut info = Value::Null;
    if let Some(pass) = request.passphrase.as_deref() {
        let (meta, b) = bundle(&snapshot, &data, &stage, pass, year, generated_at)?;
        files.push(meta);
        info = b;
    }
    let checks: Vec<_> = [
        "no_plaintext_evidence",
        "no_passphrase",
        "no_local_paths",
        "csv_formula_guard",
        "no_tax_id_in_manifest",
    ]
    .iter()
    .map(|key| json!({"key":key,"passed":true}))
    .collect();
    let manifest = pretty(&json!({
        "schemaVersion": 1,
        "kind": "free-worker.accountant-pack",
        "year": year,
        "format": format.key(),
        "asOf": as_of,
        "generatedAt": generated_at,
        "appVersion": env!("CARGO_PKG_VERSION"),
        "isProvisionalDraft": draft,
        "closure": p["closure"],
        "rulePack": p["rulePack"],
        "packDigest": digest,
        "files": files,
        "summary": p["summary"],
        "preflight": p["preflight"],
        "evidence": {
            "included": include,
            "indexRows": p["evidence"]["indexRows"],
            "skippedUnmanaged": p["evidence"]["skippedUnmanaged"],
            "bundle": info
        },
        "confidentialityCheck": {
            "passed": true,
            "checks": checks
        },
        "notice": NOTICE
    }))?;
    let manifest_sha256 = sha256_text(&manifest);
    let after = json!({
        "year": year,
        "format": format.key(),
        "asOf": as_of,
        "generatedAt": generated_at,
        "isProvisionalDraft": draft,
        "closureStatus": p["closure"]["status"],
        "rulePackId": p["rulePack"]["packId"],
        "rulePackSha256": p["rulePack"]["sha256"],
        "packDigest": digest,
        "manifestSha256": manifest_sha256,
        "fileCount": files.len(),
        "dirName": dir_name,
        "includeEncryptedEvidence": include,
        "evidenceFileCount": snapshot.originals.len(),
        "evidenceBundleSha256": info["sha256"],
        "blockers": p["preflight"]["blockers"],
        "warnings": p["preflight"]["warnings"]
    });
    forbidden.extend(snapshot.tax_ids.iter().cloned());
    check_text(&snapshot, &manifest, &manifest_sha256, &forbidden)?;
    let audit_text = after.to_string();
    if forbidden.iter().any(|s| audit_text.contains(s)) {
        return Err(confidential());
    }
    write_text(&stage.join("MANIFEST.json"), &manifest)?;
    ensure_new()?;
    publish_dir(&stage, &dir).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            conflict("pack_output_exists")
        } else {
            e.into()
        }
    })?;
    pending.0 = Some(dir.clone());
    write_audit(
        conn,
        actor,
        "generate",
        "accountant_pack",
        Some(year.to_string()),
        None::<&Value>,
        Some(&after),
    )?;
    pending.0 = None;
    Ok(PackOutcome {
        dir,
        dir_name,
        pack_digest: digest,
        manifest_sha256,
        file_count: files.len(),
        is_provisional_draft: draft,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::bootstrap, router::dispatch};
    const DAY: &str = "2026-12-19";
    const AT: &str = "2026-12-19T03:04:05Z";

    fn setup() -> (tempfile::TempDir, RouterContext, Connection) {
        let root = tempfile::tempdir().unwrap();
        let ctx = RouterContext {
            data_dir: root.path().to_owned(),
            db_file: root.path().join("test.sqlite"),
        };
        let conn = bootstrap(&ctx.db_file, true).unwrap();
        (root, ctx, conn)
    }

    fn request(p: &Value, pass: Option<&str>) -> PackRequest {
        PackRequest {
            year: 2026,
            format: "freee".into(),
            expected_digest: p["packDigest"].as_str().unwrap().into(),
            include_encrypted_evidence: pass.is_some(),
            passphrase: pass.map(str::to_owned),
            as_of: Some(DAY.into()),
        }
    }

    #[test]
    fn snapshot_is_read_only_and_audit_failure_rolls_back_publication() {
        let (_root, ctx, mut conn) = setup();
        let out = tempfile::tempdir().unwrap();
        let base = conn.total_changes();
        for year in [2026, 2027, 2030] {
            let pf = dispatch(
                &mut conn,
                &ctx,
                "GET",
                &format!("/api/closing/preflight?year={year}&asOf={DAY}"),
                None,
            );
            assert_eq!(pf.status, 200, "{}", pf.body);
            assert_eq!(pf.body["items"].as_array().unwrap().len(), 8);
            assert_eq!(
                pf.body["items"][7]["count"],
                match year {
                    2026 => 0,
                    2027 => 4,
                    _ => 1,
                }
            );
            for fmt in ["standard_journal", "freee", "mf_cloud", "yayoi"] {
                let p = preview(&mut conn, &ctx, year, fmt, DAY, false).unwrap();
                assert_eq!(p["files"].as_array().unwrap().len(), 12);
            }
        }
        assert_eq!(base, conn.total_changes());
        let p = preview(&mut conn, &ctx, 2026, "freee", DAY, false).unwrap();
        conn.pragma_update(None, "query_only", true).unwrap();
        let err = generate(
            &mut conn,
            &ctx,
            request(&p, None),
            out.path(),
            DAY,
            AT,
            "local_user",
        )
        .err()
        .unwrap();
        assert!(matches!(err, CoreError::Db(_)), "{err}");
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
        conn.pragma_update(None, "query_only", false).unwrap();
        let result = generate(
            &mut conn,
            &ctx,
            request(&p, None),
            out.path(),
            DAY,
            AT,
            "local_user",
        )
        .unwrap();
        assert_eq!(result.file_count, 12);
        assert_eq!(fs::read_dir(result.dir).unwrap().count(), 13);
        let collision = generate(
            &mut conn,
            &ctx,
            request(&p, None),
            out.path(),
            DAY,
            AT,
            "local_user",
        );
        assert!(
            matches!(collision,Err(CoreError::Conflict{code,..}) if code=="pack_output_exists")
        );
        assert_eq!(conn.total_changes(), base + 1);
    }

    #[test]
    fn changed_ledger_invalidates_preview_and_each_format_matches_download() {
        let (_root, ctx, mut conn) = setup();
        let out = tempfile::tempdir().unwrap();
        let original = preview(&mut conn, &ctx, 2026, "freee", DAY, false).unwrap();
        let vendor = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/vendors",
            Some(json!({"name":"=synthetic"})),
        );
        assert_eq!(vendor.status, 201);
        let paid = dispatch(
            &mut conn,
            &ctx,
            "POST",
            "/api/subcontract-orders",
            Some(json!({
                "orderNo":"synthetic-15", "vendorId":vendor.body["id"], "title":"synthetic",
                "orderedOn":"2026-01-01", "dueDate":"2026-08-10", "paidOn":"2026-08-10",
                "status":"paid", "grossAmount":100000, "withholdingTax":10210
            })),
        );
        assert_eq!(paid.status, 201, "{}", paid.body);
        let before = conn.total_changes();
        let stale = generate(
            &mut conn,
            &ctx,
            request(&original, None),
            out.path(),
            DAY,
            AT,
            "local_user",
        );
        assert!(matches!(stale,Err(CoreError::Conflict{code,..}) if code=="pack_preview_stale"));
        assert_eq!(conn.total_changes(), before);
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
        for fmt in ["standard_journal", "freee", "mf_cloud", "yayoi"] {
            let p = preview(&mut conn, &ctx, 2026, fmt, DAY, false).unwrap();
            assert_eq!(
                p["summary"]["withholdingRemittances"]["withholdingTax"],
                10210
            );
            let mut req = request(&p, None);
            req.format = fmt.into();
            let pack = generate(&mut conn, &ctx, req, out.path(), DAY, AT, "local_user").unwrap();
            let download = dispatch(
                &mut conn,
                &ctx,
                "GET",
                &format!("/api/accounting-export?year=2026&format={fmt}&download=true"),
                None,
            );
            let journal =
                fs::read_to_string(pack.dir.join(format!("03_journal_{fmt}.csv"))).unwrap();
            assert_eq!(download.body, journal);
            let csv = fs::read_to_string(pack.dir.join("07_withholding_remittances.csv")).unwrap();
            let rows =
                crate::util::csv::parse_csv_strict(csv.trim_start_matches('\u{feff}')).unwrap();
            assert_eq!(rows[1][2], "'=synthetic");
            assert_eq!(rows[1][6], "2026-09-10");
            assert_eq!(rows[1][8], "unremitted");
        }
        assert_eq!(conn.total_changes(), before + 4);
    }

    #[test]
    fn encrypted_original_is_verified_and_authenticated_before_extraction() {
        let (root, ctx, mut conn) = setup();
        let out = tempfile::tempdir().unwrap();
        let source = root.path().join("synthetic.pdf");
        let content = b"%PDF-1.4 synthetic encrypted receipt";
        fs::write(&source, content).unwrap();
        let input = attachments::AttachmentInput {
            transaction_date: DAY.into(),
            amount_tax_included: 450,
            counterparty: "=synthetic".into(),
            doc_category: Some("receipt".into()),
            label: None,
        };
        let a = attachments::ingest_attachment_file(
            &mut conn,
            root.path(),
            &source,
            input,
            "local_user",
        )
        .unwrap();
        let p = preview(&mut conn, &ctx, 2026, "freee", DAY, true).unwrap();
        assert_eq!(p["evidence"]["bundleFileCount"], 1);
        let rejected = generate(
            &mut conn,
            &ctx,
            request(&p, Some("=synthetic")),
            out.path(),
            DAY,
            AT,
            "local_user",
        );
        assert!(
            matches!(rejected,Err(CoreError::Conflict{code,..}) if code=="pack_confidentiality_check_failed")
        );
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
        let pass = "synthetic-w15-secret";
        let result = generate(
            &mut conn,
            &ctx,
            request(&p, Some(pass)),
            out.path(),
            DAY,
            AT,
            "local_user",
        )
        .unwrap();
        let archive = result.dir.join("evidence/evidence-2026.fwevd");
        let mut bytes = fs::read(&archive).unwrap();
        assert_eq!(&bytes[..8], b"FWEVD001");
        assert!(!bytes.windows(content.len()).any(|s| s == content));
        let dest = tempfile::tempdir().unwrap();
        assert!(!backup::run_restore_test(&archive, pass).success);
        assert!(extract_evidence_bundle(&archive, "synthetic-wrong", dest.path()).is_err());
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
        extract_evidence_bundle(&archive, pass, dest.path()).unwrap();
        assert_eq!(fs::read(dest.path().join(&a.file_path)).unwrap(), content);
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&archive, bytes).unwrap();
        let failed = tempfile::tempdir().unwrap();
        assert!(extract_evidence_bundle(&archive, pass, failed.path()).is_err());
        assert_eq!(fs::read_dir(failed.path()).unwrap().count(), 0);
        fs::remove_file(root.path().join(&a.file_path)).unwrap();
        let err = generate(
            &mut conn,
            &ctx,
            request(&p, Some(pass)),
            failed.path(),
            DAY,
            AT,
            "local_user",
        )
        .err()
        .unwrap();
        assert!(
            matches!(err,CoreError::Conflict{code,..} if code=="pack_evidence_integrity_failed")
        );
        assert_eq!(fs::read_dir(failed.path()).unwrap().count(), 0);
    }
}
