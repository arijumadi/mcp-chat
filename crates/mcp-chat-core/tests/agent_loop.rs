use std::sync::Arc;
use std::time::Duration;

use mcp_chat_core::agent::approvals::{ApprovalAnswer, ApprovalDecision, InputAnswer};
use mcp_chat_core::agent::{ChatEngine, runner};
use mcp_chat_core::db::Db;
use mcp_chat_core::db::repo::{conversations, messages, permissions, providers, servers, settings};
use mcp_chat_core::events::{CoreEvent, TurnStatus};
use mcp_chat_core::mcp::McpManager;
use mcp_chat_core::models::PartPayload;
use mcp_chat_core::secrets::{MemoryStore, SecretStore};
use mcp_mock::mcp::{self, McpMode};
use mcp_mock::provider;
use serde_json::{Value, json};

struct Harness {
    engine: Arc<ChatEngine>,
    db: Db,
    conversation_id: String,
    provider: provider::MockProvider,
    _tmp: tempfile::TempDir,
}

impl Harness {
    async fn new(model: &str, server_policy: Option<&str>, seed_messages: usize) -> Harness {
        Self::new_kind(model, "openai_compat", server_policy, seed_messages).await
    }

    async fn new_kind(
        model: &str,
        kind: &str,
        server_policy: Option<&str>,
        seed_messages: usize,
    ) -> Harness {
        let db = Db::open_memory().await.unwrap();
        let secrets = Arc::new(MemoryStore::default());
        let provider_mock = provider::start().await;
        let mcp = mcp::start(McpMode::Modern).await;

        let provider = providers::create(
            &db.pool,
            "Mock",
            kind,
            &provider_mock.url,
            model,
            None,
            128_000,
            4096,
        )
        .await
        .unwrap();
        providers::set_api_key_ref(&db.pool, &provider.id, Some(&provider.id))
            .await
            .unwrap();
        secrets.set(&provider.id, "test-key").await.unwrap();

        let conversation = conversations::create(&db.pool, "Test", Some(&provider.id), Some(model))
            .await
            .unwrap();
        conversations::set_tool_mode(&db.pool, &conversation.id, "direct")
            .await
            .unwrap();

        if let Some(policy) = server_policy {
            servers::create(
                &db.pool,
                &servers::ServerConfig::http(
                    "Mock MCP",
                    "mock",
                    &mcp.url,
                    "streamable_http",
                    "none",
                    "{}",
                    policy,
                ),
            )
            .await
            .unwrap();
        }

        for i in 0..seed_messages {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            let message = messages::create(&db.pool, &conversation.id, role, "completed")
                .await
                .unwrap();
            messages::append_part(
                &db.pool,
                &message.id,
                "text",
                &PartPayload::Text {
                    text: format!("seeded message {i} with enough words to matter"),
                },
            )
            .await
            .unwrap();
        }

        let manager = Arc::new(McpManager::new(db.clone(), secrets.clone()));
        let tmp = tempfile::tempdir().unwrap();
        let engine = ChatEngine::new(
            db.clone(),
            secrets,
            manager,
            tmp.path().join("tool-output"),
            tmp.path().join("attachments"),
        );

        Harness {
            engine,
            db,
            conversation_id: conversation.id,
            provider: provider_mock,
            _tmp: tmp,
        }
    }

    async fn send_and_wait(
        &self,
        text: &str,
        approval: ApprovalDecision,
        feedback: Option<&str>,
        input_name: &str,
    ) -> Vec<CoreEvent> {
        let mut receiver = self.engine.subscribe();
        self.engine
            .send_message(&self.conversation_id, text)
            .await
            .unwrap();
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(31), receiver.recv())
                .await
                .expect("turn timed out")
                .expect("event channel");
            match &event {
                CoreEvent::Status {
                    conversation_id,
                    status: TurnStatus::Idle | TurnStatus::Error,
                    ..
                } if conversation_id == &self.conversation_id => {
                    events.push(event);
                    break;
                }
                CoreEvent::Approval { call_id, .. } => {
                    self.engine.respond_approval(
                        call_id,
                        ApprovalAnswer {
                            decision: approval,
                            feedback: feedback.map(str::to_owned),
                        },
                    );
                }
                CoreEvent::InputRequest { call_id, .. } => {
                    self.engine.respond_input(
                        call_id,
                        InputAnswer {
                            responses: json!({
                                "answer": {
                                    "action": "accept",
                                    "content": {"name": input_name}
                                }
                            }),
                            cancelled: false,
                        },
                    );
                }
                _ => {}
            }
            events.push(event);
        }
        events
    }

    async fn history(&self) -> Vec<mcp_chat_core::models::MessageWithParts> {
        messages::list_for_conversation(&self.db.pool, &self.conversation_id)
            .await
            .unwrap()
    }

    async fn assistant_text(&self) -> String {
        self.history()
            .await
            .iter()
            .filter(|message| message.message.role == "assistant")
            .flat_map(|message| message.parts.iter())
            .filter(|part| part.kind == "text")
            .filter_map(|part| {
                part.payload()
                    .get("text")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

#[tokio::test]
async fn streams_text_and_persists_it() {
    let h = Harness::new("mock-text", None, 0).await;
    let events = h
        .send_and_wait("hello", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Status {
            status: TurnStatus::Idle,
            ..
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Step {
            step: 1,
            max_steps: 0,
            ..
        }
    )));
    assert!(
        h.assistant_text()
            .await
            .contains("Hello from the mock provider.")
    );
    let requests = h.provider.requests();
    assert_eq!(requests.len(), 1);
    let tool_names = requests[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect::<Vec<_>>();
    assert!(tool_names.contains(&"read_tool_output"));
    assert!(tool_names.contains(&"bash"));
    assert!(tool_names.contains(&"read"));
    assert!(tool_names.contains(&"edit"));
    assert!(tool_names.contains(&"write"));
    assert!(tool_names.contains(&"grep"));
    assert!(tool_names.contains(&"glob"));
    assert!(tool_names.contains(&"skill"));
    assert!(tool_names.contains(&"subagent"));
    assert!(tool_names.contains(&"question"));
    let messages = requests[0]["messages"].as_array().unwrap();
    let system = messages
        .iter()
        .find(|message| message["role"] == "system")
        .and_then(|message| message["content"].as_str())
        .unwrap_or("");
    assert!(system.contains("You are Jarvis"));
    assert!(system.contains("# Harness rules"));
    assert!(system.contains("shell=powershell"));
    assert!(system.contains("non-zero exit code"));
    assert!(system.contains("<env>"));
    assert!(system.contains("Default shell:"));
    assert!(!system.contains("Message sent at"));
    let user = messages
        .iter()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["content"].as_str())
        .unwrap_or("");
    assert!(user.starts_with("[Message sent at: "));
    assert!(user.contains("UTC"));
    assert!(user.ends_with("hello"));
}

#[tokio::test]
async fn time_note_stays_in_user_messages_and_system_is_stable_across_turns() {
    let h = Harness::new("mock-text", None, 0).await;
    h.send_and_wait("first turn", ApprovalDecision::Once, None, "ari")
        .await;
    h.send_and_wait("second turn", ApprovalDecision::Once, None, "ari")
        .await;
    let requests = h.provider.requests();
    assert_eq!(requests.len(), 2);

    let system = |index: usize| {
        requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "system")
            .and_then(|message| message["content"].as_str())
            .unwrap_or("")
            .to_owned()
    };
    assert_eq!(system(0), system(1), "system prompt changed between turns");
    assert!(!system(0).contains("Message sent at"));

    let users = |index: usize| {
        requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "user")
            .filter_map(|message| message["content"].as_str())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let first = users(0);
    let second = users(1);
    assert_eq!(first[0], second[0], "historical user message changed");
    assert!(first[0].starts_with("[Message sent at: "));
    assert!(first[0].contains("first turn"));
    assert!(second[1].starts_with("[Message sent at: "));
    assert!(second[1].contains("second turn"));
}

#[tokio::test]
async fn runs_a_tool_call_end_to_end() {
    let h = Harness::new("mock-tool", Some("auto"), 0).await;
    h.send_and_wait("use echo", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let tool_part = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .find(|part| part.kind == "tool_call")
        .expect("tool part");
    let payload = tool_part.payload();
    assert_eq!(payload["state"], "completed");
    assert_eq!(payload["executed"], true);
    assert!(
        payload["resultPreview"]
            .as_str()
            .unwrap()
            .contains("echo: hello")
    );

    let tool_message = history
        .iter()
        .find(|message| message.message.role == "tool")
        .expect("tool result message");
    let result = tool_message.parts[0].payload();
    assert_eq!(result["ok"], true);
    assert_eq!(result["content"], "echo: hello");

    let requests = h.provider.requests();
    assert_eq!(requests.len(), 2);
    let second = &requests[1];
    let tool_message = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool message in provider request");
    assert_eq!(tool_message["content"], "echo: hello");
    let echo_schema = second["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| {
            tool["function"]["name"]
                .as_str()
                .unwrap()
                .ends_with("__echo")
        })
        .unwrap()["function"]["parameters"]
        .clone();
    assert_eq!(echo_schema["properties"]["text"]["type"], "string");
}

#[tokio::test]
async fn parallel_tools_keep_call_order() {
    let h = Harness::new("mock-parallel", Some("auto"), 0).await;
    h.send_and_wait("two tools", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let results = history
        .iter()
        .filter(|message| message.message.role == "tool")
        .flat_map(|message| message.parts.iter())
        .map(|part| part.payload())
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2);
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("echo: one")
    );
    assert!(results[1]["content"].as_str().unwrap().contains("sum"));
}

#[tokio::test]
async fn unknown_and_invalid_tools_settle_as_errors() {
    let unknown = Harness::new("mock-unknown", Some("auto"), 0).await;
    unknown
        .send_and_wait("unknown", ApprovalDecision::Once, None, "ari")
        .await;
    let history = unknown.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert!(result["ok"] == false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("No tool named")
    );

    let bad = Harness::new("mock-badargs", Some("auto"), 0).await;
    bad.send_and_wait("bad args", ApprovalDecision::Once, None, "ari")
        .await;
    let history = bad.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert!(result["ok"] == false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("Invalid tool input")
    );
}

#[tokio::test]
async fn output_limit_continues_then_stops() {
    let h = Harness::new("mock-length", None, 0).await;
    h.send_and_wait("long answer", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let assistant = history
        .iter()
        .filter(|message| message.message.role == "assistant")
        .count();
    assert_eq!(assistant, 2);
    let synthetic = history
        .iter()
        .filter(|message| message.message.status == "synthetic")
        .count();
    assert_eq!(synthetic, 1);
    assert!(h.assistant_text().await.contains("Second piece."));
}

#[tokio::test]
async fn interrupted_stream_continues_with_partial_history() {
    let h = Harness::new("mock-cut", None, 0).await;
    h.send_and_wait("cut", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let assistants = history
        .iter()
        .filter(|message| message.message.role == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(assistants.len(), 2);
    assert_eq!(assistants[0].message.status, "interrupted");
    assert!(
        h.assistant_text()
            .await
            .contains("Continued after interruption.")
    );
}

#[tokio::test]
async fn context_overflow_compacts_and_retries() {
    let h = Harness::new("mock-overflow", None, 10).await;
    let events = h
        .send_and_wait("overflow now", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Status {
            status: TurnStatus::Compacting,
            ..
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::MessageStart {
            role: Some(role),
            ..
        } if role == "system"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Part { kind, .. } if kind == "summary"
    )));
    let history = h.history().await;
    let summary = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .find(|part| part.kind == "summary")
        .expect("summary part");
    assert!(
        summary
            .payload()
            .get("text")
            .and_then(|value| value.as_str())
            .unwrap()
            .contains("Summary")
    );

    let requests = h.provider.requests();
    assert!(
        requests.len() >= 3,
        "expected normal, compaction, retry requests"
    );
    let normal = &requests[0];
    let compact = &requests[1];
    assert_eq!(
        normal["tools"], compact["tools"],
        "compactor must reuse the normal tool catalog for prefix caching"
    );
    let normal_messages = normal["messages"].as_array().unwrap();
    let compact_messages = compact["messages"].as_array().unwrap();
    assert_eq!(normal_messages[0], compact_messages[0]);
    for (normal_message, compact_message) in normal_messages
        .iter()
        .zip(compact_messages.iter())
        .take(compact_messages.len().saturating_sub(1))
    {
        assert_eq!(normal_message, compact_message);
    }
    let instruction = compact_messages
        .last()
        .and_then(|message| message["content"].as_str())
        .unwrap_or("");
    assert!(instruction.contains("Compaction task:"));
    assert!(instruction.contains("## Objective"));
    assert!(instruction.contains("## Next move"));
    assert!(instruction.contains("merge it"));
    assert!(h.assistant_text().await.contains("After compaction."));
}

#[tokio::test]
async fn user_rejection_with_feedback_reaches_the_model() {
    let h = Harness::new("mock-tool", Some("ask"), 0).await;
    h.send_and_wait(
        "use echo",
        ApprovalDecision::Reject,
        Some("do not echo this"),
        "ari",
    )
    .await;
    let history = h.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert!(result["ok"] == false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("User rejected this call: do not echo this")
    );
    let requests = h.provider.requests();
    let second = &requests[1];
    assert!(
        second["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "tool"
                && message["content"]
                    .as_str()
                    .unwrap()
                    .contains("do not echo this"))
    );
}

#[tokio::test]
async fn mrtr_elicitation_round_trip() {
    let h = Harness::new("mock-elicit", Some("auto"), 0).await;
    let events = h
        .send_and_wait("ask me", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, CoreEvent::InputRequest { .. }))
    );
    let history = h.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert_eq!(result["content"], "answer: ari");
}

#[tokio::test]
async fn progress_notifications_update_the_card() {
    let h = Harness::new("mock-slow", Some("auto"), 0).await;
    let events = h
        .send_and_wait("slow", ApprovalDecision::Once, None, "ari")
        .await;
    let progress = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                CoreEvent::Tool {
                    progress: Some(_),
                    ..
                }
            )
        })
        .count();
    assert!(progress >= 3, "expected progress events, got {progress}");
}

#[tokio::test]
async fn large_output_spills_and_can_be_paged() {
    let h = Harness::new("mock-big", Some("auto"), 0).await;
    h.send_and_wait("big", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let part = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .find(|part| part.kind == "tool_call")
        .unwrap();
    let payload = part.payload();
    assert_eq!(payload["truncated"], true);
    assert!(payload["fullResultRef"].as_str().is_some());
    let call_id = payload["callId"].as_str().unwrap();
    let page = h.engine.read_tool_output(call_id, 0).await.unwrap();
    let page: serde_json::Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["total"], 50000);
    assert_eq!(page["content"].as_str().unwrap().len(), 24_000);
}

#[tokio::test]
async fn unknown_finish_reason_does_not_loop() {
    let h = Harness::new("mock-weird-finish", None, 0).await;
    h.send_and_wait("weird", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(h.assistant_text().await.contains("Odd finish."));
    assert_eq!(h.provider.requests().len(), 1);
}

#[tokio::test]
async fn denied_server_policy_hides_tools() {
    let h = Harness::new("mock-tool", Some("deny"), 0).await;
    h.send_and_wait("use echo", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert!(result["ok"] == false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("No tool named")
    );
    let requests = h.provider.requests();
    assert!(
        !requests[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"]
                .as_str()
                .unwrap()
                .starts_with("mock__"))
    );
}

#[tokio::test]
async fn anthropic_streams_text_and_tools() {
    let text = Harness::new_kind("mock-anthropic-text", "anthropic", None, 0).await;
    text.send_and_wait("hello", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(
        text.assistant_text()
            .await
            .contains("Hello from Anthropic mock.")
    );

    let tools = Harness::new_kind("mock-anthropic-tool", "anthropic", Some("auto"), 0).await;
    tools
        .send_and_wait("use echo", ApprovalDecision::Once, None, "ari")
        .await;
    let history = tools.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert_eq!(result["content"], "echo: anthropic");
    assert!(
        tools
            .assistant_text()
            .await
            .contains("Anthropic tool complete.")
    );
}

#[tokio::test]
async fn always_allow_persists_a_rule() {
    let h = Harness::new("mock-tool", Some("ask"), 0).await;
    h.send_and_wait("use echo", ApprovalDecision::Always, None, "ari")
        .await;
    let rules = permissions::list(&h.db.pool).await.unwrap();
    assert!(rules.iter().any(|rule| {
        rule.action == "mcp.mock.echo" && rule.effect == "allow" && rule.resource == "*"
    }));
}

#[tokio::test]
async fn max_steps_disables_tools_with_a_result() {
    let h = Harness::new("mock-always-tool", Some("auto"), 0).await;
    sqlx::query("UPDATE conversations SET max_steps = 1 WHERE id = ?1")
        .bind(&h.conversation_id)
        .execute(&h.db.pool)
        .await
        .unwrap();
    let events = h
        .send_and_wait("loop", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(events.iter().any(|event| matches!(
        event,
        CoreEvent::Step {
            step: 2,
            max_steps: 1,
            ..
        }
    )));
    let history = h.history().await;
    let results = history
        .iter()
        .filter(|message| message.message.role == "tool")
        .flat_map(|message| message.parts.iter())
        .map(|part| part.payload())
        .collect::<Vec<_>>();
    assert!(results.iter().any(|result| {
        result["content"]
            .as_str()
            .unwrap_or("")
            .contains("Tools are disabled")
    }));
    assert!(history.iter().any(|message| {
        message.message.status == "synthetic"
            && message.parts.iter().any(|part| {
                part.payload()["text"]
                    .as_str()
                    .unwrap_or("")
                    .contains("maximum number")
            })
    }));
}

#[tokio::test]
async fn invalid_json_arguments_settle_with_an_error() {
    let h = Harness::new("mock-badjson", Some("auto"), 0).await;
    h.send_and_wait("bad json", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .unwrap()
        .parts[0]
        .payload();
    assert!(result["ok"] == false);
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("arguments are not valid JSON")
    );
}

#[tokio::test]
async fn retryable_provider_errors_are_retried_with_backoff() {
    let h = Harness::new("mock-flaky", None, 0).await;
    h.send_and_wait("retry", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(h.assistant_text().await.contains("Recovered after retry."));
    assert_eq!(h.provider.requests().len(), 3);
}

#[tokio::test]
async fn stopping_during_a_tool_marks_it_aborted() {
    let h = Harness::new("mock-sleep", Some("auto"), 0).await;
    let mut receiver = h.engine.subscribe();
    h.engine
        .send_message(&h.conversation_id, "sleep")
        .await
        .unwrap();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("tool start timed out")
            .expect("event channel");
        if matches!(
            &event,
            CoreEvent::Tool {
                state,
                ..
            } if state == "running"
        ) || matches!(
            &event,
            CoreEvent::Part {
                kind,
                ..
            } if kind == "tool_call"
        ) {
            break;
        }
    }
    assert!(h.engine.stop(&h.conversation_id));
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), receiver.recv())
            .await
            .expect("idle timed out")
            .expect("event channel");
        if matches!(
            &event,
            CoreEvent::Status {
                status: TurnStatus::Idle | TurnStatus::Error,
                ..
            }
        ) {
            break;
        }
    }
    let history = h.history().await;
    let assistant = history
        .iter()
        .find(|message| message.message.role == "assistant")
        .expect("assistant message");
    assert_eq!(assistant.message.status, "interrupted");
    let tool = assistant
        .parts
        .iter()
        .find(|part| part.kind == "tool_call")
        .expect("tool part");
    assert_eq!(tool.payload()["state"], "aborted");
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .expect("tool result")
        .parts[0]
        .payload();
    assert!(result["content"].as_str().unwrap().contains("interrupted"));
}

#[tokio::test]
async fn per_conversation_server_selection_hides_tools() {
    let h = Harness::new("mock-tool", Some("auto"), 0).await;
    mcp_chat_core::db::repo::conversation_servers::set(&h.db.pool, &h.conversation_id, &[])
        .await
        .unwrap();
    h.send_and_wait("use echo", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .expect("tool result")
        .parts[0]
        .payload();
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("No tool named")
    );
}

#[tokio::test]
async fn lazy_tool_mode_reads_schema_then_calls_the_target() {
    let h = Harness::new("mock-lazy", Some("auto"), 0).await;
    conversations::set_tool_mode(&h.db.pool, &h.conversation_id, "lazy")
        .await
        .unwrap();
    h.send_and_wait("use lazy tools", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let names = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter(|part| part.kind == "tool_call")
        .map(|part| part.payload()["name"].as_str().unwrap_or("").to_owned())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["mcp_get_tool_schema", "mcp_call_tool"]);
    let target_result = history
        .iter()
        .filter(|message| message.message.role == "tool")
        .flat_map(|message| message.parts.iter())
        .map(|part| part.payload())
        .find(|payload| {
            payload["content"]
                .as_str()
                .unwrap_or("")
                .contains("echo: lazy")
        })
        .expect("target result");
    assert_eq!(target_result["ok"], true);
    assert!(h.assistant_text().await.contains("Lazy tool complete."));

    let first_request_tools = h.provider.requests()[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap_or("").to_owned())
        .collect::<Vec<_>>();
    assert!(first_request_tools.contains(&"mcp_get_tool_schema".to_string()));
    assert!(first_request_tools.contains(&"mcp_call_tool".to_string()));
    assert!(first_request_tools.contains(&"bash".to_string()));
    assert!(first_request_tools.contains(&"question".to_string()));
    assert!(!first_request_tools.contains(&"mcp_search_tools".to_string()));
    assert!(
        !first_request_tools
            .iter()
            .any(|name| name.ends_with("__echo"))
    );
    let systems = h
        .provider
        .requests()
        .iter()
        .map(|request| {
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|message| message["role"] == "system")
                .and_then(|message| message["content"].as_str())
                .unwrap_or("")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert!(systems.len() >= 2);
    assert!(systems.iter().all(|system| system == &systems[0]));
    assert!(!systems[0].contains("Message sent at"));
    assert!(systems[0].contains("mock :: echo"));
}

#[tokio::test]
async fn manual_compaction_and_context_status() {
    let h = Harness::new("mock-text", None, 10).await;
    let status = runner::context_status(h.engine.clone(), &h.conversation_id)
        .await
        .unwrap();
    assert!(status.tokens > 0);
    assert!(status.window >= 128_000);
    assert!(status.threshold > 0 && status.threshold < status.window);
    assert!(status.keep_tokens >= 1_000);

    runner::compact_now(h.engine.clone(), &h.conversation_id, None)
        .await
        .unwrap();
    let requests = h.provider.requests();
    assert_eq!(
        requests.last().and_then(|req| req["max_tokens"].as_i64()),
        Some(4096),
        "compaction should use the provider's configured max_tokens"
    );
    let history = h.history().await;
    assert!(
        history
            .iter()
            .flat_map(|message| message.parts.iter())
            .any(|part| part.kind == "summary")
    );
}

/// The text of the last message of the last request that asked for a summary.
fn last_compaction_prompt(h: &Harness) -> String {
    h.provider
        .requests()
        .iter()
        .rev()
        .filter_map(|request| request["messages"].as_array()?.last().cloned())
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .find(|content| content.contains("Compaction task:"))
        .expect("a compaction request was sent")
}

#[tokio::test]
async fn manual_compaction_passes_the_focus_to_the_summarizer() {
    let h = Harness::new("mock-text", None, 10).await;
    runner::compact_now(
        h.engine.clone(),
        &h.conversation_id,
        Some("  keep the database migration details  "),
    )
    .await
    .unwrap();
    let prompt = last_compaction_prompt(&h);
    assert!(
        prompt.contains("Compaction task:"),
        "the base instruction stays"
    );
    assert!(prompt.contains("keep the database migration details"));
    assert!(prompt.contains("Focus requested by the user"));

    // Without a focus, or with a blank one, the prompt is exactly the default.
    let plain = Harness::new("mock-text", None, 10).await;
    runner::compact_now(plain.engine.clone(), &plain.conversation_id, Some("   "))
        .await
        .unwrap();
    assert!(!last_compaction_prompt(&plain).contains("Focus requested"));
}

#[tokio::test]
async fn an_overlong_focus_is_truncated() {
    let h = Harness::new("mock-text", None, 10).await;
    let focus = "x".repeat(10_000);
    runner::compact_now(h.engine.clone(), &h.conversation_id, Some(&focus))
        .await
        .unwrap();
    let prompt = last_compaction_prompt(&h);
    assert!(
        prompt.len() < 6_000,
        "prompt grew to {} bytes",
        prompt.len()
    );
}

#[tokio::test]
async fn manual_compaction_reports_compacting_then_idle() {
    let h = Harness::new("mock-text", None, 10).await;
    let mut events = h.engine.subscribe();
    runner::compact_now(h.engine.clone(), &h.conversation_id, None)
        .await
        .unwrap();
    let mut statuses = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Status {
            status, message, ..
        } = event
        {
            statuses.push((status, message));
        }
    }
    assert_eq!(
        statuses,
        vec![(TurnStatus::Compacting, None), (TurnStatus::Idle, None)]
    );
    assert!(
        !h.engine.in_flight(&h.conversation_id),
        "the slot is released"
    );
}

#[tokio::test]
async fn compaction_holds_the_turn_slot_and_can_be_stopped() {
    let h = Harness::new("mock-slow-compact", None, 10).await;
    let engine = h.engine.clone();
    let id = h.conversation_id.clone();
    let mut events = engine.subscribe();
    let running = tokio::spawn({
        let engine = engine.clone();
        let id = id.clone();
        async move { runner::compact_now(engine, &id, None).await }
    });

    // Wait until it is really compacting.
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("compacting status")
            .unwrap();
        if matches!(
            event,
            CoreEvent::Status {
                status: TurnStatus::Compacting,
                ..
            }
        ) {
            break;
        }
    }
    assert!(engine.in_flight(&id));

    // Nothing else may start on this conversation meanwhile.
    let second = runner::compact_now(engine.clone(), &id, None).await;
    assert!(
        second
            .unwrap_err()
            .user_message()
            .contains("Stop the current turn")
    );
    let send = engine.send_message(&id, "hello").await;
    assert!(
        send.is_err(),
        "a message must not interleave with compaction"
    );

    // Stop cancels it, reports it, and frees the conversation.
    assert!(engine.stop(&id));
    let result = tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("compaction should stop promptly")
        .unwrap();
    assert!(result.is_err());
    let mut stopped = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Status {
            status: TurnStatus::Idle,
            message,
            ..
        } = event
        {
            stopped = message.as_deref() == Some("Stopped.");
        }
    }
    assert!(stopped, "the UI is told the compaction was stopped");
    assert!(!engine.in_flight(&id));
    assert!(
        !h.history()
            .await
            .iter()
            .flat_map(|message| message.parts.iter())
            .any(|part| part.kind == "summary"),
        "a cancelled compaction writes no summary"
    );
    engine
        .send_message(&id, "can talk again")
        .await
        .expect("the conversation is usable after a stopped compaction");
}

#[tokio::test]
async fn a_failed_compaction_releases_the_slot_and_reports_idle() {
    // Too little history to compact.
    let h = Harness::new("mock-text", None, 1).await;
    let mut events = h.engine.subscribe();
    let error = runner::compact_now(h.engine.clone(), &h.conversation_id, None)
        .await
        .unwrap_err();
    assert!(error.user_message().contains("Not enough history"));
    assert!(!h.engine.in_flight(&h.conversation_id));
    let mut last = None;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::Status { status, .. } = event {
            last = Some(status);
        }
    }
    assert_eq!(last, Some(TurnStatus::Idle), "the spinner must not stay on");
    h.engine
        .send_message(&h.conversation_id, "still works")
        .await
        .unwrap();
}

#[tokio::test]
async fn compaction_is_refused_while_a_turn_is_running() {
    let h = Harness::new("mock-sleep", Some("auto"), 10).await;
    h.engine
        .send_message(&h.conversation_id, "sleep")
        .await
        .unwrap();
    let error = runner::compact_now(h.engine.clone(), &h.conversation_id, None)
        .await
        .unwrap_err();
    assert!(error.user_message().contains("Stop the current turn"));
    h.engine.stop(&h.conversation_id);
}

#[tokio::test]
async fn batch_execute_runs_multiple_mcp_tools_in_one_call() {
    let h = Harness::new("mock-batch", Some("auto"), 0).await;
    conversations::set_tool_mode(&h.db.pool, &h.conversation_id, "lazy")
        .await
        .unwrap();
    h.send_and_wait("batch", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let tool_part = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .find(|part| part.kind == "tool_call")
        .expect("batch tool part");
    assert_eq!(tool_part.payload()["name"], "mcp_execute");
    let result = history
        .iter()
        .find(|message| message.message.role == "tool")
        .expect("batch result")
        .parts[0]
        .payload();
    assert_eq!(result["ok"], true);
    let content = result["content"].as_str().unwrap();
    assert!(content.contains("mock :: echo"));
    assert!(content.contains("echo: batch"));
    assert!(content.contains("sum"));
    assert!(h.assistant_text().await.contains("Batch complete."));
}

#[tokio::test]
async fn read_tool_output_pages_are_not_recursively_truncated() {
    let h = Harness::new("mock-big-read", Some("auto"), 0).await;
    h.send_and_wait("big read", ApprovalDecision::Once, None, "ari")
        .await;
    let requests = h.provider.requests();
    assert_eq!(requests.len(), 3);
    let paged_message = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == "call_read")
        .expect("read_tool_output tool result");
    let paged: serde_json::Value = serde_json::from_str(paged_message["content"].as_str().unwrap())
        .expect("read_tool_output result should stay valid JSON");
    assert_eq!(paged["total"], 50_000);
    assert_eq!(paged["next_offset"], 24_000);
    assert_eq!(paged["truncated"], true);
    assert_eq!(paged["content"].as_str().unwrap().chars().count(), 24_000);

    let second = h.engine.read_tool_output("call_1", 24_000).await.unwrap();
    let second: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(second["offset"], 24_000);
    assert_eq!(second["next_offset"], 48_000);
    assert_eq!(second["truncated"], true);
    assert!(h.assistant_text().await.contains("Paged output complete."));
}

#[tokio::test]
async fn custom_default_system_prompt_can_override_jarvis() {
    let h = Harness::new("mock-text", None, 0).await;
    settings::set(&h.db.pool, "default_system_prompt", "Custom system prompt.")
        .await
        .unwrap();
    h.send_and_wait("hello", ApprovalDecision::Once, None, "ari")
        .await;
    let requests = h.provider.requests();
    let system = requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "system")
        .and_then(|message| message["content"].as_str())
        .unwrap_or("");
    assert!(system.contains("Custom system prompt."));
    assert!(!system.contains("You are Jarvis"));
}

#[tokio::test]
async fn revert_message_removes_it_and_every_later_message() {
    let h = Harness::new("mock-text", None, 0).await;
    h.send_and_wait("first turn", ApprovalDecision::Once, None, "ari")
        .await;
    h.send_and_wait("second turn", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let first_user = history
        .iter()
        .find(|message| message.message.role == "user")
        .expect("first user message")
        .message
        .id
        .clone();

    let text = h
        .engine
        .revert_message(&h.conversation_id, &first_user)
        .await
        .unwrap();
    assert_eq!(text.text, "first turn");
    assert!(h.history().await.is_empty());
    let conversation = conversations::get(&h.db.pool, &h.conversation_id)
        .await
        .unwrap();
    assert_eq!(conversation.title, "New chat");
}

#[tokio::test]
async fn revert_message_keeps_earlier_turns() {
    let h = Harness::new("mock-text", None, 0).await;
    h.send_and_wait("first turn", ApprovalDecision::Once, None, "ari")
        .await;
    h.send_and_wait("second turn", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let second_user = history
        .iter()
        .filter(|message| message.message.role == "user")
        .nth(1)
        .expect("second user message")
        .message
        .id
        .clone();

    let text = h
        .engine
        .revert_message(&h.conversation_id, &second_user)
        .await
        .unwrap();
    assert_eq!(text.text, "second turn");
    let remaining = h.history().await;
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].message.role, "user");
    assert_eq!(remaining[1].message.role, "assistant");
}

/// Run a turn whose model asks one question, answer it with `answers`, and
/// return the request the UI received plus the harness for further checks.
async fn ask_one_question(model: &str, answers: Value) -> (Harness, Value) {
    let h = Harness::new(model, None, 0).await;
    let mut receiver = h.engine.subscribe();
    h.engine
        .send_message(&h.conversation_id, "ask me")
        .await
        .unwrap();
    let (call_id, asked) = loop {
        let event = tokio::time::timeout(Duration::from_secs(31), receiver.recv())
            .await
            .expect("question timed out")
            .expect("event channel");
        if let CoreEvent::InputRequest {
            call_id, request, ..
        } = event
        {
            break (call_id, request);
        }
    };
    assert!(h.engine.respond_input(
        &call_id,
        InputAnswer {
            responses: json!({ "answers": answers }),
            cancelled: false,
        }
    ));
    loop {
        let event = tokio::time::timeout(Duration::from_secs(31), receiver.recv())
            .await
            .expect("turn timed out")
            .expect("event channel");
        if let CoreEvent::Status {
            status: TurnStatus::Idle | TurnStatus::Error,
            ..
        } = event
        {
            break;
        }
    }
    (h, asked)
}

async fn tool_result_containing(h: &Harness, needle: &str) -> Value {
    h.history()
        .await
        .iter()
        .filter(|message| message.message.role == "tool")
        .flat_map(|message| message.parts.iter())
        .map(|part| part.payload())
        .find(|payload| {
            payload["content"]
                .as_str()
                .is_some_and(|text| text.contains(needle))
        })
        .expect("question result")
}

#[tokio::test]
async fn question_builtin_round_trip() {
    let (h, asked) = ask_one_question(
        "mock-question",
        json!([{
            "header": "Color",
            "question": "Which color should I use?",
            "answer": "Blue"
        }]),
    )
    .await;
    assert!(
        asked["questions"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );
    assert!(asked["questions"][0]["options"].is_array());
    assert!(h.assistant_text().await.contains("Question answered."));
    let result = tool_result_containing(&h, "Blue").await;
    assert_eq!(result["ok"], true);
}

#[tokio::test]
async fn question_without_options_round_trip() {
    let (h, asked) = ask_one_question(
        "mock-question-free",
        json!([{
            "header": "Database",
            "question": "Which database should I target?",
            "answer": "Postgres 16"
        }]),
    )
    .await;
    // The model sent no options and the UI is told exactly that.
    assert!(asked["questions"][0].get("options").is_none());
    assert!(h.assistant_text().await.contains("Free-form answered."));
    let result = tool_result_containing(&h, "Postgres 16").await;
    assert_eq!(result["ok"], true);
    assert_eq!(
        result["content"],
        "The user answered:\n- Database: Postgres 16\n  (Which database should I target?)\n"
    );
}

#[tokio::test]
async fn loop_guard_stops_three_identical_tool_results() {
    let h = Harness::new("mock-loop", Some("auto"), 0).await;
    h.send_and_wait("loop", ApprovalDecision::Once, None, "ari")
        .await;
    let history = h.history().await;
    let tool_errors = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .filter(|part| part.kind == "tool_result")
        .filter(|part| part.payload()["ok"] == false)
        .count();
    assert!(
        tool_errors >= 1,
        "the forced no-tool step should return an error"
    );
    let synthetic = history
        .iter()
        .filter(|message| message.message.status == "synthetic")
        .flat_map(|message| message.parts.iter())
        .map(|part| part.payload())
        .any(|payload| {
            payload["text"]
                .as_str()
                .is_some_and(|text| text.contains("repeated at least three times"))
        });
    assert!(synthetic, "loop guard prompt was not injected");
}

#[tokio::test]
async fn continue_turn_adds_a_hidden_resume_prompt() {
    let h = Harness::new("mock-text", None, 0).await;
    h.send_and_wait("hello", ApprovalDecision::Once, None, "ari")
        .await;
    let mut receiver = h.engine.subscribe();
    h.engine.continue_turn(&h.conversation_id).await.unwrap();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(31), receiver.recv())
            .await
            .expect("continue timed out")
            .expect("event channel");
        if let CoreEvent::Status {
            status: TurnStatus::Idle | TurnStatus::Error,
            ..
        } = event
        {
            break;
        }
    }
    let history = h.history().await;
    let resumed = history.iter().any(|message| {
        message.message.status == "synthetic"
            && message.parts.iter().any(|part| {
                part.payload()["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Continue from where you stopped"))
            })
    });
    assert!(resumed, "continue prompt was not persisted");
    assert!(
        h.assistant_text()
            .await
            .contains("Hello from the mock provider.")
    );
}

#[tokio::test]
async fn subagent_runs_in_a_child_conversation() {
    let h = Harness::new("mock-subagent", None, 0).await;
    let mut receiver = h.engine.subscribe();
    h.engine
        .send_message(&h.conversation_id, "delegate this")
        .await
        .unwrap();

    let mut saw_launch = false;
    loop {
        let event = tokio::time::timeout(Duration::from_secs(31), receiver.recv())
            .await
            .expect("subagent timed out")
            .expect("event channel");
        match &event {
            CoreEvent::Approval { call_id, tool, .. } => {
                if tool == "subagent" {
                    saw_launch = true;
                }
                h.engine.respond_approval(
                    call_id,
                    ApprovalAnswer {
                        decision: ApprovalDecision::Once,
                        feedback: None,
                    },
                );
            }
            CoreEvent::InputRequest { call_id, .. } => {
                h.engine.respond_input(
                    call_id,
                    InputAnswer {
                        responses: json!({
                            "answer": {
                                "action": "accept",
                                "content": {"name": "ari"}
                            }
                        }),
                        cancelled: false,
                    },
                );
            }
            CoreEvent::Status {
                conversation_id,
                status: TurnStatus::Idle | TurnStatus::Error,
                ..
            } => {
                if conversation_id != &h.conversation_id {
                    continue;
                }
                if h.assistant_text()
                    .await
                    .contains("Parent got the subagent report.")
                {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(saw_launch, "the subagent launch was not approved");

    let all = conversations::list_all(&h.db.pool).await.unwrap();
    let child = all
        .iter()
        .find(|conversation| conversation.parent_id.as_deref() == Some(&h.conversation_id))
        .expect("child conversation");
    assert_eq!(child.title, "Inspect workspace");
    assert_eq!(
        child.max_steps, 0,
        "an unlimited parent should leave the child unlimited"
    );
    let child_history = messages::list_for_conversation(&h.db.pool, &child.id)
        .await
        .unwrap();
    let child_text = child_history
        .iter()
        .filter(|message| message.message.role == "assistant")
        .flat_map(|message| message.parts.iter())
        .filter_map(|part| {
            part.payload()
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect::<Vec<_>>()
        .join("");
    assert!(child_text.contains("Subagent report"));

    let parent_history = h.history().await;
    let linked = parent_history.iter().any(|message| {
        message.parts.iter().any(|part| {
            let payload = part.payload();
            payload.get("subagentSessionId").and_then(Value::as_str) == Some(child.id.as_str())
                && payload.get("subagentState").and_then(Value::as_str) == Some("completed")
        })
    });
    assert!(
        linked,
        "the parent tool call does not link to the completed child"
    );

    let requests = h.provider.requests();
    assert!(requests.len() >= 3);
    let child_request = requests
        .iter()
        .find(|request| {
            request["messages"]
                .to_string()
                .contains("You are a subagent spawned")
        })
        .expect("child request");
    let child_tools = child_request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect::<Vec<_>>();
    assert!(!child_tools.contains(&"subagent"));
}

/// Queueing is unit-tested directly in `agent::tests`. This covers the wiring:
/// a completion must persist its report while the parent is mid-turn, and the
/// queued wake must only start after that turn releases its slot.
#[tokio::test]
async fn subagent_report_is_persisted_while_the_parent_is_busy() {
    // `ask` blocks the parent's tool call on an approval prompt, so "busy" is a
    // real state rather than a timing race.
    let h = Harness::new("mock-subagent-busy", Some("ask"), 0).await;
    let mut receiver = h.engine.subscribe();
    h.engine
        .send_message(&h.conversation_id, "work while child runs")
        .await
        .unwrap();

    let approval = loop {
        let event = tokio::time::timeout(Duration::from_secs(20), receiver.recv())
            .await
            .expect("the parent tool never asked for approval")
            .expect("event channel");
        if let CoreEvent::Approval {
            conversation_id,
            call_id,
            ..
        } = &event
        {
            if conversation_id == &h.conversation_id {
                break call_id.clone();
            }
        }
    };

    let (child_id, _) = h
        .engine
        .launch_subagent(
            &h.conversation_id,
            "Busy parent check",
            "Report while the parent is busy",
            None,
            None,
            "",
        )
        .await
        .unwrap();
    wait_for_child_assistants(&h, &child_id, 1).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let report = loop {
        let parent = h.history().await;
        let found = parent.iter().find(|message| {
            message.message.role == "user"
                && message.parts.iter().any(|part| {
                    part.payload()["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("<subagent state="))
                })
        });
        if let Some(message) = found {
            break message.clone();
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the subagent report was never persisted while the parent was busy");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let text = report
        .parts
        .iter()
        .filter_map(|part| part.payload()["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("");
    assert!(
        text.contains("Subagent report"),
        "unexpected report: {text}"
    );
    assert!(
        h.engine.in_flight(&h.conversation_id),
        "the queued wake must not start while the parent turn is blocked"
    );

    h.engine.respond_approval(
        &approval,
        ApprovalAnswer {
            decision: ApprovalDecision::Once,
            feedback: None,
        },
    );

    // The parent's own turn continues and already sees the persisted report, so
    // what matters is that the wake ran as a separate turn afterwards.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let history = h.history().await;
        let report_index = history
            .iter()
            .position(|message| {
                message.message.role == "user"
                    && message.message.status == "synthetic"
                    && message.parts.iter().any(|part| {
                        part.payload()["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("<subagent state="))
                    })
            })
            .expect("report message");
        let later_assistant = history[report_index + 1..]
            .iter()
            .any(|message| message.message.role == "assistant");
        if later_assistant && !h.engine.in_flight(&h.conversation_id) {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the queued subagent wake never produced a turn after the report");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let child = conversations::get(&h.db.pool, &child_id).await.unwrap();
    assert_eq!(child.parent_id.as_deref(), Some(h.conversation_id.as_str()));
}

#[tokio::test]
async fn subagent_inherits_an_explicit_parent_step_limit() {
    let h = Harness::new("mock-text", None, 0).await;
    conversations::set_max_steps(&h.db.pool, &h.conversation_id, 7)
        .await
        .unwrap();
    let (child_id, _) = h
        .engine
        .launch_subagent(
            &h.conversation_id,
            "Limit check",
            "Check the inherited step budget",
            None,
            None,
            "",
        )
        .await
        .unwrap();
    let child = conversations::get(&h.db.pool, &child_id).await.unwrap();
    assert_eq!(child.max_steps, 7);
    wait_for_child_assistants(&h, &child_id, 1).await;
}

#[tokio::test]
async fn subagent_follow_up_uses_session_id() {
    let h = Harness::new("mock-subagent", None, 0).await;
    let (child_id, content) = h
        .engine
        .launch_subagent(
            &h.conversation_id,
            "Inspect workspace",
            "Initial task",
            None,
            None,
            "",
        )
        .await
        .unwrap();
    assert!(content.contains("running in the background"));
    wait_for_child_assistants(&h, &child_id, 1).await;

    let (same_id, content) = h
        .engine
        .launch_subagent(
            &h.conversation_id,
            "Inspect workspace",
            "Follow-up: check again",
            Some(&child_id),
            None,
            "",
        )
        .await
        .unwrap();
    assert_eq!(same_id, child_id);
    assert!(content.contains("Follow-up sent"));
    wait_for_child_assistants(&h, &child_id, 2).await;
}

async fn wait_for_child_assistants(h: &Harness, child_id: &str, expected: usize) {
    for _ in 0..200 {
        let history = messages::list_for_conversation(&h.db.pool, child_id)
            .await
            .unwrap();
        let count = history
            .iter()
            .filter(|message| message.message.role == "assistant")
            .count();
        if count >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("subagent did not produce {expected} assistant messages");
}

#[tokio::test]
async fn auto_approve_bypasses_an_ask_policy() {
    let h = Harness::new("mock-tool", Some("ask"), 0).await;
    h.engine.set_auto_approve(&h.conversation_id, true);
    let events = h
        .send_and_wait("use echo", ApprovalDecision::Once, None, "ari")
        .await;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, CoreEvent::Approval { .. }))
    );
    assert!(h.assistant_text().await.contains("Tool turn complete."));
}

#[tokio::test]
async fn openai_tool_call_round_trips_thought_signature_through_db() {
    use axum::{Router, extract::State, response::IntoResponse, routing::post};
    use std::sync::Mutex;

    let seen_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route(
            "/chat/completions",
            post(
                |State(seen): State<Arc<Mutex<Vec<Value>>>>,
                 axum::Json(body): axum::Json<Value>| async move {
                    let turn = {
                        let mut guard = seen.lock().unwrap();
                        guard.push(body.clone());
                        guard.len()
                    };
                    let payload = if turn == 1 {
                        json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "tool_calls": [{
                                        "id": "call_sig_1",
                                        "type": "function",
                                        "function": {
                                            "name": "bash",
                                            "arguments": "{\"command\":\"echo ok\"}"
                                        },
                                        "extra_content": {
                                            "google": { "thought_signature": "sig-gemini-1" }
                                        }
                                    }]
                                },
                                "finish_reason": "tool_calls"
                            }]
                        })
                    } else {
                        let missing = body["messages"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|m| m.get("tool_calls").and_then(Value::as_array))
                            .flatten()
                            .any(|tc| {
                                tc["extra_content"]["google"]["thought_signature"] != "sig-gemini-1"
                            });
                        if missing {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                axum::Json(
                                    json!({"error": {"message": "missing thought_signature"}}),
                                ),
                            )
                                .into_response();
                        }
                        json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "Signature verified."
                                },
                                "finish_reason": "stop"
                            }]
                        })
                    };
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        axum::Json(payload),
                    )
                        .into_response()
                },
            ),
        )
        .with_state(seen_bodies.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let db = Db::open_memory().await.unwrap();
    let secrets = Arc::new(MemoryStore::default());
    let mcp = Arc::new(McpManager::new(db.clone(), secrets.clone()));
    let tmp = tempfile::tempdir().unwrap();
    let engine = ChatEngine::new(
        db.clone(),
        secrets.clone(),
        mcp,
        tmp.path().join("tool-output"),
        tmp.path().join("attachments"),
    );
    let provider = providers::create(
        &db.pool,
        "AI Studio",
        "openai_compat",
        &format!("http://{addr}"),
        "gemini-hydrogen",
        None,
        128_000,
        4096,
    )
    .await
    .unwrap();
    providers::set_api_key_ref(&db.pool, &provider.id, Some(&provider.id))
        .await
        .unwrap();
    secrets.set(&provider.id, "test-key").await.unwrap();

    let conv = conversations::create(
        &db.pool,
        "Thought sig",
        Some(&provider.id),
        Some("gemini-hydrogen"),
    )
    .await
    .unwrap();
    conversations::set_workspace(&db.pool, &conv.id, Some(&tmp.path().to_string_lossy()))
        .await
        .unwrap();
    engine.set_auto_approve(&conv.id, true);

    let mut rx = engine.subscribe();
    engine.send_message(&conv.id, "run echo").await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(CoreEvent::Status {
                conversation_id,
                status: TurnStatus::Idle,
                ..
            })) if conversation_id == conv.id => break,
            Ok(Ok(_)) => continue,
            other => panic!("unexpected event waiting for idle: {other:?}"),
        }
    }

    let history = messages::list_for_conversation(&db.pool, &conv.id)
        .await
        .unwrap();
    let text: String = history
        .iter()
        .filter(|m| m.message.role == "assistant")
        .flat_map(|m| m.parts.iter())
        .filter(|p| p.kind == "text")
        .filter_map(|p| {
            p.payload()
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    assert!(text.contains("Signature verified."), "got: {text}");
    assert_eq!(seen_bodies.lock().unwrap().len(), 2);
    server_handle.abort();
}
