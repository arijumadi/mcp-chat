//! One persistent ACP session: process, connection, and turn pump.
//!
//! The connection is driven by a single task that owns the SDK `ActiveSession`.
//! Prompts arrive over a channel and updates leave over a channel. Cancelling
//! uses a cloned connection handle, so the pump never needs to share
//! `&mut ActiveSession` between a read and a command.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, CloseSessionRequest, InitializeRequest, RequestPermissionRequest,
    SessionNotification, SessionUpdate,
};
use agent_client_protocol::v1::{ConnectionTo, SessionMessage};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectTo};
use futures::future::BoxFuture;
use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use super::error::AcpError;
use super::events::{AcpEvent, AgentCommand, ConfigChoice, ConfigOption, ReplayMessage};
use super::process::AgentProcess;

/// How to answer one permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Approve,
    Reject,
    Cancel,
}

/// A permission request, already reduced to what a decision needs.
#[derive(Debug, Clone, PartialEq)]
pub struct PermissionRequestInfo {
    pub title: String,
    pub kind: Option<String>,
    /// `(option_id, kind)` as offered by the agent.
    pub options: Vec<(String, Option<String>)>,
    /// File changes the agent included with the request, already rendered as
    /// unified diffs. An empty vector means the request showed no diff.
    pub diffs: Vec<String>,
    /// Absolute paths the tool call touches, when the agent reported any.
    pub locations: Vec<String>,
}

/// The agent's slash commands, shared between the pump and the handle.
type CommandStore = Arc<std::sync::Mutex<Vec<AgentCommand>>>;

/// The agent's configurable options, shared the same way.
type ConfigStore = Arc<std::sync::Mutex<Vec<ConfigOption>>>;

pub type PermissionHandler =
    Arc<dyn Fn(PermissionRequestInfo) -> BoxFuture<'static, PermissionDecision> + Send + Sync>;

/// Commands accepted by a running session.
enum Command {
    Prompt(Vec<agent_client_protocol::v1::schema::ContentBlock>),
    Close,
}

/// A config change waiting for the pump to send it.
#[derive(Debug)]
pub struct ConfigChange {
    pub config_id: String,
    pub value: String,
    reply: Option<oneshot::Sender<Result<Vec<ConfigOption>, String>>>,
}

/// A replayed transcript and whether it was cut at the size limit.
pub type ReplayedHistory = (Vec<ReplayMessage>, bool);

/// Where the pump leaves a replayed transcript for the handle to pick up.
type ReplaySlot = Arc<std::sync::Mutex<Option<ReplayedHistory>>>;

/// Handle to one live session.
pub struct AcpSession {
    pub local_id: String,
    pub acp_session_id: String,
    pub command: String,
    /// Whether the agent advertised `sessionCapabilities.close`. Most do not,
    /// and sending the request anyway would report a method-not-found error.
    pub supports_close: bool,
    /// Whether the agent advertised `sessionCapabilities.list`, which is what
    /// makes `session/list` legal. Not the same as having no sessions.
    pub supports_listing: bool,
    /// Name and version the agent reported during `initialize`, if any.
    pub agent_info: Option<(String, String)>,
    /// What the agent accepts beyond plain text. Sending an image block to an
    /// agent without `image` is a protocol error, so the prompt builder must
    /// know this before it assembles a turn.
    pub accepts_images: bool,
    pub accepts_embedded_context: bool,
    /// Slash commands the agent advertised, replaced whenever it announces a
    /// new set. Kept on the handle so the composer can ask at any time without
    /// needing a turn in flight.
    commands: CommandStore,
    /// Model, thinking level, mode and any other option the agent exposes.
    config: ConfigStore,
    changes: mpsc::UnboundedSender<ConfigChange>,
    /// Cleared by the pump when the process or connection ends, so the manager
    /// can drop a dead session instead of leaking one of its slots.
    alive: Arc<std::sync::atomic::AtomicBool>,
    resumed: bool,
    /// True once the session already knows the prior conversation (either via
    /// resume/load or because its opening turn already carried the handoff).
    handoff_sent: std::sync::atomic::AtomicBool,
    prompts: mpsc::UnboundedSender<Command>,
    connection: ConnectionTo<Agent>,
    acp_id: String,
    /// The transcript a `session/load` replayed, kept for the caller.
    ///
    /// It arrives during `open`, before anyone is reading the event channel, so
    /// holding it here is the difference between a chat that opens with its
    /// history and one that opens empty.
    replayed: ReplaySlot,
}

impl AcpSession {
    /// Queue a text-only prompt.
    pub fn prompt(&self, text: impl Into<String>) -> Result<(), AcpError> {
        self.prompt_blocks(vec![agent_client_protocol::v1::schema::ContentBlock::Text(
            agent_client_protocol::v1::schema::TextContent::new(text.into()),
        )])
    }

    /// Queue a prompt made of content blocks.
    ///
    /// The caller is responsible for using only blocks the agent advertised
    /// during `initialize`; this method does not second-guess it.
    pub fn prompt_blocks(
        &self,
        blocks: Vec<agent_client_protocol::v1::schema::ContentBlock>,
    ) -> Result<(), AcpError> {
        self.prompts
            .send(Command::Prompt(blocks))
            .map_err(|_| AcpError::Inactive)
    }

    /// The live connection, for requests outside the turn protocol.
    ///
    /// Only `session/list` uses this today: it is a one-off query with no turn
    /// in flight, so it does not belong in the pump.
    pub fn connection(&self) -> &ConnectionTo<Agent> {
        &self.connection
    }

    /// Ask the agent to stop the current turn. The session stays usable.
    pub fn cancel(&self) -> Result<(), AcpError> {
        self.connection
            .send_notification_to(Agent, CancelNotification::new(self.acp_id.clone()))
            .map_err(|error| AcpError::Protocol {
                message: error.to_string(),
            })
    }

    /// The agent's current slash commands.
    pub fn commands(&self) -> Vec<AgentCommand> {
        self.commands
            .lock()
            .map(|commands| commands.clone())
            .unwrap_or_default()
    }

    /// Ask the agent to change one option, such as the model or mode.
    ///
    /// The authoritative list comes back through `config_option_update`; this
    /// only sends the request.
    pub fn set_config(
        &self,
        config_id: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<(), AcpError> {
        self.changes
            .send(ConfigChange {
                config_id: config_id.into(),
                value: value.into(),
                reply: None,
            })
            .map_err(|_| AcpError::Inactive)
    }

    /// Ask the agent to change one option and wait for the authoritative
    /// updated options list back.
    pub async fn set_config_and_wait(
        &self,
        config_id: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Vec<ConfigOption>, AcpError> {
        let (tx, rx) = oneshot::channel();
        self.changes
            .send(ConfigChange {
                config_id: config_id.into(),
                value: value.into(),
                reply: Some(tx),
            })
            .map_err(|_| AcpError::Inactive)?;
        match tokio::time::timeout(std::time::Duration::from_secs(5), rx).await {
            Ok(Ok(Ok(options))) => Ok(options),
            Ok(Ok(Err(message))) => Err(AcpError::Protocol { message }),
            Ok(Err(_)) => Err(AcpError::Inactive),
            Err(_) => Err(AcpError::Protocol {
                message: "Timed out waiting for the agent to confirm that setting.".into(),
            }),
        }
    }

    /// The agent's current configurable options.
    pub fn config_options(&self) -> Vec<ConfigOption> {
        self.config
            .lock()
            .map(|options| options.clone())
            .unwrap_or_default()
    }

    /// Whether this handle continues a session the agent already knew.
    pub fn resumed(&self) -> bool {
        self.resumed
    }

    /// Whether this session still needs the prior transcript on its next prompt.
    pub fn needs_handoff(&self) -> bool {
        !self.handoff_sent.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Claim the one-time handoff for this session so subsequent turns on the
    /// same live process do not repeat the previous conversation.
    pub fn take_handoff(&self) -> bool {
        !self
            .handoff_sent
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the pump is still running.
    pub fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Close the session and let the pump terminate the process.
    ///
    /// The agent is asked to close only when it advertised support; either way
    /// the pump stops and the child process is torn down.
    /// Take the transcript a `load` replayed, if there is one.
    ///
    /// Consumed once: a second attach to the same conversation would otherwise
    /// import the same history again.
    pub fn take_replayed(&self) -> Option<ReplayedHistory> {
        self.replayed.lock().ok().and_then(|mut held| held.take())
    }

    pub fn close(&self) -> Result<(), AcpError> {
        // A closed channel means the pump is already gone, so the session is
        // already closed; that is success, not a failure to report.
        let _ = self.prompts.send(Command::Close);
        Ok(())
    }
}

/// Everything needed to start one session.
pub struct SessionSpec<'a> {
    pub local_id: String,
    pub command: &'a str,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
    /// Absolute working directory for the child and for the session request.
    pub cwd: &'a Path,
    /// Reattach to an existing ACP session instead of creating a new one.
    ///
    /// `Resume` calls `session/resume` and falls back to a new session when the
    /// agent refuses; `Load` calls `session/load`, which is the only way to open
    /// a session this client did not create, and fails instead of silently
    /// starting over when the agent refuses.
    pub attach: Attach,
    pub permissions: PermissionHandler,
}

/// How to open a session that already exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Attach {
    /// Start a new session.
    #[default]
    New,
    /// Continue a session Jarvis opened earlier. Best effort: a stale id falls
    /// back to `New`, because the chat still needs to work.
    Resume(String),
    /// Open a session somebody else created, identified by `session/list`.
    ///
    /// Unlike `Resume` this does not fall back. Attaching to the wrong
    /// conversation silently would be worse than reporting the failure.
    Load(String),
}

/// Spawn the agent, initialize, create a session, and leave the pump running.
///
/// `events` is the sink for turn updates. The caller keeps the matching
/// receiver, so the pump can always report why it stopped.
pub async fn open(
    spec: SessionSpec<'_>,
    events: mpsc::UnboundedSender<AcpEvent>,
) -> Result<AcpSession, AcpError> {
    let mut process = AgentProcess::spawn(spec.command, spec.args, spec.env, Some(spec.cwd))?;
    let stdout = process
        .child
        .stdout
        .take()
        .ok_or_else(|| AcpError::SpawnFailed {
            command: spec.command.to_owned(),
            message: "the agent exposed no stdout".into(),
        })?;
    let stdin = process
        .child
        .stdin
        .take()
        .ok_or_else(|| AcpError::SpawnFailed {
            command: spec.command.to_owned(),
            message: "the agent exposed no stdin".into(),
        })?;
    let stderr = process.child.stderr.take();
    let stderr_tail =
        std::sync::Arc::new(std::sync::Mutex::new(super::process::StderrTail::default()));

    if let Some(stderr) = stderr {
        let label = spec.local_id.clone();
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            // Draining stderr matters: a full pipe would stall the agent, and
            // the tail is what explains a premature exit.
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(agent = %label, "ACP agent stderr: {line}");
                if let Ok(mut tail) = tail.lock() {
                    tail.push(line);
                }
            }
        });
    }

    let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
    let (prompt_tx, prompt_rx) = mpsc::unbounded_channel();
    let (change_tx, change_rx) = mpsc::unbounded_channel();
    let (ready_tx, ready_rx) = oneshot::channel::<Result<SessionReady, AcpError>>();
    let permissions = spec.permissions.clone();
    let replayed_store: ReplaySlot = Arc::new(std::sync::Mutex::new(None));
    let pump_replayed = replayed_store.clone();
    let cwd = spec.cwd.to_path_buf();
    let attach = spec.attach.clone();
    let spec_command = spec.command.to_owned();

    let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let pump_alive = alive.clone();
    let commands: CommandStore = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pump_commands = commands.clone();
    let config: ConfigStore = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pump_config = config.clone();
    let pump_tail = stderr_tail.clone();
    let pump = tokio::spawn(async move {
        let result = drive(
            transport,
            Pump {
                prompts: prompt_rx,
                events: events.clone(),
                permissions,
                cwd,
                attach,
                replay_store: pump_replayed,
                spec_command,
                commands: pump_commands,
                config: pump_config,
                changes: change_rx,
                ready: ready_tx,
            },
        )
        .await;
        // A turn failure has already been reported. Only a transport-level
        // failure is left to explain here, and the stderr tail is the most
        // useful thing to say.
        if let Err(error) = result {
            let tail = pump_tail
                .lock()
                .map(|tail| tail.to_string())
                .unwrap_or_default();
            let message = if tail.trim().is_empty() {
                error.user_message()
            } else {
                format!("{}\n{}", error.user_message(), tail)
            };
            let _ = events.send(AcpEvent::TurnFailed { message });
        }
        pump_alive.store(false, std::sync::atomic::Ordering::SeqCst);
        process.terminate().await;
    });

    let ready = match ready_rx.await {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            pump.abort();
            return Err(error);
        }
        Err(_) => {
            pump.abort();
            return Err(AcpError::Crashed {
                stderr_tail: String::new(),
            });
        }
    };

    Ok(AcpSession {
        local_id: spec.local_id,
        acp_session_id: ready.session_id.clone(),
        command: spec.command.to_owned(),
        supports_close: ready.supports_close,
        supports_listing: ready.supports_listing,
        agent_info: ready.agent_info,
        commands,
        config,
        changes: change_tx,
        accepts_images: ready.accepts_images,
        accepts_embedded_context: ready.accepts_embedded_context,
        alive,
        resumed: ready.resumed,
        handoff_sent: std::sync::atomic::AtomicBool::new(ready.resumed),
        prompts: prompt_tx,
        connection: ready.connection,
        acp_id: ready.session_id,
        replayed: replayed_store,
    })
}

/// Normalise one protocol config option into the app's shape.
fn normalise_option(
    option: &agent_client_protocol::v1::schema::SessionConfigOption,
) -> ConfigOption {
    use agent_client_protocol::v1::schema::{SessionConfigKind, SessionConfigSelectOptions};
    let (kind, current_value, choices) = match &option.kind {
        SessionConfigKind::Select(select) => {
            let choices = match &select.options {
                SessionConfigSelectOptions::Ungrouped(items) => items
                    .iter()
                    .map(|item| ConfigChoice {
                        value: item.value.to_string(),
                        name: item.name.clone(),
                        description: item.description.clone(),
                    })
                    .collect(),
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|group| group.options.iter())
                    .map(|item| ConfigChoice {
                        value: item.value.to_string(),
                        name: item.name.clone(),
                        description: item.description.clone(),
                    })
                    .collect(),
                // Non-exhaustive: an unknown shape simply shows no choices.
                _ => Vec::new(),
            };
            (
                "select".to_owned(),
                select.current_value.to_string(),
                choices,
            )
        }
        SessionConfigKind::Boolean(boolean) => (
            "boolean".to_owned(),
            boolean.current_value.to_string(),
            Vec::new(),
        ),
        _ => ("unknown".to_owned(), String::new(), Vec::new()),
    };
    ConfigOption {
        id: option.id.to_string(),
        name: option.name.clone(),
        description: option.description.clone(),
        category: option.category.as_ref().map(wire_name),
        current_value,
        choices,
        kind,
    }
}

/// Read the options an agent returned with a new or resumed session.
///
/// Both responses carry the same stable `SessionConfigOption` list; agents that
/// do not support options simply omit it.
fn config_from_new(
    response: &agent_client_protocol::v1::schema::NewSessionResponse,
) -> Vec<ConfigOption> {
    response
        .config_options
        .as_ref()
        .map(|options| options.iter().map(normalise_option).collect())
        .unwrap_or_default()
}

fn config_from_resume(
    response: &agent_client_protocol::v1::schema::ResumeSessionResponse,
) -> Vec<ConfigOption> {
    response
        .config_options
        .as_ref()
        .map(|options| options.iter().map(normalise_option).collect())
        .unwrap_or_default()
}

fn config_from_load(
    response: &agent_client_protocol::v1::schema::LoadSessionResponse,
) -> Vec<ConfigOption> {
    response
        .config_options
        .as_ref()
        .map(|options| options.iter().map(normalise_option).collect())
        .unwrap_or_default()
}

/// Also fold in the legacy `modes` field, which older agents send instead of a
/// `mode` config option.
fn modes_as_option(
    modes: &Option<agent_client_protocol::v1::schema::SessionModeState>,
) -> Option<ConfigOption> {
    let modes = modes.as_ref()?;
    if modes.available_modes.is_empty() {
        return None;
    }
    Some(ConfigOption {
        id: "mode".to_owned(),
        name: "Mode".to_owned(),
        description: None,
        category: Some("mode".to_owned()),
        current_value: modes.current_mode_id.to_string(),
        choices: modes
            .available_modes
            .iter()
            .map(|mode| ConfigChoice {
                value: mode.id.to_string(),
                name: mode.name.clone(),
                description: mode.description.clone(),
            })
            .collect(),
        kind: "select".to_owned(),
    })
}

/// Merge the stable option list with the legacy modes field, preferring the
/// explicit `mode` option when an agent sends both.
fn merge_modes(
    mut options: Vec<ConfigOption>,
    modes: &Option<agent_client_protocol::v1::schema::SessionModeState>,
) -> Vec<ConfigOption> {
    if let Some(legacy) = modes_as_option(modes) {
        if !options.iter().any(|option| option.id == "mode") {
            options.push(legacy);
        }
    }
    options
}

/// What the caller needs once the connection is live.
struct SessionReady {
    connection: ConnectionTo<Agent>,
    session_id: String,
    supports_close: bool,
    supports_listing: bool,
    /// True when the agent accepted the requested resume id, false when a new
    /// session was created (including after a failed resume).
    resumed: bool,
    agent_info: Option<(String, String)>,
    accepts_images: bool,
    accepts_embedded_context: bool,
}

/// Everything the connection task owns for its lifetime.
struct Pump {
    prompts: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<AcpEvent>,
    permissions: PermissionHandler,
    cwd: std::path::PathBuf,
    attach: Attach,
    /// Where the replayed transcript is left for the handle.
    replay_store: ReplaySlot,
    /// Kept only to name the agent in an error.
    spec_command: String,
    commands: CommandStore,
    config: ConfigStore,
    changes: mpsc::UnboundedReceiver<ConfigChange>,
    ready: oneshot::Sender<Result<SessionReady, AcpError>>,
}

async fn drive<T>(transport: T, pump: Pump) -> Result<(), AcpError>
where
    T: ConnectTo<Client> + Send + 'static,
{
    let Pump {
        mut prompts,
        events,
        permissions,
        cwd,
        attach,
        replay_store,
        spec_command,
        commands,
        config,
        mut changes,
        ready,
    } = pump;
    let outcome = Client
        .v1()
        .name("jarvis")
        .connect_with(transport, async move |cx| {
            // Advertise only what this client can actually answer. A
            // capability is a promise: an agent that is told `readTextFile`
            // will call it, and answering method-not-found is worse than
            // never offering it.
            let mut initialize = InitializeRequest::new(ProtocolVersion::V1);
            initialize.client_capabilities.fs.read_text_file = true;
            let initialized = cx.send_request(initialize).block_task().await;
            let initialized = match initialized {
                Ok(response) => response,
                Err(error) => {
                    let _ = ready.send(Err(map_error(error, &AgentFacts::default())));
                    return Ok(());
                }
            };
            // Everything after this point can name the agent and its login
            // methods in an error, which is what the settings Probe shows.
            let facts = AgentFacts::from_init(&initialized);
            let session_caps = &initialized.agent_capabilities.session_capabilities;
            let supports_close = session_caps.close.is_some();
            let supports_resume = session_caps.resume.is_some();
            let supports_listing = session_caps.list.is_some();
            // `session/load` is still a top-level capability; the spec notes it
            // will move into `sessionCapabilities` later.
            let supports_load = initialized.agent_capabilities.load_session;
            let agent_info = initialized
                .agent_info
                .as_ref()
                .map(|info| (info.name.clone(), info.version.clone()));
            let prompt_caps = &initialized.agent_capabilities.prompt_capabilities;
            let accepts_images = prompt_caps.image;
            let accepts_embedded_context = prompt_caps.embedded_context;

            // ACP requires an absolute cwd; callers canonicalize it.
            // `start_session` returns a `'static` session, so the pump can loop
            // here without borrowing the closure's stack frame.
            let mut resumed = false;
            let new_session =
                || async { cx.build_session(&cwd).block_task().start_session().await };
            // Both arms must yield the same pair, so the option list always
            // belongs to the session that actually opened.
            let importing = matches!(attach, Attach::Load(_));
            let (mut session, session_config) = match attach {
                // Best effort: a stale id (the agent deleted the session, or
                // the app restarted against different agent state) must fall
                // back to a fresh session rather than fail the turn.
                Attach::Resume(session_id) if supports_resume => {
                    match cx
                        .resume_session(session_id, &cwd)
                        .block_task()
                        .start_session()
                        .await
                    {
                        Ok(setup) => {
                            resumed = true;
                            let config = merge_modes(
                                config_from_resume(&setup.response),
                                &setup.response.modes,
                            );
                            (setup.session, config)
                        }
                        Err(error) => {
                            tracing::debug!(
                                "ACP session resume failed, starting a new session: {error}"
                            );
                            match new_session().await {
                                Ok(setup) => {
                                    let config = merge_modes(
                                        config_from_new(&setup.response),
                                        &setup.response.modes,
                                    );
                                    (setup.session, config)
                                }
                                Err(error) => {
                                    let _ = ready.send(Err(map_error(error, &facts)));
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
                // No fallback on purpose: attaching to the wrong conversation
                // silently would be worse than saying it did not work.
                Attach::Load(session_id) if supports_load => {
                    match cx
                        .load_session(session_id, &cwd)
                        .block_task()
                        .start_session()
                        .await
                    {
                        Ok(setup) => {
                            resumed = true;
                            let config = merge_modes(
                                config_from_load(&setup.response),
                                &setup.response.modes,
                            );
                            (setup.session, config)
                        }
                        Err(error) => {
                            let _ = ready.send(Err(map_error(error, &facts)));
                            return Ok(());
                        }
                    }
                }
                // An agent that cannot do what was asked is a real failure, not
                // something to paper over with an empty new session.
                Attach::Resume(_) | Attach::Load(_) => {
                    let _ = ready.send(Err(AcpError::SpawnFailed {
                        command: spec_command.clone(),
                        message: if matches!(attach, Attach::Load(_)) {
                            "this agent cannot open a session from outside Jarvis: it does not advertise session/load.".into()
                        } else {
                            "this agent cannot continue a saved session: it does not advertise session/resume.".into()
                        },
                    }));
                    return Ok(());
                }
                Attach::New => match new_session().await {
                    Ok(setup) => {
                        let config =
                            merge_modes(config_from_new(&setup.response), &setup.response.modes);
                        (setup.session, config)
                    }
                    Err(error) => {
                        let _ = ready.send(Err(map_error(error, &facts)));
                        return Ok(());
                    }
                },
            };

            // Agents put the initial options in the setup response; the UI can
            // read them the moment the session is announced.
            if let Ok(mut stored) = config.lock() {
                *stored = session_config.clone();
            }
            if !session_config.is_empty() {
                let _ = events.send(AcpEvent::ConfigOptions(session_config));
            }

            // A resumed session replays its stored transcript before the resume
            // response, so by now those chunks are already queued. They look
            // exactly like live output, and Jarvis already has that transcript,
            // so appending them would show the conversation twice. Drain them
            // here, before the first prompt can be accepted: the loop below
            // reads prompts and updates in one `select!`, so a later drain would
            // race the first turn.
            if resumed {
                let mut replayed = settle_replay(
                    &mut session,
                    &events,
                    &permissions,
                    &commands,
                    &config,
                    &cwd,
                )
                .await;
                replayed.finish();
                let mut held = None;
                let summary = replayed.summary();
                let has_messages = replayed.messages() > 0;
                let transcript: Vec<ReplayMessage> = replayed.transcript.into();
                if has_messages || !transcript.is_empty() {
                    // A load is the only case where Jarvis has no copy.
                    if importing {
                        held = Some((transcript.clone(), replayed.truncated));
                    }
                    let _ = events.send(AcpEvent::HistoryReplayed {
                        messages: summary,
                        transcript,
                        truncated: replayed.truncated,
                        import: importing,
                    });
                }
                if let Ok(mut slot) = replay_store.lock() {
                    *slot = held;
                }
            }

            let _ = ready.send(Ok(SessionReady {
                connection: session.connection().clone(),
                session_id: session.session_id().to_string(),
                supports_close,
                supports_listing,
                resumed,
                agent_info,
                accepts_images,
                accepts_embedded_context,
            }));

            // Every turn failure is reported exactly once, right where it
            // becomes known; the pump wrapper only reports transport failures.
            //
            // Reading updates while idle matters: agents announce their slash
            // commands right after `session/new`, before any prompt, and an
            // announcement parked in the channel until the first turn would
            // make the composer look empty.
            'turn: loop {
                let next = tokio::select! {
                    command = prompts.recv() => match command {
                        Some(command) => Next::Command(command),
                        // Every handle was dropped.
                        None => break 'turn,
                    },
                    update = session.read_update() => Next::Update(Box::new(update)),
                    change = changes.recv() => match change {
                        Some(change) => Next::Change(change),
                        None => break 'turn,
                    },
                };

                match next {
                    Next::Change(change) => {
                        // The response carries the full updated list, which is
                        // authoritative; store it before the UI asks again.
                        use agent_client_protocol::v1::schema::{
                            SessionConfigOptionValue, SetSessionConfigOptionRequest,
                        };
                        let request = SetSessionConfigOptionRequest::new(
                            session.session_id().clone(),
                            change.config_id,
                            SessionConfigOptionValue::value_id(change.value),
                        );
                        match session
                            .connection()
                            .send_request(request)
                            .block_task()
                            .await
                        {
                            Ok(response) => {
                                let next: Vec<ConfigOption> = response
                                    .config_options
                                    .iter()
                                    .map(normalise_option)
                                    .collect();
                                if let Ok(mut stored) = config.lock() {
                                    *stored = next.clone();
                                }
                                let _ = events.send(AcpEvent::ConfigOptions(next.clone()));
                                if let Some(reply) = change.reply {
                                    let _ = reply.send(Ok(next));
                                }
                            }
                            Err(error) => {
                                tracing::debug!("ACP config change failed: {error}");
                                if let Some(reply) = change.reply {
                                    let _ = reply.send(Err(error.to_string()));
                                } else {
                                    let _ = events.send(AcpEvent::TurnFailed {
                                        message: format!("The agent rejected that setting: {error}"),
                                    });
                                }
                            }
                        }
                    }
                    Next::Update(result) => match *result {
                        Ok(SessionMessage::Message(dispatch)) => {
                            handle_dispatch(
                                dispatch.into_raw(),
                                &events,
                                &permissions,
                                &commands,
                                &config,
                                &cwd,
                                None,
                            )
                            .await;
                        }
                        // A prompt response with no turn in flight is stale;
                        // there is nothing to settle.
                        Ok(_) => {}
                        Err(error) => {
                            let _ = events.send(AcpEvent::TurnFailed {
                                message: map_error(error, &facts).user_message(),
                            });
                            break 'turn;
                        }
                    },
                    Next::Command(Command::Close) => {
                        // `session/close` is opt-in: only call it when the agent
                        // advertised the capability, or it answers with
                        // method-not-found.
                        if supports_close {
                            let _ = session
                                .connection()
                                .send_request(CloseSessionRequest::new(
                                    session.session_id().clone(),
                                ))
                                .block_task()
                                .await;
                        }
                        break 'turn;
                    }
                    Next::Command(Command::Prompt(blocks)) => {
                        if session.send_prompt_blocks(blocks).is_err() {
                            let _ = events.send(AcpEvent::TurnFailed {
                                message: AcpError::Inactive.user_message(),
                            });
                            break 'turn;
                        }
                        // Only this turn ends on a failed prompt: the agent may
                        // still be healthy and accept the next one.
                        loop {
                            match session.read_update().await {
                                Ok(SessionMessage::PromptResponse(Ok(response))) => {
                                    let _ = events.send(AcpEvent::TurnEnded {
                                        stop_reason: stop_reason(&response),
                                    });
                                    break;
                                }
                                Ok(SessionMessage::PromptResponse(Err(error))) => {
                                    let fatal = connection_is_gone(&error);
                                    let message = map_error(error, &facts).user_message();
                                    let _ = events.send(AcpEvent::TurnFailed { message });
                                    // A failed prompt is usually recoverable,
                                    // but a closed transport is not: waiting
                                    // for another prompt would keep the slot
                                    // reserved forever.
                                    if fatal {
                                        break 'turn;
                                    }
                                    break;
                                }
                                Ok(SessionMessage::Message(dispatch)) => {
                                    handle_dispatch(
                                        dispatch.into_raw(),
                                        &events,
                                        &permissions,
                                        &commands,
                                        &config,
                                        &cwd,
                                        None,
                                    )
                                    .await;
                                }
                                // `SessionMessage` is non_exhaustive: ignore
                                // variants this SDK version does not define.
                                Ok(_) => {}
                                Err(error) => {
                                    // The update stream is gone, so the
                                    // connection is dead and no turn can follow.
                                    let _ = events.send(AcpEvent::TurnFailed {
                                        message: map_error(error, &facts).user_message(),
                                    });
                                    break 'turn;
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })
        .await;

    // A failure here is transport-level: the per-turn errors were already
    // reported on the event stream, so the facts learned at init are gone.
    outcome.map_err(|error| map_error(error, &AgentFacts::default()))
}

/// What a replay put back on the wire.
#[derive(Default)]
struct Replayed {
    user_messages: usize,
    agent_messages: usize,
    thoughts: usize,
    tool_calls: usize,
    /// The user/assistant text, in order. Kept because a `Load` has no local
    /// copy: the whole point of attaching is a conversation Jarvis never saw.
    transcript: VecDeque<ReplayMessage>,
    /// Set when the transcript hit [`REPLAY_TEXT_LIMIT`] and the rest was
    /// counted but not kept.
    truncated: bool,
}

/// How much replayed text is kept, counted from the **end** of the conversation.
///
/// The newest turns matter: what is being worked on, what was decided, what is
/// still open. A long coding session replays millions of characters (12.6M in
/// the largest measured here), and the opening turns are the least useful part.
///
/// 220k tokens, so it matches the handoff budget rather than undercutting it.
/// Continuing in the same session never reads this text; only attaching does,
/// and a chat whose transcript is under the handoff budget is carried verbatim
/// instead of summarised. Past that, `acp.handoff_tokens` compacts the head and
/// keeps the tail -- the same trade this makes, one layer up.
const REPLAY_KEEP_CHARS: usize = 220_000 * crate::agent::CHARS_PER_TOKEN;

/// Hard ceiling while collecting, so a pathological replay cannot exhaust memory
/// before the tail is selected. Twice the budget leaves room to pick a clean
/// message boundary.
const REPLAY_COLLECT_CHARS: usize = REPLAY_KEEP_CHARS * 2;

impl Replayed {
    /// Append text, merging with the previous message when the role matches.
    ///
    /// Chunks arrive as fragments of one turn, so this keeps one row per turn
    /// rather than one per token. The cap here only bounds memory; which part of
    /// the conversation survives is decided by [`Self::finish`], from the end.
    fn push(&mut self, role: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        // Chunks arrive as fragments of one turn, so a matching role extends the
        // last entry. Keeping only a trailing window matters here: `finish`
        // trims to the real budget from the end, and stopping at the collection
        // cap would discard exactly the turns that matter.
        match self.transcript.back_mut() {
            Some(last) if last.role == role => last.text.push_str(text),
            _ => self.transcript.push_back(ReplayMessage {
                role: role.to_owned(),
                text: text.to_owned(),
            }),
        }
        let mut total: usize = self.transcript.iter().map(|m| m.text.len()).sum();
        while total > REPLAY_COLLECT_CHARS && self.transcript.len() > 1 {
            let dropped = self.transcript.pop_front().map_or(0, |m| m.text.len());
            total -= dropped;
            self.truncated = true;
        }
    }

    /// Cut the transcript down to the newest [`REPLAY_KEEP_CHARS`].
    ///
    /// Truncating as the chunks arrive kept the *oldest* turns, which are the
    /// least useful: what matters is the last thing being worked on. This keeps
    /// the tail, and drops a partly-kept leading message rather than showing
    /// half a sentence.
    fn finish(&mut self) {
        let total: usize = self.transcript.iter().map(|m| m.text.len()).sum();
        if total <= REPLAY_KEEP_CHARS {
            return;
        }
        self.truncated = true;

        let mut kept: VecDeque<ReplayMessage> = VecDeque::new();
        let mut budget = REPLAY_KEEP_CHARS;
        for message in std::mem::take(&mut self.transcript).into_iter().rev() {
            let len = message.text.len();
            if len <= budget {
                kept.push_front(message);
                budget -= len;
                continue;
            }
            // This message straddles the boundary. Keep its tail if it is the
            // first one we are keeping at all, so the transcript does not start
            // mid-sentence for no reason.
            if kept.is_empty() {
                // Keep the tail of this one message rather than nothing, so a
                // single huge turn still contributes its end.
                let total_chars = message.text.chars().count();
                let tail: String = message
                    .text
                    .chars()
                    .skip(total_chars.saturating_sub(budget))
                    .collect();
                kept.push_front(ReplayMessage {
                    role: message.role,
                    text: tail,
                });
            }
            break;
        }
        self.transcript = kept;
    }

    fn messages(&self) -> usize {
        self.user_messages + self.agent_messages
    }

    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.messages() > 0 {
            parts.push(format!(
                "{} message{}",
                self.messages(),
                if self.messages() == 1 { "" } else { "s" }
            ));
        }
        if self.thoughts > 0 {
            parts.push(format!(
                "{} thought{}",
                self.thoughts,
                if self.thoughts == 1 { "" } else { "s" }
            ));
        }
        if self.tool_calls > 0 {
            parts.push(format!(
                "{} tool call{}",
                self.tool_calls,
                if self.tool_calls == 1 { "" } else { "s" }
            ));
        }
        if parts.is_empty() {
            return String::new();
        }
        format!(
            "The agent replayed {} from this session; it is already in the transcript, so it was not added again.",
            parts.join(", ")
        )
    }
}

/// Count and drop the history a `resume` replays.
///
/// Must run before any prompt is sent, or the replayed chunks and the live turn
/// interleave. Bounded by a deadline: an agent that replays a very large
/// session keeps streaming, and an unbounded drain would delay every reopen.
///
/// Returns once the queue is quiet for `REPLAY_QUIET` or the deadline passes.
async fn settle_replay(
    session: &mut agent_client_protocol::v1::ActiveSession<'static, Agent>,
    events: &mpsc::UnboundedSender<AcpEvent>,
    permissions: &PermissionHandler,
    commands: &CommandStore,
    config: &ConfigStore,
    cwd: &Path,
) -> Replayed {
    const REPLAY_QUIET: std::time::Duration = std::time::Duration::from_millis(150);
    const REPLAY_MAX: std::time::Duration = std::time::Duration::from_secs(3);

    let mut counted = Replayed::default();
    let deadline = tokio::time::Instant::now() + REPLAY_MAX;

    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let wait = left.min(REPLAY_QUIET);
        match tokio::time::timeout(wait, session.read_update()).await {
            // Quiet for REPLAY_QUIET: whatever was going to arrive has.
            Err(_) => break,
            Ok(Ok(SessionMessage::Message(dispatch))) => {
                handle_dispatch(
                    dispatch.into_raw(),
                    events,
                    permissions,
                    commands,
                    config,
                    cwd,
                    Some(&mut counted),
                )
                .await;
            }
            Ok(Ok(SessionMessage::PromptResponse(_))) => {}
            Ok(Ok(_)) => {}
            Ok(Err(_)) => break,
        }
    }

    counted
}

/// What the idle pump can wake up for.
enum Next {
    Command(Command),
    Change(ConfigChange),
    // Boxed: a `Result<SessionMessage, _>` is far larger than a `Command`, and
    // the pump wakes up for one or the other thousands of times a turn.
    Update(Box<Result<SessionMessage, agent_client_protocol::Error>>),
}

async fn handle_dispatch(
    dispatch: agent_client_protocol::Dispatch,
    events: &mpsc::UnboundedSender<AcpEvent>,
    permissions: &PermissionHandler,
    commands: &CommandStore,
    config: &ConfigStore,
    workspace: &std::path::Path,
    // `Some` while settling the history a resume replays. Transcript updates
    // are counted and dropped: Jarvis already has them, and appending would
    // show the conversation twice.
    replay: Option<&mut Replayed>,
) {
    let cwd = workspace.to_path_buf();
    let events_for_update = events.clone();
    let commands_for_update = commands.clone();
    let config_for_update = config.clone();
    let permissions = permissions.clone();
    let result = agent_client_protocol::util::MatchDispatch::new(dispatch)
        .if_notification(|notification: SessionNotification| async move {
            emit_update(
                notification.update,
                &events_for_update,
                &commands_for_update,
                &config_for_update,
                replay,
            );
            Ok(())
        })
        .await
        .if_request(
            |request: agent_client_protocol::v1::schema::ReadTextFileRequest,
             responder: agent_client_protocol::Responder<
                agent_client_protocol::v1::schema::ReadTextFileResponse,
            >| {
                let root = cwd.clone();
                async move {
                    match read_text_file(&request, &root) {
                        Ok(response) => responder.respond(response),
                        Err(error) => responder.respond_with_error(error),
                    }
                }
            },
        )
        .await
        .if_request(
            |request: RequestPermissionRequest,
             responder: agent_client_protocol::Responder<
                agent_client_protocol::v1::schema::RequestPermissionResponse,
            >| async move {
                let info = permission_info(&request);
                let decision = permissions(info.clone()).await;
                let _ = events.send(AcpEvent::PermissionRequested {
                    request_id: info.title.clone(),
                    title: info.title.clone(),
                    kind: info.kind.clone(),
                    options: info.options.iter().map(|(id, _)| id.clone()).collect(),
                });
                responder.respond(permission_response(&info, decision))
            },
        )
        .await
        .otherwise_ignore();
    if let Err(error) = result {
        tracing::debug!("ACP dispatch was not handled: {error}");
    }
}

fn emit_update(
    update: SessionUpdate,
    events: &mpsc::UnboundedSender<AcpEvent>,
    commands: &CommandStore,
    config: &ConfigStore,
    mut replay: Option<&mut Replayed>,
) {
    // While settling a replayed resume, the transcript parts are counted and
    // dropped. Everything else (config options, slash commands, usage) still
    // goes through: the pickers need it and none of it duplicates history.
    let dropping = replay.is_some();
    match update {
        SessionUpdate::UserMessageChunk(chunk) => {
            // Jarvis never rendered replayed user turns before, so this arm is
            // new; outside a replay the text belongs on the transcript.
            // Counted during a replay; ignored otherwise. Jarvis's transcript
            // already carries the user's own messages, so a live chunk is never
            // new text.
            if let Some(text) = content_text(&chunk.content) {
                if let Some(counted) = replay.as_deref_mut() {
                    counted.user_messages += 1;
                    counted.push("user", &text);
                }
            }
        }
        SessionUpdate::AgentMessageChunk(chunk) => {
            if let Some(text) = content_text(&chunk.content) {
                match replay.as_deref_mut() {
                    Some(counted) => {
                        counted.agent_messages += 1;
                        counted.push("assistant", &text);
                    }
                    None => {
                        let _ = events.send(AcpEvent::Text(text));
                    }
                }
            }
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            if let Some(text) = content_text(&chunk.content) {
                match replay.as_deref_mut() {
                    Some(counted) => counted.thoughts += 1,
                    None => {
                        let _ = events.send(AcpEvent::Thought(text));
                    }
                }
            }
        }
        SessionUpdate::ToolCall(call) if dropping => {
            let _ = call;
            if let Some(counted) = replay {
                counted.tool_calls += 1;
            }
        }
        SessionUpdate::ToolCallUpdate(update) if dropping => {
            let _ = update;
            if let Some(counted) = replay {
                counted.tool_calls += 1;
            }
        }
        SessionUpdate::ToolCall(call) => {
            let _ = events.send(AcpEvent::ToolCall {
                call_id: call.tool_call_id.to_string(),
                title: call.title,
                kind: Some(wire_name(&call.kind)),
                status: wire_name(&call.status),
                detail: None,
            });
        }
        SessionUpdate::ToolCallUpdate(update) => {
            let fields = update.fields;
            let _ = events.send(AcpEvent::ToolCall {
                call_id: update.tool_call_id.to_string(),
                title: fields.title.unwrap_or_default(),
                kind: fields.kind.map(|kind| wire_name(&kind)),
                status: fields
                    .status
                    .map(|status| wire_name(&status))
                    .unwrap_or_else(|| "in_progress".to_owned()),
                detail: None,
            });
        }
        SessionUpdate::Plan(plan) => {
            let _ = events.send(AcpEvent::Plan(format!(
                "{} plan entries",
                plan.entries.len()
            )));
        }
        SessionUpdate::ConfigOptionUpdate(update) => {
            let next: Vec<ConfigOption> =
                update.config_options.iter().map(normalise_option).collect();
            if let Ok(mut stored) = config.lock() {
                *stored = next.clone();
            }
            let _ = events.send(AcpEvent::ConfigOptions(next));
        }
        SessionUpdate::AvailableCommandsUpdate(update) => {
            // The protocol replaces the whole set, so store and emit the same
            // list instead of merging.
            let next: Vec<AgentCommand> = update
                .available_commands
                .into_iter()
                .map(|command| AgentCommand {
                    name: command.name,
                    description: command.description,
                    input_hint: command.input.and_then(|input| match input {
                        agent_client_protocol::v1::schema::AvailableCommandInput::Unstructured(
                            unstructured,
                        ) => Some(unstructured.hint).filter(|hint| !hint.trim().is_empty()),
                        // The enum is non_exhaustive; an unknown input shape is
                        // better shown as "takes arguments" than dropped.
                        _ => Some("arguments".to_owned()),
                    }),
                })
                .collect();
            if let Ok(mut stored) = commands.lock() {
                *stored = next.clone();
            }
            let _ = events.send(AcpEvent::Commands(next));
        }
        _ => {}
    }
}

/// The protocol's wire name for an enum value (`AllowOnce` -> `allow_once`).
///
/// `Debug` yields `AllowOnce`, which would never match the snake_case names
/// used by `select_option` and the rest of the protocol.
fn wire_name<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned())
}

fn content_text(content: &agent_client_protocol::v1::schema::ContentBlock) -> Option<String> {
    match content {
        agent_client_protocol::v1::schema::ContentBlock::Text(text) => Some(text.text.clone()),
        _ => None,
    }
}

/// Render the diff content the agent attached to a permission request.
///
/// ACP sends whole files, not patches, so the app builds the unified diff with
/// the same renderer its own file tools use.
fn permission_diffs(request: &RequestPermissionRequest) -> Vec<String> {
    let mut rendered = Vec::new();
    let Some(content) = request.tool_call.fields.content.as_ref() else {
        return rendered;
    };
    for item in content {
        if let agent_client_protocol::v1::schema::ToolCallContent::Diff(diff) = item {
            let path = diff.path.display().to_string();
            let before = diff.old_text.as_deref().unwrap_or_default();
            let text = crate::agent::diff::file_diff(&path, before, &diff.new_text);
            if !text.is_empty() {
                rendered.push(crate::agent::diff::cap(text));
            }
        }
    }
    rendered
}

fn permission_locations(request: &RequestPermissionRequest) -> Vec<String> {
    request
        .tool_call
        .fields
        .locations
        .as_ref()
        .map(|locations| {
            locations
                .iter()
                .map(|location| location.path.display().to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Answer `fs/read_text_file`.
///
/// The agent runs with the workspace as its cwd, but it may still ask for any
/// absolute path. Jarvis confines reads to that workspace: an agent must not be
/// able to read `~/.ssh` through the client just because it asked nicely.
fn read_text_file(
    request: &agent_client_protocol::v1::schema::ReadTextFileRequest,
    workspace: &std::path::Path,
) -> Result<agent_client_protocol::v1::schema::ReadTextFileResponse, agent_client_protocol::Error> {
    use agent_client_protocol::v1::schema::ReadTextFileResponse;

    const MAX_LINES: u32 = 4_000;

    let path = &request.path;
    let allowed = path.starts_with(workspace)
        || path
            .canonicalize()
            .map(|resolved| crate::agent::tools::path_is_within(workspace, &resolved))
            .unwrap_or(false);
    if !allowed {
        // An empty file would look like a real, empty file to the agent. Say
        // what happened instead: it asked for something outside the workspace.
        tracing::debug!(path = %path.display(), "refused an out-of-workspace read");
        return Err(agent_client_protocol::Error::invalid_params()
            .data(format!("{path:?} is outside the workspace")));
    }

    let content = std::fs::read_to_string(path).map_err(|error| {
        tracing::debug!(path = %path.display(), %error, "ACP file read failed");
        agent_client_protocol::Error::invalid_params()
            .data(format!("cannot read {path:?}: {error}"))
    })?;
    // Honour the requested window so a large file does not flood the agent.
    let start = request.line.unwrap_or(1).max(1) as usize;
    let limit = request.limit.unwrap_or(MAX_LINES).min(MAX_LINES) as usize;
    if start == 1 && limit >= content.lines().count() {
        return Ok(ReadTextFileResponse::new(content));
    }
    let window: String = content
        .lines()
        .skip(start - 1)
        .take(limit)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(ReadTextFileResponse::new(window))
}

fn permission_info(request: &RequestPermissionRequest) -> PermissionRequestInfo {
    PermissionRequestInfo {
        title: request
            .tool_call
            .fields
            .title
            .clone()
            .unwrap_or_else(|| "ACP tool call".to_owned()),
        kind: request.tool_call.fields.kind.map(|kind| wire_name(&kind)),
        options: request
            .options
            .iter()
            .map(|option| (option.option_id.to_string(), Some(wire_name(&option.kind))))
            .collect(),
        diffs: permission_diffs(request),
        locations: permission_locations(request),
    }
}

fn permission_response(
    info: &PermissionRequestInfo,
    decision: PermissionDecision,
) -> agent_client_protocol::v1::schema::RequestPermissionResponse {
    use agent_client_protocol::v1::schema::{
        RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
    };

    // Cancelling a turn is not a rejection: the protocol requires the
    // `cancelled` outcome so the agent stops instead of remembering a refusal.
    if decision == PermissionDecision::Cancel {
        return RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled);
    }

    let options = info
        .options
        .iter()
        .map(|(id, kind)| super::PermissionOption {
            option_id: id.clone(),
            kind: kind.clone().unwrap_or_default(),
        })
        .collect::<Vec<_>>();

    match super::select_option(&options, decision == PermissionDecision::Approve) {
        super::PermissionOutcome::Select(id) => RequestPermissionResponse::new(
            RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(id)),
        ),
        super::PermissionOutcome::Cancel => {
            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
        }
    }
}

fn stop_reason(response: &agent_client_protocol::v1::schema::PromptResponse) -> String {
    wire_name(&response.stop_reason)
}

fn connection_is_gone(error: &agent_client_protocol::Error) -> bool {
    agent_client_protocol::is_incoming_transport_closed(error)
        || agent_client_protocol::is_connection_terminated(error)
}

/// What the mapping needs beyond the raw error, learned during `initialize`.
#[derive(Debug, Clone, Default)]
struct AgentFacts {
    label: String,
    auth_methods: Vec<String>,
}

impl AgentFacts {
    fn from_init(response: &agent_client_protocol::v1::schema::InitializeResponse) -> Self {
        Self {
            label: response
                .agent_info
                .as_ref()
                .map(|info| info.name.clone())
                .unwrap_or_else(|| "The ACP agent".to_owned()),
            auth_methods: response
                .auth_methods
                .iter()
                .map(|method| method.name().to_owned())
                .collect(),
        }
    }
}

fn map_error(error: agent_client_protocol::Error, facts: &AgentFacts) -> AcpError {
    let message = error.to_string();
    // The protocol has a dedicated code for this, which is far more reliable
    // than matching wording. The text check stays as a fallback for agents that
    // report a login problem with a generic code.
    let lower = message.to_lowercase();
    if error.code == agent_client_protocol::ErrorCode::AUTH_REQUIRED
        || lower.contains("authentication required")
        || lower.contains("login")
    {
        return AcpError::AuthRequired {
            agent: facts.label.clone(),
            methods: facts.auth_methods.clone(),
        };
    }
    if connection_is_gone(&error) {
        return AcpError::Crashed {
            stderr_tail: String::new(),
        };
    }
    AcpError::Protocol { message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{PermissionOptionKind, ToolCallStatus, ToolKind};

    /// Build the information the client keeps from a permission request.
    fn permission_request(kinds: &[PermissionOptionKind]) -> PermissionRequestInfo {
        PermissionRequestInfo {
            title: "Run tests".into(),
            kind: Some(wire_name(&ToolKind::Execute)),
            options: kinds
                .iter()
                .map(|kind| (wire_name(kind), Some(wire_name(kind))))
                .collect(),
            diffs: Vec::new(),
            locations: Vec::new(),
        }
    }

    #[test]
    fn a_read_inside_the_workspace_is_returned() {
        use agent_client_protocol::v1::schema::ReadTextFileRequest;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("notes.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();

        let request = ReadTextFileRequest::new("s1", &file);
        let response = read_text_file(&request, &root).expect("inside the workspace");
        assert_eq!(response.content, "alpha\nbeta\ngamma\n");
    }

    #[test]
    fn a_read_outside_the_workspace_is_refused_not_returned_empty() {
        use agent_client_protocol::v1::schema::ReadTextFileRequest;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = dir.path().parent().unwrap().join("secret.txt");
        std::fs::write(&outside, "do not read me").unwrap();

        let request = ReadTextFileRequest::new("s1", &outside);
        let error = read_text_file(&request, &root).expect_err("outside must be refused");
        // An empty file would look legitimate to the agent; an error tells the
        // truth.
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
    }

    #[test]
    fn a_line_window_is_honoured() {
        use agent_client_protocol::v1::schema::ReadTextFileRequest;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("long.txt");
        std::fs::write(&file, "1\n2\n3\n4\n5\n").unwrap();

        let mut request = ReadTextFileRequest::new("s1", &file);
        request.line = Some(2);
        request.limit = Some(2);
        let response = read_text_file(&request, &root).unwrap();
        assert_eq!(response.content, "2\n3");
    }

    #[test]
    fn permission_kinds_use_their_wire_names() {
        // `Debug` would give `AllowOnce`, which never matches `select_option`.
        assert_eq!(wire_name(&PermissionOptionKind::AllowOnce), "allow_once");
        assert_eq!(
            wire_name(&PermissionOptionKind::AllowAlways),
            "allow_always"
        );
        assert_eq!(wire_name(&PermissionOptionKind::RejectOnce), "reject_once");
        assert_eq!(
            wire_name(&PermissionOptionKind::RejectAlways),
            "reject_always"
        );
    }

    #[test]
    fn tool_names_and_statuses_use_their_wire_names() {
        assert_eq!(wire_name(&ToolKind::Read), "read");
        assert_eq!(wire_name(&ToolKind::Execute), "execute");
        assert_eq!(wire_name(&ToolCallStatus::Pending), "pending");
        assert_eq!(wire_name(&ToolCallStatus::InProgress), "in_progress");
        assert_eq!(wire_name(&ToolCallStatus::Completed), "completed");
        assert_eq!(wire_name(&ToolCallStatus::Failed), "failed");
    }

    #[test]
    fn wire_names_make_approval_pick_allow_once() {
        let info = permission_request(&[
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::AllowAlways,
            PermissionOptionKind::RejectOnce,
        ]);
        let response = permission_response(&info, PermissionDecision::Approve);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["outcome"]["outcome"], "selected");
        assert_eq!(json["outcome"]["optionId"], "allow_once");
    }

    #[test]
    fn an_allow_always_only_request_is_cancelled() {
        let info = permission_request(&[PermissionOptionKind::AllowAlways]);
        let response = permission_response(&info, PermissionDecision::Approve);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn cancelling_answers_cancelled_not_a_rejection() {
        let info = permission_request(&[
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::RejectOnce,
        ]);
        let response = permission_response(&info, PermissionDecision::Cancel);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(
            json["outcome"]["outcome"], "cancelled",
            "cancel must not look like a rejection: {json}"
        );
        assert!(json["outcome"].get("optionId").is_none());
    }

    /// A truncated replay must keep the newest turns, not the oldest.
    ///
    /// The first version truncated as chunks arrived, so a long session filled
    /// the budget with its opening turns and dropped the part the user is
    /// actually working on.
    #[test]
    fn a_long_replay_keeps_the_newest_turns() {
        let mut replayed = Replayed::default();
        // One turn per step, sized so the run is several times the budget.
        let chunk = "x".repeat(10_000);
        for step in 0..1_000 {
            let role = if step % 2 == 0 { "user" } else { "assistant" };
            replayed.push(role, &format!("{step:04}{chunk}"));
        }
        replayed.finish();

        assert!(replayed.truncated, "the transcript was over budget");
        assert!(
            replayed.transcript.len() < 1_000,
            "the transcript should have been cut, got {} entries",
            replayed.transcript.len()
        );

        // The last turn written must still be the last turn present.
        let last = replayed.transcript.back().expect("something is kept");
        assert!(
            last.text.starts_with("0999"),
            "the newest turn must survive, got {:?}",
            &last.text[..8.min(last.text.len())]
        );
        // And the opening turn must be gone.
        assert!(
            !replayed
                .transcript
                .iter()
                .any(|message| message.text.starts_with("0000")),
            "the oldest turn should have been dropped"
        );
        // The budget is respected.
        let total: usize = replayed.transcript.iter().map(|m| m.text.len()).sum();
        assert!(
            total <= REPLAY_KEEP_CHARS,
            "kept {total} characters, budget is {REPLAY_KEEP_CHARS}"
        );
    }

    /// A short replay is untouched and not marked truncated.
    #[test]
    fn a_short_replay_is_kept_whole() {
        let mut replayed = Replayed::default();
        replayed.push("user", "hello");
        replayed.push("assistant", "hi");
        replayed.finish();

        assert!(!replayed.truncated);
        assert_eq!(replayed.transcript.len(), 2);
        assert_eq!(replayed.transcript[0].text, "hello");
        assert_eq!(replayed.transcript[1].text, "hi");
    }

    /// Chunks of one turn merge; a change of role starts a new entry.
    #[test]
    fn chunks_merge_into_one_entry_per_turn() {
        let mut replayed = Replayed::default();
        replayed.push("user", "one ");
        replayed.push("user", "two");
        replayed.push("assistant", "three");

        assert_eq!(replayed.transcript.len(), 2);
        assert_eq!(replayed.transcript[0].text, "one two");
        assert_eq!(replayed.transcript[1].text, "three");
    }

    #[test]
    fn rejection_prefers_reject_once() {
        let info = permission_request(&[
            PermissionOptionKind::AllowOnce,
            PermissionOptionKind::RejectOnce,
            PermissionOptionKind::RejectAlways,
        ]);
        let response = permission_response(&info, PermissionDecision::Reject);
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["outcome"]["optionId"], "reject_once");
    }
}
