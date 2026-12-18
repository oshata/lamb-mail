//! AI & Assistant integration, policy/budget gates, usage accounting,
//! hybrid semantic search, and MCP server config management — 07, 08, 10 §§5–6.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use lm_llm::anthropic::AnthropicProvider;
use lm_llm::context::{
    redact_sensitive_text, AttachmentMeta, ContextBuilder, ContextInput, ContextMessage,
    UserProfile,
};
use lm_llm::embeddings::{
    cosine_similarity, decode_embedding, embed_text, encode_embedding, rrf_fuse, EMBEDDING_DIM,
};
use lm_llm::openai::OpenAiCompatibleProvider;
use lm_llm::pricing::{check_monthly_cap, compute_cost_micros};
use lm_llm::types::{Effort, FeatureId, GenerateRequest, Role, ThinkingMode, Turn, Usage};
use lm_llm::Provider;
use lm_mcp::client::validate_env_no_inline_secrets;
use lm_policy::{EgressMode, EgressPolicy, HostKind, HttpClient};
use lm_store::StoreError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AiFeatureFlags {
    pub summarise: bool,
    pub draft_reply: bool,
    pub extract: bool,
    pub semantic_find: bool,
    pub nl_fallback: bool,
    #[serde(default)]
    pub triage: bool,
    #[serde(default)]
    pub schedule: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    pub enabled: bool,
    pub egress_mode: String,
    pub monthly_cap_micros: Option<i64>,
    pub features: AiFeatureFlags,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            egress_mode: "configured".into(),
            monthly_cap_micros: None,
            features: AiFeatureFlags::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ProviderProfileDto {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub model: String,
    pub base_url: Option<String>,
    pub secret_handle: Option<String>,
    pub is_default: bool,
    pub is_local: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ProviderProfileInput {
    pub id: Option<i64>,
    pub name: String,
    pub kind: String,
    pub model: String,
    pub base_url: Option<String>,
    pub secret_handle: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    pub month_input_tokens: i64,
    pub month_output_tokens: i64,
    pub month_cached_tokens: i64,
    pub month_cost_micros: i64,
    pub monthly_cap_micros: Option<i64>,
    pub request_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SummaryBullet {
    pub message_id: i64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummaryResult {
    pub gist: String,
    pub bullets: Vec<SummaryBullet>,
    pub open_questions: Vec<String>,
    pub asked_of_you: Vec<String>,
    pub model: String,
    pub data_left_machine: bool,
    pub used_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct DraftReplyResult {
    pub subject: String,
    pub to: Vec<String>,
    pub body: String,
    pub model: String,
    pub data_left_machine: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ExtractedActionItem {
    pub text: String,
    pub owner: Option<String>,
    pub due: Option<String>,
    pub message_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct ExtractResult {
    pub action_items: Vec<ExtractedActionItem>,
    pub dates: Vec<String>,
    pub commitments: Vec<String>,
    pub model: String,
    pub data_left_machine: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct SemanticSearchHit {
    pub message_id: i64,
    pub subject: String,
    pub sender: String,
    pub date_received: i64,
    pub snippet: String,
    pub score: f64,
    pub matched_lexical: bool,
    pub matched_semantic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct McpServerDto {
    pub id: i64,
    pub name: String,
    pub transport: String,
    pub config_json: String,
    pub enabled: bool,
    pub state: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct McpServerInput {
    pub id: Option<i64>,
    pub name: String,
    pub transport: String,
    pub config_json: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProfileConfigJson {
    model: String,
    #[serde(default)]
    base_url: Option<String>,
}

pub fn get_ai_settings(conn: &Connection) -> Result<AiSettings, StoreError> {
    let row = conn
        .query_row(
            "SELECT enabled, egress_mode, monthly_cap_micros, feature_flags
               FROM ai_settings WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((enabled, egress_mode, monthly_cap_micros, flags_json)) = row else {
        return Ok(AiSettings::default());
    };
    let features = serde_json::from_str::<AiFeatureFlags>(&flags_json).unwrap_or_default();
    Ok(AiSettings {
        enabled,
        egress_mode,
        monthly_cap_micros,
        features,
    })
}

pub fn save_ai_settings(conn: &Connection, settings: AiSettings) -> Result<(), String> {
    if !matches!(
        settings.egress_mode.as_str(),
        "local-only" | "configured" | "open"
    ) {
        return Err("egressMode must be local-only, configured, or open".into());
    }
    if let Some(cap) = settings.monthly_cap_micros {
        if cap < 0 {
            return Err("monthly budget cap cannot be negative".into());
        }
    }
    let flags_json = serde_json::to_string(&settings.features).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO ai_settings (id, enabled, egress_mode, monthly_cap_micros, feature_flags)
         VALUES (1, ?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET
           enabled = excluded.enabled,
           egress_mode = excluded.egress_mode,
           monthly_cap_micros = excluded.monthly_cap_micros,
           feature_flags = excluded.feature_flags",
        params![
            if settings.enabled { 1i64 } else { 0i64 },
            settings.egress_mode,
            settings.monthly_cap_micros,
            flags_json
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn list_provider_profiles(conn: &Connection) -> Result<Vec<ProviderProfileDto>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, kind, config, secret_handle, is_default
           FROM provider_profiles
          ORDER BY is_default DESC, id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let id: i64 = r.get(0)?;
            let name: String = r.get(1)?;
            let kind: String = r.get(2)?;
            let cfg_raw: String = r.get(3)?;
            let secret_handle: Option<String> = r.get(4)?;
            let is_default = r.get::<_, i64>(5)? != 0;
            let cfg = serde_json::from_str::<ProfileConfigJson>(&cfg_raw).unwrap_or_default();
            let is_local = is_profile_local(&kind, cfg.base_url.as_deref());
            Ok(ProviderProfileDto {
                id,
                name,
                kind,
                model: cfg.model,
                base_url: cfg.base_url,
                secret_handle,
                is_default,
                is_local,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn is_profile_local(kind: &str, base_url: Option<&str>) -> bool {
    if kind == "local" {
        return true;
    }
    if kind == "openai-compatible" {
        if let Some(u) = base_url {
            if let Ok(parsed) = tauri::Url::parse(u) {
                return matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"));
            }
        }
    }
    false
}

pub fn save_provider_profile(
    conn: &Connection,
    input: ProviderProfileInput,
) -> Result<i64, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("profile name is required".into());
    }
    if !matches!(
        input.kind.as_str(),
        "anthropic" | "openai-compatible" | "local"
    ) {
        return Err("provider kind must be anthropic, openai-compatible, or local".into());
    }
    let model = input.model.trim();
    if model.is_empty() {
        return Err("model name is required".into());
    }
    let cfg_json = serde_json::to_string(&ProfileConfigJson {
        model: model.to_string(),
        base_url: input.base_url.filter(|s| !s.trim().is_empty()),
    })
    .map_err(|e| e.to_string())?;

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    if input.is_default {
        tx.execute("UPDATE provider_profiles SET is_default = 0", [])
            .map_err(|e| e.to_string())?;
    }
    let id = if let Some(existing_id) = input.id {
        let changed = tx
            .execute(
                "UPDATE provider_profiles
                    SET name = ?2, kind = ?3, config = ?4, secret_handle = ?5, is_default = ?6
                  WHERE id = ?1",
                params![
                    existing_id,
                    name,
                    input.kind,
                    cfg_json,
                    input.secret_handle,
                    if input.is_default { 1i64 } else { 0i64 }
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err("provider profile not found".into());
        }
        existing_id
    } else {
        tx.execute(
            "INSERT INTO provider_profiles (name, kind, config, secret_handle, is_default)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                name,
                input.kind,
                cfg_json,
                input.secret_handle,
                if input.is_default { 1i64 } else { 0i64 }
            ],
        )
        .map_err(|e| e.to_string())?;
        tx.last_insert_rowid()
    };
    tx.commit().map_err(|e| e.to_string())?;
    Ok(id)
}

pub fn delete_provider_profile(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM provider_profiles WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn get_usage_summary(conn: &Connection, now_utc: i64) -> Result<UsageSummary, StoreError> {
    let since = now_utc - 30 * 86_400;
    let (in_tok, out_tok, cached_tok, cost, reqs): (i64, i64, i64, i64, i64) = conn.query_row(
        "SELECT COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cached_tokens), 0),
                COALESCE(SUM(cost_micros), 0),
                COUNT(*)
           FROM llm_usage
          WHERE ts >= ?1",
        [since],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let settings = get_ai_settings(conn)?;
    Ok(UsageSummary {
        month_input_tokens: in_tok,
        month_output_tokens: out_tok,
        month_cached_tokens: cached_tok,
        month_cost_micros: cost,
        monthly_cap_micros: settings.monthly_cap_micros,
        request_count: reqs,
    })
}

#[derive(Debug, Clone)]
pub struct ResolvedProfile {
    pub profile_id: Option<i64>,
    pub kind: String,
    pub model: String,
    pub base_url: Option<String>,
    pub secret_handle: Option<String>,
    pub is_local: bool,
    pub egress_mode: String,
}

fn feature_enabled(flags: &AiFeatureFlags, feature: FeatureId) -> bool {
    match feature {
        FeatureId::Summarise => flags.summarise,
        FeatureId::DraftReply => flags.draft_reply,
        FeatureId::Extract => flags.extract,
        FeatureId::SemanticFind => flags.semantic_find,
        FeatureId::NlEventParse => flags.nl_fallback,
        FeatureId::Triage => flags.triage,
        FeatureId::Schedule => flags.schedule,
    }
}

pub fn check_feature_policy(
    conn: &Connection,
    feature: FeatureId,
    now_utc: i64,
) -> Result<ResolvedProfile, String> {
    let settings = get_ai_settings(conn).map_err(|e| e.to_string())?;
    if !settings.enabled {
        return Err("AI features are disabled in Settings".into());
    }
    if !feature_enabled(&settings.features, feature) {
        return Err(format!(
            "AI feature `{}` is disabled in Settings",
            feature.as_str()
        ));
    }

    let profiles = list_provider_profiles(conn).map_err(|e| e.to_string())?;
    let chosen = profiles.into_iter().next().unwrap_or(ProviderProfileDto {
        id: 0,
        name: "local-extractive".into(),
        kind: "local".into(),
        model: "local-extractive-v1".into(),
        base_url: None,
        secret_handle: None,
        is_default: true,
        is_local: true,
    });

    let is_local = chosen.is_local;
    if settings.egress_mode == "local-only" && !is_local {
        return Err("Hosted AI profile blocked in local-only egress mode".into());
    }

    let usage = get_usage_summary(conn, now_utc).map_err(|e| e.to_string())?;
    // Estimate baseline input tokens cleanly before dispatching
    let estimated_micros = if is_local { 0 } else { 1_000 };
    check_monthly_cap(
        usage.month_cost_micros,
        estimated_micros,
        settings.monthly_cap_micros,
        is_local,
    )
    .map_err(|e| e.to_string())?;

    Ok(ResolvedProfile {
        profile_id: if chosen.id > 0 { Some(chosen.id) } else { None },
        kind: chosen.kind,
        model: chosen.model,
        base_url: chosen.base_url,
        secret_handle: chosen.secret_handle,
        is_local,
        egress_mode: settings.egress_mode,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_usage(
    conn: &Connection,
    now_utc: i64,
    profile_id: Option<i64>,
    feature: FeatureId,
    model: &str,
    usage: &Usage,
    is_local: bool,
    outcome: &str,
) -> Result<(), StoreError> {
    let cost = compute_cost_micros(model, usage, is_local);
    conn.execute(
        "INSERT INTO llm_usage (ts, profile_id, feature, model, input_tokens, output_tokens, cached_tokens, cost_micros, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            now_utc,
            profile_id,
            feature.as_str(),
            model,
            usage.input_tokens as i64,
            usage.output_tokens as i64,
            usage.cache_read_tokens as i64,
            cost,
            outcome
        ],
    )?;
    Ok(())
}

struct ThreadLoaded {
    profile: UserProfile,
    messages: Vec<ContextMessage>,
    primary_subject: String,
    reply_recipients: Vec<String>,
}

fn load_thread_context(conn: &Connection, message_id: i64) -> Result<ThreadLoaded, String> {
    let (account_id, thread_id, subject): (i64, Option<i64>, String) = conn
        .query_row(
            "SELECT account_id, thread_id, COALESCE(subject, '') FROM messages WHERE id = ?1",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| "message not found".to_string())?;

    let (disp_name, acct_email): (String, String) = conn
        .query_row(
            "SELECT display_name, email FROM accounts WHERE id = ?1",
            [account_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or_else(|_| ("User".into(), "".into()));

    let sql = if thread_id.is_some() {
        "SELECT id, COALESCE(sender_addr, sender_display), COALESCE(subject, ''),
                COALESCE(fts_body, preview, ''), date_received, COALESCE(to_addrs, '[]')
           FROM messages
          WHERE thread_id = ?1
          ORDER BY date_received ASC, id ASC
          LIMIT 30"
    } else {
        "SELECT id, COALESCE(sender_addr, sender_display), COALESCE(subject, ''),
                COALESCE(fts_body, preview, ''), date_received, COALESCE(to_addrs, '[]')
           FROM messages
          WHERE id = ?1"
    };
    let param = thread_id.unwrap_or(message_id);
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([param], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut att_stmt = conn
        .prepare(
            "SELECT COALESCE(filename, 'attachment'), mime_type, size_bytes
               FROM message_parts
              WHERE message_id = ?1 AND filename IS NOT NULL AND filename != ''",
        )
        .map_err(|e| e.to_string())?;

    let mut messages = Vec::with_capacity(rows.len());
    let mut reply_set = Vec::new();
    for (mid, sender, sub, body, date_ts, _to_json) in rows {
        let is_inbound = !acct_email.eq_ignore_ascii_case(sender.trim());
        if is_inbound && !sender.trim().is_empty() && !reply_set.contains(&sender) {
            reply_set.push(sender.clone());
        }
        let attachments = att_stmt
            .query_map([mid], |r| {
                Ok(AttachmentMeta {
                    filename: r.get(0)?,
                    mime_type: r.get(1)?,
                    size_bytes: r.get::<_, i64>(2)?.max(0) as u64,
                    explicit_user_text: None,
                })
            })
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();

        messages.push(ContextMessage {
            message_id: mid,
            sender,
            recipients: vec![acct_email.clone()],
            date: format!("{date_ts}"),
            subject: sub,
            body,
            attachments,
            is_inbound,
        });
    }

    Ok(ThreadLoaded {
        profile: UserProfile {
            display_name: disp_name,
            primary_email: acct_email,
            additional_emails: Vec::new(),
            tone_notes: None,
        },
        messages,
        primary_subject: subject,
        reply_recipients: reply_set,
    })
}

fn try_run_provider(
    resolved: &ResolvedProfile,
    feature: FeatureId,
    built: &lm_llm::context::BuiltContext,
    max_tokens: u32,
) -> Result<Option<(String, Usage, bool)>, String> {
    if resolved.kind == "local" && resolved.base_url.is_none() {
        return Ok(None);
    }
    let egress_mode = match resolved.egress_mode.as_str() {
        "local-only" => EgressMode::LocalOnly,
        "open" => EgressMode::Open,
        _ => EgressMode::Configured,
    };
    let mut policy = EgressPolicy::new(egress_mode);
    let url_str = match resolved.kind.as_str() {
        "anthropic" => resolved
            .base_url
            .clone()
            .unwrap_or_else(|| lm_llm::anthropic::DEFAULT_ANTHROPIC_BASE_URL.into()),
        _ => {
            let Some(ref u) = resolved.base_url else {
                return Ok(None);
            };
            u.clone()
        }
    };
    if let Ok(parsed) = tauri::Url::parse(&url_str) {
        if let Some(host) = parsed.host_str() {
            let _ = policy.allow(host, HostKind::Service);
        }
    }
    let http = HttpClient::new(policy, Duration::from_secs(30)).map_err(|e| e.to_string())?;
    let req = GenerateRequest {
        model: resolved.model.clone(),
        system: built.system_blocks.clone(),
        messages: vec![Turn {
            role: Role::User,
            content: built.user_prompt.clone(),
        }],
        tools: Vec::new(),
        max_output_tokens: max_tokens,
        effort: Effort::Medium,
        thinking: ThinkingMode::Adaptive,
        response_format: None,
        feature,
        server_side_fallbacks: false,
    };
    let cancel = CancellationToken::new();
    let mut sink = |_ev| {};

    let outcome = match resolved.kind.as_str() {
        "anthropic" => {
            let key = resolved
                .secret_handle
                .as_deref()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Anthropic profile requires a configured secret handle".to_string())?
                .to_string();
            let p =
                AnthropicProvider::new(&http, key, resolved.model.clone()).with_base_url(url_str);
            p.generate(&req, &mut sink, &cancel)
                .map_err(|e| e.to_string())?
        }
        _ => {
            let p = OpenAiCompatibleProvider::new(
                &http,
                url_str,
                resolved.model.clone(),
                resolved.is_local,
            );
            p.generate(&req, &mut sink, &cancel)
                .map_err(|e| e.to_string())?
        }
    };

    Ok(Some((outcome.text, outcome.usage, outcome.used_fallback)))
}

pub fn summarise_thread(
    conn: &Connection,
    message_id: i64,
    now_utc: i64,
) -> Result<ThreadSummaryResult, String> {
    let resolved = check_feature_policy(conn, FeatureId::Summarise, now_utc)?;
    let loaded = load_thread_context(conn, message_id)?;
    let ctx = ContextBuilder::default().build(
        FeatureId::Summarise,
        &ContextInput {
            feature: Some(FeatureId::Summarise),
            profile: loaded.profile.clone(),
            selected_and_thread: loaded.messages.clone(),
            user_instruction: "Summarise this thread with message_id citations.".into(),
            ..Default::default()
        },
        &[],
    );

    if let Some((text, usage, used_fallback)) =
        try_run_provider(&resolved, FeatureId::Summarise, &ctx, 2048)?
    {
        let _ = record_usage(
            conn,
            now_utc,
            resolved.profile_id,
            FeatureId::Summarise,
            &resolved.model,
            &usage,
            resolved.is_local,
            "ok",
        );
        let bullets: Vec<SummaryBullet> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(6)
            .map(|l| SummaryBullet {
                message_id,
                text: l
                    .trim()
                    .trim_start_matches(['-', '*', '•'])
                    .trim()
                    .to_string(),
            })
            .collect();
        return Ok(ThreadSummaryResult {
            gist: bullets
                .first()
                .map(|b| b.text.clone())
                .unwrap_or_else(|| text.clone()),
            bullets,
            open_questions: Vec::new(),
            asked_of_you: Vec::new(),
            model: resolved.model,
            data_left_machine: !resolved.is_local,
            used_fallback,
        });
    }

    // Local extractive summary preserving strict message_id attribution (07 §8.1).
    let mut bullets = Vec::new();
    let mut open_questions = Vec::new();
    let mut asked_of_you = Vec::new();
    for msg in loaded.messages.iter().rev().take(6) {
        let clean = redact_sensitive_text(&msg.body);
        let first_line = clean
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("(empty body)");
        bullets.push(SummaryBullet {
            message_id: msg.message_id,
            text: format!(
                "{}: {}",
                msg.sender,
                first_line.chars().take(160).collect::<String>()
            ),
        });
        for line in clean.lines() {
            let trimmed = line.trim();
            if trimmed.ends_with('?') && open_questions.len() < 4 {
                open_questions.push(trimmed.to_string());
            }
            let lower = trimmed.to_ascii_lowercase();
            if (lower.contains("please ")
                || lower.contains("could you")
                || lower.contains("action"))
                && asked_of_you.len() < 4
            {
                asked_of_you.push(trimmed.to_string());
            }
        }
    }
    let gist = format!(
        "Thread \"{}\" across {} message(s).",
        loaded.primary_subject,
        loaded.messages.len()
    );
    let usage = Usage {
        input_tokens: ctx.estimated_tokens as u64,
        output_tokens: (bullets.len() * 20) as u64,
        ..Default::default()
    };
    let _ = record_usage(
        conn,
        now_utc,
        resolved.profile_id,
        FeatureId::Summarise,
        &resolved.model,
        &usage,
        true,
        "ok",
    );

    Ok(ThreadSummaryResult {
        gist,
        bullets,
        open_questions,
        asked_of_you,
        model: resolved.model,
        data_left_machine: false,
        used_fallback: false,
    })
}

pub fn draft_reply(
    conn: &Connection,
    message_id: i64,
    intent: &str,
    now_utc: i64,
) -> Result<DraftReplyResult, String> {
    let resolved = check_feature_policy(conn, FeatureId::DraftReply, now_utc)?;
    let loaded = load_thread_context(conn, message_id)?;
    let ctx = ContextBuilder::default().build(
        FeatureId::DraftReply,
        &ContextInput {
            feature: Some(FeatureId::DraftReply),
            profile: loaded.profile.clone(),
            selected_and_thread: loaded.messages.clone(),
            user_instruction: intent.to_string(),
            ..Default::default()
        },
        &[],
    );

    let subject = if loaded
        .primary_subject
        .to_ascii_lowercase()
        .starts_with("re:")
    {
        loaded.primary_subject.clone()
    } else {
        format!("Re: {}", loaded.primary_subject)
    };

    if let Some((text, usage, _)) = try_run_provider(&resolved, FeatureId::DraftReply, &ctx, 2048)?
    {
        let _ = record_usage(
            conn,
            now_utc,
            resolved.profile_id,
            FeatureId::DraftReply,
            &resolved.model,
            &usage,
            resolved.is_local,
            "ok",
        );
        return Ok(DraftReplyResult {
            subject,
            to: loaded.reply_recipients,
            body: text,
            model: resolved.model,
            data_left_machine: !resolved.is_local,
        });
    }

    let intent_note = if intent.trim().is_empty() {
        "Thanks for your message — I will review and follow up shortly."
    } else {
        intent.trim()
    };
    let greeting = loaded
        .reply_recipients
        .first()
        .map(|s| format!("Hi {s},"))
        .unwrap_or_else(|| "Hi,".into());
    let body = format!(
        "{greeting}\n\n{intent_note}\n\nBest,\n{}",
        loaded.profile.display_name
    );
    let usage = Usage {
        input_tokens: ctx.estimated_tokens as u64,
        output_tokens: (body.len() / 4).max(12) as u64,
        ..Default::default()
    };
    let _ = record_usage(
        conn,
        now_utc,
        resolved.profile_id,
        FeatureId::DraftReply,
        &resolved.model,
        &usage,
        true,
        "ok",
    );

    Ok(DraftReplyResult {
        subject,
        to: loaded.reply_recipients,
        body,
        model: resolved.model,
        data_left_machine: false,
    })
}

pub fn extract_items(
    conn: &Connection,
    message_id: i64,
    now_utc: i64,
) -> Result<ExtractResult, String> {
    let resolved = check_feature_policy(conn, FeatureId::Extract, now_utc)?;
    let loaded = load_thread_context(conn, message_id)?;
    let ctx = ContextBuilder::default().build(
        FeatureId::Extract,
        &ContextInput {
            feature: Some(FeatureId::Extract),
            profile: loaded.profile.clone(),
            selected_and_thread: loaded.messages.clone(),
            user_instruction: "Extract action items, dates, and commitments.".into(),
            ..Default::default()
        },
        &[],
    );

    let mut action_items = Vec::new();
    let mut dates = Vec::new();
    let mut commitments = Vec::new();
    for msg in &loaded.messages {
        let clean = redact_sensitive_text(&msg.body);
        for line in clean.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("todo")
                || lower.contains("action")
                || lower.contains("please ")
                || lower.contains("need to")
            {
                action_items.push(ExtractedActionItem {
                    text: trimmed.to_string(),
                    owner: None,
                    due: None,
                    message_id: msg.message_id,
                });
            }
            if lower.contains("i will") || lower.contains("i'll") || lower.contains("we will") {
                commitments.push(trimmed.to_string());
            }
            for raw_tok in trimmed.split_whitespace() {
                let tok = raw_tok.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
                if tok.len() == 10
                    && tok.as_bytes().get(4) == Some(&b'-')
                    && tok.as_bytes().get(7) == Some(&b'-')
                    && tok.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                    && tok.as_bytes()[5..7].iter().all(u8::is_ascii_digit)
                    && tok.as_bytes()[8..10].iter().all(u8::is_ascii_digit)
                    && !dates.contains(&tok.to_string())
                {
                    dates.push(tok.to_string());
                }
            }
        }
    }

    let usage = Usage {
        input_tokens: ctx.estimated_tokens as u64,
        output_tokens: ((action_items.len() + dates.len() + commitments.len()) * 15) as u64,
        ..Default::default()
    };
    let _ = record_usage(
        conn,
        now_utc,
        resolved.profile_id,
        FeatureId::Extract,
        &resolved.model,
        &usage,
        resolved.is_local,
        "ok",
    );

    Ok(ExtractResult {
        action_items,
        dates,
        commitments,
        model: resolved.model,
        data_left_machine: !resolved.is_local,
    })
}

/// Populate missing rows in `message_embeddings` using deterministic local embeddings (04 §6.4 / FR-7.5).
#[allow(dead_code)] // Unit-tested helper for local vector index backfill (04 §6.4).
pub fn index_missing_embeddings(
    conn: &Connection,
    limit: usize,
    now_utc: i64,
) -> Result<usize, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT m.id, COALESCE(m.subject, ''), COALESCE(m.fts_body, m.preview, '')
           FROM messages m
           LEFT JOIN message_embeddings e ON e.message_id = m.id
          WHERE e.message_id IS NULL
          ORDER BY m.date_received DESC
          LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count = 0usize;
    for (mid, sub, body) in rows {
        let vec = embed_text(&format!("{sub}\n{body}"));
        let blob = encode_embedding(&vec);
        conn.execute(
            "INSERT OR REPLACE INTO message_embeddings (message_id, model, dim, vector, updated_at)
             VALUES (?1, 'local-hash-128', ?2, ?3, ?4)",
            params![mid, EMBEDDING_DIM as i64, blob, now_utc],
        )?;
        count += 1;
    }
    Ok(count)
}

/// Hybrid lexical (FTS5) + semantic (local embedding cosine) search combined via RRF (FR-7.5).
/// Runs strictly read-only so it is safe on `ReaderPool` (`PRAGMA query_only = ON`) and in `local-only` mode.
pub fn semantic_search(
    conn: &Connection,
    query: &str,
    limit: usize,
) -> Result<Vec<SemanticSearchHit>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let lim = limit.clamp(1, 50);

    // 1. Lexical FTS5 results
    let lexical_rows = crate::search::page(conn, trimmed, 50, 0)
        .map(|p| p.page.rows)
        .unwrap_or_default();
    let lexical_ids: Vec<i64> = lexical_rows.iter().map(|r| r.id).collect();
    let lexical_set: HashSet<i64> = lexical_ids.iter().copied().collect();

    // 2. Semantic cosine similarity over stored embeddings + recent fallback rows
    let q_vec = embed_text(trimmed);
    let mut stored_stmt = conn
        .prepare(
            "SELECT m.id, COALESCE(m.subject, ''), COALESCE(m.sender_display, ''),
                    m.date_received, COALESCE(m.preview, m.fts_body, ''), e.vector
               FROM messages m
               LEFT JOIN message_embeddings e ON e.message_id = m.id
              ORDER BY m.date_received DESC
              LIMIT 500",
        )
        .map_err(|e| e.to_string())?;
    let mut meta: HashMap<i64, (String, String, i64, String)> = HashMap::new();
    let mut semantic_ranked: Vec<(i64, f32)> = Vec::new();
    for r in stored_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<Vec<u8>>>(5)?,
            ))
        })
        .map_err(|e| e.to_string())?
    {
        let (mid, sub, sender, date, body, blob_opt) = r.map_err(|e| e.to_string())?;
        let sim = if let Some(vec) = blob_opt.as_deref().and_then(decode_embedding) {
            cosine_similarity(&q_vec, &vec)
        } else {
            let doc_vec = embed_text(&format!("{sub}\n{body}"));
            cosine_similarity(&q_vec, &doc_vec)
        };
        let snippet: String = body.chars().take(180).collect();
        meta.insert(mid, (sub, sender, date, snippet));
        if sim > 0.05 {
            semantic_ranked.push((mid, sim));
        }
    }
    semantic_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let semantic_set: HashSet<i64> = semantic_ranked.iter().take(50).map(|x| x.0).collect();

    // 3. RRF Fusion (k = 60.0)
    let fused = rrf_fuse(&lexical_ids, &semantic_ranked, 60.0, lim);
    let mut out = Vec::with_capacity(fused.len());
    for (mid, score) in fused {
        if let Some((subject, sender, date_received, snippet)) = meta.get(&mid) {
            out.push(SemanticSearchHit {
                message_id: mid,
                subject: subject.clone(),
                sender: sender.clone(),
                date_received: *date_received,
                snippet: redact_sensitive_text(snippet),
                score,
                matched_lexical: lexical_set.contains(&mid),
                matched_semantic: semantic_set.contains(&mid),
            });
        }
    }
    Ok(out)
}

pub fn list_mcp_servers(conn: &Connection) -> Result<Vec<McpServerDto>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, name, transport, config, enabled, state, last_error
           FROM mcp_servers
          ORDER BY name ASC, id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(McpServerDto {
                id: r.get(0)?,
                name: r.get(1)?,
                transport: r.get(2)?,
                config_json: r.get(3)?,
                enabled: r.get::<_, i64>(4)? != 0,
                state: r.get(5)?,
                last_error: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn save_mcp_server(conn: &Connection, input: McpServerInput) -> Result<i64, String> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err("MCP server name is required".into());
    }
    if !matches!(input.transport.as_str(), "stdio" | "http") {
        return Err("MCP transport must be stdio or http".into());
    }
    let cfg: serde_json::Value = serde_json::from_str(&input.config_json)
        .map_err(|e| format!("invalid MCP config JSON: {e}"))?;
    if let Some(env_obj) = cfg.get("env").and_then(|v| v.as_object()) {
        let mut map = BTreeMap::new();
        for (k, v) in env_obj {
            map.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
        }
        validate_env_no_inline_secrets(&map)?;
    }

    if let Some(existing_id) = input.id {
        let changed = conn
            .execute(
                "UPDATE mcp_servers SET name = ?2, transport = ?3, config = ?4, enabled = ?5 WHERE id = ?1",
                params![
                    existing_id,
                    name,
                    input.transport,
                    input.config_json,
                    if input.enabled { 1i64 } else { 0i64 }
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err("MCP server not found".into());
        }
        Ok(existing_id)
    } else {
        conn.execute(
            "INSERT INTO mcp_servers (name, transport, config, enabled, state)
             VALUES (?1, ?2, ?3, ?4, 'stopped')",
            params![
                name,
                input.transport,
                input.config_json,
                if input.enabled { 1i64 } else { 0i64 }
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(conn.last_insert_rowid())
    }
}

pub fn delete_mcp_server(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM mcp_servers WHERE id = ?1", [id])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lm_store::Store;

    fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        (dir, store)
    }

    fn seed_message(conn: &Connection, now: i64) {
        conn.execute(
            "INSERT INTO accounts (id, uuid, display_name, email, kind, protocol_config, secret_handle, sync_policy, enabled, state, created_at, updated_at)
             VALUES (1, 'acc-1', 'Lucas', 'lucas@example.test', 'imap', '{}', 'sec-1', '{}', 1, '{}', ?1, ?1)",
            [now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, base_subject, message_count, unread_count, has_flagged, participants, last_date)
             VALUES (10, 'Invoice Q3', 1, 1, 0, '[]', ?1)",
            [now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (id, account_id, thread_id, subject, base_subject, sender_addr, sender_display, date_received, body_state, preview, fts_body, created_at, updated_at)
             VALUES (100, 1, 10, 'Invoice Q3', 'Invoice Q3', 'billing@vendor.test', 'Vendor Billing', ?1, 'full', 'Please review the Q3 invoice by 2026-09-30. Can you approve?', 'Please review the Q3 invoice by 2026-09-30. Can you approve?', ?1, ?1)",
            [now],
        )
        .unwrap();
    }

    #[test]
    fn ai_is_disabled_by_default_and_refuses_when_off() {
        let (_d, store) = test_store();
        let conn = store.conn();
        seed_message(conn, 1_750_000_000);

        let settings = get_ai_settings(conn).unwrap();
        assert!(!settings.enabled, "AI must default to off (FR-7.2)");

        save_ai_settings(
            conn,
            AiSettings {
                enabled: false,
                egress_mode: "configured".into(),
                monthly_cap_micros: None,
                features: AiFeatureFlags {
                    summarise: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();

        let err =
            summarise_thread(conn, 100, 1_750_000_000).expect_err("must refuse when disabled");
        assert!(
            err.contains("disabled"),
            "AI disabled refusal must say so: {err}"
        );
    }

    #[test]
    fn local_only_egress_blocks_hosted_profiles_and_allows_local() {
        let (_d, store) = test_store();
        let conn = store.conn();
        let now = 1_750_000_000;
        seed_message(conn, now);

        save_ai_settings(
            conn,
            AiSettings {
                enabled: true,
                egress_mode: "local-only".into(),
                monthly_cap_micros: None,
                features: AiFeatureFlags {
                    summarise: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
        save_provider_profile(
            conn,
            ProviderProfileInput {
                id: None,
                name: "hosted".into(),
                kind: "anthropic".into(),
                model: "claude-opus-5".into(),
                base_url: None,
                secret_handle: Some("anthropic:default".into()),
                is_default: true,
            },
        )
        .unwrap();

        let err = check_feature_policy(conn, FeatureId::Summarise, now)
            .expect_err("local-only gate must refuse hosted profile");
        assert!(
            err.contains("local-only"),
            "local-only refusal must name egress mode: {err}"
        );
    }

    #[test]
    fn monthly_budget_cap_blocks_hosted_requests_pre_flight() {
        let (_d, store) = test_store();
        let conn = store.conn();
        let now = 1_750_000_000;
        seed_message(conn, now);

        let pid = save_provider_profile(
            conn,
            ProviderProfileInput {
                id: None,
                name: "hosted".into(),
                kind: "anthropic".into(),
                model: "claude-opus-5".into(),
                base_url: None,
                secret_handle: Some("anthropic:default".into()),
                is_default: true,
            },
        )
        .unwrap();
        save_ai_settings(
            conn,
            AiSettings {
                enabled: true,
                egress_mode: "configured".into(),
                monthly_cap_micros: Some(500_000),
                features: AiFeatureFlags {
                    summarise: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
        conn.execute(
            "INSERT INTO llm_usage (ts, profile_id, feature, model, input_tokens, output_tokens, cost_micros, outcome)
             VALUES (?1, ?2, 'summarise', 'claude-opus-5', 1000, 500, 500_000, 'ok')",
            params![now - 60, pid],
        )
        .unwrap();

        let err = check_feature_policy(conn, FeatureId::Summarise, now)
            .expect_err("exceeded budget cap must block pre-request");
        assert!(
            err.contains("budget cap"),
            "budget refusal must name cap: {err}"
        );
    }

    #[test]
    fn mcp_server_config_refuses_inline_secrets_and_accepts_handles() {
        let (_d, store) = test_store();
        let conn = store.conn();

        let err =
            save_mcp_server(
                conn,
                McpServerInput {
                    id: None,
                    name: "github".into(),
                    transport: "stdio".into(),
                    config_json:
                        r#"{"command":"npx","args":[],"env":{"GITHUB_TOKEN":"ghp_inline_leak"}}"#
                            .into(),
                    enabled: true,
                },
            )
            .expect_err("inline secret must be refused");
        assert!(
            err.contains("@secret:"),
            "MCP config refusal must require @secret handle: {err}"
        );

        let id = save_mcp_server(
            conn,
            McpServerInput {
                id: None,
                name: "github".into(),
                transport: "stdio".into(),
                config_json:
                    r#"{"command":"npx","args":[],"env":{"GITHUB_TOKEN":"@secret:github-mcp"}}"#
                        .into(),
                enabled: true,
            },
        )
        .unwrap();
        assert_eq!(list_mcp_servers(conn).unwrap().len(), 1);
        delete_mcp_server(conn, id).unwrap();
        assert!(list_mcp_servers(conn).unwrap().is_empty());
    }

    #[test]
    fn summarise_draft_extract_and_hybrid_semantic_search_end_to_end() {
        let (_d, store) = test_store();
        let conn = store.conn();
        let now = 1_750_000_000;
        seed_message(conn, now);

        save_ai_settings(
            conn,
            AiSettings {
                enabled: true,
                egress_mode: "local-only".into(),
                monthly_cap_micros: None,
                features: AiFeatureFlags {
                    summarise: true,
                    draft_reply: true,
                    extract: true,
                    semantic_find: true,
                    nl_fallback: false,
                    ..Default::default()
                },
            },
        )
        .unwrap();

        let sum = summarise_thread(conn, 100, now).unwrap();
        assert!(!sum.data_left_machine);
        assert_eq!(sum.bullets[0].message_id, 100);
        assert_eq!(sum.open_questions.len(), 1);

        let draft = draft_reply(conn, 100, "Approved for payment", now).unwrap();
        assert_eq!(draft.subject, "Re: Invoice Q3");
        assert!(draft.body.contains("Approved for payment"));

        let ext = extract_items(conn, 100, now).unwrap();
        assert_eq!(ext.action_items[0].message_id, 100);
        assert_eq!(ext.dates, vec!["2026-09-30"]);

        let usage = get_usage_summary(conn, now).unwrap();
        assert_eq!(usage.request_count, 3);

        assert_eq!(index_missing_embeddings(conn, 10, now).unwrap(), 1);
        let hits = semantic_search(conn, "invoice payment review", 5).unwrap();
        assert_eq!(hits[0].message_id, 100);
        assert!(hits[0].matched_semantic);
    }
}
