//! One ACP-backed turn of a child conversation.
//!
//! This is where the isolated client meets the engine. It owns three things:
//!
//! - the transcript: [`AcpEvent`]s become `text`, `reasoning`, and `tool_call`
//!   parts on one assistant message, so the existing UI renders an ACP child
//!   exactly like an internal subagent;
//! - permissions: a request from the agent is forwarded to the same approval
//!   prompt the built-in tools use, and the answer picks a real ACP option;
//! - the report: the child history is what the parent receives.
//!
//! Everything here is deliberately engine-shaped. The protocol work stays in
//! [`crate::acp`]; this module only translates.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::acp::AcpEvent;
use crate::acp::session::{PermissionDecision, PermissionHandler, PermissionRequestInfo};
use crate::agent::ChatEngine;
use crate::agent::approvals::ApprovalDecision;
use crate::db::repo::{acp_agents, conversations, messages};
use crate::events::{CoreEvent, TurnStatus};
use crate::models::{MessageWithParts, PartPayload};
use crate::{CoreError, Result};

/// The text a parent sees when an ACP turn ends badly.
const NO_ANSWER: &str = "The ACP agent finished without a final answer.";

/// Everything a turn needs from the parent conversation.
pub struct TurnSpec<'a> {
    /// The child conversation that owns this ACP session.
    pub child_id: &'a str,
    /// The prompt text to send.
    pub prompt: &'a str,
    /// Attachments and file contexts from the same user message.
    pub attachments: Vec<crate::acp::prompt::AttachmentInput>,
    pub contexts: Vec<crate::models::MessageContext>,
    /// The registry row the child was configured with.
    pub agent: &'a crate::models::AcpAgent,
    /// Absolute working directory, already checked to be inside the parent's
    /// workspace.
    pub cwd: &'a std::path::Path,
    /// Prepended to the prompt when this turn opens a brand-new session, so an
    /// agent that was switched to mid-conversation is not starting from zero.
    /// Empty means "nothing to carry over" and changes nothing.
    pub handoff: &'a str,
}

/// Run one prompt turn against the agent, reusing its live session if any.
///
/// Output is written as it streams, so the child conversation is readable while
/// the turn runs. A turn failure is stored on the assistant message, which is
/// what [`report_from_history`] later turns into a failed report.
pub async fn run_turn(
    engine: Arc<ChatEngine>,
    spec: TurnSpec<'_>,
    cancel: CancellationToken,
) -> Result<()> {
    // The stored policy is only a default; the per-chat Auto switch is read
    // per request inside the handler, so toggling it mid-session works.
    let stored =
        crate::db::repo::acp_agents::PermissionPolicy::parse(&spec.agent.permission_policy)
            .unwrap_or(crate::db::repo::acp_agents::PermissionPolicy::Ask);
    let active = ensure_session(
        engine.clone(),
        spec.child_id,
        spec.agent,
        spec.cwd,
        &cancel,
        stored,
    )
    .await?;

    run_turn_on_session(
        engine,
        active,
        spec.prompt,
        &spec.attachments,
        &spec.contexts,
        spec.handoff,
        cancel,
    )
    .await;
    Ok(())
}

/// Run one prompt turn against an already opened/taken ACP session.
///
/// Always returns the session's event stream back to `engine.acp` so the
/// session remains reusable across turns.
pub async fn run_turn_on_session(
    engine: Arc<ChatEngine>,
    active: crate::acp::manager::ActiveSession,
    prompt_text: &str,
    attachments: &[crate::acp::prompt::AttachmentInput],
    contexts: &[crate::models::MessageContext],
    handoff: &str,
    cancel: CancellationToken,
) {
    // Only blocks the agent advertised are sent; the builder degrades the rest
    // to a visible note rather than provoking a protocol error.
    let caps = crate::acp::prompt::PromptCapabilities {
        images: active.handle.accepts_images,
        embedded_context: active.handle.accepts_embedded_context,
    };
    // A session that neither existed nor could be resumed has no memory of this
    // conversation. Carry the handoff at most once — on that session's first
    // turn — so subsequent turns on the same live process do not repeat it.
    let first_turn = active.handle.take_handoff();
    let prompt = if first_turn && !handoff.trim().is_empty() {
        let carried = crate::agent::context::handoff_block(handoff);
        if prompt_text.trim().is_empty() {
            carried
        } else {
            format!("{carried}\n\n{prompt_text}")
        }
    } else {
        prompt_text.to_owned()
    };
    let blocks = crate::acp::prompt::build_prompt(&prompt, attachments, contexts, caps);

    let events = stream_turn(
        engine.clone(),
        &active.handle.local_id,
        blocks,
        &active.handle,
        active.events,
        cancel,
    )
    .await;
    // The stream always comes back, even after a failure: dropping the receiver
    // would close the pump's send side and leave the session unusable.
    engine.acp.put_events(&active.handle.local_id, events).await;
}

/// Ask the bound ACP agent to summarise `older` messages for `/compact`.
///
/// Used when no built-in LLM provider is configured or the provider is
/// temporarily unavailable (for example, rate-limited). Runs a text-only prompt
/// without recording messages into the conversation transcript, and always
/// returns the session's event stream back to `engine.acp`.
pub async fn summarize_older(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    slug: &str,
    older: &[MessageWithParts],
    focus: Option<&str>,
    cancel: &CancellationToken,
) -> Result<String> {
    let agent = match acp_agents::get_by_slug(&engine.db.pool, slug).await? {
        Some(agent) if agent.enabled => agent,
        Some(_) => {
            return Err(CoreError::Message(format!(
                "The ACP agent {slug:?} is disabled."
            )));
        }
        None => {
            return Err(CoreError::Message(format!(
                "The ACP agent bound to this chat ({slug:?}) no longer exists."
            )));
        }
    };
    let workspace =
        crate::agent::tools::workspace_root_for_conversation(&engine.db.pool, conversation_id)
            .await?;
    let tokens = crate::db::repo::settings::get_i64(
        &engine.db.pool,
        "acp.handoff_tokens",
        crate::agent::HANDOFF_DEFAULT_TOKENS,
    )
    .await
    .unwrap_or(crate::agent::HANDOFF_DEFAULT_TOKENS)
    .max(1_000);
    let budget = (tokens as usize).saturating_mul(crate::agent::CHARS_PER_TOKEN);

    let (prior_summary, slice) = match crate::agent::context::latest_summary(older) {
        Some((covers, text)) => {
            let start = older
                .iter()
                .position(|item| item.message.id == covers)
                .map(|idx| idx + 1)
                .unwrap_or(0);
            (
                Some(format!("[earlier summary]\n{text}\n\n")),
                &older[start..],
            )
        }
        None => (None, older),
    };
    let prefix = prior_summary.unwrap_or_default();
    let tail_budget = budget.saturating_sub(prefix.chars().count());
    let body = crate::agent::context::transcript_for_handoff(slice, tail_budget);
    let transcript = format!("{prefix}{body}");
    if transcript.trim().is_empty() {
        return Err(CoreError::Message("Nothing to summarize.".into()));
    }

    let instruction = crate::agent::runner::compaction_prompt(focus);
    let prompt = format!(
        "{}\n\nDo not call any tools, read files, or run commands. Reply only with the Markdown summary.\n\n<conversation_to_summarize>\n{transcript}\n</conversation_to_summarize>\n\n{instruction}",
        crate::agent::runner::handoff_system_prompt(),
    );

    let stored = acp_agents::PermissionPolicy::parse(&agent.permission_policy)
        .unwrap_or(acp_agents::PermissionPolicy::Ask);
    let mut active = ensure_session(
        engine.clone(),
        conversation_id,
        &agent,
        &workspace,
        cancel,
        stored,
    )
    .await?;

    let blocks = crate::acp::prompt::build_prompt(
        &prompt,
        &[],
        &[],
        crate::acp::prompt::PromptCapabilities::minimal(),
    );
    if active.handle.prompt_blocks(blocks).is_err() {
        engine.acp.put_events(conversation_id, active.events).await;
        return Err(CoreError::Message(
            "That ACP session has ended. Start a new session.".into(),
        ));
    }

    let mut summary = String::new();
    let mut outcome: Result<()> = Ok(());
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                let _ = active.handle.cancel();
                outcome = Err(CoreError::Cancelled);
                None
            }
            next = active.events.recv() => next,
        };
        let Some(event) = next else {
            break;
        };
        match event {
            AcpEvent::Text(chunk) => summary.push_str(&chunk),
            AcpEvent::TurnEnded { stop_reason } => {
                match stop_reason.as_str() {
                    "cancelled" => outcome = Err(CoreError::Cancelled),
                    "refusal" => {
                        outcome = Err(CoreError::Message(
                            "The ACP agent refused to summarize this conversation.".into(),
                        ))
                    }
                    _ => {}
                }
                break;
            }
            AcpEvent::TurnFailed { message } => {
                outcome = Err(CoreError::Message(message));
                break;
            }
            AcpEvent::Thought(_)
            | AcpEvent::ToolCall { .. }
            | AcpEvent::Plan(_)
            | AcpEvent::PermissionRequested { .. }
            | AcpEvent::Commands(_)
            | AcpEvent::ConfigOptions(_)
            | AcpEvent::HistoryReplayed { .. } => {}
        }
    }
    engine.acp.put_events(conversation_id, active.events).await;
    outcome?;

    if summary.trim().is_empty() {
        return Err(CoreError::Message(
            "The summarizer returned an empty result.".into(),
        ));
    }
    Ok(summary)
}

/// Open the chat's ACP session if it is not already running.
///
/// Called before a turn, and again when a chat is bound to an agent: the model,
/// thinking level and mode only exist once the agent has answered
/// `session/new`, so binding without opening left the pickers empty until the
/// first message arrived.
pub async fn ensure_session(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    agent: &crate::models::AcpAgent,
    cwd: &std::path::Path,
    cancel: &CancellationToken,
    policy: crate::db::repo::acp_agents::PermissionPolicy,
) -> Result<crate::acp::manager::ActiveSession> {
    // A stored id lets the agent continue the conversation after an app
    // restart; the client falls back to a fresh session when the agent no
    // longer knows it.
    let resume = conversations::get(&engine.db.pool, conversation_id)
        .await
        .ok()
        .and_then(|conversation| conversation.acp_session_id);
    let attach = match resume {
        Some(id) => crate::acp::session::Attach::Resume(id),
        None => crate::acp::session::Attach::New,
    };
    ensure_session_at(engine, conversation_id, agent, cwd, attach, cancel, policy).await
}

/// [`ensure_session`], but with an explicit attach mode.
///
/// The session picker needs `Attach::Load` plus a `cwd` that is the session's
/// own, not the chat's workspace.
pub async fn ensure_session_at(
    engine: Arc<ChatEngine>,
    conversation_id: &str,
    agent: &crate::models::AcpAgent,
    cwd: &std::path::Path,
    attach: crate::acp::session::Attach,
    cancel: &CancellationToken,
    policy: crate::db::repo::acp_agents::PermissionPolicy,
) -> Result<crate::acp::manager::ActiveSession> {
    if let Some(active) = engine.acp.take(conversation_id).await {
        return Ok(active);
    }

    let is_load = matches!(attach, crate::acp::session::Attach::Load(_));
    let args = acp_agents::agent_args(agent)?;
    let env = acp_agents::agent_env(agent)?;
    let handler = permission_handler(engine.clone(), conversation_id, cancel, policy);
    let active = engine
        .acp
        .open(crate::acp::session::SessionSpec {
            local_id: conversation_id.to_owned(),
            command: &agent.command,
            args: &args,
            env: &env,
            cwd,
            attach,
            permissions: handler,
        })
        .await
        .map_err(|error| CoreError::Message(error.user_message()))?;
    conversations::set_acp_session_id(
        &engine.db.pool,
        conversation_id,
        &active.handle.acp_session_id,
    )
    .await
    .ok();
    if !is_load {
        restore_saved_config(&engine, conversation_id, &agent.slug, &active.handle).await;
    }
    Ok(active)
}

pub(crate) fn parse_acp_config_map(
    raw: Option<&str>,
) -> std::collections::BTreeMap<String, String> {
    raw.and_then(|text| {
        serde_json::from_str::<std::collections::BTreeMap<String, String>>(text).ok()
    })
    .unwrap_or_default()
}

pub(crate) fn agent_default_config_key(slug: &str) -> String {
    format!("acp.default_config.{slug}")
}

fn option_category(option: &crate::acp::ConfigOption) -> &str {
    option.category.as_deref().unwrap_or(option.id.as_str())
}

pub(crate) fn is_agent_default_category(option: &crate::acp::ConfigOption) -> bool {
    matches!(option_category(option), "model" | "thought_level")
}

async fn apply_saved_option(
    session: &crate::acp::session::AcpSession,
    config_id: &str,
    value: &str,
) {
    let options = session.config_options();
    let Some(option) = options.iter().find(|option| option.id == config_id) else {
        return;
    };
    if option.current_value == value || !option.choices.iter().any(|choice| choice.value == value) {
        return;
    }
    if let Err(error) = session.set_config_and_wait(config_id, value).await {
        tracing::debug!(
            config_id,
            value,
            error = %error.user_message(),
            "could not restore saved ACP config option"
        );
    }
}

async fn restore_saved_config(
    engine: &ChatEngine,
    conversation_id: &str,
    slug: &str,
    session: &crate::acp::session::AcpSession,
) {
    let mut merged = parse_acp_config_map(
        crate::db::repo::settings::get(&engine.db.pool, &agent_default_config_key(slug))
            .await
            .ok()
            .flatten()
            .as_deref(),
    );
    if let Ok(conversation) = conversations::get(&engine.db.pool, conversation_id).await {
        for (key, value) in parse_acp_config_map(conversation.acp_config_json.as_deref()) {
            merged.insert(key, value);
        }
    }
    if merged.is_empty() {
        return;
    }

    // Apply `model` first: agents may change or reset dependent options such as
    // thinking level when switching models.
    let initial = session.config_options();
    let model_keys: Vec<String> = merged
        .keys()
        .filter(|key| {
            initial
                .iter()
                .find(|option| &option.id == *key)
                .is_some_and(|option| option_category(option) == "model")
        })
        .cloned()
        .collect();
    for key in &model_keys {
        if let Some(value) = merged.get(key) {
            apply_saved_option(session, key, value).await;
        }
    }
    for (key, value) in &merged {
        if !model_keys.contains(key) {
            apply_saved_option(session, key, value).await;
        }
    }
}

struct SegmentBuffer {
    kind: &'static str,
    part_id: Option<String>,
    text: String,
    dirty: bool,
    /// When the accumulated text was last written to SQLite. Writing on every
    /// chunk costs a synchronous disk write per token; the built-in runner
    /// already batches at 250ms and this path did not.
    last_flush: std::time::Instant,
}

impl SegmentBuffer {
    fn new(kind: &'static str) -> Self {
        Self {
            kind,
            part_id: None,
            text: String::new(),
            dirty: false,
            last_flush: std::time::Instant::now(),
        }
    }

    async fn append(
        &mut self,
        engine: &ChatEngine,
        conversation_id: &str,
        message_id: &str,
        chunk: &str,
    ) {
        if self.part_id.is_none() {
            let payload = if self.kind == "reasoning" {
                PartPayload::Reasoning {
                    text: String::new(),
                }
            } else {
                PartPayload::Text {
                    text: String::new(),
                }
            };
            let part =
                messages::append_part(&engine.db.pool, message_id, self.kind, &payload).await;
            self.part_id = part.ok().map(|part| part.id);
        }
        let Some(part_id) = self.part_id.clone() else {
            return;
        };
        self.text.push_str(chunk);
        self.dirty = true;
        let _ = engine.events.send(CoreEvent::Delta {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            part_id,
            delta_type: self.kind.to_owned(),
            text: chunk.to_owned(),
        });
        if self.last_flush.elapsed() >= std::time::Duration::from_millis(250) {
            self.flush(engine).await;
        }
    }

    async fn flush(&mut self, engine: &ChatEngine) {
        if !self.dirty {
            return;
        }
        if let Some(part_id) = &self.part_id {
            let _ = messages::update_part_text(&engine.db.pool, part_id, &self.text).await;
        }
        self.dirty = false;
        self.last_flush = std::time::Instant::now();
    }

    async fn seal(&mut self, engine: &ChatEngine) {
        self.flush(engine).await;
        self.part_id = None;
        self.text.clear();
        self.dirty = false;
    }
}

struct TurnRun<'a> {
    engine: &'a ChatEngine,
    child_id: &'a str,
    events: mpsc::UnboundedReceiver<AcpEvent>,
    message_id: Option<String>,
    text: SegmentBuffer,
    reasoning: SegmentBuffer,
    tools: HashMap<String, String>,
    failure: Option<String>,
    /// The user stopped this turn, so the transcript is incomplete on purpose.
    cancelled: bool,
}

async fn stream_turn(
    engine: Arc<ChatEngine>,
    child_id: &str,
    blocks: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    handle: &Arc<crate::acp::AcpSession>,
    events: mpsc::UnboundedReceiver<AcpEvent>,
    cancel: CancellationToken,
) -> mpsc::UnboundedReceiver<AcpEvent> {
    let mut run = TurnRun {
        engine: &engine,
        child_id,
        events,
        message_id: None,
        text: SegmentBuffer::new("text"),
        reasoning: SegmentBuffer::new("reasoning"),
        tools: HashMap::new(),
        failure: None,
        cancelled: false,
    };

    if handle.prompt_blocks(blocks).is_err() {
        // Recorded on the turn so the caller still gets its stream back.
        run.failure = Some("That ACP session has ended. Start a new session.".into());
        run.finish().await;
        return run.events;
    }
    let _ = engine.events.send(CoreEvent::Status {
        conversation_id: child_id.to_owned(),
        status: TurnStatus::Thinking,
        message: None,
    });

    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                // The agent must be told, or it keeps working for nobody.
                let _ = handle.cancel();
                None
            }
            next = run.events.recv() => next,
        };
        let Some(event) = next else {
            break;
        };
        match event {
            AcpEvent::Text(chunk) => run.append_text(&chunk).await,
            AcpEvent::Thought(chunk) => run.append_reasoning(&chunk).await,
            AcpEvent::ToolCall {
                call_id,
                title,
                kind,
                status,
                detail,
            } => {
                run.upsert_tool(&call_id, &title, kind, &status, detail)
                    .await;
            }
            // Plans, the command list, and config options are metadata: the pump
            // already stored them, and none belongs in the transcript.
            AcpEvent::Plan(_)
            | AcpEvent::PermissionRequested { .. }
            | AcpEvent::Commands(_)
            | AcpEvent::ConfigOptions(_) => {}
            // A replayed transcript. On `resume` Jarvis already has it and the
            // pump dropped the chunks; on `load` it is the only record, so it
            // becomes this conversation's transcript.
            AcpEvent::HistoryReplayed {
                messages,
                transcript,
                truncated,
                import,
            } => {
                tracing::info!(conversation = %child_id, "ACP replay: {messages}");
                let _ = (transcript, truncated, import);
            }
            AcpEvent::TurnEnded { stop_reason } => {
                match stop_reason.as_str() {
                    "end_turn" => {}
                    "cancelled" => run.cancelled = true,
                    "refusal" => {
                        run.failure = Some(
                            "The agent refused this request. Its own model declined, so nothing ran."
                                .into(),
                        )
                    }
                    "max_tokens" => {
                        run.failure = Some(
                            "The agent stopped because it reached its token limit. The answer above is incomplete."
                                .into(),
                        )
                    }
                    "max_turn_requests" => {
                        run.failure = Some(
                            "The agent stopped because it reached its limit of tool requests for one turn. Continue in a new message to let it finish."
                                .into(),
                        )
                    }
                    // An unknown reason is not a failure: the turn did end and
                    // the transcript above is what the agent produced.
                    other => {
                        tracing::debug!("ACP turn ended with an unmapped stop reason: {other}")
                    }
                }
                break;
            }
            AcpEvent::TurnFailed { message } => {
                run.failure = Some(message);
                break;
            }
        }
    }

    run.finish().await;
    run.events
}

impl TurnRun<'_> {
    /// Create the assistant message on first output.
    async fn message(&mut self) -> Option<String> {
        if let Some(id) = &self.message_id {
            return Some(id.clone());
        }
        let message = messages::create(
            &self.engine.db.pool,
            self.child_id,
            "assistant",
            "streaming",
        )
        .await
        .ok()?;
        self.message_id = Some(message.id.clone());
        let _ = self.engine.events.send(CoreEvent::MessageStart {
            conversation_id: self.child_id.to_owned(),
            message_id: message.id.clone(),
            role: None,
        });
        Some(message.id)
    }

    async fn append_text(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let Some(message_id) = self.message().await else {
            return;
        };
        self.text
            .append(self.engine, self.child_id, &message_id, chunk)
            .await;
    }

    async fn append_reasoning(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let Some(message_id) = self.message().await else {
            return;
        };
        self.reasoning
            .append(self.engine, self.child_id, &message_id, chunk)
            .await;
    }

    async fn upsert_tool(
        &mut self,
        call_id: &str,
        title: &str,
        kind: Option<String>,
        status: &str,
        detail: Option<String>,
    ) {
        let Some(message_id) = self.message().await else {
            return;
        };
        // The UI's vocabulary, not the protocol's: `running`, `completed`,
        // `error`. `in_progress` and `pending` both mean a live row.
        let state = match status {
            "completed" => "completed",
            "failed" => "error",
            _ => "running",
        };

        if !self.tools.contains_key(call_id) {
            // A tool call ends the current prose/reasoning segment; flush buffered
            // chunks to SQLite before opening a new segment after the tool.
            self.text.seal(self.engine).await;
            self.reasoning.seal(self.engine).await;
        }
        if let Some(part_id) = self.tools.get(call_id).cloned() {
            let Ok(part) = messages::get_part(&self.engine.db.pool, &part_id).await else {
                return;
            };
            let mut payload = part.payload();
            payload["state"] = json!(state);
            if state != "running" {
                payload["endedAt"] = json!(crate::now_ms());
            }
            if let Some(detail) = detail {
                payload["resultPreview"] = json!(detail);
            }
            let _ = messages::update_part_payload(&self.engine.db.pool, &part_id, &payload).await;
            let _ = self.engine.events.send(CoreEvent::Part {
                conversation_id: self.child_id.to_owned(),
                message_id,
                part_id,
                kind: "tool_call".into(),
                payload,
            });
            return;
        }

        let mut payload = json!({
            "callId": call_id,
            "name": title,
            "server": "ACP",
            "args": {
                "title": title,
                "kind": kind,
            },
            "state": state,
            "startedAt": crate::now_ms(),
            "endedAt": if state == "running" { serde_json::Value::Null } else { json!(crate::now_ms()) },
            "executed": false,
            "approval": null,
        });
        if let Some(detail) = detail {
            payload["resultPreview"] = json!(detail);
        }
        let Ok(part) =
            messages::append_raw_part(&self.engine.db.pool, &message_id, "tool_call", &payload)
                .await
        else {
            return;
        };
        self.tools.insert(call_id.to_owned(), part.id.clone());
        let _ = self.engine.events.send(CoreEvent::Part {
            conversation_id: self.child_id.to_owned(),
            message_id,
            part_id: part.id,
            kind: "tool_call".into(),
            payload,
        });
    }

    /// Settle the message and its status.
    async fn finish(&mut self) {
        // Flush what the 250ms batch might still be holding, so the last words
        // of a turn survive a reload.
        self.text.flush(self.engine).await;
        self.reasoning.flush(self.engine).await;
        // A failure that happens before the agent emits anything leaves no
        // assistant message behind. Without this the chat keeps only the user
        // message and the run looks like it silently did nothing — which is
        // exactly how an authentication error in the agent presented itself.
        if self.message_id.is_none() && self.failure.is_some() && !self.cancelled {
            self.message().await;
        }
        if let Some(message_id) = self.message_id.clone() {
            let (status, error) = if self.cancelled {
                // The same status the built-in runner uses, so the transcript
                // renders a stop notice rather than an error.
                ("interrupted", None)
            } else {
                match &self.failure {
                    Some(message) => ("error", Some(message.clone())),
                    None => ("completed", None),
                }
            };
            let _ =
                messages::set_status(&self.engine.db.pool, &message_id, status, error.as_deref())
                    .await;
            let _ = self.engine.events.send(CoreEvent::MessageEnd {
                conversation_id: self.child_id.to_owned(),
                message_id,
                status: status.to_owned(),
                error,
            });
        }
        let notice = if self.cancelled {
            Some("Stopped.".to_owned())
        } else {
            self.failure.clone()
        };
        let _ = self.engine.events.send(CoreEvent::Status {
            conversation_id: self.child_id.to_owned(),
            status: TurnStatus::Idle,
            message: notice,
        });
    }
}

/// Whether the agent's configured policy settles this request without asking.
///
/// Only read-only work can be auto-approved. Everything else, including an
/// action whose kind the agent did not report, goes to the user.
fn policy_allows(
    policy: crate::db::repo::acp_agents::PermissionPolicy,
    kind: Option<&str>,
) -> bool {
    let kind = crate::db::repo::acp_agents::PermissionKind::parse(kind);
    crate::db::repo::acp_agents::auto_decide(policy, kind)
}

/// Forward an ACP permission request to the normal approval prompt.
///
/// The answer maps onto a real ACP option: approve selects `allow_once`, reject
/// selects `reject_once`, and a dismissal cancels the turn. `allow_always` is
/// never offered, because Jarvis cannot scope a rule the agent owns.
fn permission_handler(
    engine: Arc<ChatEngine>,
    child_id: &str,
    cancel: &CancellationToken,
    stored_policy: crate::db::repo::acp_agents::PermissionPolicy,
) -> PermissionHandler {
    let cancel = cancel.clone();
    let child_id = child_id.to_owned();
    Arc::new(move |info: PermissionRequestInfo| {
        let engine = engine.clone();
        let child_id = child_id.clone();
        let cancel = cancel.clone();
        Box::pin(async move {
            // Read the switch per request, not once when the session opened:
            // a session can outlive the toggle, and a binding now opens the
            // session before the user has touched Auto.
            let policy = if engine.auto_approve(&child_id) {
                crate::db::repo::acp_agents::PermissionPolicy::Auto
            } else {
                stored_policy
            };
            if policy_allows(policy, info.kind.as_deref()) {
                return PermissionDecision::Approve;
            }
            let call_id = format!("acp-{}", uuid::Uuid::new_v4());
            // Register before announcing: the UI may answer the moment it sees
            // the event, and an answer for an unknown call id would be lost.
            let receiver = engine.approvals.register(&call_id);
            // ACP gives whole files; join them so the existing modal shows
            // everything the agent intends to change.
            let diff = (!info.diffs.is_empty()).then(|| info.diffs.join("\n"));
            let mut args = json!({
                "kind": info.kind,
                "options": info
                    .options
                    .iter()
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>(),
            });
            if !info.locations.is_empty() {
                args["locations"] = json!(info.locations);
            }
            let _ = engine.events.send(CoreEvent::Approval {
                conversation_id: child_id.clone(),
                call_id: call_id.clone(),
                server: "ACP".into(),
                tool: info.title.clone(),
                args,
                // The agent remembers "always" itself, and ACP has no way for
                // us to scope a rule it owns.
                allow_always: false,
                action: info.kind.clone().unwrap_or_else(|| "tool".into()),
                resource: info
                    .locations
                    .first()
                    .cloned()
                    .unwrap_or_else(|| info.title.clone()),
                save_pattern: None,
                diff,
            });
            let answer = tokio::select! {
                _ = cancel.cancelled() => {
                    engine.approvals.cancel(&call_id);
                    return PermissionDecision::Cancel;
                }
                answer = receiver => answer.ok(),
            };
            match answer.map(|answer| answer.decision) {
                Some(ApprovalDecision::Once | ApprovalDecision::Always) => {
                    PermissionDecision::Approve
                }
                // A rejection's feedback is dropped on purpose: ACP's outcome is
                // just `reject_once`, with no field to carry text back. The
                // modal hides its comment box for ACP for the same reason.
                Some(ApprovalDecision::Reject) => PermissionDecision::Reject,
                None => PermissionDecision::Cancel,
            }
        })
    })
}

/// Turn a finished child history into the parent-facing report.
pub fn report_from_history(history: &[MessageWithParts]) -> (String, String) {
    let Some(last) = history
        .iter()
        .rev()
        .find(|item| item.message.role == "assistant")
    else {
        return ("failed".to_owned(), NO_ANSWER.to_owned());
    };
    if last.message.status == "error" {
        return (
            "failed".to_owned(),
            last.message
                .error
                .clone()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "The ACP agent failed.".to_owned()),
        );
    }
    if last.message.status == "interrupted" {
        // The user stopped it, so the answer is incomplete by definition. A
        // parent that is told "completed" here would build on half an answer.
        return (
            "failed".to_owned(),
            "The ACP turn was stopped before it finished, so its answer is incomplete.".to_owned(),
        );
    }
    // An ACP turn starts a new text part after each tool call, so the last
    // non-empty one is the report: the narration before a tool call is not the
    // answer the parent asked for.
    let report = last
        .parts
        .iter()
        .rev()
        .filter(|part| part.kind == "text")
        .filter_map(|part| {
            part.payload()
                .get("text")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
        .find(|text| !text.trim().is_empty());
    match report {
        Some(report) => ("completed".to_owned(), report.trim().to_owned()),
        None => ("failed".to_owned(), NO_ANSWER.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Message, Part};

    fn message(role: &str, status: &str, error: Option<&str>) -> Message {
        Message {
            id: "m1".into(),
            conversation_id: "c1".into(),
            role: role.into(),
            created_at: 0,
            status: status.into(),
            error: error.map(str::to_owned),
        }
    }

    fn text_part(text: &str) -> Part {
        Part {
            id: "p1".into(),
            message_id: "m1".into(),
            idx: 0,
            kind: "text".into(),
            payload_json: json!({ "text": text }).to_string(),
        }
    }

    fn history(message: Message, parts: Vec<Part>) -> Vec<MessageWithParts> {
        vec![MessageWithParts { message, parts }]
    }

    #[test]
    fn a_completed_turn_reports_its_text() {
        let (state, report) = report_from_history(&history(
            message("assistant", "completed", None),
            vec![text_part("All done.")],
        ));
        assert_eq!(state, "completed");
        assert_eq!(report, "All done.");
    }

    #[test]
    fn an_error_turn_reports_its_reason() {
        let (state, report) = report_from_history(&history(
            message("assistant", "error", Some("agent crashed")),
            vec![],
        ));
        assert_eq!(state, "failed");
        assert_eq!(report, "agent crashed");
    }

    #[test]
    fn an_empty_answer_is_a_failure_not_an_empty_report() {
        let (state, report) =
            report_from_history(&history(message("assistant", "completed", None), vec![]));
        assert_eq!(state, "failed");
        assert!(report.contains("without a final answer"));
    }

    #[test]
    fn auto_reads_policy_settles_read_only_requests() {
        use crate::db::repo::acp_agents::PermissionPolicy;
        // Reads and searches never reach the user under this policy.
        assert!(policy_allows(PermissionPolicy::AutoReads, Some("read")));
        assert!(policy_allows(PermissionPolicy::AutoReads, Some("search")));
        assert!(policy_allows(PermissionPolicy::AutoReads, Some("think")));
        // Anything that can change state still asks.
        assert!(!policy_allows(PermissionPolicy::AutoReads, Some("edit")));
        assert!(!policy_allows(PermissionPolicy::AutoReads, Some("execute")));
        assert!(!policy_allows(PermissionPolicy::AutoReads, Some("delete")));
        // An unreported kind must not be guessed as harmless.
        assert!(!policy_allows(PermissionPolicy::AutoReads, None));
        assert!(!policy_allows(PermissionPolicy::AutoReads, Some("mystery")));
    }

    #[test]
    fn an_interrupted_message_is_not_a_completed_report() {
        let (state, report) = report_from_history(&history(
            message("assistant", "interrupted", None),
            vec![text_part("half an answer")],
        ));
        assert_eq!(state, "failed");
        assert!(report.contains("stopped"), "{report}");
    }

    #[test]
    fn auto_policy_allows_everything_except_delete() {
        use crate::db::repo::acp_agents::PermissionPolicy;
        assert!(policy_allows(PermissionPolicy::Auto, Some("read")));
        assert!(policy_allows(PermissionPolicy::Auto, Some("edit")));
        assert!(policy_allows(PermissionPolicy::Auto, Some("execute")));
        assert!(policy_allows(PermissionPolicy::Auto, Some("move")));
        // Irreversible, so it still asks even in Auto.
        assert!(!policy_allows(PermissionPolicy::Auto, Some("delete")));
        // An unreported kind is allowed here: the user asked for automatic
        // approval, and refusing unknown kinds would make the setting look
        // broken as soon as an agent adds a tool.
        assert!(policy_allows(PermissionPolicy::Auto, None));
        assert!(policy_allows(PermissionPolicy::Auto, Some("mystery")));
    }

    #[test]
    fn auto_reads_still_refuses_edits_even_though_auto_allows_them() {
        use crate::db::repo::acp_agents::PermissionPolicy;
        assert!(!policy_allows(PermissionPolicy::AutoReads, Some("edit")));
        assert!(policy_allows(PermissionPolicy::Auto, Some("edit")));
    }

    #[test]
    fn ask_policy_never_settles_anything() {
        use crate::db::repo::acp_agents::PermissionPolicy;
        for kind in [Some("read"), Some("search"), Some("think"), None] {
            assert!(!policy_allows(PermissionPolicy::Ask, kind), "{kind:?}");
        }
    }

    #[test]
    fn a_history_without_an_assistant_message_fails() {
        let (state, _) = report_from_history(&history(
            message("user", "completed", None),
            vec![text_part("question")],
        ));
        assert_eq!(state, "failed");
    }

    #[test]
    fn the_last_assistant_message_wins() {
        let history = vec![
            MessageWithParts {
                message: message("assistant", "completed", None),
                parts: vec![text_part("old")],
            },
            MessageWithParts {
                message: Message {
                    id: "m2".into(),
                    ..message("assistant", "completed", None)
                },
                parts: vec![Part {
                    id: "p2".into(),
                    message_id: "m2".into(),
                    idx: 0,
                    kind: "text".into(),
                    payload_json: json!({ "text": "new" }).to_string(),
                }],
            },
        ];
        let (state, report) = report_from_history(&history);
        assert_eq!(state, "completed");
        assert_eq!(report, "new");
    }

    #[tokio::test]
    async fn pre_tool_text_is_flushed_and_separated_when_a_tool_starts() {
        let db = crate::db::Db::open_memory().await.unwrap();
        let secrets = Arc::new(crate::secrets::MemoryStore::default());
        let mcp = Arc::new(crate::mcp::McpManager::new(db.clone(), secrets.clone()));
        let tmp = tempfile::tempdir().unwrap();
        let engine = ChatEngine::new(
            db.clone(),
            secrets,
            mcp,
            tmp.path().join("tool-output"),
            tmp.path().join("attachments"),
        );
        let conversation = conversations::create(&db.pool, "ACP test", None, None)
            .await
            .unwrap();
        let (_tx, rx) = mpsc::unbounded_channel();
        let mut run = TurnRun {
            engine: &engine,
            child_id: &conversation.id,
            events: rx,
            message_id: None,
            text: SegmentBuffer::new("text"),
            reasoning: SegmentBuffer::new("reasoning"),
            tools: HashMap::new(),
            failure: None,
            cancelled: false,
        };

        run.append_text("Checking files first.").await;
        run.upsert_tool("c1", "Read", Some("read".into()), "in_progress", None)
            .await;
        run.append_text("All good.").await;
        run.finish().await;

        let message_id = run.message_id.unwrap();
        let parts = messages::parts_for_message(&db.pool, &message_id)
            .await
            .unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].kind, "text");
        assert_eq!(parts[0].payload()["text"], "Checking files first.");
        assert_eq!(parts[1].kind, "tool_call");
        assert_eq!(parts[2].kind, "text");
        assert_eq!(parts[2].payload()["text"], "All good.");
    }
}
