use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::audit::write_audit;
use crate::error::{CoreError, CoreResult};
use crate::util::dates::validate_exact_iso_date;

pub const VALID_AI_PROVIDERS: &[&str] = &["none", "ollama", "lmstudio", "gemini_flash"];
const AI_CONFIG_KEY: &str = "ai_config";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AiConfig {
    pub enabled: bool,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "none".to_string(),
            endpoint: None,
            model: None,
            api_key: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAiConfigInput {
    pub enabled: Option<bool>,
    pub provider: Option<String>,
    pub endpoint: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
}

pub fn get_setting(conn: &Connection, key: &str) -> CoreResult<Option<String>> {
    let val = conn
        .query_row("SELECT value FROM app_settings WHERE key = ?1", [key], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    Ok(val)
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> CoreResult<()> {
    conn.execute(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, CURRENT_TIMESTAMP)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = CURRENT_TIMESTAMP",
        params![key, value],
    )?;
    Ok(())
}

pub fn get_ai_config(conn: &Connection) -> CoreResult<AiConfig> {
    let Some(raw) = get_setting(conn, AI_CONFIG_KEY)? else {
        return Ok(AiConfig::default());
    };
    let parsed: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Ok(AiConfig::default()),
    };
    let mut cfg = AiConfig::default();
    if let Some(enabled) = parsed.get("enabled").and_then(|v| v.as_bool()) {
        cfg.enabled = enabled;
    }
    if let Some(provider) = parsed.get("provider").and_then(|v| v.as_str()) {
        if VALID_AI_PROVIDERS.contains(&provider) {
            cfg.provider = provider.to_string();
        }
    }
    if let Some(endpoint) = parsed.get("endpoint").and_then(|v| v.as_str()) {
        if !endpoint.is_empty() {
            cfg.endpoint = Some(endpoint.to_string());
        }
    }
    if let Some(model) = parsed.get("model").and_then(|v| v.as_str()) {
        if !model.is_empty() {
            cfg.model = Some(model.to_string());
        }
    }
    if let Some(api_key) = parsed.get("apiKey").and_then(|v| v.as_str()) {
        if !api_key.is_empty() {
            cfg.api_key = Some(api_key.to_string());
        }
    }
    Ok(cfg)
}

pub fn set_ai_config(conn: &Connection, config: &AiConfig) -> CoreResult<()> {
    if !VALID_AI_PROVIDERS.contains(&config.provider.as_str()) {
        return Err(CoreError::validation_coded("invalid_provider", "invalid provider"));
    }
    let json = serde_json::to_string(config)?;
    set_setting(conn, AI_CONFIG_KEY, &json)
}

pub fn update_ai_config(conn: &Connection, patch: UpdateAiConfigInput) -> CoreResult<AiConfig> {
    if let Some(ref provider) = patch.provider {
        if !VALID_AI_PROVIDERS.contains(&provider.as_str()) {
            return Err(CoreError::validation_coded("invalid_provider", "invalid provider"));
        }
    }
    let current = get_ai_config(conn)?;
    let next = AiConfig {
        enabled: patch.enabled.unwrap_or(current.enabled),
        provider: patch.provider.unwrap_or(current.provider),
        endpoint: patch.endpoint.or(current.endpoint),
        model: patch.model.or(current.model),
        api_key: patch.api_key.or(current.api_key),
    };
    set_ai_config(conn, &next)?;
    Ok(next)
}

const STARTUP_NOTIFY_ENABLED: &str = "startup_notify_enabled";
const STARTUP_NOTIFY_LAST_DATE: &str = "startup_notify_last_date";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupNotificationSettings {
    pub enabled: bool,
}

pub fn get_startup_notification_settings(conn: &Connection) -> CoreResult<StartupNotificationSettings> {
    Ok(StartupNotificationSettings {
        enabled: get_setting(conn, STARTUP_NOTIFY_ENABLED)?.as_deref() != Some("false"),
    })
}

pub fn update_startup_notification_settings(
    conn: &mut Connection,
    input: StartupNotificationSettings,
    actor: &str,
) -> CoreResult<StartupNotificationSettings> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = get_startup_notification_settings(&tx)?;
    if input.enabled != before.enabled {
        set_setting(&tx, STARTUP_NOTIFY_ENABLED, if input.enabled { "true" } else { "false" })?;
        write_audit(&tx, actor, "update", "app_setting", Some(STARTUP_NOTIFY_ENABLED.into()),
            Some(&before), Some(&input))?;
    }
    tx.commit()?;
    Ok(input)
}

pub fn claim_startup_notification(
    conn: &mut Connection,
    today: &str,
    has_alerts: bool,
) -> CoreResult<bool> {
    validate_exact_iso_date(today)?;
    if !has_alerts {
        return Ok(false);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !get_startup_notification_settings(&tx)?.enabled {
        return Ok(false);
    }
    let previous = get_setting(&tx, STARTUP_NOTIFY_LAST_DATE)?;
    if previous.as_deref().is_some_and(|date| date >= today) {
        return Ok(false);
    }
    set_setting(&tx, STARTUP_NOTIFY_LAST_DATE, today)?;
    write_audit(&tx, "system", "update", "app_setting", Some(STARTUP_NOTIFY_LAST_DATE.into()),
        previous.as_ref(), Some(&today))?;
    tx.commit()?;
    Ok(true)
}
