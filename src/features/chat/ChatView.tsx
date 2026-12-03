import { useState } from "react";
import {
  CornerUpLeft,
  FolderTree,
  MessageSquare,
  PanelLeft,
  Settings,
  Plug,
} from "lucide-react";
import { useApp } from "@/app/store";
import { Button } from "@/components/Button";
import { Logo } from "@/components/Logo";
import { cn } from "@/lib/cn";
import { ConversationTools } from "./ConversationTools";
import { SetupChecklist } from "./SetupChecklist";
import { Transcript } from "./Transcript";
import { Composer } from "./Composer";
import { WorkspacePanel } from "./WorkspacePanel";

export function ChatView() {
  const activeId = useApp((state) => state.activeId);
  const conversations = useApp((state) => state.conversations);
  const subagents = useApp((state) => state.subagents);
  const messages = useApp((state) => state.messages);
  const providers = useApp((state) => state.providers);
  const servers = useApp((state) => state.servers);
  const sidebarOpen = useApp((state) => state.sidebarOpen);
  const toggleSidebar = useApp((state) => state.toggleSidebar);
  const setView = useApp((state) => state.setView);
  const setDraft = useApp((state) => state.setDraft);
  const newChat = useApp((state) => state.newChat);
  const openConversation = useApp((state) => state.openConversation);
  const renameConversation = useApp((state) => state.renameConversation);
  const conversation =
    conversations.find((item) => item.id === activeId) ??
    (activeId ? subagents[activeId] : undefined);

  const [editingTitle, setEditingTitle] = useState(false);
  const [title, setTitle] = useState("");
  const [workspaceOpen, setWorkspaceOpen] = useState(false);

  const pickPrompt = (prompt: string) => {
    setDraft(prompt);
    requestAnimationFrame(() => {
      document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')?.focus();
    });
  };

  if (!conversation) {
    return (
      <EmptyChat
        providers={providers.length}
        hasProviderKey={providers.some(
          (provider) =>
            provider.hasKey ||
            /^(https?:\/\/)?(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])/i.test(
              provider.baseUrl,
            ),
        )}
        servers={servers.length}
        sidebarOpen={sidebarOpen}
        onToggleSidebar={toggleSidebar}
        onSelectPrompt={pickPrompt}
        onSettings={() => setView("settings")}
        onServers={() => setView("servers")}
      />
    );
  }

  const saveTitle = () => {
    setEditingTitle(false);
    const trimmed = title.trim();
    if (trimmed && trimmed !== conversation.title) {
      void renameConversation(conversation.id, trimmed);
    }
  };

  return (
    <div className="flex h-full min-w-0 flex-1">
      <div className="flex h-full min-w-0 flex-1 flex-col">
        <header
          className="relative flex h-12 shrink-0 items-center gap-1.5 border-b px-3"
          style={{ background: "var(--bg)", borderColor: "var(--border)" }}
        >
          {!sidebarOpen ? (
            <button
              onClick={toggleSidebar}
              className="focus-ring flex h-9 w-9 items-center justify-center rounded-lg transition hover:bg-[var(--panel-2)] sm:h-7 sm:w-7"
              title="Open sidebar"
              aria-label="Open sidebar"
            >
              <PanelLeft size={16} />
            </button>
          ) : null}
          {conversation.parentId ? (
            <button
              onClick={() => void openConversation(conversation.parentId!)}
              className="focus-ring rounded-lg p-1.5 transition hover:bg-[var(--panel-2)]"
              title="Back to parent chat"
              aria-label="Back to parent chat"
            >
              <CornerUpLeft size={15} />
            </button>
          ) : null}
          <MessageSquare
            size={14}
            className="shrink-0"
            style={{ color: "var(--faint)" }}
            aria-hidden="true"
          />
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {editingTitle ? (
              <input
                autoFocus
                value={title}
                onChange={(event) => setTitle(event.target.value)}
                onBlur={saveTitle}
                onKeyDown={(event) => {
                  if (event.key === "Enter") saveTitle();
                  if (event.key === "Escape") setEditingTitle(false);
                }}
                className="w-full max-w-[420px] rounded border bg-transparent px-1.5 py-0.5 text-[12.5px] font-medium outline-none"
                style={{ borderColor: "var(--accent)" }}
              />
            ) : (
              <button
                onClick={() => {
                  setTitle(conversation.title);
                  setEditingTitle(true);
                }}
                className="focus-ring block max-w-full truncate rounded text-left text-[12.5px] font-medium tracking-[-0.01em]"
                title="Rename conversation"
              >
                {conversation.title}
              </button>
            )}
            {conversation.acpAgent ? (
              <span
                className="shrink-0 rounded-md border px-1.5 py-0.5 text-[10px] font-medium"
                style={{
                  borderColor: "var(--border)",
                  background: "var(--panel)",
                  color: "var(--muted)",
                }}
              >
                ACP
              </span>
            ) : null}
            {conversation.parentId ? (
              <span
                className="shrink-0 rounded border px-1 py-0.5 text-[9px] uppercase tracking-wide"
                style={{ borderColor: "var(--border)", color: "var(--faint)" }}
              >
                subagent
              </span>
            ) : null}
          </div>
          <div className="flex shrink-0 items-center gap-0.5">
            <button
              type="button"
              onClick={() => void newChat()}
              className="focus-ring rounded-lg p-1.5 transition hover:bg-[var(--panel-2)] sm:hidden"
              title="New chat"
              aria-label="New chat"
            >
              <NewChatIcon size={16} />
            </button>
            <button
              type="button"
              onClick={() => setWorkspaceOpen((open) => !open)}
              aria-expanded={workspaceOpen}
              className={cn(
                "focus-ring rounded-lg p-1.5 transition hover:bg-[var(--panel-2)]",
                workspaceOpen && "bg-[var(--panel-2)]",
              )}
              title={workspaceOpen ? "Close workspace files" : "Open workspace files"}
              aria-label={workspaceOpen ? "Close workspace files" : "Open workspace files"}
            >
              <FolderTree size={15} />
            </button>
            <ConversationTools conversation={conversation} />
          </div>
        </header>

        {messages.length === 0 ? (
          <div className="flex min-h-0 flex-1 items-center justify-center px-6">
            <div className="w-full max-w-[640px] text-center">
              <div className="mx-auto mb-3 flex items-center justify-center">
                <Logo size={44} />
              </div>
              <div className="text-[16px] font-medium tracking-[-0.01em]">New conversation</div>
              <p className="mt-1 text-[12.5px]" style={{ color: "var(--muted)" }}>
                Ask a question, paste some code, or connect an MCP server and let the model use its
                tools.
              </p>
              {providers.length > 0 ? (
                <QuickStarts onSelect={pickPrompt} />
              ) : null}
            </div>
          </div>
        ) : (
          <Transcript />
        )}
        {conversation.parentId ? (
          <div
            className="border-t px-4 py-3 text-center text-[11.5px]"
            style={{ borderColor: "var(--border)", color: "var(--faint)" }}
          >
            Subagent transcript · follow-ups are managed by the parent chat.
          </div>
        ) : (
          <Composer conversation={conversation} />
        )}
      </div>
      <WorkspacePanel
        open={workspaceOpen}
        conversation={conversation}
        onClose={() => setWorkspaceOpen(false)}
      />
    </div>
  );
}

const QUICK_STARTS = [
  {
    title: "Map the workspace",
    body: "Orient me in this project and point to the files that matter.",
    prompt:
      "Map this workspace and tell me the main entry points, architecture, and the first files I should read.",
  },
  {
    title: "Find a bug",
    body: "Inspect the current state, tests, and likely failure points.",
    prompt:
      "Help me find and fix the next bug in this workspace. Start by checking the current state and tests.",
  },
  {
    title: "Use MCP tools",
    body: "See what tools are available and try a safe read-only call.",
    prompt:
      "Show me which MCP tools are available, then demonstrate one useful read-only call.",
  },
] as const;

function QuickStarts({ onSelect }: { onSelect: (prompt: string) => void }) {
  return (
    <div className="mt-6 grid w-full gap-2.5 text-left sm:grid-cols-3">
      {QUICK_STARTS.map((item) => (
        <button
          key={item.title}
          type="button"
          onClick={() => onSelect(item.prompt)}
          className="focus-ring rounded-xl border px-3.5 py-3 text-left transition hover:border-[var(--border-strong)] hover:bg-[var(--panel-2)]"
          style={{ borderColor: "var(--border)", background: "var(--panel)" }}
        >
          <div className="text-[12.5px] font-medium">{item.title}</div>
          <div className="mt-0.5 text-[11.5px] leading-snug" style={{ color: "var(--muted)" }}>
            {item.body}
          </div>
        </button>
      ))}
    </div>
  );
}

function EmptyChat({
  providers,
  hasProviderKey,
  servers,
  sidebarOpen,
  onToggleSidebar,
  onSelectPrompt,
  onSettings,
  onServers,
}: {
  providers: number;
  hasProviderKey: boolean;
  servers: number;
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  onSelectPrompt: (prompt: string) => void;
  onSettings: () => void;
  onServers: () => void;
}) {
  const modHint =
    typeof navigator !== "undefined" && /Mac|iPhone|iPad/i.test(navigator.platform)
      ? "⌘K"
      : "Ctrl+K";

  return (
    <div className="flex h-full min-w-0 flex-1 flex-col">
      <header
        className="flex h-12 shrink-0 items-center gap-2 border-b px-3"
        style={{ background: "var(--bg)", borderColor: "var(--border)" }}
      >
        {!sidebarOpen ? (
          <button
            onClick={onToggleSidebar}
            className="focus-ring flex h-9 w-9 items-center justify-center rounded-lg transition hover:bg-[var(--panel-2)] sm:h-7 sm:w-7"
            aria-label="Open sidebar"
          >
            <PanelLeft size={16} />
          </button>
        ) : null}
        <div className="ml-1 min-w-0 flex-1 truncate text-[12px] font-medium" style={{ color: "var(--muted)" }}>
          New conversation
        </div>
        <div className="ml-auto flex shrink-0 items-center gap-1 sm:gap-1.5">
          <Button size="sm" variant="ghost" icon={<Plug size={13} />} onClick={onServers}>
            Servers
          </Button>
          <Button size="sm" variant="ghost" icon={<Settings size={13} />} onClick={onSettings}>
            Settings
          </Button>
        </div>
      </header>
      <div className="flex min-h-0 flex-1 items-center justify-center overflow-y-auto px-6 py-6">
        <div className="w-full max-w-[660px] text-center">
          <div className="mx-auto mb-4 flex justify-center">
            <Logo size={56} />
          </div>
          <h1 className="text-[24px] font-semibold tracking-[-0.03em]">
            A quiet place to talk to your tools.
          </h1>
          <p className="mt-2 text-[13.5px] leading-relaxed" style={{ color: "var(--muted)" }}>
            Stream answers from your own model endpoint and run remote MCP tools with explicit
            approval. Everything stays on this machine.
          </p>
          {providers === 0 || !hasProviderKey ? (
            <SetupChecklist
              providers={providers}
              hasProviderKey={hasProviderKey}
              servers={servers}
              onSettings={onSettings}
              onServers={onServers}
            />
          ) : (
            <QuickStarts onSelect={onSelectPrompt} />
          )}
          <div
            className="mt-5 flex items-center justify-center gap-3 text-[11px]"
            style={{ color: "var(--faint)" }}
          >
            <span className={cn(providers > 0 ? "text-[var(--accent)]" : "")}>
              {providers} provider{providers === 1 ? "" : "s"}
            </span>
            <span>·</span>
            <span>
              {servers} MCP server{servers === 1 ? "" : "s"}
            </span>
            <span>·</span>
            <span>{modHint} to switch</span>
          </div>
        </div>
      </div>
      <Composer conversation={null} />
    </div>
  );
}

function NewChatIcon({ size = 16 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={2}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M12 3H8.5A5.5 5.5 0 0 0 3 8.5v7A5.5 5.5 0 0 0 8.5 21h7a5.5 5.5 0 0 0 5.5-5.5V12" />
      <path d="M17.2 3.6a2.26 2.26 0 0 1 3.2 3.2l-8.2 8.2-4.1.9.9-4.1 8.2-8.2Z" />
    </svg>
  );
}
