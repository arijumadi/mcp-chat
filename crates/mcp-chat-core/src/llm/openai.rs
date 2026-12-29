use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::llm::provider::{
    ChatRequest, ChatRole, ContentBlock, Delta, DeltaStream, FinishReason, Provider, http_client,
    openai_url, parse_finish_reason, response_error,
};
use crate::llm::sse::{SseEvent, SseParser};
use crate::models::Usage;
use crate::{CoreError, Result};

pub struct OpenAiProvider;

#[async_trait]
impl Provider for OpenAiProvider {
    async fn stream(&self, req: ChatRequest, cancel: CancellationToken) -> Result<DeltaStream> {
        let client = http_client()?;
        let url = openai_url(&req.base_url);
        let body = build_body(&req)?;
        let mut builder = client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
        if let Some(key) = req.api_key.as_deref() {
            builder = builder.bearer_auth(key);
        }
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(CoreError::Cancelled),
            response = builder.json(&body).send() => response?,
        };
        if !response.status().is_success() {
            return Err(response_error(response).await);
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        if content_type.contains("application/json") {
            let body = response.text().await?;
            return json_fallback(&body);
        }

        let stream = response.bytes_stream();
        let state = OpenAiState {
            stream: Box::pin(stream),
            parser: SseParser::new(),
            pending: VecDeque::new(),
            tools: HashMap::new(),
            started: HashSet::new(),
            finished: false,
            usage_emitted: false,
        };
        let stream = futures::stream::unfold(state, |mut state| async move {
            let item = next_item(&mut state).await?;
            Some((item, state))
        });
        Ok(Box::pin(stream))
    }
}

struct OpenAiState {
    stream: Pin<Box<dyn Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send>>,
    parser: SseParser,
    pending: VecDeque<Result<Delta>>,
    tools: HashMap<usize, (String, String, Option<Value>)>,
    started: HashSet<usize>,
    finished: bool,
    usage_emitted: bool,
}

async fn next_item(state: &mut OpenAiState) -> Option<Result<Delta>> {
    loop {
        if let Some(item) = state.pending.pop_front() {
            return Some(item);
        }
        if state.finished {
            return None;
        }
        match state.stream.next().await {
            Some(Ok(bytes)) => {
                for event in state.parser.push(&bytes) {
                    handle_event(state, event);
                }
            }
            Some(Err(err)) => {
                state.finished = true;
                return Some(Err(CoreError::Http(err)));
            }
            None => {
                if let Some(event) = state.parser.finish() {
                    handle_event(state, event);
                }
                state.finished = true;
                if state.pending.is_empty() {
                    return Some(Ok(Delta::Done(FinishReason::Unknown(
                        "end_of_stream".into(),
                    ))));
                }
            }
        }
    }
}

fn handle_event(state: &mut OpenAiState, event: SseEvent) {
    let data = event.data.trim();
    if data.is_empty() {
        return;
    }
    if data == "[DONE]" {
        if state.pending.is_empty() {
            state
                .pending
                .push_back(Ok(Delta::Done(FinishReason::Unknown(
                    "done_without_finish_reason".into(),
                ))));
        }
        return;
    }
    let value: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(_) => {
            state.pending.push_back(Err(CoreError::message(
                "The provider sent a malformed streaming chunk.",
            )));
            return;
        }
    };
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("The provider returned an error.");
        let err = if crate::error::is_context_overflow_message(message) {
            CoreError::ContextOverflow
        } else {
            CoreError::message(message.to_owned())
        };
        state.pending.push_back(Err(err));
        state.finished = true;
        return;
    }

    if let Some(usage) = value.get("usage").and_then(Usage::from_json) {
        if !state.usage_emitted && (usage.prompt_tokens > 0 || usage.completion_tokens > 0) {
            state.usage_emitted = true;
            state.pending.push_back(Ok(Delta::Usage(usage)));
        }
    }

    let Some(choice) = value.get("choices").and_then(|c| c.get(0)) else {
        return;
    };
    if let Some(delta) = choice.get("delta") {
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            if !text.is_empty() {
                state.pending.push_back(Ok(Delta::Text(text.to_owned())));
            }
        }
        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
        {
            if !reasoning.is_empty() {
                state
                    .pending
                    .push_back(Ok(Delta::Reasoning(reasoning.to_owned())));
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                handle_tool_delta(state, call);
            }
        }
    }
    if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
        if !state.finished {
            for index in state.started.iter() {
                if let Some((id, _, extra_content)) = state.tools.get(index) {
                    state.pending.push_back(Ok(Delta::ToolCallEnd {
                        index: *index,
                        id: id.clone(),
                        extra_content: extra_content.clone(),
                    }));
                }
            }
            state
                .pending
                .push_back(Ok(Delta::Done(parse_finish_reason(reason))));
            state.finished = true;
        }
    }
}

fn handle_tool_delta(state: &mut OpenAiState, call: &Value) {
    let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let id = call
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .or_else(|| state.tools.get(&index).map(|(id, _, _)| id.clone()))
        .unwrap_or_else(|| format!("call_{index}"));
    let name = call
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| state.tools.get(&index).map(|(_, name, _)| name.clone()));
    let extra_content = call.get("extra_content").filter(|v| !v.is_null()).cloned();

    let Some(name) = name else {
        return;
    };
    if !state.started.contains(&index) {
        state.started.insert(index);
        state
            .tools
            .insert(index, (id.clone(), name.clone(), extra_content.clone()));
        state.pending.push_back(Ok(Delta::ToolCallStart {
            index,
            id: id.clone(),
            name,
            extra_content,
        }));
    } else if let Some(extra) = extra_content {
        if let Some((_, _, stored)) = state.tools.get_mut(&index) {
            *stored = Some(extra);
        }
    }
    if let Some(fragment) = call
        .get("function")
        .and_then(|f| f.get("arguments"))
        .and_then(Value::as_str)
    {
        if !fragment.is_empty() {
            state.pending.push_back(Ok(Delta::ToolCallArgs {
                index,
                id,
                fragment: fragment.to_owned(),
            }));
        }
    }
}

fn json_fallback(body: &str) -> Result<DeltaStream> {
    let value: Value = serde_json::from_str(body)?;
    let mut deltas = Vec::new();
    if let Some(usage) = value.get("usage").and_then(Usage::from_json) {
        deltas.push(Ok(Delta::Usage(usage)));
    }
    let choice = value
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| CoreError::message("The provider returned no choices."))?;
    if let Some(message) = choice.get("message") {
        if let Some(text) = message.get("content").and_then(Value::as_str) {
            deltas.push(Ok(Delta::Text(text.to_owned())));
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for (index, call) in calls.iter().enumerate() {
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("call_0")
                    .to_owned();
                let name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                let extra_content = call.get("extra_content").filter(|v| !v.is_null()).cloned();
                deltas.push(Ok(Delta::ToolCallStart {
                    index,
                    id: id.clone(),
                    name,
                    extra_content: extra_content.clone(),
                }));
                let args = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                deltas.push(Ok(Delta::ToolCallArgs {
                    index,
                    id: id.clone(),
                    fragment: args.to_owned(),
                }));
                deltas.push(Ok(Delta::ToolCallEnd {
                    index,
                    id,
                    extra_content,
                }));
            }
        }
    }
    let reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop");
    deltas.push(Ok(Delta::Done(parse_finish_reason(reason))));
    Ok(Box::pin(futures::stream::iter(deltas)))
}

fn is_google_gemini_endpoint(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    parsed.host_str().is_some_and(|host| {
        let lower = host.to_ascii_lowercase();
        lower == "googleapis.com" || lower.ends_with(".googleapis.com")
    })
}

fn build_body(req: &ChatRequest) -> Result<Value> {
    let gemini_endpoint = is_google_gemini_endpoint(&req.base_url);
    let deepseek = crate::llm::provider::is_deepseek_openai(req.kind, &req.base_url, &req.model);
    let mut messages: Vec<Value> = Vec::new();
    if let Some(system) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": system}));
    }
    for message in &req.messages {
        match message.role {
            ChatRole::System => {
                messages.push(json!({"role": "system", "content": message.text_content()}));
            }
            ChatRole::User => {
                let has_image = message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Image { .. }));
                if has_image {
                    let content: Vec<Value> = message
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) if !text.is_empty() => {
                                Some(json!({"type": "text", "text": text}))
                            }
                            ContentBlock::Image { media_type, data } => Some(json!({
                                "type": "image_url",
                                "image_url": {
                                    "url": format!("data:{media_type};base64,{data}"),
                                }
                            })),
                            _ => None,
                        })
                        .collect();
                    messages.push(json!({"role": "user", "content": content}));
                } else {
                    messages.push(json!({"role": "user", "content": message.text_content()}));
                }
            }
            ChatRole::Assistant => {
                let text = message.text_content();
                let calls = message.tool_calls();
                let reasoning = message.reasoning_content();
                if text.is_empty() && calls.is_empty() {
                    continue;
                }
                let mut object = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { Value::String(text) },
                });
                if deepseek && !reasoning.is_empty() {
                    object["reasoning_content"] = json!(reasoning);
                }
                if !calls.is_empty() {
                    object["tool_calls"] = Value::Array(
                        calls
                            .into_iter()
                            .map(|(id, name, arguments, extra_content)| {
                                let mut item = json!({
                                    "id": id,
                                    "type": "function",
                                    "function": {
                                        "name": name,
                                        "arguments": serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".into()),
                                    }
                                });
                                let extra = extra_content.filter(|v| !v.is_null()).or_else(|| {
                                    gemini_endpoint.then(|| {
                                        json!({
                                            "google": {
                                                "thought_signature": "skip_thought_signature_validator"
                                            }
                                        })
                                    })
                                });
                                if let Some(extra) = extra {
                                    item["extra_content"] = extra;
                                }
                                item
                            })
                            .collect(),
                    );
                }
                messages.push(object);
            }
            ChatRole::Tool => {
                for block in &message.content {
                    if let ContentBlock::ToolResult {
                        call_id,
                        content,
                        is_error,
                        ..
                    } = block
                    {
                        let text = if *is_error {
                            format!("Error: {content}")
                        } else {
                            content.clone()
                        };
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": call_id,
                            "content": text,
                        }));
                    }
                }
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
        "max_tokens": req.max_tokens.max(1),
    });
    if let Some(temperature) = req.temperature {
        body["temperature"] = json!(temperature);
    }
    if let Some(effort) = req
        .reasoning_effort
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        body["reasoning_effort"] = json!(effort);
    }
    if !req.tools.is_empty() {
        body["tools"] = Value::Array(
            req.tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                        }
                    })
                })
                .collect(),
        );
        body["tool_choice"] = json!(match req.tool_choice {
            crate::llm::provider::ToolChoice::Auto => "auto",
            crate::llm::provider::ToolChoice::None => "none",
        });
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{ChatMessage, ChatRequest, ChatRole, ContentBlock, ToolChoice};
    use crate::models::ProviderKind;

    #[test]
    fn users_with_images_send_openai_content_parts() {
        let request = ChatRequest {
            kind: ProviderKind::OpenaiCompat,
            base_url: "https://example.invalid".into(),
            api_key: None,
            model: "vision-model".into(),
            system: None,
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: vec![
                    ContentBlock::Text("What is this?".into()),
                    ContentBlock::Image {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                ],
            }],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_body(&request).unwrap();
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn reasoning_effort_is_sent_when_selected() {
        let request = ChatRequest {
            kind: ProviderKind::OpenaiCompat,
            base_url: "https://example.invalid".into(),
            api_key: None,
            model: "reasoning-model".into(),
            system: None,
            messages: vec![ChatMessage::text(ChatRole::User, "Think")],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            reasoning_effort: Some("high".into()),
        };
        let body = build_body(&request).unwrap();
        assert_eq!(body["reasoning_effort"], "high");
    }

    fn empty_state() -> OpenAiState {
        OpenAiState {
            stream: Box::pin(futures::stream::empty()),
            parser: SseParser::new(),
            pending: VecDeque::new(),
            tools: HashMap::new(),
            started: HashSet::new(),
            finished: false,
            usage_emitted: false,
        }
    }

    #[test]
    fn streaming_tool_calls_capture_extra_content_and_build_body_echoes_it() {
        let mut state = empty_state();
        let sig = json!({"google": {"thought_signature": "sig-abc-123"}});

        handle_event(
            &mut state,
            SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "bash", "arguments": "{\"command\":\"ls\"}" },
                                "extra_content": sig
                            }]
                        }
                    }]
                })
                .to_string(),
            },
        );
        handle_event(
            &mut state,
            SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {},
                        "finish_reason": "tool_calls"
                    }]
                })
                .to_string(),
            },
        );

        let deltas: Vec<_> = state.pending.into_iter().map(|r| r.unwrap()).collect();
        let start_extra = deltas.iter().find_map(|d| match d {
            Delta::ToolCallStart { extra_content, .. } => extra_content.clone(),
            _ => None,
        });
        assert_eq!(start_extra, Some(sig.clone()));

        let request = ChatRequest {
            kind: ProviderKind::OpenaiCompat,
            base_url: "https://example.invalid".into(),
            api_key: None,
            model: "gemini-hydrogen".into(),
            system: None,
            messages: vec![ChatMessage {
                role: ChatRole::Assistant,
                content: vec![ContentBlock::ToolCall {
                    id: "call_1".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"}),
                    extra_content: start_extra,
                }],
            }],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            reasoning_effort: None,
        };
        let body = build_body(&request).unwrap();
        assert_eq!(body["messages"][0]["tool_calls"][0]["extra_content"], sig);
    }

    #[test]
    fn streaming_tool_calls_capture_trailing_extra_content_on_end() {
        let mut state = empty_state();
        let sig = json!({"google": {"thought_signature": "sig-trailing"}});

        handle_event(
            &mut state,
            SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_1",
                                "type": "function",
                                "function": { "name": "bash", "arguments": "" }
                            }]
                        }
                    }]
                })
                .to_string(),
            },
        );
        handle_event(
            &mut state,
            SseEvent {
                event: None,
                data: json!({
                    "choices": [{
                        "delta": {
                            "tool_calls": [{
                                "index": 0,
                                "function": { "arguments": "{}" },
                                "extra_content": sig
                            }]
                        },
                        "finish_reason": "tool_calls"
                    }]
                })
                .to_string(),
            },
        );

        let deltas: Vec<_> = state.pending.into_iter().map(|r| r.unwrap()).collect();
        let end_extra = deltas.iter().find_map(|d| match d {
            Delta::ToolCallEnd { extra_content, .. } => extra_content.clone(),
            _ => None,
        });
        assert_eq!(end_extra, Some(sig));
    }

    #[test]
    fn json_fallback_preserves_extra_content() {
        let sig = json!({"google": {"thought_signature": "sig-json"}});
        let payload = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "bash", "arguments": "{}" },
                        "extra_content": sig
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })
        .to_string();
        let deltas: Vec<_> =
            futures::executor::block_on(json_fallback(&payload).unwrap().collect());
        let start_extra = deltas.into_iter().find_map(|r| match r.unwrap() {
            Delta::ToolCallStart { extra_content, .. } => extra_content,
            _ => None,
        });
        assert_eq!(start_extra, Some(sig));
    }

    #[test]
    fn gemini_endpoint_fills_skip_thought_signature_validator_for_legacy_tool_calls() {
        let make_request = |base_url: &str| ChatRequest {
            kind: ProviderKind::OpenaiCompat,
            base_url: base_url.into(),
            api_key: None,
            model: "gemini-4-hydrogen".into(),
            system: None,
            messages: vec![ChatMessage {
                role: ChatRole::Assistant,
                content: vec![ContentBlock::ToolCall {
                    id: "call_legacy".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"}),
                    extra_content: None,
                }],
            }],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            reasoning_effort: None,
        };

        let gemini = build_body(&make_request(
            "https://generativelanguage.googleapis.com/v1beta/openai",
        ))
        .unwrap();
        assert_eq!(
            gemini["messages"][0]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "skip_thought_signature_validator"
        );

        let generic = build_body(&make_request("https://api.openai.com/v1")).unwrap();
        assert!(
            generic["messages"][0]["tool_calls"][0]
                .get("extra_content")
                .is_none()
        );
        assert_eq!(generic["stream_options"]["include_usage"], true);
    }

    #[test]
    fn replays_reasoning_content_only_for_deepseek_and_skips_reasoning_only_messages() {
        let make_request = |base_url: &str, model: &str| ChatRequest {
            kind: ProviderKind::OpenaiCompat,
            base_url: base_url.into(),
            api_key: None,
            model: model.into(),
            system: None,
            messages: vec![
                ChatMessage::text(ChatRole::User, "first"),
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![ContentBlock::Reasoning("dropped orphan".into())],
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning("step one reasoning".into()),
                        ContentBlock::ToolCall {
                            id: "call_1".into(),
                            name: "bash".into(),
                            arguments: json!({"command": "ls"}),
                            extra_content: None,
                        },
                    ],
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: vec![ContentBlock::ToolResult {
                        call_id: "call_1".into(),
                        name: "bash".into(),
                        content: "ok".into(),
                        is_error: false,
                    }],
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: vec![
                        ContentBlock::Reasoning("final reasoning".into()),
                        ContentBlock::Text("done".into()),
                    ],
                },
                ChatMessage::text(ChatRole::User, "follow-up"),
            ],
            tools: Vec::new(),
            tool_choice: ToolChoice::Auto,
            max_tokens: 1024,
            temperature: None,
            reasoning_effort: None,
        };

        // DeepSeek model on Vercel gateway keeps reasoning across turns and skips orphan reasoning-only msg.
        let deepseek_body = build_body(&make_request(
            "https://ai-gateway.vercel.sh/v1",
            "deepseek/deepseek-v4.1-flash-1214",
        ))
        .unwrap();
        let msgs = deepseek_body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 5);
        assert_eq!(msgs[1]["reasoning_content"], "step one reasoning");
        assert_eq!(msgs[3]["reasoning_content"], "final reasoning");

        // Official DeepSeek endpoint matches by host even with custom model alias.
        let host_body =
            build_body(&make_request("https://api.deepseek.com/v1", "custom-alias")).unwrap();
        assert_eq!(
            host_body["messages"][1]["reasoning_content"],
            "step one reasoning"
        );

        // Non-DeepSeek models omit reasoning_content and still skip orphan reasoning-only msg.
        let other_body = build_body(&make_request("https://api.openai.com/v1", "gpt-5")).unwrap();
        let other_msgs = other_body["messages"].as_array().unwrap();
        assert_eq!(other_msgs.len(), 5);
        assert!(other_msgs[1].get("reasoning_content").is_none());
        assert!(other_msgs[3].get("reasoning_content").is_none());
    }
}
