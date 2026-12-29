import { useEffect, useRef, useState, type ClipboardEvent } from "react";
import {
  ArrowUp,
  FileText,
  History,
  Loader2,
  MessageSquareText,
  Paperclip,
  Pencil,
  Square,
  Upload,
  X,
} from "lucide-react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { BUSY_STATUSES, useApp } from "@/app/store";
import { Button } from "@/components/Button";
import { inputClass } from "@/components/ui";
import { cn } from "@/lib/cn";
import { formatTokens } from "@/lib/format";
import type { ContextItem, Conversation } from "@/lib/types";
import { AgentPicker } from "./AgentPicker";
import { ModelPicker } from "./ModelPicker";
import { ReasoningPicker } from "./ReasoningPicker";
import { WorkspacePicker } from "./WorkspacePicker";
import { AutoApproveButton } from "./AutoApproveButton";
import { AttachmentGrid } from "./Attachments";
import { parseCompactCommand } from "./slashCommands";
import { AgentCommandMenu } from "./AgentCommandMenu";
import { AgentConfigPicker } from "./AgentConfigPicker";
import { AgentSessionPicker } from "./AgentSessionPicker";

function contextRange(context: Pick<ContextItem, "startLine" | "endLine">): string {
  if (context.startLine == null) return "";
  return context.startLine === context.endLine
    ? `:${context.startLine}`
    : `:${context.startLine}-${context.endLine}`;
}

export function Composer({ conversation }: { conversation: Conversation | null }) {
  const value = useApp((state) => state.draft);
  const setValue = useApp((state) => state.setDraft);
  const ref = useRef<HTMLTextAreaElement>(null);
  const send = useApp((state) => state.sendMessage);
  const steer = useApp((state) => state.steerMessage);
  const stop = useApp((state) => state.stop);
  const openCompact = useApp((state) => state.openCompact);
  const status = useApp((state) => state.status);
  const providers = useApp((state) => state.providers);
  const usage = useApp((state) => state.usage);
  const step = useApp((state) => state.step);
  const limitReached = useApp((state) => state.limitReached);
  const continueTurn = useApp((state) => state.continueTurn);
  const setView = useApp((state) => state.setView);
  const pendingAttachments = useApp((state) => state.pendingAttachments);
  const stageAttachments = useApp((state) => state.stageAttachments);
  const stageImageFile = useApp((state) => state.stageImageFile);
  const stageClipboardImage = useApp((state) => state.stageClipboardImage);
  const removeAttachment = useApp((state) => state.removeAttachment);
  const contexts = useApp((state) => state.contexts);
  const updateContextComment = useApp((state) => state.updateContextComment);
  const removeContext = useApp((state) => state.removeContext);
  const [editingContextId, setEditingContextId] = useState<string | null>(null);
  const [editingComment, setEditingComment] = useState("");
  const editingContext = contexts.find((context) => context.id === editingContextId) ?? null;
  const [attaching, setAttaching] = useState(false);
  const [steering, setSteering] = useState(false);
  const [sessionPickerOpen, setSessionPickerOpen] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [dragCount, setDragCount] = useState(0);
  const active = BUSY_STATUSES.includes(status);
  const agentCommands = useApp((state) => state.agentCommands);
  const agentConfig = useApp((state) => state.agentConfig);
  const refreshAgentCommands = useApp((state) => state.refreshAgentCommands);
  const refreshAgentConfig = useApp((state) => state.refreshAgentConfig);
  const isAcp = Boolean(conversation?.acpAgent);
  const hasSecondaryAgentConfig =
    isAcp &&
    agentConfig.some(
      (option) =>
        option.kind === "select" &&
        option.choices.length > 0 &&
        !["model", "thought_level"].includes(option.category ?? option.id),
    );
  const disabled = providers.length === 0;
  const hasContent =
    value.trim().length > 0 || pendingAttachments.length > 0 || contexts.length > 0;
  const canSend = hasContent && !active && !disabled;
  const canSteer = hasContent && active && !disabled && !steering;
  const showDrop = dragging && !active && !disabled;

  // `acpAgent` is part of the dependency list on purpose: switching agents
  // keeps the same conversation id, so id alone never re-ran this and the
  // model picker stayed empty until the first message.
  useEffect(() => {
    if (!conversation?.id) return;
    void refreshAgentCommands(conversation.id);
    void refreshAgentConfig(conversation.id);
  }, [
    conversation?.id,
    conversation?.acpAgent,
    refreshAgentCommands,
    refreshAgentConfig,
  ]);

  useEffect(() => {
    if (!active && conversation?.id) {
      void refreshAgentCommands(conversation.id);
      void refreshAgentConfig(conversation.id);
    }
  }, [
    active,
    conversation?.id,
    conversation?.acpAgent,
    refreshAgentCommands,
    refreshAgentConfig,
  ]);

  useEffect(() => {
    const textarea = ref.current;
    if (!textarea) return;
    textarea.style.height = "auto";
    textarea.style.height = `${Math.min(textarea.scrollHeight, 240)}px`;
  }, [value]);

  useEffect(() => {
    if (active || disabled) {
      setDragging(false);
      setDragCount(0);
    }
  }, [active, disabled]);

  useEffect(() => {
    // Browser fallback (and the Playwright harness): do not let a file drop
    // navigate away from the app. Native Tauri drops are handled below.
    if (window.__MCP_CHAT_MOCK__ || !("__TAURI_INTERNALS__" in window)) {
      const hasFiles = (event: DragEvent) =>
        Array.from(event.dataTransfer?.types ?? []).includes("Files");
      const onDragOver = (event: DragEvent) => {
        if (hasFiles(event)) event.preventDefault();
      };
      const onDrop = (event: DragEvent) => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        if (window.__MCP_CHAT_MOCK__) {
          useApp
            .getState()
            .toast("Drag and drop is available in the desktop app.", "info");
          return;
        }
        // Server mode: the browser owns the files, so upload them instead of
        // pretending we can read a path.
        const files = Array.from(event.dataTransfer?.files ?? []);
        if (files.length === 0) return;
        void (async () => {
          const stageFile = useApp.getState().stageFile;
          for (const file of files) await stageFile(file);
        })();
      };
      window.addEventListener("dragover", onDragOver);
      window.addEventListener("drop", onDrop);
      return () => {
        window.removeEventListener("dragover", onDragOver);
        window.removeEventListener("drop", onDrop);
      };
    }
    if (active || disabled) return;

    let unlisten: (() => void) | undefined;
    let cancelled = false;
    void getCurrentWebview()
      .onDragDropEvent((event) => {
        if (event.payload.type === "enter") {
          setDragCount(event.payload.paths.length);
          setDragging(true);
        } else if (event.payload.type === "over") {
          setDragging(true);
        } else if (event.payload.type === "leave") {
          setDragging(false);
          setDragCount(0);
        } else if (event.payload.type === "drop") {
          setDragging(false);
          setDragCount(0);
          if (event.payload.paths.length === 0) return;
          setAttaching(true);
          void stageAttachments(event.payload.paths).finally(() => {
            setAttaching(false);
            ref.current?.focus();
          });
        }
      })
      .then((stop) => {
        if (cancelled) {
          stop();
        } else {
          unlisten = stop;
        }
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [active, disabled, stageAttachments]);

  const submit = () => {
    const text = value.trim();
    if (disabled || steering) return;
    // `/compact [focus]` is a command, not a message. It must not reach the
    // model, not even as a steer message while a turn runs.
    const compact =
      conversation && pendingAttachments.length === 0
        ? parseCompactCommand(text)
        : null;
    if (compact) {
      // The draft stays until the user confirms, so Cancel loses nothing.
      openCompact(compact.focus);
      return;
    }
    if (active) {
      if (!hasContent) return;
      setValue("");
      setSteering(true);
      void steer(text).finally(() => setSteering(false));
      return;
    }
    if (!hasContent) return;
    setValue("");
    void send(text);
  };

  const onPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    const image = Array.from(event.clipboardData?.items ?? []).find(
      (item) => item.kind === "file" && item.type.startsWith("image/"),
    );
    const file = image?.getAsFile();
    if (file) {
      event.preventDefault();
      void stageImageFile(file);
      return;
    }
    if (window.__MCP_CHAT_MOCK__ || !("__TAURI_INTERNALS__" in window)) return;

    // WebKitGTK does not expose clipboard images through clipboardData on
    // Linux. When an image item is present without a blob, or the clipboard
    // has no text at all, ask the native clipboard reader for an image.
    if (!image) {
      const plain = event.clipboardData?.getData("text/plain") ?? "";
      const html = event.clipboardData?.getData("text/html") ?? "";
      if (plain.trim() || html.trim()) return;
    }
    event.preventDefault();
    void stageClipboardImage().finally(() => ref.current?.focus());
  };

  const chooseFiles = async () => {
    if (active || disabled || attaching) return;
    if (window.__MCP_CHAT_MOCK__) {
      useApp
        .getState()
        .toast("The native file picker is unavailable in the browser demo.", "info");
      return;
    }
    if (!("__TAURI_INTERNALS__" in window)) {
      // No native dialog in a browser, but a plain input works and the file is
      // uploaded through the same staging path.
      const input = document.createElement("input");
      input.type = "file";
      input.multiple = true;
      input.onchange = () => {
        const files = Array.from(input.files ?? []);
        if (files.length === 0) return;
        void (async () => {
          const stageFile = useApp.getState().stageFile;
          for (const file of files) await stageFile(file);
        })();
      };
      input.click();
      return;
    }
    setAttaching(true);
    try {
      const selected = await open({
        multiple: true,
        directory: false,
        title: "Attach files",
      });
      const paths =
        typeof selected === "string"
          ? [selected]
          : Array.isArray(selected)
            ? selected
            : [];
      if (paths.length > 0) await stageAttachments(paths);
    } catch (error) {
      useApp.getState().toast(String(error), "error");
    } finally {
      setAttaching(false);
    }
  };

  return (
    <div className="shrink-0 px-4 pb-4">
      {showDrop ? (
        <div
          className="pointer-events-none fixed inset-0 z-50 flex items-center justify-center p-6"
          style={{
            background: "color-mix(in srgb, var(--bg) 78%, transparent)",
            backdropFilter: "blur(3px)",
          }}
          role="status"
          aria-live="polite"
        >
          <div
            className="w-full max-w-md rounded-2xl border-2 border-dashed px-8 py-10 text-center shadow-xl"
            style={{
              borderColor: "var(--accent)",
              background: "var(--panel)",
            }}
          >
            <span
              className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl"
              style={{ background: "var(--accent-soft)", color: "var(--accent)" }}
            >
              <Upload size={22} />
            </span>
            <div className="mt-4 text-[15px] font-semibold">
              Drop {dragCount > 0 ? `${dragCount} file${dragCount === 1 ? "" : "s"}` : "files"} to attach
            </div>
            <div className="mt-1 text-[12.5px]" style={{ color: "var(--muted)" }}>
              Images, text and PDFs · up to 6 files · 25 MB total
            </div>
          </div>
        </div>
      ) : null}
      <div className="mx-auto w-full max-w-(--chat-width)">
        {limitReached && !active ? (
          <div
            className="mb-2 flex items-center justify-between gap-3 rounded-lg border px-3 py-2 text-[12.5px]"
            style={{ borderColor: "var(--border)", background: "var(--panel)" }}
          >
            <span style={{ color: "var(--muted)" }}>
              Tool step limit reached{step ? ` (${step.max})` : ""}. The model stopped with a summary.
            </span>
            <Button
              size="sm"
              variant="primary"
              onClick={() => void continueTurn()}
            >
              Continue
            </Button>
          </div>
        ) : null}
        {disabled ? (
          <div
            className="mb-2 flex items-center justify-between gap-3 rounded-lg border px-3 py-2 text-[12.5px]"
            style={{ borderColor: "var(--border)", background: "var(--panel)" }}
          >
            <span style={{ color: "var(--muted)" }}>
              Add a provider and API key to start chatting.
            </span>
            <button
              onClick={() => setView("settings")}
              className="focus-ring rounded px-1 font-medium"
              style={{ color: "var(--accent)" }}
            >
              Open settings
            </button>
          </div>
        ) : null}
        <div
          className={cn(
            "composer-shell rounded-2xl border p-2 transition",
            active && "opacity-95",
          )}
          style={{
            borderColor: "var(--border-strong)",
            background: "var(--panel)",
          }}
        >
          {pendingAttachments.length > 0 ? (
            <div className="px-1 pt-1.5">
              <AttachmentGrid
                attachments={pendingAttachments}
                compact
                onRemove={(id) => void removeAttachment(id)}
              />
            </div>
          ) : null}
          {contexts.length > 0 ? (
            <div className="flex flex-wrap gap-1.5 px-1 pt-1.5">
              {contexts.map((context) => {
                const range = contextRange(context);
                return (
                  <span
                    key={context.id}
                    className="flex max-w-full items-center gap-1.5 rounded-lg border px-2 py-1 text-[11px]"
                    style={{ borderColor: "var(--border)", background: "var(--panel-2)" }}
                    title={context.comment}
                  >
                    <FileText size={11} style={{ color: "var(--muted)" }} />
                    <span className="max-w-[260px] truncate font-mono">
                      {context.path}
                      {range}
                    </span>
                    {context.comment ? (
                      <span className="flex min-w-0 items-center gap-1" style={{ color: "var(--muted)" }}>
                        <MessageSquareText size={11} />
                        <span className="max-w-[180px] truncate">{context.comment}</span>
                      </span>
                    ) : null}
                    <button
                      type="button"
                      onClick={() => {
                        setEditingContextId(context.id);
                        setEditingComment(context.comment);
                      }}
                      className="focus-ring rounded p-0.5 hover:bg-[var(--panel)]"
                      title="Edit comment"
                      aria-label={`Edit context from ${context.path}`}
                    >
                      <Pencil size={11} />
                    </button>
                    <button
                      type="button"
                      onClick={() => removeContext(context.id)}
                      className="focus-ring rounded p-0.5 hover:bg-[var(--panel)]"
                      title="Remove context"
                      aria-label={`Remove context from ${context.path}`}
                    >
                      <X size={11} />
                    </button>
                  </span>
                );
              })}
            </div>
          ) : null}
          {editingContext ? (
            <div
              className="mx-1 mt-1.5 rounded-lg border p-2"
              style={{ borderColor: "var(--border)", background: "var(--panel-2)" }}
            >
              <div className="flex min-w-0 items-center gap-1.5 text-[11px]">
                <FileText size={11} style={{ color: "var(--muted)" }} />
                <span className="truncate font-mono">
                  {editingContext.path}
                  {contextRange(editingContext)}
                </span>
              </div>
              <textarea
                autoFocus
                value={editingComment}
                onChange={(event) => setEditingComment(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Escape") {
                    event.preventDefault();
                    setEditingContextId(null);
                  }
                  if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
                    event.preventDefault();
                    const text = editingComment.trim();
                    if (!text) return;
                    updateContextComment(editingContext.id, text);
                    setEditingContextId(null);
                  }
                }}
                aria-label="Edit file context comment"
                className={cn(inputClass, "mt-1.5 min-h-[56px] resize-y text-[11.5px]")}
                style={{ borderColor: "var(--border)" }}
              />
              <div className="mt-1.5 flex justify-end gap-1.5">
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setEditingContextId(null)}
                >
                  Cancel
                </Button>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={!editingComment.trim()}
                  onClick={() => {
                    updateContextComment(editingContext.id, editingComment.trim());
                    setEditingContextId(null);
                  }}
                >
                  Save comment
                </Button>
              </div>
            </div>
          ) : null}
          {isAcp ? (
            <div className="relative">
              <AgentCommandMenu
                draft={value}
                commands={agentCommands}
                onPick={(command) => {
                  setValue(`/${command.name}${command.inputHint ? " " : ""}`);
                  ref.current?.focus();
                }}
              />
            </div>
          ) : null}
          <textarea
            ref={ref}
            value={value}
            onChange={(event) => setValue(event.target.value)}
            onKeyDown={(event) => {
              // While the suggestion menu is open it owns arrows and Enter, so
              // the composer does not send a half-typed command.
              const menu = document.querySelector('[role="listbox"][aria-label="Agent commands"]');
              if (
                menu &&
                (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "Enter")
              ) {
                event.preventDefault();
                (menu as HTMLElement).focus();
                menu.dispatchEvent(
                  new KeyboardEvent("keydown", { key: event.key, bubbles: true }),
                );
                return;
              }
              if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) {
                event.preventDefault();
                submit();
              }
            }}
            onPaste={onPaste}
            rows={1}
            disabled={disabled}
            placeholder={
              disabled
                ? "Configure a provider first…"
                : isAcp
                  ? "Message the agent, or type / for its commands…"
                  : "Message the model…"
            }
            className="composer-input max-h-[200px] min-h-[38px] w-full resize-none bg-transparent px-2 py-1.5 leading-relaxed outline-none placeholder:text-[var(--faint)] disabled:cursor-not-allowed"
            style={{ fontSize: "calc(var(--chat-fs) - 1px)" }}
            title="Enter to send · Shift+Enter for a new line · drop or paste files"
            aria-label="Message"
          />
          <div className="relative mt-1 flex min-w-0 flex-wrap items-center gap-1 px-0.5 sm:flex-nowrap">
            <button
              type="button"
              onClick={() => void chooseFiles()}
              disabled={active || disabled || attaching}
              className="focus-ring flex h-7 w-7 shrink-0 items-center justify-center rounded-lg transition hover:bg-[var(--panel-2)] disabled:cursor-not-allowed disabled:opacity-40"
              style={{ color: "var(--muted)" }}
              title="Attach files or images — drop or paste them here"
              aria-label="Attach files or images"
            >
              {attaching ? (
                <Loader2 size={14} className="animate-spin" />
              ) : (
                <Paperclip size={14} />
              )}
            </button>
            <div className="flex min-w-0 flex-1 items-center gap-1">
              {conversation?.acpAgent ? (
                <AgentConfigPicker
                  conversation={conversation}
                  disabled={active}
                  categories={["model", "thought_level"]}
                />
              ) : (
                <ModelPicker conversation={conversation} disabled={active} />
              )}
            </div>
            <div className="ml-auto flex shrink-0 items-center gap-2">
              {active ? (
                <>
                  {hasContent || steering ? (
                    <button
                      onClick={submit}
                      disabled={!canSteer}
                      className="focus-ring flex h-7 w-7 shrink-0 items-center justify-center rounded-lg transition hover:brightness-95 disabled:cursor-not-allowed disabled:opacity-40"
                      style={{ background: "var(--accent)", color: "var(--accent-fg)" }}
                      title="Steer: stop the current turn and send this message"
                      aria-label="Steer message"
                    >
                      {steering ? (
                        <Loader2 size={13} className="animate-spin" />
                      ) : (
                        <ArrowUp size={14} strokeWidth={2.2} />
                      )}
                    </button>
                  ) : null}
                  <button
                    onClick={() => void stop()}
                    className="focus-ring flex h-7 w-7 shrink-0 items-center justify-center rounded-lg transition hover:brightness-95"
                    style={{ background: "var(--fg)", color: "var(--bg)" }}
                    title="Stop generating (Esc)"
                    aria-label="Stop generating"
                  >
                    <Square size={10} fill="currentColor" />
                  </button>
                </>
              ) : (
                <button
                  onClick={submit}
                  disabled={!canSend}
                  className="focus-ring flex h-7 w-7 shrink-0 items-center justify-center rounded-lg transition hover:brightness-95 disabled:cursor-not-allowed disabled:opacity-30"
                  style={{ background: "var(--accent)", color: "var(--accent-fg)" }}
                  title="Send (Enter)"
                  aria-label="Send message"
                >
                  <ArrowUp size={14} strokeWidth={2.2} />
                </button>
              )}
            </div>
          </div>
        </div>
        {/*
          Layer 2: compact per-chat pickers on the left and live session/context
          telemetry on the right without redundant static instructions.
        */}
        <div className="relative mt-1.5 flex min-w-0 flex-wrap items-center justify-between gap-x-2 gap-y-1 px-1">
          <div className="flex min-w-0 flex-wrap items-center gap-1">
            {conversation?.acpAgent ? (
              <AgentConfigPicker
                conversation={conversation}
                disabled={active}
                withoutCategories={["model", "thought_level"]}
              />
            ) : (
              <>
                <ReasoningPicker conversation={conversation} disabled={active} />
                <AutoApproveButton />
              </>
            )}
            {!isAcp || hasSecondaryAgentConfig ? (
              <span className="mx-0.5 hidden h-3 w-px sm:block" style={{ background: "var(--border)" }} />
            ) : null}
            <AgentPicker conversation={conversation} disabled={active} />
            {conversation?.acpAgent ? (
              <button
                type="button"
                onClick={() => setSessionPickerOpen(true)}
                disabled={active}
                className="focus-ring flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-transparent px-2 text-[11px] transition hover:bg-[var(--panel-2)] disabled:cursor-not-allowed disabled:opacity-50"
                style={{ color: "var(--muted)" }}
                title="Continue a session that already exists on the agent"
              >
                <History size={11} className="shrink-0" />
                <span className="truncate font-medium" style={{ color: "var(--fg)" }}>
                  Sessions
                </span>
              </button>
            ) : null}
            <WorkspacePicker conversation={conversation} disabled={active} />
          </div>
          {steering || active || usage ? (
            <span
              className={cn(
                "min-w-0 truncate rounded-md px-1.5 py-0.5 text-[10.5px] tabular-nums",
                !steering && !usage && !(active && step) && "hidden sm:inline",
              )}
              style={{ color: "var(--faint)", background: "var(--panel-2)" }}
            >
              {steering ? (
                "Steering… stopping current turn"
              ) : (
                <>
                  {active && step
                    ? step.max > 0
                      ? `step ${step.current}/${step.max}`
                      : `step ${step.current}`
                    : null}
                  {active ? (
                    <span className="hidden sm:inline">
                      {active && step ? " · " : ""}
                      Esc to stop
                      {usage ? " · " : ""}
                    </span>
                  ) : null}
                  {usage ? (
                    <>
                      {active && step ? <span className="sm:hidden"> · </span> : null}
                      {`ctx ~${formatTokens(usage.promptTokens)} / ${formatTokens(usage.contextWindow)}${
                        usage.cachedTokens && usage.cachedTokens > 0 && usage.promptTokens > 0
                          ? ` · cache ${Math.min(100, Math.round((usage.cachedTokens / usage.promptTokens) * 100))}%`
                          : ""
                      }${
                        usage.completionTokens > 0
                          ? ` · out ${formatTokens(usage.completionTokens)}`
                          : ""
                      }`}
                    </>
                  ) : null}
                </>
              )}
            </span>
          ) : null}
        </div>
      </div>
      {conversation ? (
        <AgentSessionPicker
          conversation={conversation}
          open={sessionPickerOpen}
          onClose={() => setSessionPickerOpen(false)}
        />
      ) : null}
    </div>
  );
}
