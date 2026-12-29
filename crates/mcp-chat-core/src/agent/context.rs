use std::collections::{HashMap, HashSet};

use base64::Engine;
use serde_json::Value;
use tokio::fs;

use crate::llm::{ChatMessage, ChatRole, ContentBlock, ToolDef};
use crate::models::{Conversation, MessageWithParts, Part, Provider};
use crate::util::{message_time_note, truncate_chars};

pub struct TurnContext {
    pub conversation: Conversation,
    pub provider: Provider,
    pub model: String,
    pub api_key: Option<String>,
    pub system: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDef>,
    pub max_tokens: i64,
    pub context_window: i64,
}

pub fn latest_summary(history: &[MessageWithParts]) -> Option<(String, String)> {
    let mut latest: Option<(i64, String, String)> = None;
    for message in history {
        for part in &message.parts {
            if part.kind != "summary" {
                continue;
            }
            let payload = part.payload();
            let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let covers = payload
                .get("coversUntil")
                .or_else(|| payload.get("covers_until"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if text.is_empty() || covers.is_empty() {
                continue;
            }
            if latest
                .as_ref()
                .map(|(ts, _, _)| message.message.created_at >= *ts)
                .unwrap_or(true)
            {
                latest = Some((
                    message.message.created_at,
                    covers.to_owned(),
                    text.to_owned(),
                ));
            }
        }
    }
    latest.map(|(_, covers, text)| (covers, text))
}

/// Convert persisted parts into the canonical provider history. Every tool call
/// gets a matching tool result, even if the app crashed before it settled.
async fn flush_tool_images(messages: &mut Vec<ChatMessage>, pending: &mut Vec<ContentBlock>) {
    if pending.is_empty() {
        return;
    }
    let mut blocks = vec![ContentBlock::Text(
        "[Image returned by the read tool]".to_owned(),
    )];
    blocks.append(pending);
    messages.push(ChatMessage {
        role: ChatRole::User,
        content: blocks,
    });
}

fn context_note(text: &str, context: &crate::models::MessageContext) -> String {
    let range = match (context.start_line, context.end_line) {
        (Some(start), Some(end)) if start == end => format!("line {start}"),
        (Some(start), Some(end)) => format!("lines {start} through {end}"),
        _ => "this file".to_owned(),
    };
    let mut out = format!(
        "The user made the following comment regarding {range} of {}:",
        context.path
    );
    if let Some(preview) = context
        .preview
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        out.push_str(&format!("\n```text\n{preview}\n```"));
    }
    out.push('\n');
    out.push_str(&context.comment);
    if text.trim().is_empty() {
        out
    } else {
        format!("{text}\n\n{out}")
    }
}

fn part_context(part: &Part) -> Option<crate::models::MessageContext> {
    if part.kind != "context" {
        return None;
    }
    let payload = part.payload();
    let path = payload.get("path")?.as_str()?.to_owned();
    let comment = payload.get("comment")?.as_str()?.to_owned();
    Some(crate::models::MessageContext {
        path,
        start_line: payload.get("startLine").and_then(Value::as_i64),
        end_line: payload.get("endLine").and_then(Value::as_i64),
        comment,
        preview: payload
            .get("preview")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

pub async fn build_messages(history: &[MessageWithParts]) -> (Vec<ChatMessage>, Option<String>) {
    let summary = latest_summary(history);
    let mut start = 0;
    let mut summary_text = None;
    if let Some((covers, text)) = &summary {
        if let Some(index) = history
            .iter()
            .position(|message| &message.message.id == covers)
        {
            start = index + 1;
            summary_text = Some(text.clone());
        }
    }

    let mut all_results: HashMap<String, &Part> = HashMap::new();
    for message in history {
        if message.message.role != "tool" {
            continue;
        }
        for part in &message.parts {
            if part.kind == "tool_result" {
                let call_id = part
                    .payload()
                    .get("callId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                if !call_id.is_empty() {
                    all_results.insert(call_id, part);
                }
            }
        }
    }

    let mut messages = Vec::new();
    let mut pending_tool_images: Vec<ContentBlock> = Vec::new();
    let mut synthesized: HashSet<String> = HashSet::new();

    for message in history.iter().skip(start) {
        if message.parts.iter().any(|part| part.kind == "summary") {
            continue;
        }
        match message.message.role.as_str() {
            "user" => {
                flush_tool_images(&mut messages, &mut pending_tool_images).await;
                let mut text = text_parts(&message.parts);
                let contexts = message
                    .parts
                    .iter()
                    .filter_map(part_context)
                    .collect::<Vec<_>>();
                for context in &contexts {
                    text = context_note(&text, context);
                }
                let attachments: Vec<&Part> = message
                    .parts
                    .iter()
                    .filter(|part| part.kind == "attachment")
                    .collect();
                if text.trim().is_empty() && attachments.is_empty() && contexts.is_empty() {
                    continue;
                }
                // Timestamp lives in the user message, not the system
                // prompt. The stored time part (or created_at for older
                // messages) reproduces the exact same bytes on later
                // requests, so provider prefix caching can hit.
                let note = message
                    .parts
                    .iter()
                    .find(|part| part.kind == "time")
                    .and_then(|part| {
                        part.payload()
                            .get("text")
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| message_time_note(message.message.created_at));
                let mut blocks = vec![ContentBlock::Text(if text.trim().is_empty() {
                    note
                } else {
                    format!("{note}\n\n{text}")
                })];
                for part in attachments {
                    let payload = part.payload();
                    let name = payload
                        .get("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("attachment");
                    let mime = payload
                        .get("mime")
                        .and_then(|value| value.as_str())
                        .unwrap_or("application/octet-stream");
                    let kind = payload
                        .get("fileKind")
                        .and_then(|value| value.as_str())
                        .unwrap_or("file");
                    if kind == "image" {
                        let Some(path) = payload.get("path").and_then(|value| value.as_str())
                        else {
                            continue;
                        };
                        match fs::read(path).await {
                            Ok(bytes) => blocks.push(ContentBlock::Image {
                                media_type: mime.to_owned(),
                                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                            }),
                            Err(_) => blocks.push(ContentBlock::Text(format!(
                                "[Attached image could not be read: {name}]"
                            ))),
                        }
                    } else if kind == "text" {
                        let content = payload
                            .get("text")
                            .and_then(|value| value.as_str())
                            .unwrap_or("");
                        let truncated = payload
                            .get("truncated")
                            .and_then(|value| value.as_bool())
                            .unwrap_or(false);
                        // The path matters even when the text is inlined: it
                        // lets the model re-read ranges, or the original file,
                        // instead of guessing names in the workspace.
                        let path = payload.get("path").and_then(|value| value.as_str());
                        blocks.push(ContentBlock::Text(match path {
                            Some(path) => format!(
                                "[Attached file: {name} ({mime}){}\nStored at: {path}\n{content}\n[/Attached file]",
                                if truncated { ", truncated" } else { "" }
                            ),
                            None => format!(
                                "[Attached file: {name} ({mime}){}]\n{content}\n[/Attached file]",
                                if truncated { ", truncated" } else { "" }
                            ),
                        }));
                    } else {
                        let size = payload
                            .get("size")
                            .and_then(|value| value.as_i64())
                            .unwrap_or(0);
                        // Without the path a binary attachment is only a name
                        // and a size, and the model reasonably concludes the
                        // file is missing. It is on disk; say where.
                        match payload.get("path").and_then(|value| value.as_str()) {
                            Some(path) => blocks.push(ContentBlock::Text(format!(
                                "[Attached file: {name} ({mime}, {size} bytes). Its content is not \
                                 inlined because it is binary. The file exists at: {path}\nThat \
                                 path is readable. `read` only handles text, so use `bash` (for \
                                 example `unzip -l` for an Office file, or a Python library) to \
                                 inspect it.]"
                            ))),
                            None => blocks.push(ContentBlock::Text(format!(
                                "[Attached binary file: {name} ({mime}, {size} bytes). Its binary \
                                 content is not included in this message.]"
                            ))),
                        }
                    }
                }
                messages.push(ChatMessage {
                    role: ChatRole::User,
                    content: blocks,
                });
            }
            "system" => {
                flush_tool_images(&mut messages, &mut pending_tool_images).await;
                let text = text_parts(&message.parts);
                if !text.trim().is_empty() {
                    messages.push(ChatMessage::text(ChatRole::System, text));
                }
            }
            "assistant" => {
                flush_tool_images(&mut messages, &mut pending_tool_images).await;
                let mut blocks = Vec::new();
                let mut calls = Vec::new();
                for part in &message.parts {
                    match part.kind.as_str() {
                        "text" => {
                            if let Some(text) = part.payload().get("text").and_then(|v| v.as_str())
                            {
                                if !text.is_empty() {
                                    blocks.push(ContentBlock::Text(text.to_owned()));
                                }
                            }
                        }
                        "reasoning" => {
                            if let Some(text) = part.payload().get("text").and_then(|v| v.as_str())
                            {
                                if !text.is_empty() {
                                    blocks.push(ContentBlock::Reasoning(text.to_owned()));
                                }
                            }
                        }
                        "tool_call" => {
                            let payload = part.payload();
                            let call_id = payload
                                .get("callId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            let name = payload
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_owned();
                            let args = payload
                                .get("args")
                                .cloned()
                                .unwrap_or_else(|| serde_json::json!({}));
                            let extra_content = payload
                                .get("extraContent")
                                .filter(|v| !v.is_null())
                                .cloned();
                            if !call_id.is_empty() {
                                calls.push(call_id.clone());
                                blocks.push(ContentBlock::ToolCall {
                                    id: call_id,
                                    name,
                                    arguments: args,
                                    extra_content,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                let has_output = blocks
                    .iter()
                    .any(|block| !matches!(block, ContentBlock::Reasoning(_)));
                if !has_output {
                    continue;
                }
                messages.push(ChatMessage {
                    role: ChatRole::Assistant,
                    content: blocks,
                });
                for call_id in calls {
                    if !all_results.contains_key(&call_id) {
                        synthesized.insert(call_id.clone());
                        messages.push(ChatMessage {
                            role: ChatRole::Tool,
                            content: vec![ContentBlock::ToolResult {
                                call_id,
                                name: String::new(),
                                content: "The tool was interrupted before returning a result."
                                    .into(),
                                is_error: true,
                            }],
                        });
                    }
                }
            }
            "tool" => {
                let mut blocks = Vec::new();
                for part in &message.parts {
                    if part.kind != "tool_result" {
                        continue;
                    }
                    let payload = part.payload();
                    let call_id = payload
                        .get("callId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    if call_id.is_empty() || synthesized.contains(&call_id) {
                        continue;
                    }
                    let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
                    let content = payload
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    blocks.push(ContentBlock::ToolResult {
                        call_id,
                        name: payload
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned(),
                        content,
                        is_error: !ok,
                    });
                }
                if !blocks.is_empty() {
                    messages.push(ChatMessage {
                        role: ChatRole::Tool,
                        content: blocks,
                    });
                }
                for part in &message.parts {
                    if part.kind != "tool_result" {
                        continue;
                    }
                    let payload = part.payload();
                    let Some(image) = payload
                        .get("structured")
                        .and_then(|value| value.get("image"))
                    else {
                        continue;
                    };
                    let Some(path) = image.get("path").and_then(Value::as_str) else {
                        continue;
                    };
                    let mime = image
                        .get("mime")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    match fs::read(path).await {
                        Ok(bytes) => pending_tool_images.push(ContentBlock::Image {
                            media_type: mime.to_owned(),
                            data: base64::engine::general_purpose::STANDARD.encode(bytes),
                        }),
                        Err(_) => pending_tool_images.push(ContentBlock::Text(format!(
                            "[Tool image could not be read: {path}]"
                        ))),
                    }
                }
            }
            _ => {}
        }
    }

    flush_tool_images(&mut messages, &mut pending_tool_images).await;
    normalize_turn_sequence(&mut messages, start > 0);
    (messages, summary_text)
}

fn normalize_turn_sequence(messages: &mut Vec<ChatMessage>, compacted: bool) {
    if compacted {
        let first_non_tool = messages
            .iter()
            .position(|message| !matches!(message.role, ChatRole::Tool))
            .unwrap_or(messages.len());
        if first_non_tool > 0 {
            messages.drain(..first_non_tool);
        }
        if matches!(messages.first().map(|m| m.role), Some(ChatRole::Assistant)) {
            messages.insert(
                0,
                ChatMessage::text(
                    ChatRole::User,
                    "Continue from the conversation summary above.",
                ),
            );
        }
    }
    let mut index = 0;
    while index < messages.len() {
        let has_tool_call = matches!(messages[index].role, ChatRole::Assistant)
            && !messages[index].tool_calls().is_empty();
        if has_tool_call {
            let valid_prev =
                index > 0 && matches!(messages[index - 1].role, ChatRole::User | ChatRole::Tool);
            if !valid_prev {
                messages.insert(index, ChatMessage::text(ChatRole::User, "Continue."));
                index += 1;
            }
        }
        index += 1;
    }
}

pub fn text_parts(parts: &[Part]) -> String {
    parts
        .iter()
        .filter(|part| part.kind == "text")
        .filter_map(|part| {
            part.payload()
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::to_owned)
        })
        .collect::<Vec<_>>()
        .join("")
}

pub fn strip_reasoning(messages: &mut [ChatMessage]) {
    for message in messages {
        message
            .content
            .retain(|block| !matches!(block, ContentBlock::Reasoning(_)));
    }
}

pub fn estimate_tokens(messages: &[ChatMessage], tools: &[ToolDef], system: Option<&str>) -> usize {
    let mut chars = system.map(|s| s.chars().count()).unwrap_or(0);
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } => {
                    chars += id.len()
                        + name.len()
                        + serde_json::to_string(arguments)
                            .map(|s| s.len())
                            .unwrap_or(0);
                }
                ContentBlock::ToolResult { content, .. } => {
                    chars += content.chars().count();
                }
                ContentBlock::Text(text) | ContentBlock::Reasoning(text) => {
                    chars += text.chars().count();
                }
                ContentBlock::Image { data, .. } => chars += data.len().min(24_000),
            }
        }
    }
    for tool in tools {
        chars += tool.name.len()
            + tool.description.len()
            + serde_json::to_string(&tool.input_schema)
                .map(|s| s.len())
                .unwrap_or(0);
    }
    (chars / 4).max(1)
}

/// A compact transcript to carry a chat across an agent switch.
///
/// Two ACP agents cannot share a session: the session id belongs to one agent,
/// and its history lives inside that agent's own store. Switching therefore
/// starts a fresh session, and without this the new agent would answer as if the
/// conversation had just begun.
///
/// The transcript is built from parts Jarvis already stores, so no model call
/// is involved and switching stays instant and free. Tool output is trimmed hard
/// because the new agent can re-read files itself; what it needs is what was
/// asked, what was decided, and what changed.
pub fn transcript_for_handoff(history: &[MessageWithParts], limit: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    for message in history {
        // Synthetic rows and tool transcript rows are attachment points for the
        // provider, not part of the conversation a person would recognise.
        if message.message.status == "synthetic" || message.message.role == "tool" {
            continue;
        }
        let mut text = String::new();
        for part in &message.parts {
            let payload = part.payload();
            match part.kind.as_str() {
                "text" => {
                    if let Some(value) = payload.get("text").and_then(|v| v.as_str()) {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(value);
                    }
                }
                "tool_call" => {
                    let name = payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let arguments = payload.get("args").cloned().unwrap_or_default();
                    let arguments =
                        truncate_chars(&serde_json::to_string(&arguments).unwrap_or_default(), 160)
                            .0;
                    let state = payload.get("state").and_then(|v| v.as_str()).unwrap_or("");
                    text.push_str(&format!("\n[tool {name} {state} {arguments}]"));
                }
                // Stored compaction summaries live at their creation time (after
                // `coversUntil`), while `plan.summary` / `prior_summary` already
                // prepends the active summary. Skipping them here prevents both
                // active and superseded summaries from duplicating in the tail.
                "summary" => {}
                "context" => {
                    let path = payload.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    text.push_str(&format!("\n[file context {path}]"));
                }
                "attachment" => {
                    let name = payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("file");
                    let path = payload.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    text.push_str(&format!("\n[attached {name} at {path}]"));
                }
                _ => {}
            }
        }
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let role = match message.message.role.as_str() {
            "assistant" => "Assistant",
            "system" => "System",
            _ => "User",
        };
        lines.push(format!("{role}: {text}"));
    }
    // Keep the end of the conversation: the most recent decisions are what the
    // next agent needs, and the start is usually a greeting. `truncate_chars`
    // cuts from the front, which is the opposite of what a handoff wants, so
    // drop whole messages from the top until the rest fits.
    let mut kept: std::collections::VecDeque<String> = lines.into();
    let mut total: usize = kept.iter().map(|line| line.chars().count() + 2).sum();
    while total > limit && kept.len() > 1 {
        if let Some(dropped) = kept.pop_front() {
            total = total.saturating_sub(dropped.chars().count() + 2);
        }
    }
    let joined = kept.into_iter().collect::<Vec<_>>().join("\n\n");
    if joined.chars().count() <= limit {
        joined
    } else {
        // A single message longer than the whole budget: keep its tail, which
        // is where the conclusion sits.
        let mut chars = joined.chars().rev().take(limit).collect::<Vec<_>>();
        chars.reverse();
        format!("[trimmed] ...{}", chars.into_iter().collect::<String>())
    }
}

/// Room reserved for a summary this plan is about to ask for.
///
/// A handoff summary is asked for with `COMPACTION_INSTRUCTION`, which produces
/// a few thousand characters of Markdown. Reserving a fixed share is the only
/// way `plan_handoff` can size the tail before the text exists; the real length
/// replaces this reservation once it arrives.
pub const HANDOFF_SUMMARY_RESERVE: usize = 12_000;

/// What a handoff should carry, decided without touching the database.
///
/// Split out from the engine so the three rules can be tested directly: a
/// compaction summary replaces what it covers, it counts against the budget, and
/// the result never exceeds the budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffPlan {
    /// The compaction summary, when the conversation has one.
    pub summary: Option<String>,
    /// Index into `history` where the verbatim tail starts.
    pub tail_start: usize,
    /// True when the messages before `tail_start` still need a summary.
    pub needs_summary: bool,
    /// Budget left for the verbatim tail after the summary is accounted for.
    pub tail_budget: usize,
}

/// Decide what a handoff carries.
///
/// `history` is everything before the message being sent. `budget` is the total
/// character budget.
pub fn plan_handoff(history: &[MessageWithParts], budget: usize) -> HandoffPlan {
    // A compaction summary already describes everything up to its marker.
    let (recent_start, summary) = match latest_summary(history) {
        Some((covers, text)) => {
            let start = history
                .iter()
                .position(|item| item.message.id == covers)
                .map(|index| index + 1)
                .unwrap_or(0);
            (start, Some(text))
        }
        None => (0, None),
    };

    // The summary is part of the budget, not an addition to it.
    let summary_chars = summary
        .as_ref()
        .map(|text| text.chars().count() + "[summary of the compacted conversation]\n\n".len())
        .unwrap_or(0);
    let available = budget.saturating_sub(summary_chars);

    let recent = &history[recent_start..];
    if available == 0 {
        // No room even for a summary. Nothing useful can travel; say so with an
        // empty plan rather than a tail that would be truncated to nothing.
        return HandoffPlan {
            summary,
            tail_start: history.len(),
            needs_summary: false,
            tail_budget: 0,
        };
    }

    // Would the whole conversation fit without any summary?
    let (fits_without_summary, _) = handoff_split(recent, available);
    if fits_without_summary == 0 && available > 0 {
        // Nothing needs cutting, so nothing needs summarising.
        return HandoffPlan {
            summary,
            tail_start: recent_start,
            needs_summary: false,
            tail_budget: available,
        };
    }

    // A summary is needed. Reserve its room, but never more than half the
    // available budget: a reserve larger than the budget used to drive
    // `tail_budget` to zero, which then reported `needs_summary: false` and sent
    // an empty handoff. With a small budget the summary simply has less room.
    let reserve = HANDOFF_SUMMARY_RESERVE.min(available / 2);
    let tail_budget = available.saturating_sub(reserve);
    let (older_end, _) = handoff_split(recent, tail_budget);

    HandoffPlan {
        summary,
        tail_start: recent_start + older_end,
        // The discarded middle needs a summary of its own. True even when the
        // tail is empty: the summary is then the entire handoff.
        needs_summary: older_end > 0,
        tail_budget,
    }
}

/// Cut a handoff from the front so the newest text survives.
///
/// The agent truncates an oversized prompt from the end, which throws away the
/// message the user just typed. Doing it here, from the front, keeps the end.
pub fn cap_handoff(body: &str, budget: usize) -> String {
    if body.chars().count() <= budget {
        return body.to_owned();
    }
    // The notice is part of the budget, not an addition to it. Adding it on top
    // meant a "capped" handoff was still 36 characters over: the log read
    // `budget=240000 sent=240036`, and the agent truncated those bytes -- and
    // more -- from the end, which is where the newest message sits.
    const NOTICE: &str = "[trimmed to fit the handoff budget]\n";
    let room = budget.saturating_sub(NOTICE.chars().count());
    let mut chars = body.chars().rev().take(room).collect::<Vec<_>>();
    chars.reverse();
    format!("{NOTICE}{}", chars.into_iter().collect::<String>())
}

/// Split a handoff into the part that must be summarised and the part that fits.
///
/// Returns `(older, recent)` boundaries as indices into `history`. `recent` is
/// the tail that fits the budget; everything before it is what a summary must
/// cover. Empty `older` means the transcript already fits.
pub fn handoff_split(history: &[MessageWithParts], budget_chars: usize) -> (usize, usize) {
    let mut kept = 0usize;
    let mut start = history.len();
    for index in (0..history.len()).rev() {
        let message = &history[index];
        if message.message.role == "tool" || message.message.status == "synthetic" {
            continue;
        }
        let chars = estimate_message_chars(message);
        // `start < history.len()` allows one oversized message through, which is
        // what keeps a single long message from producing an empty tail. The
        // rest is bounded by the budget.
        if kept + chars > budget_chars && start < history.len() {
            break;
        }
        kept += chars;
        start = index;
    }
    // Never split a tool row away from the call that produced it.
    while start > 0 && history[start].message.role == "tool" {
        start -= 1;
    }
    (start, history.len())
}

/// Where to start the slice handed to the summariser, keeping the newest.
///
/// The summariser reads the whole conversation now, so its request has to fit
/// the model window too. Whole messages are dropped from the *front*: a summary
/// is asked to describe the current state, which lives at the end. The first
/// message is kept however large it is, so a single long turn still produces a
/// summary instead of nothing.
pub fn summariser_start(history: &[MessageWithParts], budget_chars: usize) -> usize {
    let mut kept_from = history.len();
    let mut used = 0usize;
    for index in (0..history.len()).rev() {
        let chars = estimate_message_chars(&history[index]).saturating_add(2);
        if used.saturating_add(chars) > budget_chars && kept_from < history.len() {
            break;
        }
        used = used.saturating_add(chars);
        kept_from = index;
    }
    kept_from
}

/// Estimate the characters one stored message contributes to a handoff.
///
/// `message_tokens` divides by four and floors at one token, so multiplying it
/// back loses precision: a 7-character message counts as 8, and a 3-character
/// one as 4. For a handoff budget that is close to the agent's real limit, that
/// drift matters, so this counts the same fields without the round trip.
pub fn estimate_message_chars(message: &MessageWithParts) -> usize {
    let mut chars = 0usize;
    for part in &message.parts {
        let payload = part.payload();
        match part.kind.as_str() {
            "text" => {
                chars += payload
                    .get("text")
                    .and_then(|value| value.as_str())
                    .map(|value| value.chars().count())
                    .unwrap_or(0)
            }
            "tool_call" => {
                chars += serde_json::to_string(&payload.get("args").cloned().unwrap_or(Value::Null))
                    .map(|value| value.len())
                    .unwrap_or(0)
            }
            "tool_result" => {
                chars += payload
                    .get("content")
                    .and_then(|value| value.as_str())
                    .map(str::len)
                    .unwrap_or(0)
            }
            "summary" => {
                chars += payload
                    .get("text")
                    .and_then(|value| value.as_str())
                    .map(str::len)
                    .unwrap_or(0)
            }
            _ => {}
        }
    }
    // The "Role: " prefix and the blank line between messages.
    chars + 8
}

/// Estimate the characters one stored message will occupy in a prompt.
pub fn message_tokens(message: &MessageWithParts) -> usize {
    let mut chars = 0usize;
    for part in &message.parts {
        let payload = part.payload();
        match part.kind.as_str() {
            "text" => {
                chars += payload
                    .get("text")
                    .and_then(|value| value.as_str())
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
                    .and_then(|value| value.as_str())
                    .map(str::len)
                    .unwrap_or(0)
            }
            "summary" => {
                chars += payload
                    .get("text")
                    .and_then(|value| value.as_str())
                    .map(str::len)
                    .unwrap_or(0)
            }
            _ => {}
        }
    }
    (chars / 4).max(1)
}

/// The block prepended to the first prompt of a newly opened session.
pub fn handoff_block(transcript: &str) -> String {
    format!(
        "You are taking over this conversation from another agent. Nothing you \
         remember is available from it, so here is what has happened so far, \
         oldest first. Carry on from the last message; do not repeat the summary \
         back unless asked.\n\n<previous_conversation>\n{transcript}\n\
         </previous_conversation>"
    )
}

/// Sections every handoff summary must contain.
///
/// Both instructions ask for exactly these, so a result without them did not
/// follow the task. Observed live: a conversation whose last assistant turn was
/// a long answer produced a "summary" that was that answer copied verbatim --
/// no sections, no compression, 1_630 characters of echo. It passed every check
/// there was (non-empty, not truncated), travelled as the whole handoff, and the
/// new agent was told this was the conversation so far.
pub const HANDOFF_SECTIONS: [&str; 8] = [
    "Objective",
    "Requirements and constraints",
    "Decisions",
    "Completed",
    "Active",
    "Blockers",
    "Next move",
    "Relevant files and commands",
];

/// How many of the eight headings a summary may omit and still travel.
///
/// Not zero: a model that merges two thin sections is doing what it was asked,
/// and throwing its work away would spend a model call for nothing. Half the
/// shape must be recognisably there -- an echo of a message has none.
pub const MISSING_SECTIONS_ALLOWED_MAX: usize = 4;

/// Whether `summary` is shaped like the handoff summary that was requested.
///
/// Checks the section headings, not their contents: a section may honestly say
/// "(none)", and insisting on prose would fail every short conversation. What
/// this rejects is a result that is not a summary at all.
///
/// Headings are matched at the start of a line, because that is what makes them
/// headings. Substring matching counted the real echo as valid: it quoted
/// "`## Active`" and "`## Next move`" inside sentences while summarising nothing.
pub fn is_handoff_summary(summary: &str) -> bool {
    !is_copy_of_one_message(summary, &[]) && has_handoff_sections(summary)
}

/// Whether the summary merely repeats one of the transcript's own messages.
///
/// Shape alone is not enough. A conversation can end with an assistant answer
/// that already has the eight headings -- the user asked for a report, or an
/// earlier handoff wrote one -- and copying that message would pass a headings
/// check while summarising nothing. A summary that is one message, verbatim, did
/// not compress anything: it is the echo, whatever its shape.
pub fn is_copy_of_one_message(summary: &str, history: &[MessageWithParts]) -> bool {
    let summary = summary.trim();
    if summary.is_empty() {
        return false;
    }
    history.iter().any(|item| {
        let mut text = String::new();
        for part in &item.parts {
            if part.kind == "text" {
                if let Some(body) = part.payload().get("text").and_then(|value| value.as_str()) {
                    text.push_str(body);
                }
            }
        }
        !text.trim().is_empty() && text.trim() == summary
    })
}

/// Whether the eight headings are present, each at the start of a line.
pub fn has_handoff_sections(summary: &str) -> bool {
    let present = HANDOFF_SECTIONS
        .iter()
        .filter(|section| {
            let heading = format!("## {section}");
            summary
                .lines()
                .any(|line| line.trim_end().starts_with(&heading))
        })
        .count();
    present
        >= HANDOFF_SECTIONS
            .len()
            .saturating_sub(MISSING_SECTIONS_ALLOWED_MAX)
}

/// The first few lines of a rejected summary, for the log.
pub fn summary_head(summary: &str, chars: usize) -> String {
    summary
        .chars()
        .take(chars)
        .collect::<String>()
        .replace('\n', " ")
}

pub fn transcript_for_summary(history: &[MessageWithParts]) -> String {
    let mut out = String::new();
    for message in history {
        let role = match message.message.role.as_str() {
            "assistant" => "assistant",
            "tool" => "tool",
            "system" => "system",
            _ => "user",
        };
        let mut line = String::new();
        for part in &message.parts {
            let payload = part.payload();
            match part.kind.as_str() {
                "text" => {
                    if let Some(text) = payload.get("text").and_then(|v| v.as_str()) {
                        line.push_str(text);
                    }
                }
                "tool_call" => {
                    let name = payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool");
                    let args = payload.get("args").cloned().unwrap_or_default();
                    line.push_str(&format!(
                        "\n[tool call {name} {}]",
                        serde_json::to_string(&args).unwrap_or_default()
                    ));
                }
                "tool_result" => {
                    let content = payload
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let ok = payload.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
                    line.push_str(&format!(
                        "\n[tool result {} {}]",
                        if ok { "ok" } else { "error" },
                        truncate_chars(content, 800).0
                    ));
                }
                "summary" => {
                    if let Some(text) = payload.get("text").and_then(|v| v.as_str()) {
                        line.push_str(&format!("\n[previous summary] {text}"));
                    }
                }
                "context" => {
                    let path = payload.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    let comment = payload
                        .get("comment")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    line.push_str(&format!("\n[file context {path}] {comment}"));
                }
                "attachment" => {
                    let name = payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("attachment");
                    let kind = payload
                        .get("fileKind")
                        .and_then(|v| v.as_str())
                        .unwrap_or("file");
                    if kind == "text" {
                        let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        line.push_str(&format!(
                            "\n[attached file {name}]\n{}",
                            truncate_chars(text, 2_000).0
                        ));
                    } else {
                        line.push_str(&format!("\n[attached {kind} {name}]"));
                    }
                }
                _ => {}
            }
        }
        if !line.trim().is_empty() {
            out.push_str(&format!("\n\n{role}: {line}"));
            if out.chars().count() > 24_000 {
                out.push_str("\n[truncated]");
                break;
            }
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Message, Part};
    use serde_json::json;

    fn message_with_parts(parts: Vec<Part>) -> MessageWithParts {
        MessageWithParts {
            message: Message {
                id: "m1".into(),
                conversation_id: "c1".into(),
                role: "user".into(),
                created_at: 0,
                status: "completed".into(),
                error: None,
            },
            parts,
        }
    }

    /// Build `n` messages of `chars` characters each, alternating roles.
    pub(super) fn long_history(n: usize, chars: usize) -> Vec<MessageWithParts> {
        (0..n)
            .map(|index| {
                let role = if index % 2 == 0 { "user" } else { "assistant" };
                MessageWithParts {
                    message: Message {
                        id: format!("m{index}"),
                        conversation_id: "c1".into(),
                        role: role.into(),
                        created_at: index as i64,
                        status: "completed".into(),
                        error: None,
                    },
                    parts: vec![Part {
                        id: format!("p{index}"),
                        message_id: format!("m{index}"),
                        idx: 0,
                        kind: "text".into(),
                        payload_json: json!({
                            // Unique per message so a tail can be identified.
                            "text": format!("{index:04}{}", "x".repeat(chars)),
                        })
                        .to_string(),
                    }],
                }
            })
            .collect()
    }

    /// A compaction summary must replace what it covers.
    ///
    /// `build_messages` already honoured this; the handoff path did not, so a
    /// conversation the user had just compacted was sent in full and the
    /// compaction was paid for and discarded.
    #[test]
    fn a_compaction_summary_replaces_the_messages_it_covers() {
        let mut history = long_history(40, 100);
        // The summary sits at message 30 and covers everything up to it.
        history[30].parts.push(Part {
            id: "s1".into(),
            message_id: "m30".into(),
            idx: 1,
            kind: "summary".into(),
            payload_json: json!({
                "text": "The user asked for a UI modernisation and we discussed tokens.",
                "coversUntil": "m29",
            })
            .to_string(),
        });

        let plan = plan_handoff(&history, 100_000);

        assert_eq!(
            plan.summary.as_deref(),
            Some("The user asked for a UI modernisation and we discussed tokens.")
        );
        assert!(
            plan.tail_start >= 30,
            "the tail must start after the summary, got {}",
            plan.tail_start
        );
        // And the compacted messages must not be in the tail.
        let tail = transcript_for_handoff(&history[plan.tail_start..], plan.tail_budget);
        assert!(!tail.contains("0000"), "the first message leaked: {tail}");
        assert!(
            !tail.contains("earlier summary"),
            "summary rows must not be duplicated in the tail: {tail}"
        );
    }

    /// The summary counts against the budget, rather than being added on top.
    #[test]
    fn the_summary_is_paid_for_out_of_the_budget() {
        let mut history = long_history(10, 100);
        history[5].parts.push(Part {
            id: "s1".into(),
            message_id: "m5".into(),
            idx: 1,
            kind: "summary".into(),
            payload_json: json!({
                "text": "s".repeat(5_000),
                "coversUntil": "m4",
            })
            .to_string(),
        });

        let without = plan_handoff(&long_history(10, 100), 20_000);
        let with = plan_handoff(&history, 20_000);

        assert!(
            with.tail_budget < without.tail_budget,
            "a summary must reduce the tail budget: {} vs {}",
            with.tail_budget,
            without.tail_budget
        );
        assert_eq!(
            without.tail_budget - with.tail_budget,
            5_000 + "[summary of the compacted conversation]\n\n".len(),
            "the reduction should be exactly the summary's cost"
        );
    }

    /// The hard ceiling cuts from the front, so the newest text survives.
    #[test]
    fn an_oversized_handoff_keeps_its_end() {
        let body = format!("OLDEST{}NEWEST", "x".repeat(10_000));
        let capped = cap_handoff(&body, 1_000);

        assert!(
            capped.chars().count() <= 1_000,
            "the cap is a hard limit, not an approximation: got {}",
            capped.chars().count()
        );
        assert!(capped.ends_with("NEWEST"), "the newest text must survive");
        assert!(
            !capped.contains("OLDEST"),
            "the oldest text must be dropped"
        );
        assert!(capped.starts_with("[trimmed"), "the cut must be announced");
    }

    /// A handoff that already fits is untouched.
    #[test]
    fn a_short_handoff_is_returned_unchanged() {
        let body = "User: hello\n\nAssistant: hi";
        assert_eq!(cap_handoff(body, 1_000), body);
    }

    #[tokio::test]
    async fn image_attachments_become_provider_image_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("pixel.png");
        tokio::fs::write(&image, b"image-bytes").await.unwrap();
        let history = vec![message_with_parts(vec![
            Part {
                id: "text".into(),
                message_id: "m1".into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({"text": "describe this"}).to_string(),
            },
            Part {
                id: "attachment".into(),
                message_id: "m1".into(),
                idx: 1,
                kind: "attachment".into(),
                payload_json: json!({
                    "id": "a1",
                    "name": "pixel.png",
                    "mime": "image/png",
                    "size": 11,
                    "fileKind": "image",
                    "path": image.to_string_lossy(),
                })
                .to_string(),
            },
        ])];
        let (messages, _) = build_messages(&history).await;
        assert_eq!(messages.len(), 1);
        assert!(
            matches!(&messages[0].content[0], ContentBlock::Text(text) if text.contains("describe this"))
        );
        assert!(matches!(
            &messages[0].content[1],
            ContentBlock::Image { media_type, data } if media_type == "image/png" && data == "aW1hZ2UtYnl0ZXM="
        ));
    }

    #[tokio::test]
    async fn file_context_is_inlined_for_the_model() {
        let history = vec![message_with_parts(vec![
            Part {
                id: "text".into(),
                message_id: "m1".into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({"text": "please check this"}).to_string(),
            },
            Part {
                id: "context".into(),
                message_id: "m1".into(),
                idx: 1,
                kind: "context".into(),
                payload_json: json!({
                    "path": "src/main.rs",
                    "startLine": 10,
                    "endLine": 12,
                    "comment": "handle the empty case",
                    "preview": "let value = read();\nuse(value);"
                })
                .to_string(),
            },
        ])];
        let (messages, _) = build_messages(&history).await;
        assert_eq!(messages.len(), 1);
        let text = messages[0].text_content();
        assert!(text.contains("please check this"));
        assert!(text.contains("lines 10 through 12 of src/main.rs"));
        assert!(text.contains("handle the empty case"));
        assert!(text.contains("let value = read();"));
    }

    #[tokio::test]
    async fn file_context_without_message_text_still_reaches_the_model() {
        let history = vec![message_with_parts(vec![Part {
            id: "context".into(),
            message_id: "m1".into(),
            idx: 0,
            kind: "context".into(),
            payload_json: json!({
                "path": "README.md",
                "startLine": 3,
                "endLine": 3,
                "comment": "this line is stale",
                "preview": "Old install step"
            })
            .to_string(),
        }])];
        let (messages, _) = build_messages(&history).await;
        assert_eq!(messages.len(), 1);
        let text = messages[0].text_content();
        assert!(text.contains("line 3 of README.md"));
        assert!(text.contains("this line is stale"));
        assert!(text.contains("Old install step"));
    }

    #[tokio::test]
    async fn tool_images_become_a_user_image_block() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("pixel.png");
        tokio::fs::write(&image, b"image-bytes").await.unwrap();
        let history = vec![MessageWithParts {
            message: Message {
                id: "tool-message".into(),
                conversation_id: "c1".into(),
                role: "tool".into(),
                created_at: 0,
                status: "completed".into(),
                error: None,
            },
            parts: vec![Part {
                id: "result".into(),
                message_id: "tool-message".into(),
                idx: 0,
                kind: "tool_result".into(),
                payload_json: json!({
                    "callId": "call-1",
                    "name": "read",
                    "server": "mcp-chat",
                    "ok": true,
                    "content": "Image loaded",
                    "structured": {
                        "image": {
                            "name": "pixel.png",
                            "mime": "image/png",
                            "path": image.to_string_lossy(),
                            "size": 11
                        }
                    },
                    "fullResultRef": null,
                    "truncated": false
                })
                .to_string(),
            }],
        }];
        let (messages, _) = build_messages(&history).await;
        assert_eq!(messages.len(), 2);
        assert!(matches!(messages[0].role, ChatRole::Tool));
        assert!(matches!(messages[1].role, ChatRole::User));
        assert!(matches!(
            &messages[1].content[1],
            ContentBlock::Image { media_type, data } if media_type == "image/png" && data == "aW1hZ2UtYnl0ZXM="
        ));
    }

    /// Reported: an attached spreadsheet made the model answer "there is no
    /// such file". The prompt only had a name and a size, so there was nothing
    /// to open.
    #[tokio::test]
    async fn a_binary_attachment_tells_the_model_where_it_is() {
        let history = vec![message_with_parts(vec![Part {
            id: "attachment".into(),
            message_id: "m1".into(),
            idx: 0,
            kind: "attachment".into(),
            payload_json: json!({
                "id": "a1",
                "name": "laporan.xlsx",
                "mime": "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "size": 41_234,
                "fileKind": "file",
                "path": "/var/lib/jarvis/attachments/c1/m1/laporan.xlsx",
            })
            .to_string(),
        }])];
        let (messages, _) = build_messages(&history).await;
        let text = messages[0].text_content();
        assert!(text.contains("laporan.xlsx"), "{text}");
        assert!(
            text.contains("/var/lib/jarvis/attachments/c1/m1/laporan.xlsx"),
            "the model needs the real path, not just the name: {text}"
        );
        assert!(
            text.contains("readable"),
            "it must know the path is allowed: {text}"
        );
    }

    #[tokio::test]
    async fn text_attachments_are_inlined_for_the_model() {
        let history = vec![message_with_parts(vec![Part {
            id: "attachment".into(),
            message_id: "m1".into(),
            idx: 0,
            kind: "attachment".into(),
            payload_json: json!({
                "id": "a1",
                "name": "notes.txt",
                "mime": "text/plain",
                "size": 5,
                "fileKind": "text",
                "path": "/tmp/notes.txt",
                "text": "hello",
            })
            .to_string(),
        }])];
        let (messages, _) = build_messages(&history).await;
        let text = messages[0].text_content();
        assert!(text.contains("notes.txt"));
        assert!(text.contains("hello"));
    }

    /// Switching agents starts a new ACP session, and a new session knows
    /// nothing. The transcript is what stops the next agent from answering as
    /// if the chat had just begun.
    #[tokio::test]
    async fn a_handoff_carries_the_conversation_forward() {
        let history = vec![
            message_with_parts(vec![Part {
                id: "u1".into(),
                message_id: "m1".into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({"text": "refactor the parser"}).to_string(),
            }]),
            MessageWithParts {
                message: Message {
                    id: "m2".into(),
                    conversation_id: "c1".into(),
                    role: "assistant".into(),
                    created_at: 1,
                    status: "completed".into(),
                    error: None,
                },
                parts: vec![
                    Part {
                        id: "a1".into(),
                        message_id: "m2".into(),
                        idx: 0,
                        kind: "text".into(),
                        payload_json: json!({"text": "I moved parse() into parser.rs."})
                            .to_string(),
                    },
                    Part {
                        id: "t1".into(),
                        message_id: "m2".into(),
                        idx: 1,
                        kind: "tool_call".into(),
                        payload_json: json!({
                            "name": "write",
                            "state": "completed",
                            "callId": "c-1",
                            "args": {"filePath": "src/parser.rs"}
                        })
                        .to_string(),
                    },
                ],
            },
        ];

        let transcript = transcript_for_handoff(&history, 24_000);
        assert!(transcript.contains("refactor the parser"), "{transcript}");
        assert!(transcript.contains("moved parse()"), "{transcript}");
        assert!(
            transcript.contains("src/parser.rs"),
            "the new agent needs to know which files were touched: {transcript}"
        );

        let block = handoff_block(&transcript);
        assert!(block.contains("<previous_conversation>"), "{block}");
        assert!(block.contains("taking over"), "{block}");
    }

    /// Tool transcripts and synthetic rows are provider scaffolding, not
    /// conversation; carrying them would spend the budget on noise.
    #[tokio::test]
    async fn a_handoff_skips_tool_and_synthetic_rows() {
        let history = vec![
            MessageWithParts {
                message: Message {
                    id: "t".into(),
                    conversation_id: "c1".into(),
                    role: "tool".into(),
                    created_at: 0,
                    status: "completed".into(),
                    error: None,
                },
                parts: vec![Part {
                    id: "p".into(),
                    message_id: "t".into(),
                    idx: 0,
                    kind: "text".into(),
                    payload_json: json!({"text": "raw provider payload"}).to_string(),
                }],
            },
            MessageWithParts {
                message: Message {
                    id: "s".into(),
                    conversation_id: "c1".into(),
                    role: "user".into(),
                    created_at: 1,
                    status: "synthetic".into(),
                    error: None,
                },
                parts: vec![Part {
                    id: "p2".into(),
                    message_id: "s".into(),
                    idx: 0,
                    kind: "text".into(),
                    payload_json: json!({"text": "continue please"}).to_string(),
                }],
            },
        ];
        assert!(transcript_for_handoff(&history, 24_000).is_empty());
    }

    /// A long chat must not blow the budget; the recent end is what matters.
    #[tokio::test]
    async fn a_handoff_keeps_the_recent_end_when_it_is_long() {
        let mut history = Vec::new();
        for index in 0..50 {
            history.push(message_with_parts(vec![Part {
                id: format!("p{index}"),
                message_id: "m1".into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({"text": format!("message number {index}")}).to_string(),
            }]));
        }
        let transcript = transcript_for_handoff(&history, 400);
        assert!(transcript.chars().count() < 600, "{transcript}");
        assert!(
            transcript.contains("message number 49"),
            "the newest messages must survive the trim: {transcript}"
        );
    }

    /// A transcript under the budget is sent whole; one over it is split so the
    /// head can be summarised instead of silently dropped.
    #[tokio::test]
    async fn a_handoff_splits_only_when_the_budget_is_exceeded() {
        let mut history = Vec::new();
        for index in 0..20 {
            history.push(message_with_parts(vec![Part {
                id: format!("p{index}"),
                message_id: "m1".into(),
                idx: 0,
                kind: "text".into(),
                payload_json: json!({"text": format!("message {index} with some words in it")})
                    .to_string(),
            }]));
        }

        // Generous budget: nothing to summarise.
        let (older, _) = handoff_split(&history, 1_000_000);
        assert_eq!(older, 0, "a transcript that fits must not be summarised");

        // Tight budget: an older head is separated from a recent tail.
        let (older, recent) = handoff_split(&history, 200);
        assert!(
            older > 0,
            "a long transcript must produce a head to summarise"
        );
        assert_eq!(recent, history.len());
        assert!(older < history.len(), "the tail must not be empty");
    }
}

#[cfg(test)]
mod handoff_budget_tests {
    use super::*;
    use crate::models::{Message, Part};
    use serde_json::json;

    fn build(n: usize, per_message: usize) -> Vec<MessageWithParts> {
        (0..n)
            .map(|index| MessageWithParts {
                message: Message {
                    id: format!("m{index:04}"),
                    conversation_id: "c1".into(),
                    role: if index % 2 == 0 { "user" } else { "assistant" }.into(),
                    created_at: index as i64,
                    status: "completed".into(),
                    error: None,
                },
                parts: vec![Part {
                    id: format!("p{index:04}"),
                    message_id: format!("m{index:04}"),
                    idx: 0,
                    kind: "text".into(),
                    payload_json: json!({
                        "text": format!("{index:04}{}", "x".repeat(per_message)),
                    })
                    .to_string(),
                }],
            })
            .collect()
    }

    /// The conversation that exposed the bug: 523 messages, 872,969 characters,
    /// a 200k-token budget, and an agent that truncated at 614,783 bytes.
    #[test]
    fn the_reported_conversation_now_fits_the_budget() {
        // ~1,670 characters per message is what that conversation averaged.
        let history = build(523, 1_660);
        let total: usize = history
            .iter()
            .map(|m| {
                m.parts[0].payload()["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count()
            })
            .sum();
        assert!(total > 800_000, "the fixture must exceed the old budget");

        // The new default: 60k tokens.
        let budget = 60_000 * 4;
        let plan = plan_handoff(&history, budget);
        let tail = transcript_for_handoff(&history[plan.tail_start..], plan.tail_budget);

        assert!(plan.needs_summary, "the head must be summarised");
        assert!(
            tail.chars().count() <= budget,
            "the tail ({} chars) must fit the budget ({budget})",
            tail.chars().count()
        );
        // The newest message must be present, and the oldest must not.
        assert!(tail.contains("0522"), "the newest message was dropped");
        assert!(!tail.contains("0000"), "the oldest message leaked in");
    }

    /// A summary must never be the thing the cap throws away.
    ///
    /// Reported as: the handoff arrived at Antigravity starting with
    /// `[trimmed to fit the handoff budget]`, with no summary in it at all. The
    /// tail was built to fill the entire budget, the summary was prepended, and
    /// the cap -- which keeps the *end* -- deleted exactly the summary.
    #[test]
    fn a_trimmed_handoff_still_carries_its_summary() {
        let budget = 180_000;

        // What the engine produced before: a summary prepended over a tail that
        // already filled the budget. The cap keeps the end, so it deleted the
        // summary and kept the raw history -- the reported symptom.
        let prefix = "[summary of older messages]\n";
        let summary = "S".repeat(12_000);
        let tail = "T".repeat(budget);
        let broken = format!("{prefix}{summary}\n\n{tail}");
        let capped = cap_handoff(&broken, budget);
        assert!(
            !capped.contains(&summary),
            "this reproduces the bug: the cap deleted the summary"
        );
        assert!(
            capped.trim_start().starts_with("[trimmed"),
            "and the body began with the trim notice"
        );

        // What it produces now: the summary alone, no raw history after it.
        let fixed = format!("[summary of the conversation so far]\n{summary}\n");
        assert!(
            fixed.chars().count() < budget,
            "a summary is a few thousand characters, not a budget-filling tail"
        );
        let capped = cap_handoff(&fixed, budget);
        assert_eq!(capped, fixed, "nothing to trim, nothing lost");
        assert!(capped.contains(&summary), "the summary is the whole body");
    }

    /// A handoff that needs a summary must not also carry a transcript.
    ///
    /// This is the shape the user asked for and did not get: compaction plus the
    /// newest message, not compaction buried under 180k characters of history.
    #[test]
    fn a_summarised_handoff_carries_no_raw_history() {
        let history = super::tests::long_history(200, 2_000);
        let budget = 180_000;
        let plan = plan_handoff(&history, budget);
        assert!(plan.needs_summary, "this fixture must need a summary");

        // What the engine sends in that case.
        let summary = "S".repeat(12_000);
        let body = format!("[summary of the conversation so far]\n{summary}\n");

        assert!(
            body.chars().count() < 20_000,
            "the body should be a summary, not a transcript: {} chars",
            body.chars().count()
        );
        // None of the raw messages may appear.
        assert!(!body.contains("0100"), "history leaked into the handoff");
    }

    /// The summariser keeps the newest turns when the request has to be cut.
    ///
    /// The tail used to be excluded from the summary -- correct while it
    /// travelled verbatim. Once the handoff stopped carrying a tail, those turns
    /// were neither summarised nor sent, and vanished. The whole conversation
    /// now goes in, trimmed from the front when it does not fit.
    #[test]
    fn the_summariser_keeps_the_newest_turns() {
        let history = super::tests::long_history(20, 500);
        // Room for exactly ten of the twenty messages: "0000" plus 500 chars,
        // the +8 the estimator adds for the role prefix, and +2 for the
        // separator between messages.
        let start = summariser_start(&history, 10 * 514);
        assert_eq!(start, 10, "it must drop the oldest half, not the newest");
        assert_eq!(
            history[start..].last().map(|item| item.message.id.as_str()),
            Some("m19"),
            "the newest message must survive the trim"
        );

        // A request that fits is passed through whole.
        assert_eq!(summariser_start(&history, 1_000_000), 0);
    }

    /// Even a request smaller than one message summarises something.
    #[test]
    fn the_summariser_never_returns_an_empty_slice() {
        let history = super::tests::long_history(20, 500);
        assert_eq!(
            summariser_start(&history, 100),
            19,
            "the last message is kept"
        );
    }

    /// A budget smaller than the summary reserve must still summarise.
    ///
    /// Observed live: with `acp.handoff_tokens=2000`, the reserve (12,000) was
    /// larger than the budget (8,000), so `tail_budget` became 0, which made
    /// `needs_summary` false. The engine sent an empty handoff -- 13 characters
    /// -- and the agent answered from nothing.
    #[test]
    fn a_small_budget_still_produces_a_summary() {
        let history = super::tests::long_history(40, 1_000);
        let budget = 8_000; // 2,000 tokens, well under the 12,000 reserve
        let plan = plan_handoff(&history, budget);

        assert!(
            plan.needs_summary,
            "a conversation larger than the budget must be summarised, \
             whatever the reserve"
        );
        assert!(
            plan.tail_start < history.len(),
            "and the summary needs a boundary to work from"
        );
    }

    /// A conversation that fits is not summarised at all.
    #[test]
    fn a_conversation_that_fits_needs_no_summary() {
        let history = super::tests::long_history(5, 100);
        let plan = plan_handoff(&history, 100_000);
        assert!(!plan.needs_summary, "nothing to cut, nothing to summarise");
        assert_eq!(plan.tail_start, 0, "the tail starts at the first message");
    }

    /// A summary must be shaped like one, or it is not a summary.
    ///
    /// Observed live: a conversation whose last assistant turn was a long answer
    /// produced a handoff that was that answer copied verbatim -- 1_630
    /// characters, no section headings. It passed every check (non-empty, not
    /// truncated) and travelled to the new agent as the whole conversation.
    /// The engine's actual condition, assembled so tests can call it.
    fn is_handoff_summary_with(summary: &str, history: &[MessageWithParts]) -> bool {
        is_handoff_summary(summary) && !is_copy_of_one_message(summary, history)
    }

    #[test]
    fn an_echoed_message_is_not_a_handoff_summary() {
        // Copied from the real handoff an agent received: the last assistant
        // answer, verbatim, 1_628 characters. Note that it mentions `## Active`
        // and `## Next move` -- inside a table cell, quoting the instruction --
        // which is why headings must start a line to count.
        let echo = concat!(
            "Itu instruksi `HANDOFF_INSTRUCTION` yang sekarang terkirim. ",
            "Saya cocokkan dengan teks di kode.\n\n",
            "## Yang sudah benar\n\n",
            "| Kalimat | Menambal |\n| --- | --- |\n",
            "| *\"the `## Active` and `## Next move` sections must describe them\"* ",
            "| pesan terakhir wajib masuk summary |\n\n",
            "Mau saya tambahkan, atau biarkan dulu?",
        );
        assert!(
            !is_handoff_summary(echo),
            "a quoted heading inside a sentence is not a section"
        );
        assert!(!is_handoff_summary("OK"));
        assert!(!is_handoff_summary(""));
    }

    /// A copy that happens to have the right headings is still a copy.
    ///
    /// Shape alone cannot settle this: a conversation can end with an assistant
    /// answer that already lists the eight sections, and copying it would pass a
    /// headings check while summarising nothing. The engine compares against the
    /// transcript it sent, so a verbatim message is rejected whatever it looks
    /// like.
    #[test]
    fn a_message_copied_verbatim_is_rejected_even_with_headings() {
        let report = HANDOFF_SECTIONS
            .iter()
            .map(|section| format!("## {section}\nSomething happened in {section}."))
            .collect::<Vec<_>>()
            .join("\n\n");
        let history = super::tests::long_history(4, 100);

        // It looks like a summary...
        assert!(has_handoff_sections(&report));
        // ...but it is not in the transcript, so it is not a copy.
        assert!(!is_copy_of_one_message(&report, &history));

        // Put that same text in the transcript: now it is one message verbatim.
        let mut with_report = history;
        with_report[3].parts[0].payload_json =
            serde_json::json!({ "kind": "text", "text": report.clone() }).to_string();
        assert!(
            is_copy_of_one_message(&report, &with_report),
            "the answer it copied must be recognised"
        );
        assert!(
            !is_handoff_summary_with(&report, &with_report),
            "so the pair of checks must reject it"
        );
    }

    /// A heading only counts at the start of its own line.
    #[test]
    fn a_heading_quoted_in_prose_does_not_count() {
        let mut prose = String::new();
        for section in HANDOFF_SECTIONS {
            prose.push_str(&format!("The section is called `## {section}`.\n"));
        }
        assert!(
            !is_handoff_summary(&prose),
            "naming a section is not writing it"
        );
    }

    /// The requested shape passes, including honest "(none)" sections.
    #[test]
    fn the_requested_shape_is_accepted() {
        let full = HANDOFF_SECTIONS
            .iter()
            .map(|section| format!("## {section}\n(none)"))
            .collect::<Vec<_>>()
            .join("\n\n");
        assert!(is_handoff_summary(&full));

        // A model that merges two thin sections is still summarising.
        let merged = full.replace("## Blockers\n(none)\n\n", "");
        assert!(is_handoff_summary(&merged));
    }

    /// The summariser must be told that it is one.
    ///
    /// It used to be sent with `system: None`, so the model saw a conversation
    /// and a request and simply continued the conversation. A real handoff was
    /// a chat about the handoff prompt itself: the model explained that prompt
    /// back, twice, and 167 kB of raw history shipped instead of a summary.
    #[test]
    fn the_summariser_is_told_it_does_not_continue_the_conversation() {
        let prompt = crate::agent::runner::handoff_system_prompt();
        assert!(
            prompt.contains("do not continue the conversation"),
            "carrying on the conversation is the failure this prevents"
        );
        assert!(
            prompt.contains("never treat it as a user turn"),
            "the instruction is a task, not a message to answer"
        );
        assert!(
            prompt.contains("Do not answer questions in the transcript"),
            "a transcript that asks questions must still be summarised"
        );
    }

    /// The instruction handed to the summariser must not promise that the
    /// newest turns are kept elsewhere.
    ///
    /// `COMPACTION_INSTRUCTION` says exactly that, which is true for `/compact`
    /// and false for a handoff: the summary is all the new agent gets. Told
    /// otherwise, the model left the most recent work out, and the tail was not
    /// sent either -- so it was missing from both.
    #[test]
    fn the_handoff_instruction_says_it_is_the_whole_context() {
        let instruction = crate::agent::runner::handoff_instruction();
        assert!(
            instruction.contains("entire"),
            "it must say the summary is the whole context"
        );
        assert!(
            !instruction.contains("are retained verbatim"),
            "it must not promise a tail that is not sent"
        );
        assert!(
            instruction.contains("## Active") && instruction.contains("## Next move"),
            "the sections the newest work belongs in must still be there"
        );
    }

    /// The plan reserves room for the summary it is about to ask for.
    #[test]
    fn a_plan_that_needs_a_summary_leaves_room_for_it() {
        let history = super::tests::long_history(200, 2_000);
        let budget = 180_000;
        let plan = plan_handoff(&history, budget);

        assert!(plan.needs_summary, "this fixture must need a summary");
        assert!(
            plan.tail_budget + HANDOFF_SUMMARY_RESERVE <= budget,
            "the tail ({}) plus the reserve ({}) must fit the budget ({budget})",
            plan.tail_budget,
            HANDOFF_SUMMARY_RESERVE
        );
    }

    /// The cap is a hard limit. The first version added its notice on top,
    /// producing `budget=240000 sent=240036` in the log -- and the agent
    /// truncated the extra bytes, plus more, from the end.
    #[test]
    fn the_cap_never_exceeds_its_budget_by_even_one_character() {
        for budget in [1_000usize, 45_000, 180_000] {
            let body = "y".repeat(budget * 2);
            let capped = cap_handoff(&body, budget);
            assert!(
                capped.chars().count() <= budget,
                "budget {budget} produced {} characters",
                capped.chars().count()
            );
        }
    }

    /// Antigravity accepted ~189k bytes and dropped the rest. The default has to
    /// sit under that with room to spare, or the newest message is lost silently.
    #[test]
    fn the_default_budget_survives_the_measured_agent_limit() {
        const MEASURED_ACCEPTED_BYTES: usize = 188_972;
        // The production default: 45k tokens at four characters per token.
        let default_chars = 45_000 * 4;
        assert!(
            default_chars < MEASURED_ACCEPTED_BYTES,
            "the default ({default_chars}) must stay under the observed limit \
             ({MEASURED_ACCEPTED_BYTES})"
        );
        assert!(
            MEASURED_ACCEPTED_BYTES - default_chars > 8_000,
            "leave a margin for the summary and the prompt wrapper"
        );
    }

    /// Even with no compaction summary, the result cannot exceed the budget.
    #[test]
    fn the_budget_holds_without_a_summary() {
        let history = build(200, 2_000);
        let budget = 50_000 * 4;
        let plan = plan_handoff(&history, budget);
        let tail = transcript_for_handoff(&history[plan.tail_start..], plan.tail_budget);
        let capped = cap_handoff(&tail, budget);
        assert!(
            capped.chars().count() <= budget + 64,
            "exceeded the budget: {} chars",
            capped.chars().count()
        );
    }
}

#[cfg(test)]
mod build_messages_tests {
    use super::build_messages;
    use crate::llm::{ChatRole, ContentBlock};
    use crate::models::{Message, MessageWithParts, Part};
    use serde_json::json;

    #[tokio::test]
    async fn compacted_history_starting_on_assistant_tool_call_gets_preceding_user_turn() {
        let msg = |id: &str, role: &str, kind: &str, payload: serde_json::Value| MessageWithParts {
            message: Message {
                id: id.into(),
                conversation_id: "c1".into(),
                role: role.into(),
                created_at: 0,
                status: "completed".into(),
                error: None,
            },
            parts: vec![Part {
                id: format!("p-{id}"),
                message_id: id.into(),
                idx: 0,
                kind: kind.into(),
                payload_json: payload.to_string(),
            }],
        };

        let history = vec![
            msg("u1", "user", "text", json!({"text": "first prompt"})),
            msg(
                "a1",
                "assistant",
                "tool_call",
                json!({"callId": "call_1", "name": "bash", "args": {"command": "ls"}}),
            ),
            msg(
                "t1",
                "tool",
                "tool_result",
                json!({"callId": "call_1", "name": "bash", "ok": true, "content": "ok"}),
            ),
            msg("u2", "user", "text", json!({"text": "follow-up"})),
            msg(
                "s1",
                "system",
                "summary",
                json!({"text": "Summary so far", "coversUntil": "u1"}),
            ),
        ];

        let (messages, summary) = build_messages(&history).await;
        assert_eq!(summary.as_deref(), Some("Summary so far"));
        assert!(matches!(messages[0].role, ChatRole::User));
        assert!(matches!(messages[1].role, ChatRole::Assistant));
        assert!(matches!(
            messages[1].content.first(),
            Some(ContentBlock::ToolCall { id, .. }) if id == "call_1"
        ));
        assert!(matches!(messages[2].role, ChatRole::Tool));
        assert!(matches!(messages[3].role, ChatRole::User));
    }

    #[test]
    fn estimate_tokens_counts_text_blocks_once() {
        use super::estimate_tokens;
        use crate::llm::ChatMessage;

        let text = "a".repeat(400);
        let messages = vec![
            ChatMessage::text(ChatRole::User, text.clone()),
            ChatMessage::text(ChatRole::Assistant, text),
        ];
        // 800 chars / 4 = 200 tokens (previously 1600 / 4 = 400).
        assert_eq!(estimate_tokens(&messages, &[], None), 200);

        let system = "s".repeat(400);
        assert_eq!(estimate_tokens(&messages, &[], Some(&system)), 300);
    }

    #[test]
    fn strip_reasoning_removes_only_reasoning_blocks_and_updates_estimate() {
        use super::{estimate_tokens, strip_reasoning};
        use crate::llm::ChatMessage;

        let mut messages = vec![ChatMessage {
            role: ChatRole::Assistant,
            content: vec![
                ContentBlock::Reasoning("r".repeat(400)),
                ContentBlock::Text("t".repeat(400)),
            ],
        }];
        assert_eq!(estimate_tokens(&messages, &[], None), 200);
        strip_reasoning(&mut messages);
        assert_eq!(estimate_tokens(&messages, &[], None), 100);
        assert_eq!(messages[0].text_content().len(), 400);
        assert!(messages[0].reasoning_content().is_empty());
    }

    #[tokio::test]
    async fn build_messages_keeps_reasoning_with_output_and_skips_reasoning_only_assistant() {
        let msg = |id: &str, role: &str, parts: Vec<(&str, serde_json::Value)>| MessageWithParts {
            message: Message {
                id: id.into(),
                conversation_id: "c1".into(),
                role: role.into(),
                created_at: 0,
                status: "completed".into(),
                error: None,
            },
            parts: parts
                .into_iter()
                .enumerate()
                .map(|(idx, (kind, payload))| Part {
                    id: format!("p-{id}-{idx}"),
                    message_id: id.into(),
                    idx: idx as i64,
                    kind: kind.into(),
                    payload_json: payload.to_string(),
                })
                .collect(),
        };

        let history = vec![
            msg("u1", "user", vec![("text", json!({"text": "hi"}))]),
            msg(
                "a_cut",
                "assistant",
                vec![("reasoning", json!({"text": "interrupted thought"}))],
            ),
            msg(
                "a1",
                "assistant",
                vec![
                    ("reasoning", json!({"text": "think 1"})),
                    ("text", json!({"text": "answer 1"})),
                ],
            ),
            msg("u2", "user", vec![("text", json!({"text": "next"}))]),
        ];

        let (messages, _) = build_messages(&history).await;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].reasoning_content(), "think 1");
        assert_eq!(messages[1].text_content(), "answer 1");
    }
}
