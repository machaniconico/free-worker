//! Tauri IPC およびヘッドレステスト向けの統一 API ルータ。
//! ネットワークソケットを開かず、`packages/server` の全 `/api/*` エンドポイントと互換の
//! JSON / CSV レスポンスを返す。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::audit::{export_audit_csv, list_audit, AuditFilter};
use crate::error::CoreError;
use crate::rules::{calendar, loader as rule_packs, resolver as fiscal_rules, schema::valid_year};
use crate::seed::seed_checklist;
use crate::services::agenda::{today_agenda, TodayAgendaOptions};
use crate::services::apportionment::{self, CreateApportionmentRuleInput, UpdateApportionmentRuleInput};
use crate::services::ar_aging::accounts_receivable_aging;
use crate::services::attachments::{self, AttachmentFilter, AttachmentInput};
use crate::services::backup::{
    create_backup_v2, list_backup_history, list_restore_test_logs, run_restore_test_for_db,
    CreateBackupOptions,
};
use crate::services::content::{
    create_content_project, create_content_task, delete_content_project, delete_content_task,
    get_content_project, get_content_task, list_content_projects, list_content_tasks_for_project,
    pre_release_check, transition_content_project_status, update_content_project,
    update_content_task, update_content_task_status, update_rights_check_status,
    CreateContentProjectInput, CreateContentTaskInput, UpdateContentProjectInput,
    UpdateContentTaskInput,
};
use crate::services::customers::{
    create_customer, delete_customer, get_consent, get_customer, grant_consent,
    list_consent_history, list_customers, revoke_consent, update_customer, CreateCustomerInput,
    GrantConsentInput, RevokeConsentInput, UpdateCustomerInput,
};
use crate::services::documents::{
    create_document_version, delete_document_version, get_document_version, list_document_versions,
    list_document_versions_by_type, parse_doc_type, publish_document_version,
    update_document_version, CreateDocumentVersionInput, UpdateDocumentVersionInput,
};
use crate::services::expenses::{
    create_expense_with_tax, delete_expense, export_expenses_csv, get_expense, import_expenses_csv,
    list_expenses, summarize_expenses_by_category, summarize_expenses_by_month, update_expense_with_tax,
    CreateExpenseWithTaxInput, UpdateExpenseWithTaxInput,
};
use crate::services::accounting_export::{self, MappingPatch};
use crate::services::sidejob_payroll;
use crate::services::cashflow::{self, AccountPatch, SchedulePatch};
use crate::services::fixed_assets::{self, AssetPatch};
use crate::services::invoice_tax_sim::{self, InvoiceOptions};
use crate::services::invoice_view::build_invoice_view;
use crate::services::print_views::{self, PrintKind, PrintOptions};
use crate::services::subcontracts::{self, ReceivedReportPatch, ReportBasis, SubcontractPatch, VendorPatch};
use crate::services::legal_generator::{generate_legal_draft, GENERATABLE_DOC_TYPES};
use crate::services::obligations::{
    create_obligation, delete_obligation, get_obligation, list_with_due_status, update_obligation,
    update_obligation_status, CreateObligationInput, UpdateObligationInput,
};
use crate::services::payments::{
    delete_payment, list_payments_by_order, payment_summary_at, record_payment_with_fees,
    RecordPaymentWithFeesInput,
};
use crate::services::products::{
    check_product_completeness, create_product, create_subscription_plan, delete_product,
    delete_subscription_plan, get_product, get_subscription_plan, list_products,
    list_subscription_plans_for_product, update_product, update_subscription_plan,
    CreateProductInput, CreateSubscriptionPlanInput, UpdateProductInput,
    UpdateSubscriptionPlanInput,
};
use crate::services::profile::{
    create_profile_with_tax, delete_profile, get_profile, list_profiles, update_profile_with_tax,
    CreateProfileWithTaxInput, UpdateProfileWithTaxInput,
};
use crate::services::quotes::{
    convert_quote_to_order, create_quote, delete_quote, get_quote, list_quotes, update_quote,
    update_quote_status, CreateQuoteInput, UpdateQuoteInput,
};
use crate::services::recurring_billing::{
    create_recurring_billing, delete_recurring_billing, generate_due_billings,
    get_recurring_billing, list_recurring_billings, update_recurring_billing,
    update_recurring_billing_status, CreateRecurringBillingInput, UpdateRecurringBillingInput,
};
use crate::services::receivables;
use crate::services::sales::{
    create_order, delete_order, export_orders_csv, get_order, import_orders_csv, list_orders,
    monthly_summary_at, update_delivery_status, update_order, CreateOrderInput, UpdateOrderInput,
};
use crate::services::subscription_metrics::compute_subscription_metrics;
use crate::services::tax_reserve::{self, DeductionInput, ReserveOptions, SnapshotInput as ReserveSnapshotInput, TransferInput};
use crate::services::tax_report::{annual_report, export_annual_report_csv};
use crate::settings::{get_ai_config, get_startup_notification_settings, update_ai_config,
    update_startup_notification_settings, UpdateAiConfigInput, VALID_AI_PROVIDERS};
use crate::util::dates::{current_month, now_iso_utc, today_iso, validate_exact_iso_date, validate_year_month};
use crate::util::money::compute_withholding_tax;

const ACTOR: &str = "local_user";

#[derive(Debug, Clone)]
pub struct RouterContext {
    pub data_dir: PathBuf,
    pub db_file: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Value,
}

impl ApiResponse {
    pub fn ok<T: Serialize>(data: T) -> Self {
        Self::json(200, data)
    }

    pub fn created<T: Serialize>(data: T) -> Self {
        Self::json(201, data)
    }

    pub fn no_content() -> Self {
        Self {
            status: 204,
            content_type: "application/json".to_string(),
            body: Value::Null,
        }
    }

    pub fn json<T: Serialize>(status: u16, data: T) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            body: serde_json::to_value(data).unwrap_or(Value::Null),
        }
    }

    pub fn csv(text: String) -> Self {
        Self {
            status: 200,
            content_type: "text/csv; charset=utf-8".to_string(),
            body: Value::String(text),
        }
    }

    pub fn err(status: u16, code: &str, message: Option<String>) -> Self {
        let body = match message {
            Some(m) => json!({ "error": code, "message": m }),
            None => json!({ "error": code }),
        };
        Self {
            status,
            content_type: "application/json".to_string(),
            body,
        }
    }

    pub fn from_error(err: CoreError) -> Self {
        match err {
            CoreError::Details { status, body } => Self::json(status, body),
            CoreError::PeriodClosed { code, periods } => Self::json(409, json!({
                "error":code, "message":"締め済みの期間です", "periods":periods,
                "overrideRequired":code=="period_soft_closed"
            })),
            CoreError::Validation { code, message } => Self::err(400, &code, Some(message)),
            CoreError::NotFound(msg) => Self::err(404, "not_found", Some(msg)),
            CoreError::Conflict { code, message } => Self::err(409, &code, Some(message)),
            CoreError::Db(e) => {
                // UNIQUE / CHECK / FK violations -> 400
                Self::err(400, "invalid_payload", Some(e.to_string()))
            }
            CoreError::Io(e) => Self::err(400, "invalid_payload", Some(e.to_string())),
            CoreError::Json(e) => Self::err(400, "invalid_payload", Some(e.to_string())),
            CoreError::Internal(m) => Self::err(500, "internal_error", Some(m)),
        }
    }
}

pub fn dispatch(
    conn: &mut Connection,
    ctx: &RouterContext,
    method: &str,
    raw_path: &str,
    body: Option<Value>,
) -> ApiResponse {
    dispatch_inner(conn, ctx, method, raw_path, body, false)
}

pub fn dispatch_ipc(
    conn: &mut Connection,
    ctx: &RouterContext,
    method: &str,
    raw_path: &str,
    body: Option<Value>,
) -> ApiResponse {
    dispatch_inner(conn, ctx, method, raw_path, body, true)
}

fn dispatch_inner(
    conn: &mut Connection,
    ctx: &RouterContext,
    method: &str,
    raw_path: &str,
    body: Option<Value>,
    ipc: bool,
) -> ApiResponse {
    let method = method.to_uppercase();
    let (path, query) = split_path_and_query(raw_path);
    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();

    if segments.first() != Some(&"api") {
        return ApiResponse::err(404, "not_found", None);
    }

    if ipc && matches!((method.as_str(), &segments[1..]), ("POST", ["backup","restore"])) {
        return ApiResponse::err(403, "restore_requires_dedicated_command", Some("本復元は専用の復元画面からのみ実行できます。".into()));
    }

    let mut body_val = body.unwrap_or(Value::Null);
    use crate::services::{bank_reconciliation, export_batches, period_guard};
    use crate::services::{ar_followups, fixed_costs, metrics, fixed_assets::promotion, subcontracts::proposal};
    let _scope = match period_guard::extract(&mut body_val) {
        Ok(value) => period_guard::scope(value),
        Err(e) => return ApiResponse::from_error(e),
    };

    match (method.as_str(), &segments[1..]) {
        (m @ ("GET" | "PUT"), ["settings", "reconciliation-policy"]) =>
            wrap(period_guard::reconciliation_policy(conn, (m == "PUT").then_some(body_val), ACTOR)),
        (m, ["platform-payouts", rest @ ..]) =>
            crate::services::platform_payouts::route(conn, m, rest, &query, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        ("GET", ["settings", "closing-policy"]) => wrap(period_guard::policy(conn)),
        ("PUT", ["settings", "closing-policy"]) => wrap(period_guard::set_policy(conn, body_val, ACTOR)),
        ("GET", ["metrics", "monthly-trend"]) => wrap(metrics::report(conn, &query, false)),
        ("GET", ["cashflow", "history"]) => wrap(metrics::report(conn, &query, true)),
        ("GET", ["subcontract-orders", raw, "expense-proposal"]) =>
            wrap(workflow_id(raw).and_then(|id| proposal::preview(conn, id))),
        ("POST", ["subcontract-orders", raw, "expense-proposal", "confirm"]) =>
            wrap_created_or_ok(workflow_id(raw).and_then(|id| proposal::confirm(conn, id, body_val, ACTOR))),
        ("GET", ["fixed-assets", "promotion-candidates"]) =>
            wrap(required_rules_year(&query).and_then(|year| promotion::list(conn, year))),
        ("GET", ["expenses", raw, "asset-promotion"]) =>
            wrap(workflow_id(raw).and_then(|id| promotion::preview(conn, id))),
        ("POST", ["expenses", raw, "asset-promotion"]) =>
            wrap_created(workflow_id(raw).and_then(|id| promotion::promote(conn, id, body_val, ACTOR))),
        ("GET", ["ar-followups"]) =>
            wrap(workflow_id(query.get("orderId").map_or("", String::as_str)).and_then(|id| ar_followups::list(conn, id))),
        ("POST", ["ar-followups"]) => wrap_created(ar_followups::save(conn, None, body_val, ACTOR)),
        ("PUT", ["ar-followups", raw]) =>
            wrap(workflow_id(raw).and_then(|id| ar_followups::save(conn, Some(id), body_val, ACTOR))),
        ("DELETE", ["ar-followups", raw]) =>
            wrap(workflow_id(raw).and_then(|id| ar_followups::delete(conn, id, ACTOR))),
        ("GET", ["cashflow", "fixed-costs"]) => wrap(fixed_costs::list(conn)),
        ("POST", ["cashflow", "fixed-costs"]) => wrap_created(fixed_costs::save(conn, None, body_val, ACTOR)),
        ("GET", ["cashflow", "fixed-costs", raw]) =>
            wrap(workflow_id(raw).and_then(|id| fixed_costs::get(conn, id))),
        ("PUT", ["cashflow", "fixed-costs", raw]) =>
            wrap(workflow_id(raw).and_then(|id| fixed_costs::save(conn, Some(id), body_val, ACTOR))),
        ("DELETE", ["cashflow", "fixed-costs", raw]) =>
            wrap(workflow_id(raw).and_then(|id| fixed_costs::delete(conn, id, ACTOR))),
        ("POST", ["products"]) | ("PUT", ["products", _])
            if !body_val["taxRateBps"].is_null() && !body_val["taxRateBps"].is_i64() =>
            ApiResponse::err(400, "invalid_tax_rate_bps", None),
        ("POST", ["sales"]) | ("PUT", ["sales", _])
            if !body_val["category"].is_null() && !body_val["category"].is_string() =>
            ApiResponse::err(400, "invalid_category", None),
        ("POST", ["sales"]) | ("PUT", ["sales", _])
            if !body_val["expectedPaymentMethod"].is_null() && !body_val["expectedPaymentMethod"].is_string() =>
            ApiResponse::err(400, "invalid_expected_payment_method", None),
        ("POST", [kind @ ("expenses" | "quotes" | "sales")]) if body_val.get("idempotencyKey").is_some() =>
            crate::services::idempotency::create(conn, kind, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        (m, ["drafts", rest @ ..]) =>
            crate::services::form_drafts::route(conn, m, rest, &query, body_val).unwrap_or_else(ApiResponse::from_error),
        (m, ["pending-deletions", rest @ ..]) =>
            crate::services::pending_deletions::route(conn, m, rest, &query, body_val, ACTOR, chrono::Utc::now().timestamp_millis()).unwrap_or_else(ApiResponse::from_error),
        (m, ["attachment-inbox", rest @ ..]) =>
            crate::services::attachment_inbox::route(conn, &ctx.data_dir, m, rest, &query, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        ("GET", ["closing", "preflight"]) => wrap((|| {
            use crate::services::year_end_close;
            let year = parse_year_query(query.get("year")).ok().flatten()
                .ok_or_else(|| CoreError::validation_coded("invalid_year", "invalid_year"))?;
            let format = query.get("format").map(|s| year_end_close::parse_format(s)).transpose()?;
            let as_of = query.get("asOf").cloned().unwrap_or_else(today_iso);
            year_end_close::preflight(conn, year, format, &as_of)
        })()),
        ("GET", ["accountant-pack", "preview"]) => wrap((|| {
            if ["passphrase", "outDir", "path", "filePath", "dir"].iter().any(|k| query.contains_key(*k)) {
                return Err(CoreError::validation_coded("pack_param_not_allowed", "pack_param_not_allowed"));
            }
            if query.keys().any(|k| !matches!(k.as_str(), "year" | "format" | "includeEncryptedEvidence" | "asOf")) {
                return Err(CoreError::validation("invalid_payload"));
            }
            let year = parse_year_query(query.get("year")).ok().flatten()
                .ok_or_else(|| CoreError::validation_coded("invalid_year", "invalid_year"))?;
            let format = query.get("format").map(String::as_str).unwrap_or_default();
            let include = match query.get("includeEncryptedEvidence").map(String::as_str) {
                None | Some("false") => false,
                Some("true") => true,
                _ => return Err(CoreError::validation("invalid_payload")),
            };
            let as_of = query.get("asOf").cloned().unwrap_or_else(today_iso);
            crate::services::accountant_pack::preview(conn, ctx, year, format, &as_of, include)
        })()),
        (m, ["closing", "periods", rest @ ..]) =>
            period_guard::route(conn, ctx, m, rest, &query, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        (m, ["bank", rest @ ..]) =>
            bank_reconciliation::route(conn, m, rest, &query, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        (m, ["accounting-export", rest @ ..]) if !rest.is_empty() =>
            export_batches::route(conn, m, rest, &query, body_val, ACTOR).unwrap_or_else(ApiResponse::from_error),
        (method, ["imports", rest @ ..]) => dispatch_imports(conn, ctx, method, rest, body_val, &query),
        // ---- Health & App Info ----
        ("GET", ["health"]) => {
            let migrations: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
                .unwrap_or(0);
            ApiResponse::ok(json!({
                "status": "ok",
                "offline": true,
                "runtime": "tauri-rust",
                "migrations": migrations,
                "now": now_iso_utc(),
            }))
        }
        ("GET", ["app-info"]) => ApiResponse::ok(json!({
            "name": "free-worker",
            "description": "個人事業主・フリーランス向けローカル業務支援(クラウドAI非依存 / Rustネイティブ)",
            "runtime": "tauri-rust",
            "dataDir": ctx.data_dir.to_string_lossy(),
        })),

        // ---- Tax rule packs ----
        ("GET", ["rule-packs"]) => match rules_year(&query) {
            Ok(year) => wrap(rule_packs::list_packs(conn, year)),
            Err(error) => ApiResponse::from_error(error),
        },
        ("GET", ["rule-packs", "active"]) => {
            wrap(required_rules_year(&query).and_then(|year| fiscal_rules::resolve_rules(conn, year)))
        }
        ("POST", ["rule-packs", "import"]) => {
            wrap_created_or_ok(rule_packs::import_pack(conn, body_val, ACTOR))
        }
        ("POST", ["rule-packs", id, "activate"]) => wrap(rule_packs::activate_pack(conn, id, ACTOR)),
        ("GET", ["rule-packs", "overrides"]) => match rules_year(&query) {
            Ok(year) => wrap(fiscal_rules::list_overrides(conn, year)),
            Err(error) => ApiResponse::from_error(error),
        },
        ("PUT", ["rule-packs", "overrides"]) => match parse_body(body_val) {
            Ok(input) => wrap_created_or_ok(fiscal_rules::put_override(conn, input, ACTOR)),
            Err(response) => response,
        },
        ("DELETE", ["rule-packs", "overrides"]) => wrap_deleted(
            required_rules_year(&query).and_then(|year| {
                let path = query.get("rulePath").ok_or_else(|| CoreError::validation("rulePath を指定してください"))?;
                fiscal_rules::delete_override(conn, year, path, ACTOR).map(|()| true)
            }),
        ),
        ("DELETE", ["rule-packs", id]) => wrap_deleted(rule_packs::delete_pack(conn, id, ACTOR).map(|()| true)),
        ("GET", ["fiscal-snapshots"]) => match rules_year(&query) {
            Ok(year) => wrap(fiscal_rules::list_snapshots(conn, year)),
            Err(error) => ApiResponse::from_error(error),
        },
        ("POST", ["fiscal-snapshots"]) => match parse_body(body_val) {
            Ok(input) => wrap_created(fiscal_rules::create_snapshot(conn, input, ACTOR)),
            Err(response) => response,
        },

        ("GET", ["tax-calendar"]) => {
            wrap(required_rules_year(&query).and_then(|year| calendar::list_calendar(conn, year)))
        }
        ("POST", ["tax-calendar", "generate"]) => match parse_body(body_val) {
            Ok(input) => wrap(calendar::generate_calendar(conn, input, ACTOR)),
            Err(response) => response,
        },

        ("GET", ["attachments"]) => {
            wrap(attachment_filter(&query).and_then(|filter| attachments::list_attachments(conn, &filter)))
        }
        ("GET", ["attachments", "export"]) => {
            match attachment_filter(&query).and_then(|filter| attachments::export_attachments(conn, &filter)) {
                Ok(csv) => ApiResponse::csv(csv),
                Err(error) => ApiResponse::from_error(error),
            }
        }
        ("GET", ["attachments", id_s, "verify"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(attachments::verify_attachment(conn, &ctx.data_dir, id))
        }
        ("PUT", ["attachments", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: AttachmentInput = match parse_body(body_val) {
                Ok(input) => input,
                Err(response) => return response,
            };
            wrap(attachments::update_attachment(conn, id, input, ACTOR))
        }
        ("DELETE", ["attachments", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct DeleteAttachmentInput { deletion_reason: String }
            let body_val = if body_val.is_null() && matches!(attachments::unfiled(conn, id), Ok(true)) {
                json!({"deletionReason":"未仕分け証憑の破棄"})
            } else { body_val };
            let input: DeleteAttachmentInput = match parse_body(body_val) {
                Ok(input) => input,
                Err(response) => return response,
            };
            wrap_deleted(attachments::delete_attachment(conn, id, &input.deletion_reason, ACTOR).map(|()| true))
        }

        // ---- Settings ----
        ("GET", ["settings", "startup-notification"]) => wrap(get_startup_notification_settings(conn)),
        ("PUT", ["settings", "startup-notification"]) => match parse_body(body_val) {
            Ok(input) => wrap(update_startup_notification_settings(conn, input, ACTOR)),
            Err(response) => response,
        },
        ("GET", ["settings", "ai"]) => match get_ai_config(conn) {
            Ok(cfg) => ApiResponse::ok(cfg),
            Err(e) => ApiResponse::from_error(e),
        },
        ("PUT", ["settings", "ai"]) => {
            let input: UpdateAiConfigInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            if let Some(ref p) = input.provider {
                if !VALID_AI_PROVIDERS.contains(&p.as_str()) {
                    return ApiResponse::json(
                        400,
                        json!({ "error": "invalid_provider", "allowed": VALID_AI_PROVIDERS }),
                    );
                }
            }
            match update_ai_config(conn, input) {
                Ok(cfg) => ApiResponse::ok(cfg),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Profile ----
        ("GET", ["profile"]) => wrap(list_profiles(conn)),
        ("GET", ["profile", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_profile(conn, id))
        }
        ("POST", ["profile"]) => {
            let input: CreateProfileWithTaxInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_profile_with_tax(conn, input))
        }
        ("PUT", ["profile", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateProfileWithTaxInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_profile_with_tax(conn, id, input))
        }
        ("DELETE", ["profile", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_profile(conn, id))
        }

        // ---- Obligations (Checklist) ----
        ("GET", ["obligations"]) => {
            let today = query
                .get("today")
                .cloned()
                .unwrap_or_else(today_iso);
            wrap(list_with_due_status(conn, &today))
        }
        ("POST", ["obligations", "seed"]) => wrap(seed_checklist(conn, None)),
        ("GET", ["obligations", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_obligation(conn, id))
        }
        ("POST", ["obligations"]) => {
            let input: CreateObligationInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_obligation(conn, input, ACTOR))
        }
        ("PUT", ["obligations", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateObligationInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap(update_obligation(conn, id, input, ACTOR))
        }
        ("PATCH" | "POST", ["obligations", id_s, "status"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let status = body_val
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            wrap(update_obligation_status(conn, id, status, ACTOR))
        }
        ("DELETE", ["obligations", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match delete_obligation(conn, id, ACTOR) {
                Ok(()) => ApiResponse::no_content(),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Products & Subscription Plans ----
        ("GET", ["products"]) => wrap(list_products(conn).map(|products| {
            // Keep the v1 list shape for products without an assigned rate.
            let mut items = json!(products);
            for item in items.as_array_mut().unwrap() {
                if item["taxRateBps"].is_null() {
                    item.as_object_mut().unwrap().remove("taxRateBps");
                }
            }
            items
        })),
        ("GET", ["products", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_product(conn, id))
        }
        ("POST", ["products"]) => {
            let input: CreateProductInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_product(conn, input, ACTOR))
        }
        ("PUT", ["products", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateProductInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_product(conn, id, input, ACTOR))
        }
        ("DELETE", ["products", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_product(conn, id, ACTOR))
        }
        ("GET", ["products", id_s, "plans"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_product(conn, id) {
                Ok(Some(_)) => wrap(list_subscription_plans_for_product(conn, id)),
                Ok(None) => ApiResponse::err(404, "not_found", None),
                Err(e) => ApiResponse::from_error(e),
            }
        }
        ("POST", ["products", id_s, "plans"]) => {
            let Some(product_id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_product(conn, product_id) {
                Ok(Some(_)) => {}
                Ok(None) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            let mut obj = match body_val {
                Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            obj.insert("productId".into(), json!(product_id));
            let input: CreateSubscriptionPlanInput = match parse_body(Value::Object(obj)) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_subscription_plan(conn, input, ACTOR))
        }
        ("PUT", ["products", pid_s, "plans", plan_id_s]) => {
            let (Some(pid), Some(plan_id)) = (parse_id(pid_s), parse_id(plan_id_s)) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_subscription_plan(conn, plan_id) {
                Ok(Some(p)) if p.product_id == pid => {}
                Ok(_) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            let input: UpdateSubscriptionPlanInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_subscription_plan(conn, plan_id, input, ACTOR))
        }
        ("DELETE", ["products", pid_s, "plans", plan_id_s]) => {
            let (Some(pid), Some(plan_id)) = (parse_id(pid_s), parse_id(plan_id_s)) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_subscription_plan(conn, plan_id) {
                Ok(Some(p)) if p.product_id == pid => {}
                Ok(_) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            wrap_deleted(delete_subscription_plan(conn, plan_id, ACTOR))
        }
        ("GET", ["products", id_s, "completeness"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let product = match get_product(conn, id) {
                Ok(Some(p)) => p,
                Ok(None) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            };
            let plans = match list_subscription_plans_for_product(conn, id) {
                Ok(p) => p,
                Err(e) => return ApiResponse::from_error(e),
            };
            let comp = check_product_completeness(&product, &plans);
            ApiResponse::ok(json!({
                "product": product,
                "plans": plans,
                "complete": comp.complete,
                "warnings": comp.warnings,
            }))
        }

        // ---- Sales (Orders) ----
        ("GET", ["search"]) => wrap(crate::services::search::search(conn, &query)),
        ("GET", [kind @ ("sales" | "expenses"), "list"]) =>
            wrap(crate::services::ledger_list::list(conn, kind, &query)),
        ("PATCH", ["expenses", "bulk-category"]) => match parse_body(body_val) {
            Ok(input) => wrap(crate::services::expenses::bulk_category(conn, input, ACTOR)),
            Err(resp) => resp,
        },
        ("GET", ["sales"]) => wrap(list_orders(conn)),
        ("GET", ["sales", "summary"]) => {
            let month = query.get("month").map(String::as_str);
            wrap(monthly_summary_at(conn, month, query.get("asOf").map(String::as_str)))
        }
        ("GET", ["sales", "aging"]) => {
            let as_of = query.get("asOf").map(String::as_str);
            if let Some(d) = as_of {
                if validate_exact_iso_date(d).is_err() {
                    return ApiResponse::err(400, "invalid_asof", None);
                }
            }
            wrap(accounts_receivable_aging(conn, as_of))
        }
        ("GET", ["sales", "export"]) => match export_orders_csv(conn) {
            Ok(csv) => ApiResponse::csv(csv),
            Err(e) => ApiResponse::from_error(e),
        },
        ("POST", ["sales", "import"]) => {
            let Some(csv_text) = body_val.get("csv").and_then(|v| v.as_str()) else {
                return ApiResponse::err(400, "csv_required", None);
            };
            match import_orders_csv(conn, csv_text, ACTOR) {
                Ok(res) => ApiResponse::ok(res),
                Err(e @ CoreError::PeriodClosed { .. }) => ApiResponse::from_error(e),
                Err(e) => ApiResponse::err(400, "invalid_csv", Some(e.to_string())),
            }
        }
        ("GET", ["sales", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_order(conn, id))
        }
        ("POST", ["sales"]) => {
            let input: CreateOrderInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_order(conn, input, ACTOR))
        }
        ("PUT", ["sales", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateOrderInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_order(conn, id, input, ACTOR))
        }
        ("PATCH" | "POST", ["sales", id_s, kind @ ("payment" | "refund")]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct StatusChange {
                status: String,
                effective_on: Option<String>,
                #[serde(alias = "claimReductionAmount")]
                claim_reduction: Option<i64>,
                #[serde(alias = "cashRefundAmount")]
                cash_refund: Option<i64>,
            }
            let change: StatusChange = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let mut patch = UpdateOrderInput {
                effective_on: change.effective_on,
                ..Default::default()
            };
            if *kind == "payment" {
                patch.payment_status = Some(change.status);
            } else {
                patch.refund_status = Some(change.status);
                patch.claim_reduction = change.claim_reduction;
                patch.cash_refund = change.cash_refund;
            }
            wrap_opt(update_order(conn, id, patch, ACTOR))
        }
        ("PATCH" | "POST", ["sales", id_s, "delivery"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let Some(status) = body_val.get("status").and_then(|v| v.as_str()) else {
                return ApiResponse::err(400, "invalid_payload", Some("status must be a string".into()));
            };
            wrap_opt(update_delivery_status(conn, id, status, ACTOR))
        }
        ("DELETE", ["sales", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_order(conn, id, ACTOR))
        }

        // ---- Payments ----
        ("GET", ["payments"]) => {
            let Some(order_id) = query.get("orderId").and_then(|s| parse_id(s)) else {
                return ApiResponse::err(400, "invalid_id", Some("orderId is required".into()));
            };
            let day = match receivables::resolve_as_of(query.get("asOf").map(String::as_str)) {
                Ok(v) => v,
                Err(e) => return ApiResponse::from_error(e),
            };
            let _snapshot = match conn.unchecked_transaction() {
                Ok(tx) => tx,
                Err(e) => return ApiResponse::from_error(e.into()),
            };
            let mut payments = match list_payments_by_order(conn, order_id) {
                Ok(v) => v,
                Err(CoreError::NotFound(m)) => return ApiResponse::err(404, "order_not_found", Some(m)),
                Err(e) => return ApiResponse::from_error(e),
            };
            let cutoff = day.to_string();
            payments.retain(|p| receivables::legacy_ledger_day(&p.paid_on).is_some_and(|d| d <= cutoff));
            let summary = match payment_summary_at(conn, order_id, day) {
                Ok(v) => v,
                Err(CoreError::NotFound(m)) => return ApiResponse::err(404, "order_not_found", Some(m)),
                Err(e) => return ApiResponse::from_error(e),
            };
            ApiResponse::ok(json!({ "payments": payments, "summary": summary }))
        }
        ("POST", ["payments"]) => {
            let input: RecordPaymentWithFeesInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match record_payment_with_fees(conn, input, ACTOR) {
                Ok(created) => ApiResponse::created(created),
                Err(CoreError::NotFound(m)) => ApiResponse::err(404, "order_not_found", Some(m)),
                Err(e) => ApiResponse::from_error(e),
            }
        }
        ("DELETE", ["payments", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match delete_payment(conn, id, ACTOR) {
                Ok(true) => ApiResponse::no_content(),
                Ok(false) => ApiResponse::err(404, "not_found", None),
                Err(CoreError::NotFound(m)) => ApiResponse::err(404, "order_not_found", Some(m)),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Quotes ----
        ("GET", ["quotes"]) => wrap(list_quotes(conn)),
        ("GET", ["quotes", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_quote(conn, id))
        }
        ("POST", ["quotes"]) => {
            let input: CreateQuoteInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_quote(conn, input, ACTOR))
        }
        ("PUT", ["quotes", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateQuoteInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap(update_quote(conn, id, input, ACTOR))
        }
        ("PATCH" | "POST", ["quotes", id_s, "status"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let Some(status) = body_val.get("status").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
                return ApiResponse::err(400, "invalid_payload", Some("status is required".into()));
            };
            wrap(update_quote_status(conn, id, status, ACTOR))
        }
        ("POST", ["quotes", id_s, "convert"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(convert_quote_to_order(conn, id, ACTOR))
        }
        ("DELETE", ["quotes", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match delete_quote(conn, id, ACTOR) {
                Ok(()) => ApiResponse::no_content(),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Recurring Billings ----
        ("GET", ["recurring-billings"]) => wrap(list_recurring_billings(conn)),
        ("POST", ["recurring-billings", "run"]) => {
            let as_of = body_val
                .get("asOf")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(today_iso);
            wrap(generate_due_billings(conn, &as_of, ACTOR))
        }
        ("GET", ["recurring-billings", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_recurring_billing(conn, id))
        }
        ("POST", ["recurring-billings"]) => {
            let input: CreateRecurringBillingInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_recurring_billing(conn, input, ACTOR))
        }
        ("PUT", ["recurring-billings", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateRecurringBillingInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap(update_recurring_billing(conn, id, input, ACTOR))
        }
        ("POST" | "PATCH", ["recurring-billings", id_s, "status"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let Some(status) = body_val.get("status").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) else {
                return ApiResponse::err(400, "invalid_payload", Some("status is required".into()));
            };
            wrap(update_recurring_billing_status(conn, id, status, ACTOR))
        }
        ("DELETE", ["recurring-billings", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match delete_recurring_billing(conn, id, ACTOR) {
                Ok(()) => ApiResponse::no_content(),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Expenses ----
        ("GET", ["expenses"]) => wrap(list_expenses(conn)),
        ("GET", ["expenses", "summary"]) => {
            let month = query.get("month").map(String::as_str);
            if query.get("groupBy").map(String::as_str) == Some("category") {
                wrap(summarize_expenses_by_category(conn, month))
            } else {
                wrap(summarize_expenses_by_month(conn, month))
            }
        }
        ("GET", ["expenses", "export"]) => match export_expenses_csv(conn) {
            Ok(csv) => ApiResponse::csv(csv),
            Err(e) => ApiResponse::from_error(e),
        },
        ("POST", ["expenses", "import"]) => {
            let Some(csv_text) = body_val.get("csv").and_then(|v| v.as_str()) else {
                return ApiResponse::err(400, "csv_required", None);
            };
            match import_expenses_csv(conn, csv_text, ACTOR) {
                Ok(res) => ApiResponse::ok(res),
                Err(CoreError::Conflict { code, message }) if code == "attachment_unfiled" => {
                    ApiResponse::err(409, &code, Some(message))
                }
                Err(e @ CoreError::PeriodClosed { .. }) => ApiResponse::from_error(e),
                Err(e) => ApiResponse::err(400, "invalid_csv", Some(e.to_string())),
            }
        }
        ("GET", ["expenses", "apportionment-summary"]) => {
            wrap(required_rules_year(&query).and_then(|year| apportionment::summarize(conn, year)))
        }
        ("GET", ["expenses", "apportionment-rules"]) => wrap(apportionment::list_rules(conn)),
        ("POST", ["expenses", "apportionment-rules"]) => {
            let input: CreateApportionmentRuleInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(apportionment::create_rule(conn, input, ACTOR))
        }
        ("GET", ["expenses", "apportionment-rules", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(apportionment::get_rule(conn, id))
        }
        ("PUT", ["expenses", "apportionment-rules", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateApportionmentRuleInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(apportionment::update_rule(conn, id, input, ACTOR))
        }
        ("DELETE", ["expenses", "apportionment-rules", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(apportionment::delete_rule(conn, id, ACTOR))
        }
        ("GET", ["expenses", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_expense(conn, id))
        }
        ("POST", ["expenses"]) => {
            let input: CreateExpenseWithTaxInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_expense_with_tax(conn, input, ACTOR))
        }
        ("PUT", ["expenses", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateExpenseWithTaxInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_expense_with_tax(conn, id, input, ACTOR))
        }
        ("DELETE", ["expenses", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_expense(conn, id, ACTOR))
        }

        // ---- Documents & Legal Generator ----
        ("GET", ["documents"]) => {
            if let Some(doc_type) = query.get("docType") {
                if parse_doc_type(doc_type).is_err() {
                    return ApiResponse::err(400, "invalid_doc_type", None);
                }
                wrap(list_document_versions_by_type(conn, doc_type))
            } else {
                wrap(list_document_versions(conn))
            }
        }
        ("GET", ["documents", "history", doc_type]) => {
            if parse_doc_type(doc_type).is_err() {
                return ApiResponse::err(400, "invalid_doc_type", None);
            }
            wrap(list_document_versions_by_type(conn, doc_type))
        }
        ("GET", ["documents", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_document_version(conn, id))
        }
        ("POST", ["documents"]) => {
            let input: CreateDocumentVersionInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_document_version(conn, input, ACTOR))
        }
        ("PUT", ["documents", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateDocumentVersionInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_document_version(conn, id, input, ACTOR))
        }
        ("POST", ["documents", id_s, "publish"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(publish_document_version(conn, id, ACTOR))
        }
        ("DELETE", ["documents", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_document_version(conn, id, ACTOR))
        }
        ("POST", ["legal", "generate"]) => {
            let doc_type = body_val.get("docType").and_then(|v| v.as_str()).unwrap_or("");
            if !GENERATABLE_DOC_TYPES.contains(&doc_type) {
                return ApiResponse::json(
                    400,
                    json!({ "error": "invalid_doc_type", "allowed": GENERATABLE_DOC_TYPES }),
                );
            }
            let draft = match generate_legal_draft(conn, doc_type) {
                Ok(d) => d,
                Err(e) => return ApiResponse::from_error(e),
            };
            let save = body_val.get("save").and_then(|v| v.as_bool()) == Some(true);
            if save {
                let saved = match create_document_version(
                    conn,
                    CreateDocumentVersionInput {
                        doc_type: draft.doc_type.clone(),
                        title: draft.title.clone(),
                        version_label: draft.version_label.clone(),
                        body: draft.body.clone(),
                        state: Some("draft".to_string()),
                        effective_date: None,
                        next_review_date: None,
                        source_id: draft.source_ids.first().cloned(),
                    },
                    ACTOR,
                ) {
                    Ok(s) => s,
                    Err(e) => return ApiResponse::from_error(e),
                };
                ApiResponse::created(json!({ "draft": draft, "saved": saved }))
            } else {
                ApiResponse::ok(json!({ "draft": draft }))
            }
        }

        // ---- Customers & Consents ----
        ("GET", ["customers"]) => wrap(list_customers(conn)),
        ("GET", ["customers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_customer(conn, id))
        }
        ("POST", ["customers"]) => {
            let input: CreateCustomerInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_customer(conn, input, ACTOR))
        }
        ("PUT", ["customers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateCustomerInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_customer(conn, id, input, ACTOR))
        }
        ("DELETE", ["customers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_customer(conn, id, ACTOR))
        }
        ("GET", ["customers", id_s, "consents"]) => {
            let Some(cid) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_customer(conn, cid) {
                Ok(Some(_)) => wrap(list_consent_history(conn, cid)),
                Ok(None) => ApiResponse::err(404, "not_found", None),
                Err(e) => ApiResponse::from_error(e),
            }
        }
        ("POST", ["customers", id_s, "consents"]) => {
            let Some(cid) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_customer(conn, cid) {
                Ok(Some(_)) => {}
                Ok(None) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            let mut obj = match body_val {
                Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            obj.insert("customerId".into(), json!(cid));
            if !obj.contains_key("consentedAt") {
                obj.insert("consentedAt".into(), json!(now_iso_utc()));
            }
            let input: GrantConsentInput = match parse_body(Value::Object(obj)) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(grant_consent(conn, input, ACTOR))
        }
        ("POST", ["customers", id_s, "consents", consent_id_s, "revoke"]) => {
            let (Some(cid), Some(consent_id)) = (parse_id(id_s), parse_id(consent_id_s)) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_consent(conn, consent_id) {
                Ok(Some(c)) if c.customer_id == cid => {}
                Ok(_) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            let revoked_at = body_val
                .get("revokedAt")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(now_iso_utc);
            wrap_opt(revoke_consent(
                conn,
                cid,
                consent_id,
                RevokeConsentInput { revoked_at },
                ACTOR,
            ))
        }

        // ---- Content Projects & Tasks ----
        ("GET", ["content", "projects"]) => wrap(list_content_projects(conn)),
        ("GET", ["content", "projects", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(get_content_project(conn, id))
        }
        ("POST", ["content", "projects"]) => {
            let input: CreateContentProjectInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_content_project(conn, input, ACTOR))
        }
        ("PUT", ["content", "projects", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateContentProjectInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_content_project(conn, id, input, ACTOR))
        }
        ("PATCH" | "POST", ["content", "projects", id_s, "status"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let status = body_val.get("status").and_then(|v| v.as_str()).unwrap_or("");
            wrap_opt(transition_content_project_status(conn, id, status, ACTOR))
        }
        ("PATCH" | "POST", ["content", "projects", id_s, "rights"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let rights = body_val
                .get("rightsCheckStatus")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            wrap_opt(update_rights_check_status(conn, id, rights, ACTOR))
        }
        ("DELETE", ["content", "projects", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_content_project(conn, id, ACTOR))
        }
        ("GET", ["content", "projects", id_s, "tasks"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_content_project(conn, id) {
                Ok(Some(_)) => wrap(list_content_tasks_for_project(conn, id)),
                Ok(None) => ApiResponse::err(404, "not_found", None),
                Err(e) => ApiResponse::from_error(e),
            }
        }
        ("POST", ["content", "projects", id_s, "tasks"]) => {
            let Some(pid) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_content_project(conn, pid) {
                Ok(Some(_)) => {}
                Ok(None) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            let mut obj = match body_val {
                Value::Object(m) => m,
                _ => serde_json::Map::new(),
            };
            obj.insert("projectId".into(), json!(pid));
            let input: CreateContentTaskInput = match parse_body(Value::Object(obj)) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_created(create_content_task(conn, input, ACTOR))
        }
        ("GET", ["content", "tasks", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            // Project tasks use the existing model. Standalone agenda tasks have a nullable parent.
            match get_content_task(conn, id) {
                Err(CoreError::Db(rusqlite::Error::InvalidColumnType(1, _, rusqlite::types::Type::Null))) => {
                    use rusqlite::OptionalExtension;
                    wrap_opt(conn.query_row(
                        "SELECT title, status, priority, due_date, checklist_ref FROM tasks
                         WHERE id = ?1 AND project_id IS NULL",
                        [id],
                        |row| Ok(json!({
                            "id": id, "projectId": null,
                            "title": row.get::<_, String>(0)?,
                            "status": row.get::<_, String>(1)?,
                            "priority": row.get::<_, String>(2)?,
                            "dueDate": row.get::<_, Option<String>>(3)?,
                            "checklistRef": row.get::<_, Option<String>>(4)?,
                        })),
                    ).optional().map_err(Into::into))
                }
                result => wrap_opt(result),
            }
        }
        ("PUT", ["content", "tasks", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: UpdateContentTaskInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            wrap_opt(update_content_task(conn, id, input, ACTOR))
        }
        ("PATCH" | "POST", ["content", "tasks", id_s, "status"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let status = body_val.get("status").and_then(|v| v.as_str()).unwrap_or("");
            wrap_opt(update_content_task_status(conn, id, status, ACTOR))
        }
        ("DELETE", ["content", "tasks", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(delete_content_task(conn, id, ACTOR))
        }
        ("DELETE", ["content", "projects", pid_s, "tasks", tid_s]) => {
            let (Some(pid), Some(tid)) = (parse_id(pid_s), parse_id(tid_s)) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            match get_content_task(conn, tid) {
                Ok(Some(t)) if t.project_id == pid => {}
                Ok(_) => return ApiResponse::err(404, "not_found", None),
                Err(e) => return ApiResponse::from_error(e),
            }
            wrap_deleted(delete_content_task(conn, tid, ACTOR))
        }
        ("GET", ["content", "projects", id_s, "pre-release-check"]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(pre_release_check(conn, id, ACTOR))
        }

        // ---- Backup ----
        // These routes can reopen ctx.db_file independently. After a failed
        // reconnect the empty placeholder must never grant access to that file.
        ("POST", ["backup", ..]) if conn.path().is_none_or(str::is_empty)
            && conn.prepare("SELECT id FROM backup_history LIMIT 0").is_err() => {
            let error = crate::RestoreFailure::new("reconnect", "restore_reconnect_failed");
            ApiResponse::json(error.status, error)
        }
        ("GET", ["backup"]) => wrap(list_backup_history(conn)),
        ("GET", ["backup", "restore-logs"]) => wrap(list_restore_test_logs(conn)),
        ("POST", ["backup"]) => {
            let Some(passphrase) = body_val
                .get("passphrase")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            else {
                return ApiResponse::err(400, "invalid_payload", Some("passphrase is required".into()));
            };
            let kind = body_val
                .get("kind")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let note = body_val
                .get("note")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let raw_out_dir = body_val
                .get("outDir")
                .and_then(|v| v.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty());
            let out_dir = match resolve_out_dir(raw_out_dir, &ctx.data_dir) {
                Ok(p) => p,
                Err(e) => return ApiResponse::from_error(e),
            };
            wrap_created(create_backup_v2(
                &ctx.db_file,
                passphrase,
                &out_dir,
                CreateBackupOptions { kind, note },
            ))
        }
        ("POST", ["backup", "restore"]) => {
            use crate::{restore_live_database, RestoreFailure};
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct Input {
                file_path: String,
                passphrase: String,
                #[serde(default)]
                confirm_overwrite: Value,
            }
            if !body_val.is_object() {
                return ApiResponse::json(400, RestoreFailure::new("input", "invalid_payload"));
            }
            let result = match serde_json::from_value::<Input>(body_val) {
                Ok(input) if input.confirm_overwrite != Value::Bool(true) =>
                    Err(RestoreFailure::new("input", "restore_confirmation_required")),
                Ok(input) => restore_live_database(
                    conn, &ctx.db_file, Path::new(&input.file_path), &input.passphrase,
                ),
                Err(_) => Err(RestoreFailure::new("input", "invalid_payload")),
            };
            match result {
                Ok(outcome) => ApiResponse::ok(outcome),
                Err(error) => ApiResponse::json(error.status, error),
            }
        }
        ("POST", ["backup", "restore-test"]) => {
            let Some(file_path) = body_val
                .get("filePath")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            else {
                return ApiResponse::err(400, "invalid_payload", Some("filePath is required".into()));
            };
            let Some(passphrase) = body_val
                .get("passphrase")
                .and_then(|v| v.as_str())
                .filter(|s| s.chars().count() >= 8)
            else {
                return ApiResponse::err(
                    400,
                    "invalid_payload",
                    Some("passphrase must be at least 8 characters".into()),
                );
            };
            ApiResponse::ok(run_restore_test_for_db(Path::new(file_path), passphrase, &ctx.db_file))
        }

        // ---- Audit ----
        (m, [kind @ ("credit-notes" | "corrected-invoices"), rest @ ..]) =>
            crate::services::credit_notes::route(conn, m, kind, rest, &query, body_val, ACTOR)
                .unwrap_or_else(ApiResponse::from_error),
        ("GET", ["audit", "verify"]) => {
            let expected = match (query.get("expectedHeadId"), query.get("expectedHeadHash")) {
                (None, None) => None,
                (Some(id), Some(hash)) if hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()) => {
                    let Ok(id) = id.parse() else { return ApiResponse::err(400, "invalid_payload", None) };
                    Some((id, hash.as_str()))
                }
                _ => return ApiResponse::err(400, "invalid_payload", None),
            };
            wrap(crate::audit::verify_chain(conn, expected))
        }
        ("GET", ["audit"]) => {
            let filter = audit_filter(&query);
            wrap(list_audit(conn, &filter))
        }
        ("GET", ["audit", "export"]) => {
            let filter = audit_filter(&query);
            match export_audit_csv(conn, &filter) {
                Ok(csv) => ApiResponse::csv(csv),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Tax Report ----

        ("GET", ["tax-sim", "invoice"]) => wrap(required_rules_year(&query).and_then(|year| {
            invoice_tax_sim::compare(conn, year, invoice_options(&query)?)
        })),
        ("GET", ["tax-sim", "year-transition"]) => wrap((|| {
            let from = query.get("fromYear").map(|raw| {
                parse_year_query(Some(raw)).ok().flatten().filter(|y| (2000..=2099).contains(y))
                    .ok_or_else(|| CoreError::validation_coded("invalid_from_year", "fromYear は2000〜2099の4桁で指定してください"))
            }).transpose()?;
            invoice_tax_sim::year_transition(conn, from, invoice_options(&query)?,
                period_sales(query.get("fromBasePeriodTaxableSales"))?)
        })()),

        ("GET", ["salary-withholding-slips"]) => wrap(rules_year(&query).and_then(|year| sidejob_payroll::list_slips(conn, year))),
        ("POST", ["salary-withholding-slips"]) => wrap_created(sidejob_payroll::save_slip(conn, None, body_val, ACTOR)),
        ("GET", ["salary-withholding-slips", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(sidejob_payroll::get_slip(conn,id))
        }
        ("PUT", ["salary-withholding-slips", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(sidejob_payroll::save_slip(conn,Some(id),body_val,ACTOR))
        }
        ("DELETE", ["salary-withholding-slips", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(sidejob_payroll::delete_slip(conn,id,ACTOR))
        }
        ("GET", ["payroll-workers"]) => wrap(sidejob_payroll::list_workers(conn)),
        ("POST", ["payroll-workers"]) => wrap_created(sidejob_payroll::save_worker(conn, None, body_val, ACTOR)),
        ("GET", ["payroll-workers", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(sidejob_payroll::get_worker(conn,id))
        }
        ("PUT", ["payroll-workers", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(sidejob_payroll::save_worker(conn,Some(id),body_val,ACTOR))
        }
        ("DELETE", ["payroll-workers", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(sidejob_payroll::delete_worker(conn,id,ACTOR))
        }
        ("GET", ["payroll-payments"]) => wrap(rules_year(&query).and_then(|year| sidejob_payroll::list_payments(conn, year))),
        ("POST", ["payroll-payments"]) => wrap_created(sidejob_payroll::save_payment(conn, None, body_val, ACTOR)),
        ("GET", ["payroll-payments", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(sidejob_payroll::get_payment(conn,id))
        }
        ("PUT", ["payroll-payments", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(sidejob_payroll::save_payment(conn,Some(id),body_val,ACTOR))
        }
        ("DELETE", ["payroll-payments", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(sidejob_payroll::delete_payment(conn,id,ACTOR))
        }
        ("GET", ["sidejob-payroll", "summary"]) => wrap((|| {
            let year=required_rules_year(&query)?;
            let tx=conn.transaction()?;
            let result=sidejob_payroll::summary(&tx,year,query.get("asOf").cloned())?;
            tx.commit()?;
            Ok(result)
        })()),

        ("GET", ["accounting-mappings"]) => wrap(required_rules_year(&query)
            .and_then(|year| accounting_export::list_mappings(conn, year))),
        ("PUT", ["accounting-mappings", raw_category]) => {
            let body: MappingPatch = match parse_body(body_val) {
                Ok(body) => body,
                Err(response) => return response,
            };
            let encoded = raw_category.replace('+', "%2B");
            let category = url::form_urlencoded::parse(encoded.as_bytes())
                .next().map(|(key, _)| key.into_owned()).unwrap_or_default();
            wrap(required_rules_year(&query)
                .and_then(|year| accounting_export::put_mapping(conn, year, &category, body, ACTOR)))
        }
        ("GET", ["accounting-export"]) => {
            let result = (|| {
                let year = required_rules_year(&query)?;
                let format = accounting_export::Format::parse(
                    query.get("format").map(String::as_str).unwrap_or("standard_journal")
                )?;
                accounting_export::preview(conn, year, format)
            })();
            match result {
                Ok(data) if query.get("download").is_some_and(|value| value == "true") => ApiResponse::csv(data.csv()),
                Ok(data) => ApiResponse::ok(data),
                Err(error) => ApiResponse::from_error(error),
            }
        }

        ("GET", ["vendors"]) => wrap(subcontracts::list_vendors(conn)),
        ("POST", ["vendors"]) => {
            let input: VendorPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_created(subcontracts::save_vendor(conn, None, input, ACTOR))
        }
        ("GET", ["vendors", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(subcontracts::get_vendor(conn, id))
        }
        ("PUT", ["vendors", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: VendorPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap(subcontracts::save_vendor(conn, Some(id), input, ACTOR))
        }
        ("DELETE", ["vendors", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(subcontracts::delete_vendor(conn, id, ACTOR))
        }
        ("GET", ["subcontract-orders"]) => wrap(subcontracts::list_orders(conn)),
        ("POST", ["subcontract-orders"]) => {
            let input: SubcontractPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_created(subcontracts::save_order(conn, None, input, ACTOR))
        }
        ("GET", ["subcontract-orders", "shiharai-chosho"]) => {
            let result = (|| {
                let year = query.get("year").and_then(|value| value.parse().ok())
                    .ok_or_else(|| CoreError::validation("年分は整数で指定してください"))?;
                let basis = match query.get("basis").map(String::as_str).unwrap_or("confirmed") {
                    "confirmed" => ReportBasis::Confirmed,
                    "cash" => ReportBasis::Cash,
                    _ => return Err(CoreError::validation("集計区分を確認してください")),
                };
                let tax_excluded = match query.get("taxExcluded").map(String::as_str).unwrap_or("false") {
                    "true" => true,
                    "false" => false,
                    _ => return Err(CoreError::validation("taxExcluded は true または false で指定してください")),
                };
                subcontracts::outgoing_report(conn,year,basis,query.get("asOf").map(String::as_str),
                    query.get("preparedOn").map(String::as_str),tax_excluded)
            })();
            match result {
                Ok(report) if query.get("format").is_some_and(|value| value == "csv") => ApiResponse::csv(report.csv()),
                Ok(report) => ApiResponse::ok(report),
                Err(error) => ApiResponse::from_error(error),
            }
        }
        ("GET", ["subcontract-orders", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(subcontracts::get_order(conn, id))
        }
        ("PUT", ["subcontract-orders", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: SubcontractPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap(subcontracts::save_order(conn, Some(id), input, ACTOR))
        }
        ("DELETE", ["subcontract-orders", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(subcontracts::delete_order(conn, id, ACTOR))
        }
        ("GET", ["received-withholding-reports"]) => wrap((|| {
            let year = query.get("year").map(|value| value.parse::<i32>()).transpose()
                .map_err(|_| CoreError::validation("年分は整数で指定してください"))?;
            subcontracts::list_received_reports(conn, year)
        })()),
        ("POST", ["received-withholding-reports"]) => {
            let input: ReceivedReportPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_created(subcontracts::save_received_report(conn, None, input, ACTOR))
        }
        ("GET", ["received-withholding-reports", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(subcontracts::get_received_report(conn, id))
        }
        ("PUT", ["received-withholding-reports", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: ReceivedReportPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap(subcontracts::save_received_report(conn, Some(id), input, ACTOR))
        }
        ("DELETE", ["received-withholding-reports", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(subcontracts::delete_received_report(conn, id, ACTOR))
        }

        ("GET", ["print", "purchase-order", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap(print_views::preview_purchase_order(conn, id))
        },

        ("GET", ["cashflow", "accounts"]) => wrap(cashflow::list_accounts(conn)),
        ("POST", ["cashflow", "accounts"]) => {
            let input: AccountPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_created(cashflow::create_account(conn, input, ACTOR))
        }
        ("GET", ["cashflow", "accounts", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(cashflow::get_account(conn, id))
        }
        ("PUT", ["cashflow", "accounts", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: AccountPatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_opt(cashflow::update_account(conn, id, input, ACTOR))
        }
        ("DELETE", ["cashflow", "accounts", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(cashflow::delete_account(conn, id, ACTOR))
        }

        ("GET", ["cashflow", "schedules"]) => wrap(cashflow::list_schedules(conn)),
        ("POST", ["cashflow", "schedules"]) => {
            let input: SchedulePatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_created(cashflow::create_schedule(conn, input, ACTOR))
        }
        ("GET", ["cashflow", "schedules", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(cashflow::get_schedule(conn, id))
        }
        ("PUT", ["cashflow", "schedules", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: SchedulePatch = match parse_body(body_val) {
                Ok(value) => value,
                Err(response) => return response,
            };
            wrap_opt(cashflow::update_schedule(conn, id, input, ACTOR))
        }
        ("DELETE", ["cashflow", "schedules", raw_id]) => {
            let Some(id) = parse_id(raw_id) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(cashflow::delete_schedule(conn, id, ACTOR))
        }

        ("GET", ["cashflow", "summary"]) => wrap((|| {
            let months = query.get("months").map(|value| value.parse::<i32>()).transpose()
                .map_err(|_| CoreError::validation("months は整数で指定してください。"))?.unwrap_or(12);
            let tx = conn.transaction()?;
            let cash = parse_opt_nonneg_i64(query.get("cashOnHand"))
                .map_err(|_| CoreError::validation("cashOnHand は0以上の整数で指定してください。"))?;
            let result = cashflow::summary_with_cash(&tx, query.get("from").map(String::as_str),
                months, query.get("asOf").map(String::as_str), cash)?;
            tx.commit()?;
            Ok(result)
        })()),

        ("GET", ["fixed-assets"]) => wrap(fixed_assets::list(conn)),
        ("POST", ["fixed-assets"]) => {
            let input: AssetPatch = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_created(fixed_assets::create(conn, input, ACTOR))
        }
        ("GET", ["fixed-assets", "depreciation"]) => wrap(required_rules_year(&query).and_then(|year| {
            let tx = conn.transaction()?;
            let result = fixed_assets::depreciation_year(&tx, year)?;
            tx.commit()?;
            Ok(result)
        })),
        ("GET", ["fixed-assets", "depreciable-tax"]) => wrap(required_rules_year(&query).and_then(|year| {
            let tx = conn.transaction()?;
            let result = fixed_assets::depreciable_tax_year(&tx, year)?;
            tx.commit()?;
            Ok(result)
        })),
        ("GET", ["fixed-assets", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(fixed_assets::get(conn, id))
        }
        ("PUT", ["fixed-assets", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: AssetPatch = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_opt(fixed_assets::update(conn, id, input, ACTOR))
        }
        ("DELETE", ["fixed-assets", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(fixed_assets::delete(conn, id, ACTOR))
        }
        ("GET", ["tax-reserve", "estimate"]) => {
            wrap(required_rules_year(&query).and_then(|year| {
                tax_reserve::estimate(conn, year, ReserveOptions::from_query(&query)?)
            }))
        }
        ("GET", ["tax-reserve", "deductions"]) => {
            wrap(required_rules_year(&query).and_then(|year| tax_reserve::list_deductions(conn, year)))
        }
        ("POST", ["tax-reserve", "deductions"]) => {
            let input: DeductionInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_created(tax_reserve::create_deduction(conn, input, ACTOR))
        }
        ("GET", ["tax-reserve", "deductions", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(tax_reserve::get_deduction(conn, id))
        }
        ("PUT", ["tax-reserve", "deductions", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: DeductionInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_opt(tax_reserve::update_deduction(conn, id, input, ACTOR))
        }
        ("DELETE", ["tax-reserve", "deductions", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(tax_reserve::delete_deduction(conn, id, ACTOR))
        }
        ("GET", ["tax-reserve", "transfers"]) => {
            wrap(required_rules_year(&query).and_then(|year| tax_reserve::list_transfers(conn, year)))
        }
        ("POST", ["tax-reserve", "transfers"]) => {
            let input: TransferInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_created(tax_reserve::create_transfer(conn, input, ACTOR))
        }
        ("GET", ["tax-reserve", "transfers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(tax_reserve::get_transfer(conn, id))
        }
        ("PUT", ["tax-reserve", "transfers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: TransferInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_opt(tax_reserve::update_transfer(conn, id, input, ACTOR))
        }
        ("DELETE", ["tax-reserve", "transfers", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(tax_reserve::delete_transfer(conn, id, ACTOR))
        }
        ("GET", ["tax-reserve", "snapshots"]) => {
            wrap(required_rules_year(&query).and_then(|year| tax_reserve::list_snapshots(conn, year)))
        }
        ("POST", ["tax-reserve", "snapshots"]) => {
            let input: ReserveSnapshotInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_created(tax_reserve::create_snapshot(conn, input, ACTOR))
        }
        ("GET", ["tax-reserve", "snapshots", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(tax_reserve::get_snapshot(conn, id))
        }
        ("PUT", ["tax-reserve", "snapshots", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            let input: ReserveSnapshotInput = match parse_body(body_val) {
                Ok(v) => v,
                Err(response) => return response,
            };
            wrap_opt(tax_reserve::update_snapshot(conn, id, input, ACTOR))
        }
        ("DELETE", ["tax-reserve", "snapshots", id_s]) => {
            let Some(id) = parse_id(id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_deleted(tax_reserve::delete_snapshot(conn, id, ACTOR))
        }

        ("GET", ["tax-report", "years"]) => wrap(crate::services::tax_report::years(conn)),
        ("GET", ["tax-report", "filing-sheet"]) => wrap(required_rules_year(&query)
            .and_then(|year| crate::services::tax_report::filing_sheet(conn, year))),
        ("GET", ["tax-report"]) => {
            let year = match parse_year_query(query.get("year")) {
                Ok(y) => y,
                Err(()) => return ApiResponse::err(400, "invalid_year", None),
            };
            wrap(annual_report(conn, year))
        }
        ("GET", ["tax-report", "export"]) => {
            let year = match parse_year_query(query.get("year")) {
                Ok(y) => y,
                Err(()) => return ApiResponse::err(400, "invalid_year", None),
            };
            match export_annual_report_csv(conn, year) {
                Ok(csv) => ApiResponse::csv(csv),
                Err(e) => ApiResponse::from_error(e),
            }
        }
        ("GET", ["tax-report", "withholding"]) => {
            let Some(base_str) = query.get("base") else {
                return ApiResponse::err(400, "invalid_base", None);
            };
            if base_str.is_empty() || !base_str.bytes().all(|b| b.is_ascii_digit()) {
                return ApiResponse::err(400, "invalid_base", None);
            }
            let Ok(base) = base_str.parse::<i64>() else {
                return ApiResponse::err(400, "invalid_base", None);
            };
            match compute_withholding_tax(base) {
                Ok(wt) => ApiResponse::ok(json!({ "base": base, "withholdingTax": wt })),
                Err(e) => ApiResponse::from_error(e),
            }
        }

        // ---- Agenda ----
        ("GET", ["agenda"]) => {
            let today = match query.get("today").or_else(|| query.get("asOf")).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                Some(t) => {
                    if validate_exact_iso_date(t).is_err() {
                        return ApiResponse::err(400, "invalid_today", None);
                    }
                    t.to_string()
                }
                None => today_iso(),
            };
            let soon_days = match parse_opt_nonneg_i64(query.get("soonDays")) {
                Ok(v) => v,
                Err(()) => return ApiResponse::err(400, "invalid_soon_days", None),
            };
            let stale_days = match parse_opt_nonneg_i64(query.get("staleDays")) {
                Ok(v) => v,
                Err(()) => return ApiResponse::err(400, "invalid_stale_days", None),
            };
            wrap(today_agenda(
                conn,
                Some(&today),
                TodayAgendaOptions {
                    soon_days,
                    stale_days,
                },
            ).map(|agenda| json!({"today":agenda.today, "alerts":agenda.alerts, "items":agenda.alerts})))
        }

        // ---- Invoices ----
        ("GET" | "POST", ["print", kind, order_id_s]) => {
            let Some(kind) = PrintKind::from_route(kind) else {
                return ApiResponse::err(404, "not_found", None);
            };
            let Some(order_id) = parse_id(order_id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            if method == "GET" {
                let options = PrintOptions {
                    delivery_channel: query.get("deliveryChannel").cloned(),
                    issued_on: query.get("issuedOn").cloned(),
                };
                let show_issued = query.get("issued").is_some_and(|value| value == "true");
                return wrap(print_views::preview(conn, kind, order_id, options, show_issued));
            }
            let input = if body_val.is_null() {
                PrintOptions::default()
            } else {
                match serde_json::from_value::<PrintOptions>(body_val) {
                    Ok(input) => input,
                    Err(error) => return ApiResponse::err(400, "invalid_payload", Some(error.to_string())),
                }
            };
            wrap_created_or_ok(print_views::issue(conn, kind, order_id, input, ACTOR))
        }

        ("GET", ["invoices", order_id_s, "view"]) => {
            let Some(order_id) = parse_id(order_id_s) else {
                return ApiResponse::err(400, "invalid_id", None);
            };
            wrap_opt(build_invoice_view(conn, order_id))
        }

        // ---- Metrics ----
        ("GET", ["metrics", "subscriptions"]) => {
            let month = query
                .get("month")
                .cloned()
                .unwrap_or_else(current_month);
            if validate_year_month(&month).is_err() {
                return ApiResponse::err(400, "invalid_month", Some("month must be YYYY-MM".into()));
            }
            wrap(compute_subscription_metrics(conn, &month))
        }

        _ => ApiResponse::err(404, "not_found", None),
    }
}

fn split_path_and_query(raw: &str) -> (String, HashMap<String, String>) {
    let dummy = format!("http://localhost{}", if raw.starts_with('/') { raw } else { "/" });
    if let Ok(parsed) = url::Url::parse(&dummy) {
        let mut query = HashMap::new();
        for (k, v) in parsed.query_pairs() {
            query.insert(k.into_owned(), v.into_owned());
        }
        return (parsed.path().to_string(), query);
    }
    (raw.split('?').next().unwrap_or(raw).to_string(), HashMap::new())
}

fn workflow_id(s: &str) -> Result<i64, CoreError> {
    parse_id(s).ok_or_else(|| CoreError::validation_coded("invalid_id", "ID が不正です"))
}

fn parse_id(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = s.parse::<i64>().ok()?;
    if n > 0 { Some(n) } else { None }
}

fn parse_body<T: for<'de> Deserialize<'de>>(val: Value) -> Result<T, ApiResponse> {
    let target = if val.is_null() { json!({}) } else { val };
    serde_json::from_value(target)
        .map_err(|e| ApiResponse::err(400, "invalid_payload", Some(e.to_string())))
}

fn period_sales(value: Option<&String>) -> Result<Option<i64>, CoreError> {
    value.map(|raw| raw.parse::<i64>().map_err(|_| CoreError::validation("基準期間の課税売上高は整数で指定してください"))).transpose()
}

fn invoice_options(query: &HashMap<String, String>) -> Result<InvoiceOptions, CoreError> {
    let business_class = query.get("businessClass").map(|raw| {
        raw.parse::<u8>().map_err(|_| CoreError::validation("businessClass は1〜6の整数で指定してください"))
    }).transpose()?;
    let profile_id = query.get("profileId").map(|raw| {
        parse_id(raw).ok_or_else(|| CoreError::validation("profileId は正の整数で指定してください"))
    }).transpose()?;
    let became_taxable_via_invoice = query.get("becameTaxableViaInvoice").map(|raw| {
        raw.parse::<bool>().map_err(|_| CoreError::validation("becameTaxableViaInvoice は true または false を指定してください"))
    }).transpose()?;
    let base_period_taxable_sales = period_sales(query.get("basePeriodTaxableSales"))?;
    Ok(InvoiceOptions { business_class, profile_id, base_period_taxable_sales, became_taxable_via_invoice })
}

fn parse_year_query(val: Option<&String>) -> Result<Option<i32>, ()> {
    let Some(s) = val else {
        return Ok(None);
    };
    if s.trim().is_empty() {
        return Ok(None);
    }
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    s.parse::<i32>().map(Some).map_err(|_| ())
}

fn rules_year(query: &HashMap<String, String>) -> Result<Option<i32>, CoreError> {
    let value = query.get("year").or_else(|| query.get("fiscalYear"));
    let year = parse_year_query(value).map_err(|_| CoreError::validation("年分は4桁で指定してください"))?;
    if let Some(year) = year {
        valid_year(year)?;
    }
    Ok(year)
}

fn required_rules_year(query: &HashMap<String, String>) -> Result<i32, CoreError> {
    rules_year(query)?.ok_or_else(|| CoreError::validation("year を指定してください"))
}

fn wrap_created_or_ok<T: Serialize>(result: Result<(T, bool), CoreError>) -> ApiResponse {
    match result {
        Ok((row, true)) => ApiResponse::created(row),
        Ok((row, false)) => ApiResponse::ok(row),
        Err(error) => ApiResponse::from_error(error),
    }
}

fn attachment_filter(query: &HashMap<String, String>) -> Result<AttachmentFilter, CoreError> {
    let text = |key: &str| query.get(key).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let amount = |key: &str| {
        parse_opt_nonneg_i64(query.get(key)).map_err(|_| CoreError::validation("金額は非負整数で指定してください"))
    };
    Ok(AttachmentFilter {
        from: text("from"),
        to: text("to"),
        min_amount: amount("minAmount")?,
        max_amount: amount("maxAmount")?,
        counterparty: text("counterparty"),
    })
}

fn parse_opt_nonneg_i64(val: Option<&String>) -> Result<Option<i64>, ()> {
    let Some(s) = val else {
        return Ok(None);
    };
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    if !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    t.parse::<i64>().map(Some).map_err(|_| ())
}

fn audit_filter(query: &HashMap<String, String>) -> AuditFilter {
    AuditFilter {
        entity_type: query
            .get("entityType")
            .or_else(|| query.get("entity_type"))
            .cloned(),
        action: query.get("action").cloned(),
        from: query.get("from").cloned(),
        to: query.get("to").cloned(),
    }
}

fn resolve_out_dir(out_dir: Option<&str>, data_dir: &Path) -> Result<PathBuf, CoreError> {
    let base = normalize_path(data_dir);
    let Some(raw) = out_dir else {
        return Ok(base.join("backups"));
    };
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        normalize_path(candidate)
    } else {
        normalize_path(&base.join(candidate))
    };
    if resolved != base && !resolved.starts_with(&base) {
        return Err(CoreError::validation("outDir must be within data directory"));
    }
    Ok(resolved)
}

fn normalize_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

fn wrap<T: Serialize>(res: Result<T, CoreError>) -> ApiResponse {
    match res {
        Ok(v) => ApiResponse::ok(v),
        Err(e) => ApiResponse::from_error(e),
    }
}

fn wrap_created<T: Serialize>(res: Result<T, CoreError>) -> ApiResponse {
    match res {
        Ok(v) => ApiResponse::created(v),
        Err(e) => ApiResponse::from_error(e),
    }
}

fn wrap_opt<T: Serialize>(res: Result<Option<T>, CoreError>) -> ApiResponse {
    match res {
        Ok(Some(v)) => ApiResponse::ok(v),
        Ok(None) => ApiResponse::err(404, "not_found", None),
        Err(e) => ApiResponse::from_error(e),
    }
}

fn wrap_deleted(res: Result<bool, CoreError>) -> ApiResponse {
    match res {
        Ok(true) => ApiResponse::no_content(),
        Ok(false) => ApiResponse::err(404, "not_found", None),
        Err(e) => ApiResponse::from_error(e),
    }
}

fn dispatch_imports(
    conn: &mut Connection,
    ctx: &RouterContext,
    method: &str,
    path: &[&str],
    body: Value,
    query: &HashMap<String, String>,
) -> ApiResponse {
    use crate::services::csv_import::*;
    let missing = || ApiResponse::err(404, "not_found", None);
    let profile = |body| {
        serde_json::from_value(body).map_err(|_| {
            CoreError::validation_coded(
                "invalid_import_profile",
                "取込プロファイルの設定が不正です",
            )
        })
    };
    match (method, path) {
        ("GET", ["profiles"]) => wrap(list_import_profiles(conn)),
        ("POST", ["profiles"]) => {
            wrap_created(profile(body).and_then(|p| create_import_profile(conn, p, ACTOR)))
        }
        (method, ["profiles", raw]) => {
            let Some(id) = parse_id(raw) else {
                return missing();
            };
            match method {
                "GET" => wrap_opt(get_import_profile(conn, id)),
                "PUT" => {
                    wrap_opt(profile(body).and_then(|p| update_import_profile(conn, id, p, ACTOR)))
                }
                "DELETE" => wrap_deleted(delete_import_profile(conn, id, ACTOR)),
                _ => missing(),
            }
        }
        ("POST", ["preview"]) => {
            let input = match parse_body(body) {
                Ok(v) => v,
                Err(e) => return e,
            };
            match stage_import(conn, input, ACTOR) {
                Err(CoreError::Conflict { code, message: sha }) if code == "duplicate_file" => {
                    match active_file(conn, &sha) {
                        Ok(Some((id, status))) => ApiResponse::json(
                            409,
                            json!({"error":code,"message":"同じファイルが既にあります","existingBatchId":id,"existingStatus":status}),
                        ),
                        Ok(None) => ApiResponse::err(409, &code, None),
                        Err(e) => ApiResponse::from_error(e),
                    }
                }
                result => wrap_created(result),
            }
        }
        ("GET", ["batches"]) => wrap(list_import_batches(
            conn,
            query.get("status").map(String::as_str),
        )),
        (method, ["batches", raw, rest @ ..]) => {
            let Some(id) = parse_id(raw) else {
                return missing();
            };
            match (method, rest) {
                ("GET", []) => wrap_opt(get_import_batch(conn, id)),
                ("GET", ["rows"]) => {
                    let (Ok(offset), Ok(limit)) = (
                        parse_opt_nonneg_i64(query.get("offset")),
                        parse_opt_nonneg_i64(query.get("limit")),
                    ) else {
                        return ApiResponse::err(400, "invalid_payload", None);
                    };
                    wrap_opt(list_import_rows(
                        conn,
                        id,
                        ImportRowQuery {
                            status: query.get("status").cloned(),
                            offset: offset.unwrap_or(0),
                            limit: limit.unwrap_or(200),
                        },
                    ))
                }
                ("POST", ["discard" | "refresh"]) => {
                    if !body.is_null() && body != json!({}) {
                        return ApiResponse::err(400, "invalid_payload", None);
                    }
                    if rest == ["discard"] {
                        wrap(discard_import_batch(conn, id, ACTOR))
                    } else {
                        wrap_opt(refresh_import_batch(conn, id, ACTOR))
                    }
                }
                ("POST", ["confirm"]) => {
                    if body["confirm"] != true || body["previewDigest"].as_str().is_none() {
                        return ApiResponse::err(400, "import_confirmation_required", None);
                    }
                    match parse_body(body) {
                        Ok(v) => wrap(confirm_import_batch(conn, id, v, ACTOR)),
                        Err(e) => e,
                    }
                }
                ("POST", ["revert"]) => {
                    if body["confirm"] != true {
                        return ApiResponse::err(400, "revert_confirmation_required", None);
                    }
                    let input = match parse_body(body) {
                        Ok(v) => v,
                        Err(e) => return e,
                    };
                    match revert_import_batch(conn, ctx, id, input, ACTOR) {
                        Ok(outcome) => ApiResponse::ok(outcome),
                        Err(RevertFailure::Error(e)) => ApiResponse::from_error(e),
                        Err(RevertFailure::Blocked(blockers)) => ApiResponse::json(
                            409,
                            json!({"error":"batch_revert_blocked","message":"変更または参照された取引があります","blockerCount":blockers.len(),"blockers":blockers}),
                        ),
                    }
                }
                _ => missing(),
            }
        }
        _ => missing(),
    }
}
