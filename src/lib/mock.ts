import type {
  ConnectionReport,
  Conversation,
  CoreEvent,
  ExportResult,
  MessageContext,
  MessageWithParts,
  Part,
  ProviderView,
  ServerView,
  SkillView,
  ToolInfo,
  UpdateInfo,
} from "./types";
import type { MockBridge } from "./ipc";

const now = () => Date.now();
const uid = () => Math.random().toString(36).slice(2, 10);

const TOOL: ToolInfo = {
  name: "echo",
  description: "Echo text back",
  inputSchema: {
    type: "object",
    properties: { text: { type: "string" } },
    required: ["text"],
  },
};

export function installMock(): void {
  if (!new URLSearchParams(location.search).has("mock")) return;
  if (window.__MCP_CHAT_MOCK__) return;

  const empty = new URLSearchParams(location.search).get("mock") === "empty";
  const conversations: Conversation[] = [];
  const messages = new Map<string, MessageWithParts[]>();
  const subscribers = new Set<(event: CoreEvent) => void>();
  const generating = new Set<string>();
  const approvalWaiters = new Map<string, (decision: string) => void>();
  const inputWaiters = new Map<string, (answer: { responses: unknown; cancelled: boolean }) => void>();
  const autoApprove = new Set<string>();
  const settingsStore: Record<string, string> = {
    theme: localStorage.getItem("theme") ?? "system",
    "compaction.keep_tokens": "15000",
    "compaction.buffer": "0",
    // Reading comfort settings survive a reload, as they do in the real app.
    ...JSON.parse(localStorage.getItem("mock-ui-settings") ?? "{}"),
  };
  let providers: ProviderView[] = [
    {
      id: "provider-mock",
      name: "Mock provider",
      kind: "openai_compat",
      baseUrl: "http://127.0.0.1:8788/v1",
      model: "mock-text",
      apiKeyRef: "provider-mock",
      contextWindow: 128000,
      maxOutputTokens: 8192,
      createdAt: now(),
      updatedAt: now(),
      hasKey: true,
      keyHint: "tes••••key",
      models: ["mock-text", "mock-tool", "mock-parallel"],
    },
  ];
  const servers: ServerView[] = [
    {
      id: "server-mock",
      name: "Mock MCP",
      slug: "mock",
      url: "http://127.0.0.1:8787/mcp",
      transport: "streamable_http",
      command: "",
      argsJson: "[]",
      envJson: "{}",
      cwd: "",
      authKind: "none",
      headersJson: "{}",
      enabled: true,
      policy: "ask",
      protocolVersion: "2026-07-28",
      createdAt: now(),
      lastStatus: "connected",
      lastError: null,
      lastCheckedAt: now(),
      serverInfoJson: JSON.stringify({ name: "mock-modern", version: "1.0.0" }),
      capabilitiesJson: JSON.stringify({ tools: {} }),
      toolsJson: JSON.stringify([TOOL]),
      toolsCachedAt: now(),
      oauthIssuer: null,
      oauthClientId: null,
      negotiatedAt: now(),
      hasBearer: false,
      hasApiKey: false,
      hasOAuthToken: false,
      toolCount: 1,
    },
  ];
  const skills: SkillView[] = [
    {
      name: "excalidraw",
      description: "Create hand-drawn Excalidraw JSON diagrams.",
      path: "/home/you/.config/mcp-chat/skills/excalidraw/SKILL.md",
      source: "global",
      enabled: true,
    },
    {
      name: "spreadsheet",
      description: "Probe, read, compare, and safely edit Excel workbooks.",
      path: "/home/you/.config/mcp-chat/skills/spreadsheet/SKILL.md",
      source: "global",
      enabled: true,
    },
    {
      name: "manage-skill",
      description: "Create, update, validate, and organize global Jarvis skills.",
      path: "/home/you/.config/mcp-chat/skills/manage-skill/SKILL.md",
      source: "global",
      enabled: true,
    },
  ];
  const disabledSkills = new Set<string>(JSON.parse(settingsStore["skills.disabled"] ?? "[]"));

  function emit(event: CoreEvent) {
    for (const subscriber of subscribers) subscriber(event);
  }

  function addMessage(conversationId: string, message: MessageWithParts) {
    const list = messages.get(conversationId) ?? [];
    list.push(message);
    messages.set(conversationId, list);
  }

  function textPart(messageId: string, text: string): Part {
    return {
      id: uid(),
      messageId,
      idx: 0,
      kind: "text",
      payloadJson: JSON.stringify({ text }),
    };
  }

  function plainText(parts: Part[]): string {
    return parts
      .filter((part) => part.kind === "text")
      .map((part) => {
        try {
          return String((JSON.parse(part.payloadJson) as { text?: unknown }).text ?? "");
        } catch {
          return "";
        }
      })
      .join("");
  }

  if (!empty) {
    const seeded: Conversation = {
      id: "demo",
      title: "Welcome to Jarvis",
      createdAt: now() - 1000 * 60 * 8,
      updatedAt: now() - 1000 * 60 * 8,
      providerId: "provider-mock",
      model: "mock-text",
      reasoningEffort: "default",
      workspaceRoot: "/home/you/project",
      systemPrompt: null,
      archived: false,
      pinned: false,
      maxSteps: 25,
      toolMode: "lazy",
      serversConfigured: false,
    };
    conversations.push(seeded);
    const assistantId = "demo-assistant";
    messages.set("demo", [
      {
        id: "demo-user",
        conversationId: "demo",
        role: "user",
        createdAt: now() - 1000 * 60 * 7,
        status: "completed",
        error: null,
        parts: [textPart("demo-user", "What can you do with MCP tools?")],
      },
      {
        id: assistantId,
        conversationId: "demo",
        role: "assistant",
        createdAt: now() - 1000 * 60 * 6,
        status: "completed",
        error: null,
        parts: [
          {
            id: "demo-thought",
            messageId: assistantId,
            idx: 0,
            kind: "reasoning",
            payloadJson: JSON.stringify({
              text: "The user wants to know what MCP tools can do. I should demonstrate one read-only call, then show how a file change is summarized.",
            }),
          },
          textPart(
            assistantId,
            "I can call tools exposed by remote MCP servers. Let me show you with the echo tool.",
          ),
          {
            id: "demo-tool",
            messageId: assistantId,
            idx: 1,
            kind: "tool_call",
            payloadJson: JSON.stringify({
              callId: "call_demo",
              name: "echo",
              server: "Mock MCP",
              args: { text: "hello from MCP" },
              state: "completed",
              startedAt: now() - 1000 * 60 * 6,
              endedAt: now() - 1000 * 60 * 6 + 340,
              executed: true,
              approval: "allowed",
              resultPreview: "echo: hello from MCP",
              truncated: false,
            }),
          },
          {
            id: "demo-edit",
            messageId: assistantId,
            idx: 2,
            kind: "tool_call",
            payloadJson: JSON.stringify({
              callId: "call_demo_edit",
              name: "edit",
              server: "mcp-chat",
              args: {
                filePath: "src/app.ts",
                oldString: "const greeting = \"hello\";",
                newString: "const greeting = \"hello, MCP\";\nconst tools = 1;",
              },
              state: "completed",
              startedAt: now() - 1000 * 60 * 6 + 400,
              endedAt: now() - 1000 * 60 * 6 + 520,
              executed: true,
              approval: "allowed",
              resultPreview: "Edited src/app.ts: replaced 1 occurrence(s).",
              truncated: false,
              diff: [
                "--- a/src/app.ts",
                "+++ b/src/app.ts",
                "@@ -1,4 +1,5 @@",
                " import { run } from \"./run\";",
                "-const greeting = \"hello\";",
                "+const greeting = \"hello, MCP\";",
                "+const tools = 1;",
                " run(greeting);",
                "",
              ].join("\n"),
            }),
          },
          {
            id: "demo-write",
            messageId: assistantId,
            idx: 3,
            kind: "tool_call",
            payloadJson: JSON.stringify({
              callId: "call_demo_write",
              name: "write",
              server: "mcp-chat",
              args: { filePath: "docs/notes.md", content: "# Notes\n\nWritten by the write tool.\n" },
              state: "completed",
              startedAt: now() - 1000 * 60 * 6 + 540,
              endedAt: now() - 1000 * 60 * 6 + 600,
              executed: true,
              approval: "allowed",
              resultPreview: "Wrote docs/notes.md (36 bytes).",
              truncated: false,
              diff: [
                "--- a/docs/notes.md",
                "+++ b/docs/notes.md",
                "@@ -0,0 +1,3 @@",
                "+# Notes",
                "+",
                "+Written by the write tool.",
                "",
              ].join("\n"),
            }),
          },
          {
            id: "demo-patch",
            messageId: assistantId,
            idx: 4,
            kind: "tool_call",
            payloadJson: JSON.stringify({
              callId: "call_demo_patch",
              name: "apply_patch",
              server: "mcp-chat",
              args: {
                patchText: [
                  "*** Begin Patch",
                  "*** Update File: src/util.ts",
                  "@@",
                  " export function add(a: number, b: number) {",
                  "-  return a + b;",
                  "+  return a + b + 0;",
                  " }",
                  "*** Add File: src/index.ts",
                  "+export * from \"./util\";",
                  "*** End Patch",
                ].join("\n"),
              },
              state: "completed",
              startedAt: now() - 1000 * 60 * 6 + 620,
              endedAt: now() - 1000 * 60 * 6 + 780,
              executed: true,
              approval: "allowed",
              resultPreview: "Applied patch (2 file(s)).\nM src/util.ts (+1/-1)\nA src/index.ts (+1)",
              truncated: false,
              diff: [
                "--- a/src/util.ts",
                "+++ b/src/util.ts",
                "@@ -1,3 +1,3 @@",
                " export function add(a: number, b: number) {",
                "-  return a + b;",
                "+  return a + b + 0;",
                " }",
                "--- a/src/index.ts",
                "+++ b/src/index.ts",
                "@@ -0,0 +1 @@",
                "+export * from \"./util\";",
                "",
              ].join("\n"),
            }),
          },
        ],
      },
      {
        id: "demo-final",
        conversationId: "demo",
        role: "assistant",
        createdAt: now() - 1000 * 60 * 5,
        status: "completed",
        error: null,
        parts: [
          textPart(
            "demo-final",
            "The tool returned `echo: hello from MCP`. Thoughts and tool calls appear above as compact rows — click a row to inspect its arguments, result and file changes.",
          ),
        ],
      },
    ]);
  }

  const bridge: MockBridge = {
    async invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
      const value = await handle(command, args);
      return value as T;
    },
    subscribe(handler) {
      subscribers.add(handler);
      return () => subscribers.delete(handler);
    },
  };

  async function handle(command: string, args: Record<string, unknown>): Promise<unknown> {
    switch (command) {
      case "app_info":
        return {
          name: "Jarvis",
          version: "0.1.0-mock",
          dataDir: "/home/you/.local/share/com.mcpchat.app",
          workspaceDir: "/home/you/project",
          platform: "linux",
          autoUpdate: false,
        };
      case "check_for_update":
        return {
          currentVersion: "0.1.0-mock",
          latestVersion: "0.1.0-mock",
          available: false,
          name: null,
          notes: null,
          url: "",
          publishedAt: null,
        } satisfies UpdateInfo;
      case "list_settings":
        return { ...settingsStore };
      case "set_setting":
        settingsStore[String(args.key)] = String(args.value);
        if (args.key === "theme") localStorage.setItem("theme", String(args.value));
        if (String(args.key).startsWith("ui.")) {
          const stored = JSON.parse(localStorage.getItem("mock-ui-settings") ?? "{}");
          stored[String(args.key)] = String(args.value);
          localStorage.setItem("mock-ui-settings", JSON.stringify(stored));
        }
        return null;
      case "list_skills":
        return skills.map((skill) => ({
          ...skill,
          enabled: !disabledSkills.has(skill.name),
        }));
      case "set_skill_enabled": {
        const name = String(args.name ?? "");
        if (args.enabled === false) disabledSkills.add(name);
        else disabledSkills.delete(name);
        settingsStore["skills.disabled"] = JSON.stringify([...disabledSkills].sort());
        return null;
      }
      case "list_conversations": {
        const offset = Number(args.offset ?? 0);
        const limit = Number(args.limit ?? 200);
        return [...conversations]
          .sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.updatedAt - a.updatedAt)
          .slice(offset, offset + limit);
      }
      case "search_conversations": {
        const query = String(args.query ?? "").toLowerCase();
        return conversations
          .filter((conversation) => conversation.title.toLowerCase().includes(query))
          .map((conversation) => ({
            conversationId: conversation.id,
            title: conversation.title,
            snippet: "",
            updatedAt: conversation.updatedAt,
          }));
      }
      case "get_conversation":
        return conversations.find((conversation) => conversation.id === args.conversationId) ?? null;
      case "create_conversation": {
        const conversation: Conversation = {
          id: uid(),
          title: "New chat",
          createdAt: now(),
          updatedAt: now(),
          providerId: providers[0]?.id ?? null,
          model: providers[0]?.model ?? null,
          reasoningEffort: "default",
          workspaceRoot:
            (args.input as { workspaceRoot?: string | null } | undefined)?.workspaceRoot ??
            "/home/you/project",
          systemPrompt: null,
          archived: false,
          pinned: false,
          maxSteps: 25,
          toolMode: "lazy",
          serversConfigured: false,
        };
        conversations.unshift(conversation);
        messages.set(conversation.id, []);
        return conversation;
      }
      case "rename_conversation": {
        const conversation = conversations.find((item) => item.id === args.conversationId);
        if (conversation) {
          conversation.title = String(args.title ?? conversation.title);
          conversation.updatedAt = now();
        }
        return null;
      }
      case "set_conversation_pinned": {
        const conversation = conversations.find((item) => item.id === args.conversationId);
        if (conversation) conversation.pinned = Boolean(args.pinned);
        return null;
      }
      case "delete_conversation": {
        const index = conversations.findIndex((item) => item.id === args.conversationId);
        if (index >= 0) conversations.splice(index, 1);
        messages.delete(String(args.conversationId));
        autoApprove.delete(String(args.conversationId));
        return null;
      }
      case "get_messages_page": {
        const all = messages.get(String(args.conversationId)) ?? [];
        const before = typeof args.before === "string" ? args.before : null;
        let end = before ? all.findIndex((message) => message.id === before) : all.length;
        if (end < 0) end = all.length;
        const limit = Math.min(500, Math.max(1, Number(args.limit ?? 80)));
        const start = Math.max(0, end - limit);
        return { messages: all.slice(start, end), hasMore: start > 0 };
      }
      case "get_messages":
        return messages.get(String(args.conversationId)) ?? [];
      case "get_conversation_tools": {
        const conversation = conversations.find(
          (item) => item.id === args.conversationId,
        );
        return {
          serverIds: servers.filter((server) => server.enabled).map((server) => server.id),
          allServers: !(conversation?.serversConfigured ?? false),
          toolMode: conversation?.toolMode ?? "direct",
        };
      }
      case "set_conversation_workspace": {
        const conversation = conversations.find(
          (item) => item.id === args.conversationId,
        );
        if (conversation) conversation.workspaceRoot = String(args.workspaceRoot);
        return String(args.workspaceRoot);
      }
      case "set_conversation_reasoning_effort": {
        const conversation = conversations.find(
          (item) => item.id === args.conversationId,
        );
        if (conversation) {
          conversation.reasoningEffort = String(
            args.effort ?? "default",
          ) as Conversation["reasoningEffort"];
        }
        return null;
      }
      case "set_conversation_model": {
        const conversation = conversations.find(
          (item) => item.id === args.conversationId,
        );
        if (conversation) {
          conversation.providerId = String(args.providerId ?? "");
          conversation.model = String(args.model ?? "");
          conversation.updatedAt = now();
        }
        return null;
      }
      case "discard_staged_attachments":
        return null;
      case "set_conversation_tools": {
        const conversation = conversations.find(
          (item) => item.id === args.conversationId,
        );
        if (conversation) {
          conversation.toolMode = String(args.toolMode ?? "direct") as
            | "direct"
            | "lazy";
          conversation.serversConfigured = args.serverIds != null;
        }
        return null;
      }
      case "context_status":
        return {
          tokens: 12450,
          window: 128000,
          threshold: 108800,
          keepTokens: 15000,
          toolCount: 17,
          toolMode: "lazy",
        };
      case "compact_conversation": {
        const conversationId = String(args.conversationId);
        const history = messages.get(conversationId) ?? [];
        if (generating.has(conversationId)) {
          throw new Error("Stop the current turn before compacting.");
        }
        if (history.length < 4) throw new Error("Not enough history to compact.");
        // Like the backend: hold the conversation, report Compacting then Idle,
        // and add the summary as a system row.
        generating.add(conversationId);
        emit({ type: "status", conversationId, status: "compacting", message: null });
        await delay(250);
        generating.delete(conversationId);
        const focus = typeof args.focus === "string" && args.focus ? ` Focus: ${args.focus}.` : "";
        const summaryId = uid();
        const partId = uid();
        const text = `## Objective\nEarlier conversation, summarized.${focus}`;
        history.push({
          id: summaryId,
          conversationId,
          role: "system",
          createdAt: now(),
          status: "completed",
          error: null,
          parts: [
            {
              id: partId,
              messageId: summaryId,
              idx: 0,
              kind: "summary",
              payloadJson: JSON.stringify({ text, coversUntil: history.at(-1)?.id ?? "" }),
            },
          ],
        });
        emit({ type: "message_start", conversationId, messageId: summaryId, role: "system" });
        emit({
          type: "part",
          conversationId,
          messageId: summaryId,
          partId,
          kind: "summary",
          payload: { text, coversUntil: history.at(-2)?.id ?? "" },
        });
        emit({ type: "message_end", conversationId, messageId: summaryId, status: "completed", error: null });
        emit({ type: "status", conversationId, status: "idle", message: null });
        emit({ type: "conversation_updated", conversationId });
        return null;
      }
      case "is_generating":
        return generating.has(String(args.conversationId));
      case "get_auto_approve":
        return autoApprove.has(String(args.conversationId));
      case "set_auto_approve": {
        const conversationId = String(args.conversationId);
        if (args.enabled) autoApprove.add(conversationId);
        else autoApprove.delete(conversationId);
        return autoApprove.has(conversationId);
      }
      case "stop_generation": {
        generating.delete(String(args.conversationId));
        emit({
          type: "status",
          conversationId: String(args.conversationId),
          status: "idle",
          message: "Stopped.",
        });
        return true;
      }
      case "steer_message":
      case "send_message": {
        const conversationId = String(args.conversationId);
        const text = String(args.text ?? "").trim();
        const contexts = (args.contexts as MessageContext[] | undefined) ?? [];
        const user: MessageWithParts = {
          id: uid(),
          conversationId,
          role: "user",
          createdAt: now(),
          status: "completed",
          error: null,
          parts: [
            ...(text ? [textPart("user", text)] : []),
            ...contexts.map((context, index) => ({
              id: `${conversationId}-context-${index}-${uid()}`,
              messageId: "",
              idx: index + 1,
              kind: "context",
              payloadJson: JSON.stringify(context),
            })),
          ],
        };
        addMessage(conversationId, user);
        const conversation = conversations.find((item) => item.id === conversationId);
        if (conversation && conversation.title === "New chat") {
          conversation.title =
            text.slice(0, 60) || contexts[0]?.path || "File context";
        }
        if (conversation) conversation.updatedAt = now();
        emit({ type: "conversation_updated", conversationId });
        generating.add(conversationId);
        void (/needs approval/i.test(text)
          ? simulateApprovalTurn(conversationId)
          : /needs an answer/i.test(text)
            ? simulateQuestionTurn(conversationId)
            : simulateTurn(conversationId, text));
        return user;
      }
      case "regenerate":
      case "continue_turn":
        return null;
      case "revert_message": {
        const conversationId = String(args.conversationId);
        if (generating.has(conversationId)) {
          throw new Error("Stop the current turn before reverting a message.");
        }
        const list = messages.get(conversationId) ?? [];
        const index = list.findIndex(
          (message) =>
            message.id === String(args.messageId) && message.role === "user",
        );
        if (index < 0) throw new Error("Message to revert was not found.");
        const target = list[index];
        if (!target) throw new Error("Message to revert was not found.");
        const text = plainText(target.parts).trim();
        const contexts = target.parts
          .filter((part) => part.kind === "context")
          .map((part) => JSON.parse(part.payloadJson) as MessageContext);
        messages.set(conversationId, list.slice(0, index));
        const conversation = conversations.find((item) => item.id === conversationId);
        if (conversation) {
          conversation.updatedAt = now();
          if ((messages.get(conversationId) ?? []).length === 0) {
            conversation.title = "New chat";
          }
        }
        emit({ type: "conversation_updated", conversationId });
        return { text, attachments: [], contexts };
      }
      case "respond_approval": {
        // A scripted approval turn is waiting for this answer.
        const waiter = approvalWaiters.get(String(args.callId));
        if (waiter) {
          approvalWaiters.delete(String(args.callId));
          waiter(String(args.decision));
          return true;
        }
        emit({
          type: "tool",
          conversationId: String(args.conversationId ?? ""),
          callId: String(args.callId),
          state: args.decision === "reject" ? "error" : "running",
          message: null,
        });
        return true;
      }
      case "respond_input": {
        // A scripted question turn is waiting for this answer.
        const waiter = inputWaiters.get(String(args.callId));
        if (waiter) {
          inputWaiters.delete(String(args.callId));
          waiter({ responses: args.responses, cancelled: Boolean(args.cancelled) });
        }
        return true;
      }
      case "read_tool_output":
        return JSON.stringify({
          content: "Full mock tool output. ".repeat(80),
          offset: Number(args.offset ?? 0),
          next_offset: 1600,
          total: 1600,
        });
      case "export_conversation": {
        const conversation = conversations.find((item) => item.id === args.conversationId);
        const content =
          String(args.format) === "json"
            ? JSON.stringify(
                { conversation, messages: messages.get(String(args.conversationId)) ?? [] },
                null,
                2,
              )
            : `# ${conversation?.title ?? "Conversation"}\n\nExported from Jarvis.`;
        return {
          filename: `${conversation?.title ?? "conversation"}.${String(args.format) === "json" ? "json" : "md"}`,
          content,
          mime: String(args.format) === "json" ? "application/json" : "text/markdown",
        } satisfies ExportResult;
      }
      case "list_providers":
        return providers;
      case "create_provider": {
        const input = (args.input ?? {}) as Record<string, unknown>;
        const provider: ProviderView = {
          id: uid(),
          name: String(input.name),
          kind: String(input.kind),
          baseUrl: String(input.baseUrl),
          model: String(input.model),
          apiKeyRef: null,
          contextWindow: Number(input.contextWindow ?? 128000),
          maxOutputTokens: Number(input.maxOutputTokens ?? 8192),
          createdAt: now(),
          updatedAt: now(),
          hasKey: Boolean(input.apiKey),
          keyHint: input.apiKey ? "••••" : null,
          models: (input.models as string[] | undefined) ?? [],
        };
        providers = [...providers, provider];
        return provider;
      }
      case "update_provider": {
        const input = (args.input ?? {}) as Record<string, unknown>;
        providers = providers.map((provider) =>
          provider.id === args.providerId
            ? { ...provider, ...input, apiKey: undefined, hasKey: provider.hasKey } as ProviderView
            : provider,
        );
        return providers.find((provider) => provider.id === args.providerId);
      }
      case "set_provider_key": {
        providers = providers.map((provider) =>
          provider.id === args.providerId
            ? { ...provider, hasKey: true, keyHint: "••••" }
            : provider,
        );
        return providers.find((provider) => provider.id === args.providerId);
      }
      case "clear_provider_key":
      case "delete_provider":
      case "test_provider":
        return {
          ok: true,
          models: ["mock-text", "mock-tool", "mock-tool"],
          message: "Connected. 3 model(s) available.",
        };
      case "fetch_models":
      case "fetch_models_for_config":
        return ["mock-text", "mock-tool", "mock-parallel"];
      case "list_servers":
        return servers;
      case "create_server":
      case "update_server": {
        const input = (args.input ?? {}) as Record<string, unknown>;
        const server: ServerView = {
          ...(servers[0] as ServerView),
          id: uid(),
          name: String(input.name ?? "New MCP server"),
          slug: String(input.name ?? "server").toLowerCase().replace(/[^a-z0-9]+/g, "_"),
          url: String(input.url ?? ""),
          transport: String(input.transport ?? "streamable_http"),
          command: String(input.command ?? ""),
          argsJson: String(input.argsJson ?? "[]"),
          envJson: String(input.envJson ?? "{}"),
          cwd: String(input.cwd ?? ""),
          policy: String(input.policy ?? "ask"),
          authKind: String(input.authKind ?? "none"),
          headersJson: String(input.headersJson ?? "{}"),
          lastStatus: "connected",
          toolsJson: JSON.stringify([TOOL]),
          toolCount: 1,
          hasBearer: Boolean(input.bearer),
          hasApiKey: Boolean(input.apiKey),
        };
        servers.push(server);
        return server;
      }
      case "set_server_enabled":
        return null;
      case "set_server_bearer":
        return null;
      case "delete_server":
        return null;
      case "test_server": {
        const input = (args.input ?? {}) as Record<string, unknown>;
        const stdio = input.transport === "stdio";
        return {
          protocolVersion: stdio ? "2025-11-25" : "2026-07-28",
          transport: stdio ? "stdio" : "streamable_http",
          serverInfo: { name: stdio ? "mock-stdio" : "mock-modern", version: "1.0.0" },
          capabilities: { tools: {} },
          instructions: "Mock MCP server for mcp-chat tests",
          tools: [TOOL],
        } satisfies ConnectionReport;
      }
      case "start_server_oauth": {
        const server = servers.find((item) => item.id === args.serverId);
        if (server) server.hasOAuthToken = true;
        return {
          flowId: "oauth-flow-mock",
          authUrl: "https://example.com/oauth/authorize",
          redirectUri: "http://127.0.0.1:49152/callback",
        };
      }
      case "oauth_status":
        return { status: "success", error: null };
      case "cancel_server_oauth":
        return null;
      case "disconnect_server_oauth": {
        const server = servers.find((item) => item.id === args.serverId);
        if (server) server.hasOAuthToken = false;
        return server ?? servers[0] ?? null;
      }
      case "refresh_server":
        return {
          protocolVersion: "2026-07-28",
          transport: "streamable_http",
          serverInfo: { name: "mock-modern", version: "1.0.0" },
          capabilities: { tools: {} },
          instructions: "Mock MCP server for mcp-chat tests",
          tools: [TOOL],
        } satisfies ConnectionReport;
      case "refresh_all_servers":
        return null;
      case "list_workspace_dir": {
        const path = String(args.path ?? "");
        if (!path) {
          return [
            { name: "src", path: "src", kind: "dir" },
            { name: "README.md", path: "README.md", kind: "file" },
            { name: "preview.png", path: "preview.png", kind: "file" },
          ];
        }
        if (path === "src") {
          return [{ name: "main.ts", path: "src/main.ts", kind: "file" }];
        }
        return [];
      }
      case "read_workspace_file": {
        const path = String(args.path ?? "");
        if (path === "src/main.ts") {
          return {
            path,
            content: 'export function hello() {\n  return "hi";\n}\n',
            size: 45,
            truncated: false,
            binary: false,
            mime: null,
            dataUrl: null,
          };
        }
        if (path === "preview.png") {
          return {
            path,
            content: "",
            size: 3098,
            truncated: false,
            binary: true,
            mime: "image/png",
            dataUrl: "data:image/png;base64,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",
          };
        }
        return {
          path,
          content: "# Demo workspace\n\nOpen **src/main.ts** to try line comments.\n",
          size: 63,
          truncated: false,
          binary: false,
          mime: null,
          dataUrl: null,
        };
      }
      case "list_server_tools":
        return [TOOL];
      case "run_server_tool":
        return {
          content: [{ type: "text", text: `echo: ${JSON.stringify(args.arguments)}` }],
          isError: false,
        };
      case "list_permission_rules":
        return [];
      case "delete_permission_rule":
        return null;
      case "delete_all_data":
        conversations.splice(0);
        messages.clear();
        return null;
      case "read_local_file": {
        const url = String(args.url ?? "");
        return {
          path: url.replace(/^file:\/\//i, "").replace(/#.*$/, ""),
          content: "# Demo artifact\n\nPreviewed directly from disk without repeating it in chat.\n",
          size: 74,
          truncated: false,
          binary: false,
          mime: null,
          dataUrl: null,
        };
      }
      case "open_external":
      case "open_data_dir":
        return null;
      case "list_acp_agents":
      case "list_acp_presets":
      case "list_acp_agents_for_chat":
      case "get_agent_commands":
      case "get_agent_config":
      case "list_agent_sessions":
        return [];
      case "set_conversation_acp_agent":
        return null;
      default:
        throw new Error(`Mock bridge does not implement ${command}`);
    }
  }

  /**
   * A turn that asks permission to run `bash`, then waits for the answer. A
   * message containing "needs approval" starts it, so the approval modal and its
   * keyboard shortcuts can be exercised without a real provider.
   */
  async function simulateApprovalTurn(conversationId: string) {
    await delay(120);
    // A stop can arrive while the scripted turn is waiting to start.
    if (!generating.has(conversationId)) return;
    const assistantId = uid();
    const toolPartId = uid();
    const callId = uid();
    const startedAt = now();
    const assistant: MessageWithParts = {
      id: assistantId,
      conversationId,
      role: "assistant",
      createdAt: now(),
      status: "streaming",
      error: null,
      parts: [],
    };
    addMessage(conversationId, assistant);
    emit({ type: "message_start", conversationId, messageId: assistantId });
    emit({ type: "status", conversationId, status: "streaming", message: null });
    const base = {
      callId,
      name: "bash",
      server: "mcp-chat",
      args: { command: "npm test" },
      startedAt,
    };
    emit({
      type: "part",
      conversationId,
      messageId: assistantId,
      partId: toolPartId,
      kind: "tool_call",
      payload: { ...base, state: "running", executed: false, approval: "pending" },
    });
    emit({
      type: "approval",
      conversationId,
      callId,
      server: "mcp-chat",
      tool: "bash",
      args: base.args,
      allowAlways: true,
      action: "builtin.bash",
      resource: "npm test",
      savePattern: "npm test",
      diff: null,
    });
    emit({ type: "status", conversationId, status: "waiting_approval", message: null });

    const decision = await new Promise<string>((resolve) => approvalWaiters.set(callId, resolve));
    const approved = decision !== "reject";
    const finished = approved
      ? {
          ...base,
          state: "completed",
          executed: true,
          approval: "allowed",
          endedAt: now(),
          exitCode: 0,
          resultPreview: "all tests passed",
        }
      : {
          ...base,
          state: "error",
          executed: false,
          approval: "rejected",
          endedAt: now(),
          error: "The user declined this tool call",
          resultPreview: "The user declined this tool call",
        };
    emit({
      type: "tool",
      conversationId,
      callId,
      state: finished.state,
      progress: null,
      message: finished.resultPreview,
      exitCode: approved ? 0 : null,
    });
    assistant.parts.push({
      id: toolPartId,
      messageId: assistantId,
      idx: 0,
      kind: "tool_call",
      payloadJson: JSON.stringify(finished),
    });
    assistant.status = "completed";
    generating.delete(conversationId);
    emit({ type: "message_end", conversationId, messageId: assistantId, status: "completed", error: null });
    emit({ type: "status", conversationId, status: "idle", message: null });
    emit({ type: "conversation_updated", conversationId });
  }

  /**
   * A turn where the model asks one free-form question (no options) and waits
   * for the answer. A message containing "needs an answer" starts it, so the
   * question dialog can be exercised without a real provider.
   */
  async function simulateQuestionTurn(conversationId: string) {
    await delay(120);
    // A stop can arrive while the scripted turn is waiting to start.
    if (!generating.has(conversationId)) return;
    const assistantId = uid();
    const toolPartId = uid();
    const callId = uid();
    const startedAt = now();
    const questions = [{ header: "Database", question: "Which database should I target?" }];
    const assistant: MessageWithParts = {
      id: assistantId,
      conversationId,
      role: "assistant",
      createdAt: now(),
      status: "streaming",
      error: null,
      parts: [],
    };
    addMessage(conversationId, assistant);
    emit({ type: "message_start", conversationId, messageId: assistantId });
    emit({ type: "status", conversationId, status: "streaming", message: null });
    const base = {
      callId,
      name: "question",
      server: "mcp-chat",
      args: { questions },
      startedAt,
    };
    emit({
      type: "part",
      conversationId,
      messageId: assistantId,
      partId: toolPartId,
      kind: "tool_call",
      payload: { ...base, state: "running", executed: false, approval: "allowed" },
    });
    emit({ type: "input_request", conversationId, callId, request: { questions } });

    const answer = await new Promise<{ responses: unknown; cancelled: boolean }>((resolve) =>
      inputWaiters.set(callId, resolve),
    );
    const answers = (answer.responses as { answers?: Array<{ header: string; answer: string }> })
      .answers;
    const answered = !answer.cancelled && Array.isArray(answers);
    const resultPreview = answered
      ? `The user answered: ${answers.map((item) => `${item.header}: ${item.answer}`).join("; ")}`
      : "The user cancelled the question.";
    const finished = answered
      ? {
          ...base,
          state: "completed",
          executed: true,
          approval: "allowed",
          endedAt: now(),
          resultPreview,
        }
      : {
          ...base,
          state: "error",
          executed: true,
          approval: "allowed",
          endedAt: now(),
          error: resultPreview,
          resultPreview,
        };
    emit({
      type: "tool",
      conversationId,
      callId,
      state: finished.state,
      progress: null,
      message: resultPreview,
    });
    assistant.parts.push({
      id: toolPartId,
      messageId: assistantId,
      idx: 0,
      kind: "tool_call",
      payloadJson: JSON.stringify(finished),
    });
    if (answered) {
      // The turn carries on with what the user said.
      const reply = `Thanks. I will target ${answers.map((item) => item.answer).join(", ")}.`;
      const textPartId = uid();
      assistant.parts.push({
        id: textPartId,
        messageId: assistantId,
        idx: 1,
        kind: "text",
        payloadJson: JSON.stringify({ text: reply }),
      });
      emit({
        type: "part",
        conversationId,
        messageId: assistantId,
        partId: textPartId,
        kind: "text",
        payload: { text: reply },
      });
    }
    assistant.status = "completed";
    generating.delete(conversationId);
    emit({ type: "message_end", conversationId, messageId: assistantId, status: "completed", error: null });
    emit({ type: "status", conversationId, status: "idle", message: null });
    emit({ type: "conversation_updated", conversationId });
  }

  async function simulateTurn(conversationId: string, text: string) {
    await delay(160);
    // A stop can arrive while the scripted turn is waiting to start.
    if (!generating.has(conversationId)) return;
    const assistantId = uid();
    const assistant: MessageWithParts = {
      id: assistantId,
      conversationId,
      role: "assistant",
      createdAt: now(),
      status: "streaming",
      error: null,
      parts: [],
    };
    addMessage(conversationId, assistant);
    emit({ type: "message_start", conversationId, messageId: assistantId });
    emit({ type: "status", conversationId, status: "streaming", message: null });
    emit({
      type: "usage",
      conversationId,
      promptTokens: 1840,
      completionTokens: 0,
      contextWindow: 128000,
    });
    // "long thought" streams a tall reasoning part so scrolling can be exercised.
    let thoughtText = "";
    const thoughtId = uid();
    if (/long thought/i.test(text)) {
      for (let step = 1; step <= 200; step += 1) {
        if (!generating.has(conversationId)) return;
        const line = `Step ${step}: weighing the next option against the constraints.\n`;
        thoughtText += line;
        emit({
          type: "delta",
          conversationId,
          messageId: assistantId,
          partId: thoughtId,
          deltaType: "reasoning",
          text: line,
        });
        await delay(35);
      }
      emit({
        type: "part",
        conversationId,
        messageId: assistantId,
        partId: thoughtId,
        kind: "reasoning",
        payload: { text: thoughtText },
      });
    }
    const partId = uid();
    const interim = "Let me check that with the echo tool.";
    let buffer = "";
    for (const word of interim.split(" ")) {
      if (!generating.has(conversationId)) return;
      buffer += (buffer ? " " : "") + word;
      emit({
        type: "delta",
        conversationId,
        messageId: assistantId,
        partId,
        deltaType: "text",
        text: word + " ",
      });
      await delay(28);
    }
    emit({
      type: "part",
      conversationId,
      messageId: assistantId,
      partId,
      kind: "text",
      payload: { text: buffer },
    });

    const callId = uid();
    const toolPartId = uid();
    const startedAt = now();
    emit({
      type: "part",
      conversationId,
      messageId: assistantId,
      partId: toolPartId,
      kind: "tool_call",
      payload: {
        callId,
        name: "echo",
        server: "Mock MCP",
        args: { text: text.slice(0, 60) },
        state: "running",
        startedAt,
        executed: false,
      },
    });
    emit({
      type: "tool",
      conversationId,
      callId,
      state: "running",
      progress: 0.4,
      message: "Calling tool",
    });
    await delay(520);
    emit({
      type: "tool",
      conversationId,
      callId,
      state: "completed",
      progress: null,
      message: `echo: ${text}`,
    });
    const list = messages.get(conversationId) ?? [];
    const target = list.find((message) => message.id === assistantId);
    if (thoughtText) {
      target?.parts.push({
        id: thoughtId,
        messageId: assistantId,
        idx: 0,
        kind: "reasoning",
        payloadJson: JSON.stringify({ text: thoughtText }),
      });
    }
    target?.parts.push({
      id: partId,
      messageId: assistantId,
      idx: 0,
      kind: "text",
      payloadJson: JSON.stringify({ text: buffer }),
    });
    target?.parts.push({
      id: toolPartId,
      messageId: assistantId,
      idx: 1,
      kind: "tool_call",
      payloadJson: JSON.stringify({
        callId,
        name: "echo",
        server: "Mock MCP",
        args: { text: text.slice(0, 60) },
        state: "completed",
        startedAt,
        endedAt: now(),
        executed: true,
        approval: "allowed",
        resultPreview: `echo: ${text}`,
        truncated: false,
      }),
    });
    if (target) target.status = "completed";
    emit({
      type: "message_end",
      conversationId,
      messageId: assistantId,
      status: "completed",
      error: null,
    });

    const finalId = uid();
    const finalPartId = uid();
    const finalMessage: MessageWithParts = {
      id: finalId,
      conversationId,
      role: "assistant",
      createdAt: now(),
      status: "streaming",
      error: null,
      parts: [],
    };
    addMessage(conversationId, finalMessage);
    emit({ type: "message_start", conversationId, messageId: finalId });
    emit({ type: "status", conversationId, status: "streaming", message: null });
    const finalText = `I received **${text}**. This is the mock IPC bridge, so the response is scripted. Tool cards, approvals and errors are rendered by the same UI that runs in Tauri.`;
    let finalBuffer = "";
    for (const word of finalText.split(" ")) {
      if (!generating.has(conversationId)) return;
      finalBuffer += (finalBuffer ? " " : "") + word;
      emit({
        type: "delta",
        conversationId,
        messageId: finalId,
        partId: finalPartId,
        deltaType: "text",
        text: word + " ",
      });
      await delay(24);
    }
    finalMessage.parts.push({
      id: finalPartId,
      messageId: finalId,
      idx: 0,
      kind: "text",
      payloadJson: JSON.stringify({ text: finalBuffer }),
    });
    finalMessage.status = "completed";
    generating.delete(conversationId);
    emit({
      type: "message_end",
      conversationId,
      messageId: finalId,
      status: "completed",
      error: null,
    });
    emit({
      type: "usage",
      conversationId,
      promptTokens: 1840,
      completionTokens: 96,
      contextWindow: 128000,
    });
    emit({ type: "status", conversationId, status: "idle", message: null });
    const conversation = conversations.find((item) => item.id === conversationId);
    if (conversation) conversation.updatedAt = now();
    emit({ type: "conversation_updated", conversationId });
  }

  window.__MCP_CHAT_MOCK__ = bridge;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
