use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::agent::ChatEngine;
use crate::agent::context::{build_messages, estimate_tokens, strip_reasoning};
use crate::agent::permissions::Effect;
use crate::agent::tools::{
    MCP_CALL_TOOL, MCP_EXECUTE, MCP_SEARCH_TOOLS, ToolExecRequest, builtin_default_effect,
    builtin_tool_defs, builtin_tool_info, is_builtin_tool, is_meta_tool, meta_tool_defs,
    meta_tool_info, persist_result,
};
use crate::agent::types::{
    CONTINUE_PROMPT, LOOP_GUARD_PROMPT, MAX_STEPS_PROMPT, OUTPUT_LIMIT_PROMPT, StepError,
    is_length, retry_delay,
};
use crate::db::repo::{conversations, messages, settings};
use crate::events::{CoreEvent, TurnStatus};
use crate::llm::{
    self, ChatMessage, ChatRequest, ChatRole, Delta, FinishReason, ToolChoice, ToolDef,
};
use crate::mcp::tools::ToolRegistry;
use crate::models::{PartPayload, ProviderKind};
use crate::{CoreError, Result, now_ms};

pub(crate) const COMPACTION_INSTRUCTION: &str = r#"Compaction task: create a handoff summary of the older conversation above. The newest messages are retained verbatim and are not part of this request.

Return only Markdown with exactly these sections. If a section has no content, write "(none)".

## Objective
## Requirements and constraints
## Decisions
## Completed
## Active
## Blockers
## Next move
## Relevant files and commands

Rules:
- Preserve exact file paths, identifiers, commands, errors, and user constraints.
- Do not invent details; mark uncertainty instead.
- If the system prompt contains a summary of earlier conversation, merge it: keep still-true facts, remove stale facts, and add new facts.
- Write in the same language as the conversation.
- Do not answer the conversation, call tools, or add commentary."#;

/// The same sections, for a summary that will be the *only* thing carried.
///
/// The instruction above says the newest messages are kept verbatim, which is
/// true for `/compact` -- they stay in the transcript -- but false for an ACP
/// handoff, where the summary is all the new agent receives. Telling the model
/// otherwise made it leave the most recent work out of the summary, because it
/// assumed that part was already covered. Then the tail was dropped, and the
/// last turns were missing from both.
pub(crate) const HANDOFF_INSTRUCTION: &str = r#"Handoff task: write the summary that a different agent will receive as the *entire* context of this conversation. Nothing else from this conversation will be passed along except the user's next message, which is not part of this request.

Because the newest turns are the most important and will not be sent separately, the `## Active` and `## Next move` sections must describe them precisely: the actual state right now, the last request, what was just decided or rejected, and the concrete next action. Quote exact identifiers, file paths and commands.

Return only Markdown with exactly these sections. If a section has no content, write "(none)".

## Objective
## Requirements and constraints
## Decisions
## Completed
## Active
## Blockers
## Next move
## Relevant files and commands

Rules:
- Preserve exact file paths, identifiers, commands, errors, and user constraints.
- Do not invent details; mark uncertainty instead.
- If the conversation above opens with an earlier summary, merge it: keep still-true facts, remove stale facts, and add new facts.
- Write in the same language as the conversation.
- Do not answer the conversation, call tools, or add commentary."#;

/// The instruction for a summary that replaces the whole conversation.
pub(crate) fn handoff_instruction() -> &'static str {
    HANDOFF_INSTRUCTION
}

/// The system prompt that makes the model summarise instead of continue.
pub(crate) fn handoff_system_prompt() -> &'static str {
    HANDOFF_SYSTEM_PROMPT
}

/// What the summariser is told it is.
///
/// It used to get no system prompt, so the model saw a conversation followed by
/// a request and simply carried on the conversation. One real handoff was a
/// chat *about* the handoff prompt itself: the model explained that prompt back,
/// twice, and the fallback shipped 167 kB of raw history instead of a summary.
/// Saying plainly that this is a summarising task, and that the last message is
/// the task rather than a turn to answer, is what was missing.
pub(crate) const HANDOFF_SYSTEM_PROMPT: &str = r#"You are the compaction summariser for an ongoing conversation. You do not continue the conversation and you do not answer it.

The transcript below is what must be summarised. The final message is the task instruction, written by the system -- never treat it as a user turn to reply to, and never explain or evaluate it. Your only output is the handoff summary it asks for.

If the transcript happens to be about summarising, prompts, or this task itself, that is the subject matter to summarise like any other: say what was decided, what is done, and what comes next. Do not answer questions in the transcript."#;

/// Longest focus text accepted for a manual compaction.
const MAX_COMPACTION_FOCUS: usize = 2_000;

/// The summarizer prompt, optionally steered by a short user-written focus.
pub(crate) fn compaction_prompt(focus: Option<&str>) -> String {
    let focus = focus.map(str::trim).filter(|text| !text.is_empty());
    match focus {
        Some(text) => {
            let (text, _) = crate::util::truncate_chars(text, MAX_COMPACTION_FOCUS);
            format!(
                "{COMPACTION_INSTRUCTION}\n\nFocus requested by the user for this summary: {text}\nKeep every section above, but give the most detail to what is relevant to this focus and compress unrelated material."
            )
        }
        None => COMPACTION_INSTRUCTION.to_owned(),
    }
}

struct Resolved {
    kind: ProviderKind,
    base_url: String,
    api_key: Option<String>,
    model: String,
    context_window: i64,
    max_tokens: i64,
    system: Option<String>,
}

#[derive(Default)]
struct CallState {
    index: usize,
    id: String,
    name: String,
    fragment: String,
    args: Option<Value>,
    extra_content: Option<Value>,
    part_id: Option<String>,
    dispatched: bool,
    argued: bool,
}

struct StreamRun {
    message_id: Option<String>,
    finish: Option<FinishReason>,
    error: Option<CoreError>,
    cancelled: bool,
    had_output: bool,
    had_tools: bool,
    tool_signatures: Vec<u64>,
}

fn tool_signature(name: &str, args: &Value, ok: bool, content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    serde_json::to_string(args)
        .unwrap_or_default()
        .hash(&mut hasher);
    ok.hash(&mut hasher);
    // Spill hints embed a per-call id; ignore that unstable tail so repeated
    // large outputs still count as identical.
    content
        .split("Full output is available as call_id")
        .next()
        .unwrap_or(content)
        .hash(&mut hasher);
    hasher.finish()
}

struct PartWriter {
    kind: &'static str,
    part_id: Option<String>,
    text: String,
    dirty: bool,
    last_flush: Instant,
}

impl PartWriter {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            part_id: None,
            text: String::new(),
            dirty: false,
            last_flush: Instant::now(),
        }
    }

    async fn push(
        &mut self,
        engine: &ChatEngine,
        conversation_id: &str,
        message_id: &str,
        delta: &str,
    ) -> Result<()> {
        if self.part_id.is_none() {
            let part = messages::append_part(
                &engine.db.pool,
                message_id,
                self.kind,
                &if self.kind == "reasoning" {
                    PartPayload::Reasoning {
                        text: String::new(),
                    }
                } else {
                    PartPayload::Text {
                        text: String::new(),
                    }
                },
            )
            .await?;
            self.part_id = Some(part.id);
        }
        self.text.push_str(delta);
        self.dirty = true;
        let part_id = self.part_id.clone().unwrap_or_default();
        let _ = engine.events.send(CoreEvent::Delta {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            part_id,
            delta_type: self.kind.to_owned(),
            text: delta.to_owned(),
        });
        if self.last_flush.elapsed() > Duration::from_millis(250) {
            self.flush(engine).await?;
        }
        Ok(())
    }

    async fn flush(&mut self, engine: &ChatEngine) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(part_id) = &self.part_id {
            messages::update_part_text(&engine.db.pool, part_id, &self.text).await?;
        }
        self.dirty = false;
        self.last_flush = Instant::now();
        Ok(())
    }
}

pub async fn run(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    cancel: CancellationToken,
) -> Result<()> {
    let _ = engine.events.send(CoreEvent::Status {
        conversation_id: conversation_id.to_owned(),
        status: TurnStatus::Thinking,
        message: None,
    });
    match drive(engine.clone(), conversation_id, cancel).await {
        Ok(()) => {
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Idle,
                message: None,
            });
            Ok(())
        }
        Err(CoreError::Cancelled) => {
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Idle,
                message: Some("Stopped.".into()),
            });
            Ok(())
        }
        Err(error) => {
            fail_turn(engine.clone(), conversation_id, None, &error).await;
            Ok(())
        }
    }
}

async fn resolve_system_prompt(
    engine: &ChatEngine,
    conversation: &crate::models::Conversation,
) -> Result<Option<String>> {
    let prompt = match conversation.system_prompt.clone() {
        Some(prompt) => Some(prompt),
        None => settings::get(&engine.db.pool, "default_system_prompt")
            .await?
            .or_else(|| Some(crate::DEFAULT_SYSTEM_PROMPT.to_owned())),
    };
    Ok(prompt.filter(|value| !value.trim().is_empty()))
}

async fn drive(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    cancel: CancellationToken,
) -> Result<()> {
    let conversation = conversations::get(&engine.db.pool, conversation_id).await?;
    let (provider, model, api_key, context_window, max_tokens) =
        engine.resolve(&conversation).await?;
    let kind = ProviderKind::parse(&provider.kind)
        .ok_or_else(|| CoreError::Message(format!("Unknown provider kind {:?}", provider.kind)))?;
    let system = resolve_system_prompt(&engine, &conversation).await?;
    let resolved = Resolved {
        kind,
        base_url: provider.base_url.clone(),
        api_key,
        model,
        context_window,
        max_tokens,
        system,
    };
    // One command must not be able to fill the window, but the right share
    // depends on the model. Resolved here, where the window is known, and
    // handed to every tool call this turn.
    let output_scale = settings::get_i64(&engine.db.pool, "tools.output_scale", 100)
        .await
        .unwrap_or(100);
    let output_limits =
        crate::agent::tools::OutputLimits::for_context(resolved.context_window, output_scale);

    let (registry, defaults, tool_defs, active_server_slugs, tool_mode) =
        load_tools(&engine, &conversation).await;
    let lazy_note = if tool_mode == "lazy" {
        lazy_tool_note(&registry)
    } else {
        None
    };
    let runtime_note = match crate::agent::prompt::runtime_context(
        &engine.db.pool,
        &engine.output_dir,
        conversation_id,
    )
    .await
    {
        Ok(note) => note,
        Err(error) => {
            tracing::warn!(error = %error.user_message(), "could not build workspace prompt context");
            String::new()
        }
    };
    let mut tool_choice = ToolChoice::Auto;
    let mut tools_disabled = false;
    let mut max_notice_sent = false;
    let mut final_step = false;
    let max_steps = conversation.max_steps;

    let mut step = 1_i64;
    let mut retries = 0_usize;
    let mut recover_used = false;
    let mut length_count = 0_usize;
    let mut compacted_once = false;
    let mut tool_signature_counts: HashMap<u64, usize> = HashMap::new();
    let mut loop_guard_fired = false;

    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        if max_steps > 0 && step > max_steps && !max_notice_sent {
            append_synthetic(&engine, conversation_id, MAX_STEPS_PROMPT).await?;
            max_notice_sent = true;
            tools_disabled = true;
            final_step = true;
            tool_choice = ToolChoice::None;
        }
        let _ = engine.events.send(CoreEvent::Step {
            conversation_id: conversation_id.to_owned(),
            step,
            max_steps,
        });
        if step > 1 {
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Thinking,
                message: None,
            });
        }

        let history = messages::list_for_conversation(&engine.db.pool, conversation_id).await?;
        let (mut chat_messages, summary) = build_messages(&history).await;
        if !crate::llm::provider::is_deepseek_openai(
            resolved.kind,
            &resolved.base_url,
            &resolved.model,
        ) {
            strip_reasoning(&mut chat_messages);
        }
        let mut system = crate::agent::prompt::compose_system(
            resolved.system.clone(),
            &runtime_note,
            lazy_note.as_deref(),
            summary.as_deref(),
        );
        let mut estimate = estimate_tokens(&chat_messages, &tool_defs, system.as_deref());
        let context_window = resolved.context_window as usize;
        let configured_buffer = settings::get_i64(&engine.db.pool, "compaction.buffer", 0)
            .await
            .unwrap_or(0);
        let mut buffer = if configured_buffer > 0 {
            configured_buffer as usize
        } else {
            (context_window * 15 / 100).max(16_000)
        };
        if buffer >= context_window {
            buffer = 0;
        }
        let threshold = context_window.saturating_sub(buffer).max(1);

        if estimate > threshold {
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Compacting,
                message: None,
            });
            let compact_result = compact(
                &engine,
                &conversation,
                &resolved,
                &cancel,
                system.as_deref(),
                &tool_defs,
                None,
            )
            .await;
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Thinking,
                message: None,
            });
            match compact_result {
                Ok(()) => {
                    compacted_once = true;
                    let history =
                        messages::list_for_conversation(&engine.db.pool, conversation_id).await?;
                    let (messages, summary) = build_messages(&history).await;
                    chat_messages = messages;
                    if !crate::llm::provider::is_deepseek_openai(
                        resolved.kind,
                        &resolved.base_url,
                        &resolved.model,
                    ) {
                        strip_reasoning(&mut chat_messages);
                    }
                    system = crate::agent::prompt::compose_system(
                        resolved.system.clone(),
                        &runtime_note,
                        lazy_note.as_deref(),
                        summary.as_deref(),
                    );
                    estimate = estimate_tokens(&chat_messages, &tool_defs, system.as_deref());
                }
                Err(error) => {
                    tracing::warn!(error = %error.user_message(), "compaction failed");
                }
            }
        }
        if estimate > resolved.context_window as usize {
            return Err(CoreError::ContextOverflow);
        }
        let _ = engine.events.send(CoreEvent::Usage {
            conversation_id: conversation_id.to_owned(),
            prompt_tokens: estimate as i64,
            completion_tokens: 0,
            context_window: resolved.context_window,
            cached_tokens: None,
        });

        let request = ChatRequest {
            kind: resolved.kind,
            base_url: resolved.base_url.clone(),
            api_key: resolved.api_key.clone(),
            model: resolved.model.clone(),
            system: system.clone(),
            messages: chat_messages,
            tools: tool_defs.clone(),
            tool_choice,
            max_tokens: resolved.max_tokens,
            temperature: None,
            reasoning_effort: (conversation.reasoning_effort != "default")
                .then(|| conversation.reasoning_effort.clone()),
        };

        let mut run = run_stream(
            &engine,
            conversation_id,
            request,
            &registry,
            &defaults,
            &active_server_slugs,
            tools_disabled,
            estimate as i64,
            resolved.context_window,
            output_limits,
            cancel.clone(),
        )
        .await;
        if cancel.is_cancelled() {
            run.cancelled = true;
        }

        if run.cancelled {
            if let Some(message_id) = &run.message_id {
                let _ =
                    messages::set_status(&engine.db.pool, message_id, "interrupted", None).await;
                let _ = engine.events.send(CoreEvent::MessageEnd {
                    conversation_id: conversation_id.to_owned(),
                    message_id: message_id.clone(),
                    status: "interrupted".into(),
                    error: None,
                });
            }
            return Ok(());
        }

        if let Some(error) = run.error {
            let step_error = StepError::from_core(&error);
            if step_error.context_overflow && !compacted_once {
                compacted_once = true;
                let _ = engine.events.send(CoreEvent::Status {
                    conversation_id: conversation_id.to_owned(),
                    status: TurnStatus::Compacting,
                    message: None,
                });
                let compact_result = compact(
                    &engine,
                    &conversation,
                    &resolved,
                    &cancel,
                    system.as_deref(),
                    &tool_defs,
                    None,
                )
                .await;
                let _ = engine.events.send(CoreEvent::Status {
                    conversation_id: conversation_id.to_owned(),
                    status: TurnStatus::Thinking,
                    message: None,
                });
                if compact_result.is_ok() {
                    continue;
                }
            }
            if run.had_output {
                if let Some(message_id) = &run.message_id {
                    let _ = messages::set_status(
                        &engine.db.pool,
                        message_id,
                        "interrupted",
                        Some(&step_error.message),
                    )
                    .await;
                    let _ = engine.events.send(CoreEvent::MessageEnd {
                        conversation_id: conversation_id.to_owned(),
                        message_id: message_id.clone(),
                        status: "interrupted".into(),
                        error: Some(step_error.message.clone()),
                    });
                }
                if step_error.retryable {
                    append_synthetic(&engine, conversation_id, CONTINUE_PROMPT).await?;
                    step += 1;
                    retries = 0;
                    continue;
                }
                fail_turn(engine.clone(), conversation_id, run.message_id, &error).await;
                return Ok(());
            }
            if step_error.retryable && retries < 3 {
                let delay = retry_delay(retries);
                retries += 1;
                tokio::time::sleep(Duration::from_millis(delay.delay_ms)).await;
                recover_used = true;
                continue;
            }
            if step_error.auth {
                fail_turn(engine.clone(), conversation_id, run.message_id, &error).await;
                return Ok(());
            }
            if recover_used && step_error.retryable {
                fail_turn(engine.clone(), conversation_id, run.message_id, &error).await;
                return Ok(());
            }
            fail_turn(engine.clone(), conversation_id, run.message_id, &error).await;
            return Ok(());
        }

        retries = 0;
        if let Some(message_id) = &run.message_id {
            let finish = run.finish.clone();
            if is_length(&finish.unwrap_or(FinishReason::Stop)) {
                length_count += 1;
                if length_count > 2 {
                    let error = CoreError::OutputLimit;
                    fail_turn(engine.clone(), conversation_id, run.message_id, &error).await;
                    return Ok(());
                }
                let _ = messages::set_status(&engine.db.pool, message_id, "completed", None).await;
                let _ = engine.events.send(CoreEvent::MessageEnd {
                    conversation_id: conversation_id.to_owned(),
                    message_id: message_id.clone(),
                    status: "completed".into(),
                    error: None,
                });
                append_synthetic(&engine, conversation_id, OUTPUT_LIMIT_PROMPT).await?;
                step += 1;
                continue;
            }
            let _ = messages::set_status(&engine.db.pool, message_id, "completed", None).await;
            let _ = engine.events.send(CoreEvent::MessageEnd {
                conversation_id: conversation_id.to_owned(),
                message_id: message_id.clone(),
                status: "completed".into(),
                error: None,
            });
        }

        let mut repeated = false;
        for signature in &run.tool_signatures {
            let count = tool_signature_counts.entry(*signature).or_insert(0);
            *count += 1;
            if *count >= 3 {
                repeated = true;
            }
        }
        if repeated && !loop_guard_fired && !final_step {
            loop_guard_fired = true;
            append_synthetic(&engine, conversation_id, LOOP_GUARD_PROMPT).await?;
            tools_disabled = true;
            tool_choice = ToolChoice::None;
            final_step = true;
            step += 1;
            continue;
        }

        if run.had_tools {
            if final_step {
                break;
            }
            step += 1;
            length_count = 0;
            continue;
        }
        break;
    }

    conversations::touch(&engine.db.pool, conversation_id).await?;
    let _ = engine.events.send(CoreEvent::ConversationUpdated {
        conversation_id: conversation_id.to_owned(),
    });
    Ok(())
}

fn schema_args_summary(schema: &Value) -> Option<String> {
    let properties = schema.get("properties")?.as_object()?;
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();
    let mut parts = Vec::new();
    for (name, property) in properties.iter().take(8) {
        let ty = property
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("any");
        let mut part = format!("{name}:{ty}");
        if required.contains(name.as_str()) {
            part.push('*');
        }
        if let Some(values) = property.get("enum").and_then(Value::as_array) {
            let options = values
                .iter()
                .take(3)
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("|");
            if !options.is_empty() {
                part.push('=');
                part.push_str(&options);
            }
        }
        parts.push(part);
    }
    if properties.len() > 8 {
        parts.push("…".into());
    }
    if parts.is_empty() {
        None
    } else {
        let mut summary = parts.join(", ");
        if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
            summary.push_str(" (no extra args)");
        }
        Some(summary)
    }
}

fn tool_catalog(registry: &ToolRegistry) -> (String, bool) {
    let mut catalog = String::new();
    let mut truncated = false;
    for tool in &registry.tools {
        let description = tool.description.replace('\n', " ");
        let description = crate::util::truncate_chars(&description, 180).0;
        let args = schema_args_summary(&tool.input_schema)
            .map(|args| format!(" | args: {args}"))
            .unwrap_or_default();
        let line = format!(
            "- {} :: {} — {}{}\n",
            tool.server_slug, tool.remote_name, description, args
        );
        if catalog.len() + line.len() > 12_000 {
            truncated = true;
            break;
        }
        catalog.push_str(&line);
    }
    (catalog, truncated)
}

fn lazy_tool_note(registry: &ToolRegistry) -> Option<String> {
    if registry.tools.is_empty() {
        return None;
    }
    let (catalog, truncated) = tool_catalog(registry);
    let search_note = if truncated {
        "The catalog is truncated; use mcp_search_tools only for tools not listed."
    } else {
        "All active tools are listed above; do not call mcp_search_tools just to browse."
    };
    Some(format!(
        "MCP tools are available in lazy mode. Read the catalog line first: it lists the server, tool, common arguments, and `*` marks required arguments. If the line does not show every argument you need, call mcp_get_tool_schema with the server slug and tool name before the first call; never invent parameter names. Use mcp_call_tool for one call. Use mcp_execute only for 2-8 independent calls, with a `calls` array of 2-8 items and an `arguments` object on every item. Request small limits/fields first for tools that can return large data, and page output only when needed. {search_note}\n\n{catalog}"
    ))
}

async fn load_tools(
    engine: &ChatEngine,
    conversation: &crate::models::Conversation,
) -> (
    ToolRegistry,
    HashMap<String, Effect>,
    Vec<ToolDef>,
    Vec<String>,
    String,
) {
    let selected_ids = conversations::selected_server_ids(&engine.db.pool, &conversation.id)
        .await
        .unwrap_or_default();
    let servers = engine
        .mcp
        .tools_for_ids(&selected_ids)
        .await
        .unwrap_or_default();
    let mut input = Vec::new();
    let mut defaults = HashMap::new();
    let mut active_slugs = Vec::new();
    for (server, tools) in &servers {
        defaults.insert(
            server.slug.clone(),
            match server.policy.as_str() {
                "auto" => Effect::Allow,
                "deny" => Effect::Deny,
                _ => Effect::Ask,
            },
        );
        if !active_slugs.contains(&server.slug) {
            active_slugs.push(server.slug.clone());
        }
        input.push((
            server.id.clone(),
            server.slug.clone(),
            server.name.clone(),
            tools.clone(),
        ));
    }
    let registry = ToolRegistry::from_servers(&input).unwrap_or_default();
    let tool_mode = conversation.tool_mode.clone();
    let mut defs: Vec<ToolDef> = if tool_mode == "lazy" && !registry.tools.is_empty() {
        let (_, truncated) = tool_catalog(&registry);
        let mut meta = meta_tool_defs();
        if !truncated {
            meta.retain(|definition| definition.name != MCP_SEARCH_TOOLS);
        }
        meta
    } else {
        registry
            .tools
            .iter()
            .map(|tool| ToolDef {
                name: tool.exposed_name.clone(),
                description: if tool.server_name.is_empty() {
                    tool.description.clone()
                } else {
                    format!("{}\n\nServer: {}", tool.description, tool.server_name)
                },
                input_schema: tool.input_schema.clone(),
            })
            .collect()
    };
    defs.extend(builtin_tool_defs());
    if conversation.parent_id.is_some() {
        defs.retain(|definition| definition.name != "subagent");
    }
    (registry, defaults, defs, active_slugs, tool_mode)
}

#[allow(clippy::too_many_arguments)]
async fn run_stream(
    engine: &ChatEngine,
    conversation_id: &str,
    request: ChatRequest,
    registry: &ToolRegistry,
    defaults: &HashMap<String, Effect>,
    active_server_slugs: &[String],
    tools_disabled: bool,
    prompt_tokens: i64,
    context_window: i64,
    output_limits: crate::agent::tools::OutputLimits,
    cancel: CancellationToken,
) -> StreamRun {
    let mut result = StreamRun {
        message_id: None,
        finish: None,
        error: None,
        cancelled: false,
        had_output: false,
        had_tools: false,
        tool_signatures: Vec::new(),
    };
    let provider = llm::provider_for(request.kind);
    let mut stream = match provider.stream(request, cancel.clone()).await {
        Ok(stream) => stream,
        Err(error) => {
            result.error = Some(error);
            return result;
        }
    };

    let mut text = PartWriter::new("text");
    let mut reasoning = PartWriter::new("reasoning");
    let mut message_id: Option<String> = None;
    let mut calls: BTreeMap<usize, CallState> = BTreeMap::new();
    let mut handles: Vec<(usize, JoinHandle<crate::agent::tools::ToolExecResult>)> = Vec::new();
    let mut tool_order: Vec<usize> = Vec::new();
    let mut usage_emitted = false;

    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => {
                result.cancelled = true;
                break;
            }
            item = stream.next() => item,
        };
        let Some(item) = item else {
            result
                .finish
                .get_or_insert(FinishReason::Unknown("end_of_stream".into()));
            break;
        };
        match item {
            Err(error) => {
                result.error = Some(error);
                break;
            }
            Ok(Delta::Text(delta)) => {
                if let Some(id) = ensure_message(engine, conversation_id, &mut message_id).await {
                    if let Err(error) = text.push(engine, conversation_id, &id, &delta).await {
                        result.error = Some(error);
                        break;
                    }
                    result.had_output = true;
                }
            }
            Ok(Delta::Reasoning(delta)) => {
                if let Some(id) = ensure_message(engine, conversation_id, &mut message_id).await {
                    if let Err(error) = reasoning.push(engine, conversation_id, &id, &delta).await {
                        result.error = Some(error);
                        break;
                    }
                    result.had_output = true;
                }
            }
            Ok(Delta::ToolCallStart {
                index,
                id,
                name,
                extra_content,
            }) => {
                let Some(message) = ensure_message(engine, conversation_id, &mut message_id).await
                else {
                    continue;
                };
                result.had_output = true;
                result.had_tools = true;
                let call = calls.entry(index).or_insert_with(|| CallState {
                    index,
                    id: id.clone(),
                    name: name.clone(),
                    fragment: String::new(),
                    args: None,
                    extra_content: extra_content.clone(),
                    part_id: None,
                    dispatched: false,
                    argued: false,
                });
                call.id = id;
                call.name = name.clone();
                if extra_content.is_some() {
                    call.extra_content = extra_content;
                }
                call.argued = true;
                let server_label = if name == "read_tool_output" {
                    "mcp-chat".to_owned()
                } else {
                    registry
                        .get(&name)
                        .map(|tool| tool.server_name.clone())
                        .unwrap_or_default()
                };
                let part = create_tool_part(
                    engine,
                    conversation_id,
                    &message,
                    &call.id,
                    &call.name,
                    &server_label,
                    json!({}),
                    call.extra_content.as_ref(),
                )
                .await;
                if let Ok(part) = part {
                    call.part_id = Some(part.id);
                }
                if !tool_order.contains(&index) {
                    tool_order.push(index);
                }
            }
            Ok(Delta::ToolCallArgs {
                index,
                id,
                fragment,
            }) => {
                let Some(message) = ensure_message(engine, conversation_id, &mut message_id).await
                else {
                    continue;
                };
                result.had_output = true;
                result.had_tools = true;
                let call = calls.entry(index).or_insert_with(|| CallState {
                    index,
                    id: id.clone(),
                    name: "tool".into(),
                    fragment: String::new(),
                    args: None,
                    extra_content: None,
                    part_id: None,
                    dispatched: false,
                    argued: false,
                });
                call.fragment.push_str(&fragment);
                if call.part_id.is_none() {
                    if let Ok(part) = create_tool_part(
                        engine,
                        conversation_id,
                        &message,
                        &call.id,
                        &call.name,
                        "",
                        json!({}),
                        call.extra_content.as_ref(),
                    )
                    .await
                    {
                        call.part_id = Some(part.id);
                    }
                }
                if !tool_order.contains(&index) {
                    tool_order.push(index);
                }
                if call.args.is_none() {
                    if let Some(args) = parse_args(&call.fragment) {
                        call.args = Some(args.clone());
                        if let Err(error) = dispatch_call(
                            engine,
                            conversation_id,
                            message_id.as_deref(),
                            registry,
                            defaults,
                            active_server_slugs,
                            tools_disabled,
                            cancel.clone(),
                            output_limits,
                            call,
                            &mut handles,
                        )
                        .await
                        {
                            result.error = Some(error);
                            break;
                        }
                    }
                }
            }
            Ok(Delta::ToolCallEnd {
                index,
                id,
                extra_content,
            }) => {
                if let Some(call) = calls.get_mut(&index) {
                    if call.id.is_empty() {
                        call.id = id;
                    }
                    if let Some(extra) = extra_content.filter(|v| !v.is_null()) {
                        if call.extra_content.as_ref() != Some(&extra) {
                            call.extra_content = Some(extra.clone());
                            if let Some(part_id) = call.part_id.as_deref() {
                                if let Ok(part) = messages::get_part(&engine.db.pool, part_id).await
                                {
                                    let mut payload = part.payload();
                                    payload["extraContent"] = extra;
                                    let _ = messages::update_part_payload(
                                        &engine.db.pool,
                                        part_id,
                                        &payload,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    if call.args.is_none() {
                        if let Some(args) = parse_args(&call.fragment) {
                            call.args = Some(args);
                        }
                    }
                }
            }
            Ok(Delta::Usage(usage)) => {
                let _ = engine.events.send(CoreEvent::Usage {
                    conversation_id: conversation_id.to_owned(),
                    prompt_tokens: if usage.prompt_tokens > 0 {
                        usage.prompt_tokens
                    } else {
                        prompt_tokens
                    },
                    completion_tokens: usage.completion_tokens,
                    context_window,
                    cached_tokens: (usage.cached_tokens > 0).then_some(usage.cached_tokens),
                });
                usage_emitted = true;
            }
            Ok(Delta::Done(reason)) => {
                result.finish = Some(reason);
                break;
            }
        }
    }

    if let Some(message) = &message_id {
        let _ = text.flush(engine).await;
        let _ = reasoning.flush(engine).await;
        let _ = message;
    }

    // Settle every call exactly once.
    let mut outcomes: BTreeMap<usize, crate::agent::tools::ToolExecResult> = BTreeMap::new();
    if result.cancelled || result.error.is_some() {
        for index in tool_order.clone() {
            let call = calls.get_mut(&index).expect("call");
            if !call.dispatched {
                let message = if result.cancelled {
                    "Tool execution interrupted"
                } else if !call.fragment.trim().is_empty() && call.args.is_none() {
                    invalid_tool_arguments_message(&call.name)
                } else {
                    "Provider did not return a tool result"
                };
                let outcome = settle_call_error(
                    engine,
                    conversation_id,
                    registry,
                    defaults,
                    active_server_slugs,
                    call,
                    message,
                )
                .await;
                outcomes.insert(index, outcome);
            }
        }
    } else {
        for index in tool_order.clone() {
            let call = calls.get_mut(&index).expect("call");
            if !call.dispatched {
                if call.args.is_none() {
                    if call.fragment.trim().is_empty() {
                        call.args = Some(json!({}));
                    } else if let Some(args) = parse_args(&call.fragment) {
                        call.args = Some(args);
                    } else {
                        let outcome = settle_call_error(
                            engine,
                            conversation_id,
                            registry,
                            defaults,
                            active_server_slugs,
                            call,
                            invalid_tool_arguments_message(&call.name),
                        )
                        .await;
                        outcomes.insert(index, outcome);
                        continue;
                    }
                }
                let _ = dispatch_call(
                    engine,
                    conversation_id,
                    message_id.as_deref(),
                    registry,
                    defaults,
                    active_server_slugs,
                    tools_disabled,
                    cancel.clone(),
                    output_limits,
                    call,
                    &mut handles,
                )
                .await;
            }
        }
    }

    for (index, handle) in handles {
        match handle.await {
            Ok(outcome) => {
                outcomes.insert(outcome.index, outcome);
            }
            Err(_) => {
                if let Some(call) = calls.get_mut(&index) {
                    let outcome = settle_call_error(
                        engine,
                        conversation_id,
                        registry,
                        defaults,
                        active_server_slugs,
                        call,
                        "The tool task crashed before returning a result.",
                    )
                    .await;
                    outcomes.insert(index, outcome);
                }
            }
        }
    }

    for index in &tool_order {
        if !outcomes.contains_key(index) {
            let call = calls.get_mut(index).expect("call");
            let outcome = settle_call_error(
                engine,
                conversation_id,
                registry,
                defaults,
                active_server_slugs,
                call,
                "Provider did not return a tool result",
            )
            .await;
            outcomes.insert(*index, outcome);
        }
    }

    for index in &tool_order {
        if let Some(outcome) = outcomes.get(index) {
            if let Some(message) = &message_id {
                let _ = persist_result(engine.executor.as_ref(), conversation_id, message, outcome)
                    .await;
            }
            let call = calls.get(index);
            let name = call.map(|call| call.name.as_str()).unwrap_or("");
            let args = call
                .and_then(|call| call.args.clone())
                .unwrap_or_else(|| json!({}));
            result
                .tool_signatures
                .push(tool_signature(name, &args, outcome.ok, &outcome.content));
        }
    }

    if !usage_emitted {
        let completion = ((text.text.chars().count() + reasoning.text.chars().count()) / 4) as i64;
        if completion > 0 {
            let _ = engine.events.send(CoreEvent::Usage {
                conversation_id: conversation_id.to_owned(),
                prompt_tokens,
                completion_tokens: completion,
                context_window,
                cached_tokens: None,
            });
        }
    }

    result.message_id = message_id;
    result
}

async fn ensure_message(
    engine: &ChatEngine,
    conversation_id: &str,
    message_id: &mut Option<String>,
) -> Option<String> {
    if let Some(id) = message_id {
        return Some(id.clone());
    }
    match messages::create(&engine.db.pool, conversation_id, "assistant", "streaming").await {
        Ok(message) => {
            *message_id = Some(message.id.clone());
            let _ = engine.events.send(CoreEvent::MessageStart {
                conversation_id: conversation_id.to_owned(),
                message_id: message.id.clone(),
                role: None,
            });
            let _ = engine.events.send(CoreEvent::Status {
                conversation_id: conversation_id.to_owned(),
                status: TurnStatus::Streaming,
                message: None,
            });
            Some(message.id)
        }
        Err(_) => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn create_tool_part(
    engine: &ChatEngine,
    conversation_id: &str,
    message_id: &str,
    call_id: &str,
    name: &str,
    server: &str,
    args: Value,
    extra_content: Option<&Value>,
) -> Result<crate::models::Part> {
    let mut payload = json!({
        "callId": call_id,
        "name": name,
        "server": server,
        "args": args,
        "state": "streaming",
        "startedAt": now_ms(),
        "endedAt": null,
        "executed": false,
        "approval": null,
    });
    if let Some(extra) = extra_content.filter(|v| !v.is_null()) {
        payload["extraContent"] = extra.clone();
    }
    let part =
        messages::append_raw_part(&engine.db.pool, message_id, "tool_call", &payload).await?;
    let _ = engine.events.send(CoreEvent::Part {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        part_id: part.id.clone(),
        kind: "tool_call".into(),
        payload: payload.clone(),
    });
    Ok(part)
}

fn parse_args(fragment: &str) -> Option<Value> {
    let trimmed = fragment.trim();
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) if value.is_object() => Some(value),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_call(
    engine: &ChatEngine,
    conversation_id: &str,
    message_id: Option<&str>,
    registry: &ToolRegistry,
    defaults: &HashMap<String, Effect>,
    active_server_slugs: &[String],
    tools_disabled: bool,
    cancel: CancellationToken,
    output_limits: crate::agent::tools::OutputLimits,
    call: &mut CallState,
    handles: &mut Vec<(usize, JoinHandle<crate::agent::tools::ToolExecResult>)>,
) -> Result<()> {
    if call.dispatched {
        return Ok(());
    }
    let Some(args) = call.args.clone() else {
        return Ok(());
    };
    call.dispatched = true;
    let (server_id, slug, server_name, default, tool) = if is_builtin_tool(&call.name) {
        (
            String::new(),
            "builtin".to_owned(),
            "mcp-chat".to_owned(),
            builtin_default_effect(&call.name),
            builtin_tool_info(&call.name),
        )
    } else if is_meta_tool(&call.name) {
        (
            String::new(),
            "builtin".to_owned(),
            "mcp-chat".to_owned(),
            Effect::Allow,
            meta_tool_info(&call.name),
        )
    } else if let Some(tool) = registry.get(&call.name) {
        (
            tool.server_id.clone(),
            tool.server_slug.clone(),
            tool.server_name.clone(),
            defaults
                .get(&tool.server_slug)
                .copied()
                .unwrap_or(Effect::Ask),
            Some(tool.to_info()),
        )
    } else {
        (
            String::new(),
            "unknown".to_owned(),
            "unknown".to_owned(),
            Effect::Ask,
            None,
        )
    };
    let part_id = call.part_id.clone().unwrap_or_default();
    if part_id.is_empty() {
        return Ok(());
    }
    let mut payload = json!({
        "callId": call.id,
        "name": call.name,
        "server": server_name,
        "args": args,
        "state": "queued",
        "startedAt": now_ms(),
        "endedAt": null,
        "executed": false,
        "approval": null,
    });
    if let Some(extra) = call.extra_content.as_ref().filter(|v| !v.is_null()) {
        payload["extraContent"] = extra.clone();
    }
    let _ = messages::update_part_payload(&engine.db.pool, &part_id, &payload).await;
    if let Some(message_id) = message_id {
        let _ = engine.events.send(CoreEvent::Part {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            part_id: part_id.clone(),
            kind: "tool_call".into(),
            payload: payload.clone(),
        });
    }
    let remote_name = tool
        .as_ref()
        .map(|tool| tool.name.clone())
        .unwrap_or_else(|| call.name.clone());
    let request = ToolExecRequest {
        conversation_id: conversation_id.to_owned(),
        message_id: String::new(),
        part_id,
        call_id: call.id.clone(),
        index: call.index,
        exposed_name: call.name.clone(),
        remote_name,
        server_id,
        server_slug: slug,
        server_name,
        args,
        tool,
        default_effect: default,
        auto_approve: engine.auto_approve(conversation_id),
        allow_outside_workspace: false,
        disabled: tools_disabled,
        cancel,
        active_server_slugs: active_server_slugs.to_vec(),
        output_limits,
    };
    let executor = engine.executor.clone();
    let handle = tokio::spawn(async move { executor.execute(request).await });
    handles.push((call.index, handle));
    Ok(())
}

fn invalid_tool_arguments_message(name: &str) -> &'static str {
    match name {
        MCP_EXECUTE => {
            "Invalid tool input: arguments are not valid JSON. mcp_execute needs 2-8 calls in `calls`; every item needs server, tool and an arguments object. Use mcp_call_tool for a single call, and call mcp_get_tool_schema first if you do not know a tool's arguments."
        }
        MCP_CALL_TOOL => {
            "Invalid tool input: arguments are not valid JSON. mcp_call_tool needs server, tool and an arguments object; call mcp_get_tool_schema first if you do not know them."
        }
        _ => "Invalid tool input: arguments are not valid JSON.",
    }
}

async fn settle_call_error(
    engine: &ChatEngine,
    conversation_id: &str,
    registry: &ToolRegistry,
    defaults: &HashMap<String, Effect>,
    active_server_slugs: &[String],
    call: &mut CallState,
    message: &str,
) -> crate::agent::tools::ToolExecResult {
    let (server_id, slug, server_name, default, tool) = if is_builtin_tool(&call.name) {
        (
            String::new(),
            "builtin".to_owned(),
            "mcp-chat".to_owned(),
            builtin_default_effect(&call.name),
            builtin_tool_info(&call.name),
        )
    } else if is_meta_tool(&call.name) {
        (
            String::new(),
            "builtin".to_owned(),
            "mcp-chat".to_owned(),
            Effect::Allow,
            meta_tool_info(&call.name),
        )
    } else if let Some(tool) = registry.get(&call.name) {
        (
            tool.server_id.clone(),
            tool.server_slug.clone(),
            tool.server_name.clone(),
            defaults
                .get(&tool.server_slug)
                .copied()
                .unwrap_or(Effect::Ask),
            Some(tool.to_info()),
        )
    } else {
        (
            String::new(),
            "unknown".to_owned(),
            "unknown".to_owned(),
            Effect::Ask,
            None,
        )
    };
    let remote_name = tool
        .as_ref()
        .map(|tool| tool.name.clone())
        .unwrap_or_else(|| call.name.clone());
    let request = ToolExecRequest {
        conversation_id: conversation_id.to_owned(),
        message_id: String::new(),
        part_id: call.part_id.clone().unwrap_or_default(),
        call_id: call.id.clone(),
        index: call.index,
        exposed_name: call.name.clone(),
        remote_name,
        server_id,
        server_slug: slug,
        server_name,
        args: call.args.clone().unwrap_or_else(|| json!({})),
        tool,
        default_effect: default,
        auto_approve: engine.auto_approve(conversation_id),
        allow_outside_workspace: false,
        disabled: false,
        cancel: CancellationToken::new(),
        active_server_slugs: active_server_slugs.to_vec(),
        // Never executed: this request exists only to carry the error text into
        // the transcript, so the limit is irrelevant.
        output_limits: crate::agent::tools::OutputLimits::default(),
    };
    call.dispatched = true;
    let state = if message.contains("interrupted") {
        "aborted"
    } else {
        "error"
    };
    engine
        .executor
        .settle_error(request, state, message.to_owned())
        .await
}

async fn append_synthetic(engine: &ChatEngine, conversation_id: &str, text: &str) -> Result<()> {
    let message = messages::create(&engine.db.pool, conversation_id, "user", "synthetic").await?;
    messages::append_part(
        &engine.db.pool,
        &message.id,
        "text",
        &PartPayload::Text {
            text: text.to_owned(),
        },
    )
    .await?;
    messages::append_part(
        &engine.db.pool,
        &message.id,
        "time",
        &PartPayload::Text {
            text: crate::util::message_time_note(message.created_at),
        },
    )
    .await?;
    conversations::touch(&engine.db.pool, conversation_id).await?;
    let _ = engine.events.send(CoreEvent::ConversationUpdated {
        conversation_id: conversation_id.to_owned(),
    });
    Ok(())
}

async fn fail_turn(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    message_id: Option<String>,
    error: &CoreError,
) {
    let message = error.user_message();
    let message_id = match message_id {
        Some(id) => id,
        None => {
            match messages::create(&engine.db.pool, conversation_id, "assistant", "error").await {
                Ok(message) => {
                    let _ = engine.events.send(CoreEvent::MessageStart {
                        conversation_id: conversation_id.to_owned(),
                        message_id: message.id.clone(),
                        role: None,
                    });
                    message.id
                }
                Err(_) => return,
            }
        }
    };
    let _ = messages::set_status(&engine.db.pool, &message_id, "error", Some(&message)).await;
    if let Ok(part) = messages::append_part(
        &engine.db.pool,
        &message_id,
        "error",
        &PartPayload::Error {
            message: message.clone(),
        },
    )
    .await
    {
        let _ = engine.events.send(CoreEvent::Part {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.clone(),
            part_id: part.id,
            kind: "error".into(),
            payload: json!({"message": message}),
        });
    }
    let _ = engine.events.send(CoreEvent::MessageEnd {
        conversation_id: conversation_id.to_owned(),
        message_id,
        status: "error".into(),
        error: Some(message.clone()),
    });
    let _ = engine.events.send(CoreEvent::Status {
        conversation_id: conversation_id.to_owned(),
        status: TurnStatus::Error,
        message: Some(message.clone()),
    });
}

fn select_compaction_keep_start(
    history: &[crate::models::MessageWithParts],
    keep_tokens: usize,
    max_keep_tokens: usize,
) -> Result<usize> {
    if history.len() < 4 {
        return Err(CoreError::Message("Not enough history to compact.".into()));
    }
    let keep_tokens = keep_tokens.min(max_keep_tokens).max(1_000);
    let mut keep_start = history.len();
    let mut kept = 0usize;
    for index in (0..history.len()).rev() {
        if kept >= keep_tokens && keep_start < history.len() {
            break;
        }
        kept += message_tokens(&history[index]);
        keep_start = index;
    }
    // Even when the whole transcript is smaller than keep_tokens, context
    // overflow still needs a boundary. Keep at least the last two messages.
    if keep_start == 0 {
        keep_start = history.len().saturating_sub(2);
    }
    // Align the kept tail to a user turn so strict providers (such as Gemini)
    // never see a compacted history starting mid-turn on an assistant
    // function-call or orphaned tool-result turn.
    let mut user_back = keep_start;
    while user_back > 0 && history[user_back].message.role != "user" {
        user_back -= 1;
    }
    if user_back > 0 {
        keep_start = user_back;
    } else if let Some(user_forward) =
        (keep_start.max(1)..history.len()).find(|&index| history[index].message.role == "user")
    {
        keep_start = user_forward;
    } else {
        while keep_start > 0 && history[keep_start].message.role == "tool" {
            keep_start -= 1;
        }
    }
    if keep_start == 0 {
        return Err(CoreError::Message("Not enough history to compact.".into()));
    }
    Ok(keep_start)
}

async fn record_compaction_summary(
    engine: &ChatEngine,
    conversation_id: &str,
    summary: String,
    covers_until: &str,
) -> Result<()> {
    let message = messages::create(&engine.db.pool, conversation_id, "system", "completed").await?;
    let part = messages::append_part(
        &engine.db.pool,
        &message.id,
        "summary",
        &PartPayload::Summary {
            text: summary,
            covers_until: covers_until.to_owned(),
        },
    )
    .await?;
    let _ = engine.events.send(CoreEvent::MessageStart {
        conversation_id: conversation_id.to_owned(),
        message_id: message.id.clone(),
        role: Some("system".into()),
    });
    let payload = part.payload();
    let _ = engine.events.send(CoreEvent::Part {
        conversation_id: conversation_id.to_owned(),
        message_id: message.id.clone(),
        part_id: part.id,
        kind: "summary".into(),
        payload,
    });
    let _ = engine.events.send(CoreEvent::MessageEnd {
        conversation_id: conversation_id.to_owned(),
        message_id: message.id.clone(),
        status: "completed".into(),
        error: None,
    });
    conversations::touch(&engine.db.pool, conversation_id).await?;
    let _ = engine.events.send(CoreEvent::ConversationUpdated {
        conversation_id: conversation_id.to_owned(),
    });
    Ok(())
}

async fn compact(
    engine: &ChatEngine,
    conversation: &crate::models::Conversation,
    resolved: &Resolved,
    cancel: &CancellationToken,
    system: Option<&str>,
    tool_defs: &[ToolDef],
    focus: Option<&str>,
) -> Result<()> {
    let history = messages::list_for_conversation(&engine.db.pool, &conversation.id).await?;
    let keep_tokens = settings::get_i64(&engine.db.pool, "compaction.keep_tokens", 15_000)
        .await
        .unwrap_or(15_000)
        .max(1_000) as usize;
    let keep_start = select_compaction_keep_start(
        &history,
        keep_tokens,
        (resolved.context_window as usize) * 2 / 3,
    )?;
    let boundary = &history[keep_start - 1];
    // Keep the normal system prompt, tool definitions, and older messages as
    // the request prefix so providers with prefix caching can reuse it. The
    // compaction instruction is appended after that prefix.
    let (mut older_messages, _) = build_messages(&history[..keep_start]).await;
    if !crate::llm::provider::is_deepseek_openai(resolved.kind, &resolved.base_url, &resolved.model)
    {
        strip_reasoning(&mut older_messages);
    }
    if older_messages.is_empty() {
        return Err(CoreError::Message("Nothing to summarize.".into()));
    }
    older_messages.push(ChatMessage::text(ChatRole::User, compaction_prompt(focus)));
    let request = ChatRequest {
        kind: resolved.kind,
        base_url: resolved.base_url.clone(),
        api_key: resolved.api_key.clone(),
        model: resolved.model.clone(),
        system: system.map(str::to_owned),
        messages: older_messages,
        tools: tool_defs.to_vec(),
        tool_choice: ToolChoice::None,
        // Use the provider's configured output limit so reasoning models that
        // spend tokens thinking before writing do not truncate the summary.
        max_tokens: resolved.max_tokens,
        temperature: None,
        reasoning_effort: None,
    };
    let summary = llm::complete(resolved.kind, request, cancel.clone()).await?;
    if summary.trim().is_empty() {
        return Err(CoreError::Message(
            "The summarizer returned an empty result.".into(),
        ));
    }
    record_compaction_summary(engine, &conversation.id, summary, &boundary.message.id).await
}

fn message_tokens(message: &crate::models::MessageWithParts) -> usize {
    let mut chars = 0usize;
    for part in &message.parts {
        let payload = part.payload();
        match part.kind.as_str() {
            "text" => {
                chars += payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count()
            }
            "tool_call" => {
                chars += serde_json::to_string(&payload.get("args").cloned().unwrap_or(Value::Null))
                    .map(|value| value.len())
                    .unwrap_or(0)
            }
            "tool_result" => {
                chars += payload
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count()
            }
            "context" => {
                chars += payload
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count();
                chars += payload
                    .get("comment")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count();
                chars += payload
                    .get("preview")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .count();
            }
            _ => {}
        }
    }
    (chars / 4).max(1)
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextStatus {
    pub tokens: i64,
    pub window: i64,
    pub threshold: i64,
    pub keep_tokens: i64,
    pub tool_count: usize,
    pub tool_mode: String,
}

pub async fn context_status(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
) -> Result<ContextStatus> {
    let conversation = conversations::get(&engine.db.pool, conversation_id).await?;
    let (registry, _defaults, tool_defs, _slugs, tool_mode) =
        load_tools(&engine, &conversation).await;
    let (provider, model, _, context_window, _) = engine.resolve(&conversation).await?;
    let history = messages::list_for_conversation(&engine.db.pool, conversation_id).await?;
    let (mut chat_messages, summary) = build_messages(&history).await;
    let include_reasoning = ProviderKind::parse(&provider.kind).is_some_and(|kind| {
        crate::llm::provider::is_deepseek_openai(kind, &provider.base_url, &model)
    });
    if !include_reasoning {
        strip_reasoning(&mut chat_messages);
    }
    let runtime_note =
        crate::agent::prompt::runtime_context(&engine.db.pool, &engine.output_dir, conversation_id)
            .await
            .unwrap_or_default();
    let lazy_note = if tool_mode == "lazy" {
        lazy_tool_note(&registry)
    } else {
        None
    };
    let system = crate::agent::prompt::compose_system(
        resolve_system_prompt(&engine, &conversation).await?,
        &runtime_note,
        lazy_note.as_deref(),
        summary.as_deref(),
    );
    let tokens = estimate_tokens(&chat_messages, &tool_defs, system.as_deref()) as i64;
    let window = context_window;
    let keep_tokens = settings::get_i64(&engine.db.pool, "compaction.keep_tokens", 15_000)
        .await
        .unwrap_or(15_000)
        .max(1_000);
    let configured_buffer = settings::get_i64(&engine.db.pool, "compaction.buffer", 0)
        .await
        .unwrap_or(0);
    let mut buffer = if configured_buffer > 0 {
        configured_buffer
    } else {
        (window * 15 / 100).max(16_000)
    };
    if buffer >= window {
        buffer = 0;
    }
    Ok(ContextStatus {
        tokens,
        window,
        threshold: (window - buffer).max(1),
        keep_tokens,
        tool_count: registry.tools.len(),
        tool_mode,
    })
}

/// Compact a conversation on request. `focus` optionally tells the summarizer
/// what to keep in detail.
///
/// Unlike the automatic path this runs outside a turn, so it claims the
/// conversation's turn slot for its whole duration: nothing can be sent,
/// regenerated or compacted again meanwhile, and Stop cancels it. It reports
/// `Compacting` and then `Idle` so the UI shows what is happening.
pub async fn compact_now(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    focus: Option<&str>,
) -> Result<()> {
    let (_slot, cancel) =
        engine.claim_turn(conversation_id, "Stop the current turn before compacting.")?;
    let _ = engine.events.send(CoreEvent::Status {
        conversation_id: conversation_id.to_owned(),
        status: TurnStatus::Compacting,
        message: None,
    });
    let result = compact_claimed(&engine, conversation_id, focus, &cancel).await;
    let (message, _) = match &result {
        Err(CoreError::Cancelled) => (Some("Stopped.".to_owned()), ()),
        _ => (None, ()),
    };
    let _ = engine.events.send(CoreEvent::Status {
        conversation_id: conversation_id.to_owned(),
        status: TurnStatus::Idle,
        message,
    });
    result
}

async fn summarize_older_with_provider(
    engine: &ChatEngine,
    conversation: &crate::models::Conversation,
    older: &[crate::models::MessageWithParts],
    focus: Option<&str>,
    cancel: &CancellationToken,
) -> Result<Option<String>> {
    let Ok((provider, model, api_key, _context_window, max_tokens)) =
        engine.resolve(conversation).await
    else {
        return Ok(None);
    };
    let Some(kind) = ProviderKind::parse(&provider.kind) else {
        return Ok(None);
    };
    let (mut older_messages, _) = build_messages(older).await;
    if !crate::llm::provider::is_deepseek_openai(kind, &provider.base_url, &model) {
        strip_reasoning(&mut older_messages);
    }
    if older_messages.is_empty() {
        return Ok(None);
    }
    older_messages.push(ChatMessage::text(ChatRole::User, compaction_prompt(focus)));
    let request = ChatRequest {
        kind,
        base_url: provider.base_url.clone(),
        api_key,
        model,
        system: Some(HANDOFF_SYSTEM_PROMPT.to_owned()),
        messages: older_messages,
        tools: Vec::new(),
        tool_choice: ToolChoice::None,
        // Match `summarize_for_handoff`: do not clamp at 2048 so reasoning
        // models do not hit FinishReason::Length before finishing.
        max_tokens,
        temperature: None,
        reasoning_effort: None,
    };
    match llm::complete(kind, request, cancel.clone()).await {
        Ok(summary) if !summary.trim().is_empty() => Ok(Some(summary)),
        Ok(_) => Ok(None),
        Err(CoreError::Cancelled) => Err(CoreError::Cancelled),
        Err(error) => {
            tracing::warn!(
                conversation = %conversation.id,
                error = %error.user_message(),
                "built-in provider could not summarise ACP compaction; falling back to ACP agent"
            );
            Ok(None)
        }
    }
}

async fn compact_acp_claimed(
    engine: &Arc<ChatEngine>,
    conversation: &crate::models::Conversation,
    slug: &str,
    focus: Option<&str>,
    cancel: &CancellationToken,
) -> Result<()> {
    let history = messages::list_for_conversation(&engine.db.pool, &conversation.id).await?;
    let keep_tokens = settings::get_i64(&engine.db.pool, "compaction.keep_tokens", 15_000)
        .await
        .unwrap_or(15_000)
        .max(1_000) as usize;
    let handoff_tokens = settings::get_i64(
        &engine.db.pool,
        "acp.handoff_tokens",
        crate::agent::HANDOFF_DEFAULT_TOKENS,
    )
    .await
    .unwrap_or(crate::agent::HANDOFF_DEFAULT_TOKENS)
    .max(1_000) as usize;
    let keep_start =
        select_compaction_keep_start(&history, keep_tokens, (handoff_tokens * 2 / 3).max(1_000))?;
    let boundary = &history[keep_start - 1];
    let older = &history[..keep_start];

    let summary =
        match summarize_older_with_provider(engine, conversation, older, focus, cancel).await? {
            Some(summary) => summary,
            None => {
                crate::agent::acp_turn::summarize_older(
                    engine.clone(),
                    &conversation.id,
                    slug,
                    older,
                    focus,
                    cancel,
                )
                .await?
            }
        };

    record_compaction_summary(engine, &conversation.id, summary, &boundary.message.id).await?;
    // Drop the bloated ACP session and clear its stored id so the next message
    // starts a clean session seeded once with the new compaction summary.
    engine.close_acp_session(&conversation.id).await;
    conversations::set_acp(&engine.db.pool, &conversation.id, slug, None).await?;
    engine.reopen_acp_session_if_bound(&conversation.id).await;
    Ok(())
}

async fn compact_claimed(
    engine: &Arc<ChatEngine>,
    conversation_id: &str,
    focus: Option<&str>,
    cancel: &CancellationToken,
) -> Result<()> {
    let conversation = conversations::get(&engine.db.pool, conversation_id).await?;
    if let Some(slug) = conversation
        .acp_agent
        .as_deref()
        .map(str::trim)
        .filter(|slug| !slug.is_empty())
        .map(str::to_owned)
    {
        return compact_acp_claimed(engine, &conversation, &slug, focus, cancel).await;
    }
    let (provider, model, api_key, context_window, max_tokens) =
        engine.resolve(&conversation).await?;
    let kind = ProviderKind::parse(&provider.kind)
        .ok_or_else(|| CoreError::Message("Unknown provider kind.".into()))?;
    let system = resolve_system_prompt(engine, &conversation).await?;
    let resolved = Resolved {
        kind,
        base_url: provider.base_url.clone(),
        api_key,
        model,
        context_window,
        max_tokens,
        system,
    };
    let (registry, _, tool_defs, _, tool_mode) = load_tools(engine, &conversation).await;
    let lazy_note = if tool_mode == "lazy" {
        lazy_tool_note(&registry)
    } else {
        None
    };
    let runtime_note =
        crate::agent::prompt::runtime_context(&engine.db.pool, &engine.output_dir, conversation_id)
            .await
            .unwrap_or_default();
    let history = messages::list_for_conversation(&engine.db.pool, conversation_id).await?;
    let (_, summary) = build_messages(&history).await;
    let system = crate::agent::prompt::compose_system(
        resolved.system.clone(),
        &runtime_note,
        lazy_note.as_deref(),
        summary.as_deref(),
    );
    compact(
        engine,
        &conversation,
        &resolved,
        cancel,
        system.as_deref(),
        &tool_defs,
        focus,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_summary_marks_no_extra_arguments() {
        let summary = schema_args_summary(&json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer"}
            },
            "required": ["query"],
            "additionalProperties": false
        }))
        .unwrap();
        assert!(summary.contains("query:string*"));
        assert!(summary.contains("limit:integer"));
        assert!(summary.contains("no extra args"));
    }

    #[test]
    fn invalid_mcp_arguments_point_to_schema_lookup() {
        let execute = invalid_tool_arguments_message(MCP_EXECUTE);
        assert!(execute.contains("calls"));
        assert!(execute.contains("mcp_get_tool_schema"));
        let call = invalid_tool_arguments_message(MCP_CALL_TOOL);
        assert!(call.contains("arguments object"));
        assert!(call.contains("mcp_get_tool_schema"));
    }

    #[test]
    fn select_compaction_keep_start_aligns_on_user_boundary() {
        let make = |id: &str, role: &str| crate::models::MessageWithParts {
            message: crate::models::Message {
                id: id.into(),
                conversation_id: "c1".into(),
                role: role.into(),
                created_at: 0,
                status: "completed".into(),
                error: None,
            },
            parts: vec![crate::models::Part {
                id: format!("p-{id}"),
                message_id: id.into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({ "text": "x".repeat(4_000) }).to_string(),
            }],
        };
        let history = vec![
            make("m0", "user"),
            make("m1", "assistant"),
            make("m2", "tool"),
            make("m3", "user"),
            make("m4", "assistant"),
            make("m5", "tool"),
            make("m6", "user"),
        ];
        let keep_start = select_compaction_keep_start(&history, 1_500, 10_000).unwrap();
        assert_eq!(history[keep_start].message.id, "m3");
        assert_eq!(history[keep_start].message.role, "user");

        let single_prior_user = vec![
            make("u0", "user"),
            make("a1", "assistant"),
            make("t2", "tool"),
            make("a3", "assistant"),
            make("t4", "tool"),
            make("u5", "user"),
        ];
        let keep_start = select_compaction_keep_start(&single_prior_user, 2_000, 10_000).unwrap();
        assert_eq!(single_prior_user[keep_start].message.id, "u5");
        assert_eq!(single_prior_user[keep_start].message.role, "user");
    }
}
