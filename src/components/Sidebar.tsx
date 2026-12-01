import { useEffect, useRef, useState, type TouchEvent } from "react";
import {
  Lock,
  MessageSquare,
  PanelLeftClose,
  Pin,
  Plug,
  Plus,
  Search,
  Settings,
  Trash2,
  Workflow,
  X,
} from "lucide-react";
import { useApp } from "@/app/store";
import { Button } from "@/components/Button";
import { Modal } from "@/components/Modal";
import { Logo } from "@/components/Logo";
import { cn } from "@/lib/cn";
import { groupConversations } from "@/lib/format";
import { inputClass } from "@/components/ui";

export function Sidebar({ open = true }: { open?: boolean }) {
  const conversations = useApp((state) => state.conversations);
  const hasMoreConversations = useApp((state) => state.conversationHasMore);
  const loadMoreConversations = useApp((state) => state.loadMoreConversations);
  const activeId = useApp((state) => state.activeId);
  const view = useApp((state) => state.view);
  const openConversation = useApp((state) => state.openConversation);
  const newChat = useApp((state) => state.newChat);
  const setView = useApp((state) => state.setView);
  const toggleSidebar = useApp((state) => state.toggleSidebar);
  const setSidebarOpen = useApp((state) => state.setSidebarOpen);
  // The overlay covers the chat on a phone, so picking something must close it.
  // `matchMedia` is read at the moment of the click, not at mount, so rotating
  // or resizing does not leave a stale value.
  const closeOnNarrow = () => {
    if (typeof window !== "undefined" && window.matchMedia("(max-width: 639px)").matches) {
      setSidebarOpen(false);
    }
  };
  const renameConversation = useApp((state) => state.renameConversation);
  const setConversationPinned = useApp((state) => state.setConversationPinned);
  const deleteConversation = useApp((state) => state.deleteConversation);
  const searchHits = useApp((state) => state.searchHits);
  const search = useApp((state) => state.search);
  const searching = useApp((state) => state.searching);
  const clearSearch = useApp((state) => state.clearSearch);
  const updateAvailable = useApp((state) => state.updateInfo?.available === true);

  const [query, setQuery] = useState("");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draft, setDraft] = useState("");
  const [deleting, setDeleting] = useState<string | null>(null);
  const [dragX, setDragX] = useState<number | null>(null);
  const touchStart = useRef<{ x: number; y: number; time: number; locked?: "h" | "v" } | null>(null);
  const timer = useRef<number | null>(null);

  useEffect(() => {
    if (timer.current) window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      void search(query);
    }, 180);
    return () => {
      if (timer.current) window.clearTimeout(timer.current);
    };
  }, [query, search]);

  useEffect(() => {
    if (!open || typeof window === "undefined") return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (editingId || deleting) return;
      if (window.matchMedia("(max-width: 639px)").matches) {
        setSidebarOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, editingId, deleting, setSidebarOpen]);

  const onTouchStart = (event: TouchEvent<HTMLElement>) => {
    if (!open || event.touches.length !== 1) return;
    if (!window.matchMedia("(max-width: 639px)").matches) return;
    const touch = event.touches[0]!;
    touchStart.current = { x: touch.clientX, y: touch.clientY, time: Date.now() };
  };

  const onTouchMove = (event: TouchEvent<HTMLElement>) => {
    const start = touchStart.current;
    if (!start || event.touches.length !== 1) return;
    const touch = event.touches[0]!;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    if (!start.locked) {
      if (Math.abs(dx) < 10 && Math.abs(dy) < 10) return;
      start.locked = Math.abs(dx) > Math.abs(dy) * 1.2 ? "h" : "v";
    }
    if (start.locked === "h" && dx < 0) {
      setDragX(dx);
    }
  };

  const onTouchEnd = () => {
    const start = touchStart.current;
    touchStart.current = null;
    if (dragX === null) return;
    const elapsed = Math.max(1, Date.now() - (start?.time ?? Date.now()));
    const velocity = -dragX / elapsed;
    if (dragX < -72 || velocity > 0.35) {
      setSidebarOpen(false);
    }
    setDragX(null);
  };

  const groups = groupConversations(conversations);
  const modHint =
    typeof navigator !== "undefined" && /Mac|iPhone|iPad/i.test(navigator.platform)
      ? "⌘K"
      : "Ctrl K";

  return (
    <div
      className={cn(
        "sidebar-shell sm:relative sm:h-full sm:shrink-0 sm:overflow-hidden",
        open ? "sm:w-[260px]" : "sm:w-0",
      )}
      aria-hidden={!open}
      inert={!open}
    >
      <button
        type="button"
        onClick={() => setSidebarOpen(false)}
        aria-label="Close sidebar"
        tabIndex={open ? 0 : -1}
        className={cn(
          "sidebar-backdrop fixed inset-0 z-30 bg-black/45 backdrop-blur-[2px] sm:hidden",
          open ? "pointer-events-auto opacity-100" : "pointer-events-none opacity-0",
        )}
      />
      {/* On a phone the sidebar is an overlay drawer with touch swipe-to-close;
          on desktop it stays flush inside `.sidebar-shell` without layout jank. */}
      <aside
        onTouchStart={onTouchStart}
        onTouchMove={onTouchMove}
        onTouchEnd={onTouchEnd}
        onTouchCancel={() => {
          touchStart.current = null;
          setDragX(null);
        }}
        className={cn(
          "sidebar-panel fixed inset-y-0 left-0 z-40 flex h-full w-[min(84vw,296px)] shrink-0 flex-col rounded-r-2xl border-r overscroll-contain shadow-2xl sm:static sm:z-auto sm:w-[260px] sm:rounded-none sm:shadow-none",
          open
            ? "translate-x-0 opacity-100"
            : "pointer-events-none -translate-x-full opacity-0 sm:-translate-x-3",
        )}
        style={{
          background: "var(--panel)",
          borderColor: "var(--border)",
          transform: dragX !== null ? `translate3d(${dragX}px, 0, 0)` : undefined,
          transition: dragX !== null ? "none" : undefined,
        }}
      >
        <div className="flex h-12 items-center gap-2 border-b px-3" style={{ borderColor: "var(--border)" }}>
          <Logo size={26} />
          <div className="min-w-0 flex-1 leading-tight">
            <div className="text-[13.5px] font-semibold tracking-[-0.01em]">Jarvis</div>
            <div className="truncate text-[10.5px]" style={{ color: "var(--faint)" }}>
              Virtual Intelligence System
            </div>
          </div>
          <button
            onClick={toggleSidebar}
            className="focus-ring rounded-lg p-1.5 transition hover:bg-[var(--panel-2)]"
            title="Collapse sidebar"
            aria-label="Collapse sidebar"
          >
            <PanelLeftClose size={16} />
          </button>
        </div>

        <div className="space-y-2 px-3 pt-2.5 pb-2">
          <Button
            variant="secondary"
            className="w-full justify-start border-[var(--border-strong)] bg-[var(--bg)] font-medium shadow-2xs hover:bg-[var(--panel-2)]"
            icon={<Plus size={15} style={{ color: "var(--accent)" }} />}
            onClick={() => {
              void newChat();
              closeOnNarrow();
            }}
          >
            New chat
          </Button>

          <div className="relative">
            <Search
              size={14}
              className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2"
              style={{ color: "var(--faint)" }}
            />
            <input
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                if (!event.target.value) clearSearch();
              }}
              placeholder="Search chats"
              aria-label="Search conversations"
              className={cn(
                inputClass,
                "h-8 bg-[var(--bg)]/60 py-1 pr-12 pl-8 text-[12.5px]",
              )}
              style={{ borderColor: "var(--border)" }}
            />
            {query ? (
              <button
                type="button"
                onClick={() => {
                  setQuery("");
                  clearSearch();
                }}
                aria-label="Clear search"
                className="focus-ring absolute top-1/2 right-1.5 -translate-y-1/2 rounded p-0.5 transition hover:bg-[var(--panel-2)]"
                style={{ color: "var(--muted)" }}
              >
                <X size={13} />
              </button>
            ) : (
              <span
                className="pointer-events-none absolute top-1/2 right-2 -translate-y-1/2 rounded border px-1 py-0.5 font-mono text-[10px] leading-none"
                style={{
                  borderColor: "var(--border)",
                  color: "var(--faint)",
                  background: "var(--panel)",
                }}
                aria-hidden="true"
              >
                {modHint}
              </span>
            )}
          </div>
        </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 pb-2">
        {query.trim() ? (
          <div className="pt-1">
            {searching ? (
              <div className="px-2 py-3 text-[12.5px]" style={{ color: "var(--faint)" }}>
                Searching…
              </div>
            ) : searchHits.length === 0 ? (
              <div className="px-2 py-3 text-[12.5px]" style={{ color: "var(--faint)" }}>
                No matches.
              </div>
            ) : (
              searchHits.map((hit) => (
                <button
                  key={hit.conversationId}
                  onClick={() => {
                    setQuery("");
                    clearSearch();
                    void openConversation(hit.conversationId);
                    closeOnNarrow();
                  }}
                  className="focus-ring mb-0.5 w-full rounded-lg px-2 py-2 text-left transition hover:bg-[var(--panel-2)]"
                >
                  <div className="truncate text-[12.5px] font-medium">{hit.title}</div>
                  {hit.snippet ? (
                    <div
                      className="line-clamp-2 text-[11.5px]"
                      style={{ color: "var(--muted)" }}
                    >
                      {hit.snippet}
                    </div>
                  ) : null}
                </button>
              ))
            )}
          </div>
        ) : conversations.length === 0 ? (
          <div className="px-3 py-6 text-[12.5px]" style={{ color: "var(--faint)" }}>
            No threads yet.
          </div>
        ) : (
          groups.map((group) => (
            <div key={group.label} className="mb-3">
              <div
                className="px-2 pt-2 pb-1 text-[10.5px] font-medium tracking-[0.08em] uppercase"
                style={{ color: "var(--faint)" }}
              >
                {group.label}
              </div>
              {group.items.map((conversation) => {
                const active = conversation.id === activeId && view === "chat";
                const editing = editingId === conversation.id;
                return (
                  <div
                    key={conversation.id}
                    className={cn(
                      "group relative mb-0.5 flex items-center rounded-lg transition-colors duration-150",
                      active ? "bg-[var(--panel-2)] font-medium shadow-2xs" : "hover:bg-[var(--panel-2)]/75",
                    )}
                  >
                    {active ? (
                      <span
                        className="absolute top-1/2 left-1 h-4 w-[3px] -translate-y-1/2 rounded-full"
                        style={{ background: "var(--accent)" }}
                        aria-hidden="true"
                      />
                    ) : null}
                    <MessageSquare
                      size={13}
                      className="ml-2.5 shrink-0"
                      style={{ color: active ? "var(--accent)" : "var(--faint)" }}
                    />
                    {editing ? (
                      <input
                        autoFocus
                        value={draft}
                        onChange={(event) => setDraft(event.target.value)}
                        onBlur={() => {
                          setEditingId(null);
                          if (draft.trim() && draft !== conversation.title) {
                            void renameConversation(conversation.id, draft.trim());
                          }
                        }}
                        onKeyDown={(event) => {
                          if (event.key === "Enter") {
                            event.currentTarget.blur();
                          }
                          if (event.key === "Escape") {
                            setEditingId(null);
                          }
                        }}
                        className="min-w-0 flex-1 bg-transparent px-1.5 py-2.5 text-[12.5px] outline-none sm:py-2"
                      />
                    ) : (
                      <button
                        onClick={() => {
                          void openConversation(conversation.id);
                          closeOnNarrow();
                        }}
                        onDoubleClick={() => {
                          setEditingId(conversation.id);
                          setDraft(conversation.title);
                        }}
                        className="focus-ring min-w-0 flex-1 truncate py-2.5 pr-2.5 pl-1.5 text-left text-[12.5px] sm:py-2"
                        title={conversation.title}
                      >
                        {conversation.title}
                      </button>
                    )}
                    <div
                      className={cn(
                        "sidebar-row-actions absolute inset-y-0 right-0 flex items-center gap-0.5 rounded-r-lg pr-1 pl-6 transition-opacity duration-150",
                        active
                          ? "bg-gradient-to-l from-[var(--panel-2)] via-[var(--panel-2)] to-transparent"
                          : "bg-gradient-to-l from-[var(--panel)] via-[var(--panel)] to-transparent group-hover:from-[var(--panel-2)] group-hover:via-[var(--panel-2)]",
                        conversation.pinned
                          ? "opacity-100"
                          : "pointer-events-none opacity-0 group-hover:pointer-events-auto group-hover:opacity-100 group-focus-within:pointer-events-auto group-focus-within:opacity-100",
                      )}
                    >
                      <button
                        onClick={() => setDeleting(conversation.id)}
                        className="sidebar-row-delete focus-ring max-w-0 overflow-hidden rounded p-1.5 opacity-0 transition-all group-hover:max-w-8 group-hover:opacity-100 group-focus-within:max-w-8 group-focus-within:opacity-100 focus-visible:max-w-8 focus-visible:opacity-100 hover:text-[var(--danger)] sm:p-1"
                        title="Delete conversation"
                        aria-label="Delete conversation"
                      >
                        <Trash2 size={12.5} />
                      </button>
                      <button
                        onClick={() =>
                          void setConversationPinned(
                            conversation.id,
                            !conversation.pinned,
                          )
                        }
                        className="focus-ring rounded p-1.5 transition hover:bg-[var(--panel)] sm:p-1"
                        style={{
                          color: conversation.pinned ? "var(--accent)" : undefined,
                        }}
                        title={conversation.pinned ? "Unpin conversation" : "Pin conversation"}
                        aria-label={
                          conversation.pinned ? "Unpin conversation" : "Pin conversation"
                        }
                        aria-pressed={conversation.pinned}
                      >
                        <Pin
                          size={12}
                          fill={conversation.pinned ? "currentColor" : "none"}
                        />
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          ))
        )}
        {!query.trim() && hasMoreConversations ? (
          <button
            type="button"
            onClick={() => void loadMoreConversations()}
            className="focus-ring mt-1 w-full rounded-lg px-2 py-2 text-[11.5px] transition hover:bg-[var(--panel-2)]"
            style={{ color: "var(--muted)" }}
          >
            Load older conversations
          </button>
        ) : null}
      </div>

      <div
        className="border-t px-2 pt-2 pb-[max(0.5rem,env(safe-area-inset-bottom))]"
        style={{ borderColor: "var(--border)" }}
      >
        <button
          onClick={() => {
            setView("servers");
            closeOnNarrow();
          }}
          className={cn(
            "focus-ring flex w-full items-center gap-2 rounded-lg px-2.5 py-2.5 text-left text-[12.5px] transition-colors duration-150 sm:py-2",
            view === "servers"
              ? "bg-[var(--panel-2)] font-medium"
              : "hover:bg-[var(--panel-2)]/75",
          )}
        >
          <Plug size={14} />
          <span className="flex-1">MCP servers</span>
          <span className="flex items-center gap-0.5 text-[10.5px]" style={{ color: "var(--faint)" }}>
            <Lock size={10} /> local
          </span>
        </button>
        <button
          onClick={() => {
            setView("skills");
            closeOnNarrow();
          }}
          className={cn(
            "focus-ring flex w-full items-center gap-2 rounded-lg px-2.5 py-2.5 text-left text-[12.5px] transition-colors duration-150 sm:py-2",
            view === "skills"
              ? "bg-[var(--panel-2)] font-medium"
              : "hover:bg-[var(--panel-2)]/75",
          )}
        >
          <Workflow size={14} />
          <span className="flex-1">Skills</span>
        </button>
        <button
          onClick={() => {
            setView("settings");
            closeOnNarrow();
          }}
          className={cn(
            "focus-ring flex w-full items-center gap-2 rounded-lg px-2.5 py-2.5 text-left text-[12.5px] transition-colors duration-150 sm:py-2",
            view === "settings"
              ? "bg-[var(--panel-2)] font-medium"
              : "hover:bg-[var(--panel-2)]/75",
          )}
        >
          <Settings size={14} />
          <span className="flex-1">Settings</span>
          {updateAvailable ? (
            <span
              className="h-1.5 w-1.5 rounded-full"
              style={{ background: "var(--accent)" }}
              title="Update available"
              aria-label="Update available"
            />
          ) : null}
        </button>
      </div>

      <Modal
        open={deleting !== null}
        onClose={() => setDeleting(null)}
        title="Delete this conversation?"
        subtitle="Messages, tool results and summaries will be removed locally."
        width="sm"
        footer={
          <>
            <Button size="sm" variant="ghost" onClick={() => setDeleting(null)}>
              Cancel
            </Button>
            <Button
              size="sm"
              variant="danger"
              onClick={() => {
                const id = deleting;
                setDeleting(null);
                if (id) void deleteConversation(id);
              }}
            >
              Delete
            </Button>
          </>
        }
      >
        <p className="text-[13.5px]" style={{ color: "var(--muted)" }}>
          This cannot be undone.
        </p>
      </Modal>
      </aside>
    </div>
  );
}
