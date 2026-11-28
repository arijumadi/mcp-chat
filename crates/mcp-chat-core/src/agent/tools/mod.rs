//! Built-in tool execution: the executor, permission flow and result handling.
//! Tool families live in the sibling modules.

mod defs;
mod fetch;
mod files;

pub use fetch::fetch_public;
mod guards;
mod mcp;
mod output;
mod patch;
mod question;
mod shell;
mod skills;
mod subagent;
#[cfg(test)]
mod tests;
mod ui;
mod workspace;

pub use defs::{
    builtin_default_effect, builtin_tool_def, builtin_tool_defs, builtin_tool_info, is_builtin_tool,
};
pub use guards::is_dangerous_command;
pub use mcp::{
    MCP_CALL_TOOL, MCP_EXECUTE, MCP_GET_TOOL_SCHEMA, MCP_SEARCH_TOOLS, is_meta_tool,
    meta_tool_defs, meta_tool_info,
};
pub use output::{persist_result, read_spilled, read_spilled_lines, remove_spilled};
pub use skills::{
    SkillInfo, disabled_skill_names, global_skills_dir, set_skill_enabled, skill_catalog,
    skill_catalog_infos, skill_roots,
};
pub(crate) use workspace::path_is_within;
pub(crate) use workspace::{
    display_relative, path_is_outside, path_is_outside_of, resolve_write_path,
};
pub use workspace::{resolve_workspace_path, workspace_root, workspace_root_for_conversation};

use self::guards::auto_effective_effect;
use self::ui::take_ui_diff;
use self::workspace::outside_read_target;
use crate::agent::approvals::{ApprovalDecision, ApprovalRegistry, InputRegistry};
use crate::agent::capabilities::{AccessFormat, AccessKind, table};
use crate::agent::file_locks::FileLocks;
use crate::agent::permissions::{self as permissions, Effect};
use crate::db::Db;
use crate::db::repo::{messages, permissions as rules_repo};
use crate::events::CoreEvent;
use crate::mcp::manager::McpManager;
use crate::mcp::types::ToolInfo;
use crate::util::truncate_chars;
use crate::{CoreError, Result, now_ms};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tokio::sync::{Semaphore, broadcast};
use tokio_util::sync::CancellationToken;

/// How much of one tool result reaches the model.
///
/// These were fixed numbers (12k/16k/24k), chosen when a large context was
/// expensive to assume. They do not scale: 12k characters is about 3k tokens,
/// which is under 3% of a 128k window and under 1% of a 1M one, so a capable
/// model was being fed a preview and asked to page in the rest with extra tool
/// calls. The limits are now a share of the model's own window, which keeps a
/// small model safe and stops handicapping a large one.
#[derive(Debug, Clone, Copy)]
pub struct OutputLimits {
    pub shell: usize,
    pub read: usize,
    pub other: usize,
}

/// Share of the context window one result may occupy, in percent.
const SHELL_SHARE: usize = 6;
const READ_SHARE: usize = 10;
const OTHER_SHARE: usize = 6;

/// A result is never larger than this many characters, whatever the window.
/// Even a 1M-token model should not receive a hundred thousand characters of one
/// command's output in a single message.
const MAX_RESULT_CHARS: usize = 60_000;

/// Below this the share is too small to be useful; a 16k-window model still
/// deserves to see a few thousand characters before it is asked to page.
const MIN_RESULT_CHARS: usize = 4_000;

impl Default for OutputLimits {
    fn default() -> Self {
        Self {
            shell: 16_000,
            read: 24_000,
            other: 12_000,
        }
    }
}

impl OutputLimits {
    /// Derive limits from the model's window, honouring a user override.
    ///
    /// `scale` comes from the settings and is a percentage: 100 keeps the
    /// computed value, 200 doubles it, 50 halves it. It exists because "how much
    /// output do I want to see" is a working preference, not a fact about the
    /// model.
    pub fn for_context(context_window: i64, scale: i64) -> Self {
        // `context_window` is in tokens; results are measured in characters, and
        // four characters per token is the usual rough ratio. A 128k window with
        // a 6% share is therefore about 30k characters.
        let window = context_window.max(1) as usize;
        let chars_for = |share: usize| -> usize {
            let tokens = window.saturating_mul(share) / 100;
            tokens
                .saturating_mul(4)
                .clamp(MIN_RESULT_CHARS, MAX_RESULT_CHARS)
        };
        let scaled = |value: usize| -> usize {
            if scale <= 0 {
                return value;
            }
            (value.saturating_mul(scale as usize) / 100).clamp(MIN_RESULT_CHARS, MAX_RESULT_CHARS)
        };
        Self {
            shell: scaled(chars_for(SHELL_SHARE)),
            read: scaled(chars_for(READ_SHARE)),
            other: scaled(chars_for(OTHER_SHARE)),
        }
    }
}

const PREVIEW_LIMIT: usize = 4_000;

#[derive(Clone)]
pub struct ToolExecutor {
    pub db: Db,
    pub mcp: Arc<McpManager>,
    pub approvals: Arc<ApprovalRegistry>,
    pub inputs: Arc<InputRegistry>,
    pub events: broadcast::Sender<CoreEvent>,
    pub output_dir: PathBuf,
    pub attachments_dir: PathBuf,
    pub limiter: Arc<Semaphore>,
    pub file_locks: FileLocks,
    /// Set by `ChatEngine::new` after the engine exists. The subagent tool uses
    /// this trait object so the recursive child-runner future is type-erased.
    pub subagent_host: OnceLock<Arc<dyn SubagentHost>>,
}

pub trait SubagentHost: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn run_subagent<'a>(
        &'a self,
        parent_id: &'a str,
        description: &'a str,
        prompt: &'a str,
        session_id: Option<&'a str>,
        // ACP agent slug; `None` runs the internal subagent.
        agent: Option<&'a str>,
        part_id: &'a str,
    ) -> BoxFuture<'a, crate::Result<(String, String)>>;
}

pub struct ToolExecRequest {
    pub conversation_id: String,
    pub message_id: String,
    pub part_id: String,
    pub call_id: String,
    pub index: usize,
    pub exposed_name: String,
    pub remote_name: String,
    pub server_id: String,
    pub server_slug: String,
    pub server_name: String,
    pub args: Value,
    pub tool: Option<ToolInfo>,
    pub default_effect: Effect,
    pub auto_approve: bool,
    /// Set only after the user explicitly approves outside-workspace access.
    pub allow_outside_workspace: bool,
    pub disabled: bool,
    pub cancel: CancellationToken,
    pub active_server_slugs: Vec<String>,
    /// How much of this result may reach the model, derived from the model's
    /// own context window by the caller that resolved it.
    pub output_limits: OutputLimits,
}

#[derive(Debug, Clone)]
pub struct ToolExecResult {
    pub call_id: String,
    pub index: usize,
    pub exposed_name: String,
    pub remote_name: String,
    pub server_id: String,
    pub server_slug: String,
    pub server_name: String,
    pub ok: bool,
    pub content: String,
    pub structured: Option<Value>,
    pub full_result_ref: Option<String>,
    pub truncated: bool,
    pub state: String,
    pub duration_ms: i64,
    pub executed: bool,
}

struct Rendered {
    content: String,
    structured: Option<Value>,
    ok: bool,
}

fn validate_args(schema: &Value, args: &Value) -> std::result::Result<(), String> {
    let validator = jsonschema::validator_for(schema)
        .map_err(|error| format!("tool schema is invalid: {error}"))?;
    let errors: Vec<String> = validator
        .iter_errors(args)
        .map(|error| {
            let path = error.instance_path().to_string();
            if path.is_empty() {
                error.to_string()
            } else {
                format!("{path}: {error}")
            }
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.into_iter().take(3).collect::<Vec<_>>().join("; "))
    }
}

impl ToolExecutor {
    pub async fn settle_error(
        &self,
        req: ToolExecRequest,
        state: &str,
        message: String,
    ) -> ToolExecResult {
        self.fail(req, state, message, Instant::now(), false).await
    }

    pub async fn execute(&self, mut req: ToolExecRequest) -> ToolExecResult {
        let started = Instant::now();
        let exposed_for_error = req.exposed_name.clone();
        if req.disabled {
            return self
                .fail(
                    req,
                    "error",
                    "Tools are disabled after the maximum steps for this turn.".into(),
                    started,
                    false,
                )
                .await;
        }

        let is_subagent = req.server_slug == "builtin" && req.remote_name == "subagent";
        let _permit = if is_subagent {
            // The subagent runner blocks until the child finishes. Do not hold
            // a general tool permit while the child needs permits for its own
            // tools, or four parallel subagents can deadlock the executor.
            None
        } else {
            match self.limiter.acquire().await {
                Ok(permit) => Some(permit),
                Err(_) => {
                    return self
                        .fail(
                            req,
                            "error",
                            "The tool runner is shutting down.".into(),
                            started,
                            false,
                        )
                        .await;
                }
            }
        };

        let builtin = req.server_slug == "builtin";
        let tool = req.tool.clone().or_else(|| {
            builtin
                .then(|| builtin_tool_info(&req.remote_name))
                .flatten()
        });
        let Some(tool) = tool else {
            return self
                .fail(
                    req,
                    "error",
                    format!(
                        "No tool named {:?} is available. Use one from the tool list.",
                        exposed_for_error
                    ),
                    started,
                    false,
                )
                .await;
        };

        if let Err(message) = validate_args(&tool.input_schema, &req.args) {
            let message = if builtin && req.remote_name == MCP_EXECUTE {
                format!(
                    "Invalid tool input: {message}. mcp_execute needs 2-8 calls in `calls`; every item needs server, tool and an arguments object. Use mcp_call_tool for one call, and mcp_get_tool_schema if you do not know a tool's arguments."
                )
            } else if builtin && req.remote_name == MCP_CALL_TOOL {
                format!(
                    "Invalid tool input: {message}. mcp_call_tool needs server, tool and an arguments object; call mcp_get_tool_schema first if you do not know them."
                )
            } else {
                format!("Invalid tool input: {message}")
            };
            return self.fail(req, "error", message, started, false).await;
        }

        if builtin && req.remote_name == MCP_EXECUTE {
            return self.execute_mcp_batch(req, started).await;
        }
        if builtin && req.remote_name == MCP_CALL_TOOL {
            return self.execute_mcp_call(req, started).await;
        }

        // Refuse a call that is certain to be rejected before asking the user
        // to approve it.
        if builtin {
            if let Some(message) = self.precheck_builtin(&req).await {
                return self.fail(req, "error", message, started, false).await;
            }
        }

        let action = if builtin {
            format!("builtin.{}", req.remote_name)
        } else {
            format!("mcp.{}.{}", req.server_slug, req.remote_name)
        };
        let resource = permissions::permission_resource(&req.args);
        let default = if builtin {
            builtin_default_effect(&req.remote_name)
        } else {
            req.default_effect
        };
        let rules = if builtin || req.server_id.is_empty() {
            rules_repo::list(&self.db.pool).await.unwrap_or_default()
        } else {
            rules_repo::list_for_server(&self.db.pool, &req.server_id)
                .await
                .unwrap_or_default()
        };
        let outside_write = if builtin {
            self.writes_outside_workspace(&req).await
        } else {
            false
        };
        let outside_read = if builtin {
            if let Some(raw) = outside_read_target(&req.remote_name, &req.args) {
                match workspace_root_for_conversation(&self.db.pool, &req.conversation_id).await {
                    // The attachments directory is app-owned and already
                    // approved by the act of attaching, so reading it is not an
                    // outside-workspace request.
                    Ok(workspace) => {
                        path_is_outside_of(&workspace, Some(&self.attachments_dir), raw)
                    }
                    Err(_) => false,
                }
            } else {
                false
            }
        } else {
            false
        };
        let outside_access = outside_write || (outside_read && !req.auto_approve);
        let evaluated = permissions::evaluate(&action, &resource, default, &rules);
        // Outside writes always need a per-call decision. Outside reads need
        // one too unless this chat is already in auto mode. Auto mode must not
        // turn writes into implicit filesystem writes.
        let effect = if outside_access {
            if evaluated == Effect::Deny {
                Effect::Deny
            } else {
                Effect::Ask
            }
        } else {
            auto_effective_effect(&req, evaluated)
        };
        match effect {
            Effect::Allow => {}
            Effect::Deny => {
                return self
                    .fail(
                        req,
                        "error",
                        "The user's permission policy denied this tool call.".into(),
                        started,
                        false,
                    )
                    .await;
            }
            Effect::Ask => {
                if let Err(message) = self
                    .ask_permission(&req, &action, &resource, !outside_access && !is_subagent)
                    .await
                {
                    let state = if message == "Tool execution interrupted" {
                        "aborted"
                    } else {
                        "error"
                    };
                    return self.fail(req, state, message, started, false).await;
                }
                if outside_access {
                    req.allow_outside_workspace = true;
                }
            }
        }

        self.patch_part(
            &req.part_id,
            json!({"state": "running", "approval": "allowed"}),
        )
        .await;
        let _ = self.events.send(CoreEvent::Tool {
            conversation_id: req.conversation_id.clone(),
            call_id: req.call_id.clone(),
            state: "running".into(),
            progress: None,
            message: None,
            diff: None,
            exit_code: None,
            image: None,
        });

        let outcome = if builtin {
            if req.remote_name == MCP_SEARCH_TOOLS || req.remote_name == MCP_GET_TOOL_SCHEMA {
                self.run_meta_lookup(&req).await
            } else {
                self.run_builtin(&req).await
            }
        } else {
            self.run_mcp(&req, &tool).await
        };

        self.finish(req, started, outcome).await
    }

    /// Record how an approval was answered. A call that is approved is marked
    /// `allowed` when it starts running; any other outcome must not leave the
    /// part saying `pending`, or the transcript would show "needs approval" on
    /// a call that was refused, stopped or abandoned.
    async fn settle_approval(&self, part_id: &str, outcome: &str) {
        self.patch_part(part_id, json!({"approval": outcome})).await;
    }

    /// Whether a write-access tool targets a path outside the workspace. Which
    /// argument names the target, and whether it is a path or a patch, comes
    /// from the capability table.
    async fn writes_outside_workspace(&self, req: &ToolExecRequest) -> bool {
        let Some(access) = table()
            .get(&req.remote_name)
            .and_then(|capability| capability.access.as_ref())
            .filter(|access| access.kind == AccessKind::Write)
        else {
            return false;
        };
        let Some(raw) = req.args.get(&access.arg).and_then(Value::as_str) else {
            return false;
        };
        let Ok(workspace) =
            workspace_root_for_conversation(&self.db.pool, &req.conversation_id).await
        else {
            return false;
        };
        match access.format {
            AccessFormat::Path => path_is_outside(&workspace, raw),
            AccessFormat::Patch => crate::agent::patch::touches_outside(&workspace, raw),
        }
    }

    async fn finish(
        &self,
        req: ToolExecRequest,
        started: Instant,
        outcome: Result<Rendered>,
    ) -> ToolExecResult {
        let duration_ms = started.elapsed().as_millis() as i64;
        match outcome {
            Ok(Rendered {
                mut content,
                mut structured,
                ok,
            }) => {
                // The diff is UI metadata for the transcript. Move it onto the
                // tool_call part and out of `structured`, so it is neither
                // duplicated in the tool_result part nor spilled to disk. The
                // model only ever sees `content`. Only built-in file tools set
                // it; an external MCP server's own `diff` key is left alone.
                let diff = if req.server_slug == "builtin"
                    && table()
                        .get(&req.remote_name)
                        .is_some_and(|capability| capability.produces_diff)
                {
                    take_ui_diff(&mut structured)
                } else {
                    None
                };
                let full_text = content.clone();
                let exit_code = if matches!(req.remote_name.as_str(), "bash" | "python") {
                    structured
                        .as_ref()
                        .and_then(|value| value.get("exitCode"))
                        .and_then(Value::as_i64)
                } else {
                    None
                };
                let image = structured
                    .as_ref()
                    .and_then(|value| value.get("image"))
                    .cloned();
                let mut full_result_ref = None;
                let mut truncated = false;
                let is_pager = req.remote_name == "read_tool_output";
                // A pager page is already capped at READ_PAGE_CHARS. The JSON
                // envelope can push it past that limit; truncating the envelope
                // would hide next_offset and create a new call_id on every page.
                let output_limit = if is_pager {
                    usize::MAX
                } else if matches!(req.remote_name.as_str(), "bash" | "python") {
                    req.output_limits.shell
                } else if req.remote_name == "read" {
                    req.output_limits.read
                } else {
                    req.output_limits.other
                };
                if content.chars().count() > output_limit {
                    let (cut, _) = truncate_chars(&full_text, output_limit);
                    match self.spill(&req.call_id, &full_text, &structured).await {
                        Ok(reference) => {
                            full_result_ref = Some(reference);
                            content = format!(
                                "{cut}\nFull output is available as call_id {:?}; use read_tool_output only if you need details beyond this preview.",
                                req.call_id
                            );
                        }
                        Err(_) => {
                            content = format!("{cut}\n[Full output could not be saved locally.]");
                        }
                    }
                    truncated = true;
                }
                let preview = truncate_chars(&content, PREVIEW_LIMIT).0;
                self.patch_part(
                    &req.part_id,
                    json!({
                        "state": if ok { "completed" } else { "error" },
                        "executed": true,
                        "endedAt": now_ms(),
                        "resultPreview": preview,
                        "fullResultRef": full_result_ref,
                        "truncated": truncated,
                        "exitCode": exit_code,
                        "image": image.clone(),
                        "diff": diff,
                        "error": if ok { Value::Null } else { Value::String(preview.clone()) }
                    }),
                )
                .await;
                let _ = self.events.send(CoreEvent::Tool {
                    conversation_id: req.conversation_id.clone(),
                    call_id: req.call_id.clone(),
                    state: if ok { "completed" } else { "error" }.into(),
                    progress: None,
                    message: Some(preview.clone()),
                    diff,
                    exit_code,
                    image,
                });
                ToolExecResult {
                    call_id: req.call_id,
                    index: req.index,
                    exposed_name: req.exposed_name,
                    remote_name: req.remote_name,
                    server_id: req.server_id,
                    server_slug: req.server_slug,
                    server_name: req.server_name,
                    ok,
                    content,
                    structured,
                    full_result_ref,
                    truncated,
                    state: if ok { "completed" } else { "error" }.into(),
                    duration_ms,
                    executed: true,
                }
            }
            Err(error) => {
                let (state, message) = if matches!(error, CoreError::Cancelled) {
                    ("aborted", "Tool execution interrupted".to_owned())
                } else {
                    ("error", error.user_message())
                };
                self.fail(req, state, message, started, true).await
            }
        }
    }

    async fn ask_permission(
        &self,
        req: &ToolExecRequest,
        action: &str,
        resource: &str,
        allow_always: bool,
    ) -> std::result::Result<(), String> {
        self.ask_permission_explicit(
            &req.conversation_id,
            &req.part_id,
            &req.call_id,
            &req.server_id,
            &req.server_name,
            &req.remote_name,
            &req.args,
            &req.cancel,
            action,
            resource,
            allow_always,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask_permission_explicit(
        &self,
        conversation_id: &str,
        part_id: &str,
        call_id: &str,
        server_id: &str,
        server_name: &str,
        tool_name: &str,
        args: &Value,
        cancel: &CancellationToken,
        action: &str,
        resource: &str,
        allow_always: bool,
    ) -> std::result::Result<(), String> {
        self.patch_part(part_id, json!({"approval": "pending"}))
            .await;
        let diff = self
            .approval_diff(conversation_id, server_id, tool_name, args)
            .await;
        let save_pattern = allow_always.then(|| permissions::save_pattern(action, resource, args));
        let _ = self.events.send(CoreEvent::Approval {
            conversation_id: conversation_id.to_owned(),
            call_id: call_id.to_owned(),
            server: server_name.to_owned(),
            tool: tool_name.to_owned(),
            args: args.clone(),
            allow_always,
            action: action.to_owned(),
            resource: resource.to_owned(),
            save_pattern: save_pattern.clone(),
            diff,
        });
        let receiver = self.approvals.register(call_id);
        let answer = tokio::select! {
            _ = cancel.cancelled() => {
                self.approvals.cancel(call_id);
                self.settle_approval(part_id, "rejected").await;
                return Err("Tool execution interrupted".into());
            }
            answer = receiver => answer.ok(),
        };
        let Some(answer) = answer else {
            self.settle_approval(part_id, "rejected").await;
            return Err("The approval prompt was closed without an answer.".into());
        };
        if answer.decision == ApprovalDecision::Reject {
            self.settle_approval(part_id, "rejected").await;
        }
        match answer.decision {
            ApprovalDecision::Once => Ok(()),
            ApprovalDecision::Always => {
                let server_id = (!server_id.is_empty()).then_some(server_id);
                let saved = save_pattern.as_deref().unwrap_or(resource);
                let _ = rules_repo::create(&self.db.pool, server_id, action, saved, "allow").await;
                Ok(())
            }
            ApprovalDecision::Reject => {
                let feedback = answer
                    .feedback
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(2000)
                    .collect::<String>();
                if feedback.is_empty() {
                    Err("The user declined this tool call".into())
                } else {
                    Err(format!("User rejected this call: {feedback}"))
                }
            }
        }
    }

    async fn run_builtin(&self, req: &ToolExecRequest) -> Result<Rendered> {
        match req.remote_name.as_str() {
            "read_tool_output" => {
                let call_id = req
                    .args
                    .get("call_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| CoreError::invalid("call_id is required"))?;
                let offset = req.args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let content = if let Some(line) = req.args.get("line").and_then(Value::as_u64) {
                    let max_lines = req
                        .args
                        .get("maxLines")
                        .and_then(Value::as_u64)
                        .unwrap_or(200) as usize;
                    read_spilled_lines(&self.output_dir, call_id, line as usize, max_lines).await?
                } else {
                    read_spilled(&self.output_dir, call_id, offset).await?
                };
                Ok(Rendered {
                    content,
                    structured: None,
                    ok: true,
                })
            }
            "bash" => self.run_bash(req).await,
            "python" => self.run_python(req).await,
            "read" => self.run_read(req).await,
            "write" => self.run_write(req).await,
            "edit" => self.run_edit(req).await,
            "apply_patch" => self.run_apply_patch(req).await,
            "grep" => self.run_grep(req).await,
            "glob" => self.run_glob(req).await,
            "webfetch" => fetch::run_fetch(req).await,
            "skill" => self.run_skill(req).await,
            "subagent" => self.run_subagent(req).await,
            "question" => self.run_question(req).await,
            other => Err(CoreError::invalid(format!(
                "Unknown built-in tool: {other}"
            ))),
        }
    }

    async fn fail(
        &self,
        req: ToolExecRequest,
        state: &str,
        message: String,
        started: Instant,
        executed: bool,
    ) -> ToolExecResult {
        let preview = truncate_chars(&message, PREVIEW_LIMIT).0;
        self.patch_part(
            &req.part_id,
            json!({
                "state": state,
                "executed": executed,
                "endedAt": now_ms(),
                "error": message,
                "resultPreview": preview,
            }),
        )
        .await;
        let _ = self.events.send(CoreEvent::Tool {
            conversation_id: req.conversation_id.clone(),
            call_id: req.call_id.clone(),
            state: state.into(),
            progress: None,
            message: Some(message.clone()),
            diff: None,
            exit_code: None,
            image: None,
        });
        ToolExecResult {
            call_id: req.call_id,
            index: req.index,
            exposed_name: req.exposed_name,
            remote_name: req.remote_name,
            server_id: req.server_id,
            server_slug: req.server_slug,
            server_name: req.server_name,
            ok: false,
            content: message,
            structured: None,
            full_result_ref: None,
            truncated: false,
            state: state.into(),
            duration_ms: started.elapsed().as_millis() as i64,
            executed,
        }
    }

    async fn patch_part(&self, part_id: &str, patch: Value) {
        let Ok(part) = messages::get_part(&self.db.pool, part_id).await else {
            return;
        };
        let mut payload = part.payload();
        if let (Some(target), Some(source)) = (payload.as_object_mut(), patch.as_object()) {
            for (key, value) in source {
                if value.is_null() {
                    target.remove(key);
                } else {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        let _ = messages::update_part_payload(&self.db.pool, part_id, &payload).await;
    }
}
