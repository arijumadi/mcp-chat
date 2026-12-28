import { memo, useRef, useState } from "react";
import { AlertTriangle, RotateCcw, Undo2 } from "lucide-react";
import type { MessageWithParts, Part } from "@/lib/types";
import { parsePayload, partText, useApp } from "@/app/store";
import { Markdown } from "@/components/Markdown";
import { Button } from "@/components/Button";
import { Modal } from "@/components/Modal";
import { ToolCard } from "./ToolCard";
import { ThoughtRow } from "./ThoughtRow";
import { thoughtDuration } from "./activity";
import { formatMessageDateTime } from "@/lib/format";
import { CopyButton } from "./CopyButton";
import { AttachmentGrid, attachmentsFromParts } from "./Attachments";

/**
 * A message's parts are only mutated by the store when that message changes, so
 * reference equality is the right check. Without this, every token re-rendered
 * and re-parsed the whole history -- measured at 46 long tasks in 10 seconds on
 * a 40-message transcript.
 */
export const MessageItem = memo(function MessageItem({
  message,
  canRetry,
  partsOverride,
  hideThinking,
}: {
  message: MessageWithParts;
  canRetry: boolean;
  partsOverride?: Part[];
  hideThinking?: boolean;
}) {
  const regenerate = useApp((state) => state.regenerate);
  const revertMessage = useApp((state) => state.revertMessage);
  const status = useApp((state) => state.status);
  const busy = [
    "thinking",
    "streaming",
    "compacting",
    "waiting_approval",
    "running_tool",
  ].includes(status);
  const copyRoot = useRef<HTMLDivElement>(null);
  const [confirmRevert, setConfirmRevert] = useState(false);
  if (message.role === "tool") return null;

  if (message.role === "user") {
    const parts = partsOverride ?? message.parts;
    const text = parts
      .filter((part) => part.kind === "text")
      .map(partText)
      .join("");
    const attachments = attachmentsFromParts(parts);
    const contexts = parts
      .filter((part) => part.kind === "context")
      .map((part) => parsePayload(part) as Record<string, unknown>);
    return (
      <>
        <div className="animate-in flex justify-end py-(--message-py)">
          <div
            className="group relative flex max-w-[85%] flex-col items-end"
            data-testid="user-message"
            data-message-id={message.id}
          >
          {attachments.length > 0 ? (
            <div className="mb-1.5 max-w-full">
              <AttachmentGrid attachments={attachments} align="end" />
            </div>
          ) : null}
          {contexts.length > 0 ? (
            <div className="mb-1.5 flex max-w-full flex-col items-end gap-1">
              {contexts.map((context, index) => {
                const path = String(context.path ?? "");
                const start = typeof context.startLine === "number" ? context.startLine : null;
                const end = typeof context.endLine === "number" ? context.endLine : null;
                const range =
                  start == null ? "" : start === end ? `:${start}` : `:${start}-${end}`;
                return (
                  <div
                    key={`${path}-${start ?? "file"}-${index}`}
                    className="max-w-full rounded-lg border px-2.5 py-1.5 text-left text-[11px]"
                    style={{ borderColor: "var(--border)", background: "var(--panel-2)" }}
                  >
                    <div className="font-mono" style={{ color: "var(--muted)" }}>
                      {path}{range}
                    </div>
                    {context.comment ? (
                      <div className="mt-0.5 whitespace-pre-wrap">{String(context.comment)}</div>
                    ) : null}
                  </div>
                );
              })}
            </div>
          ) : null}
          {text ? (
            <div
              data-testid="user-text"
              className="min-w-0 max-w-full rounded-2xl rounded-br-md px-4 py-2.5 text-[length:var(--fs-user)] whitespace-pre-wrap"
              style={{
                background: "var(--user)",
                overflowWrap: "anywhere",
                wordBreak: "break-word",
              }}
            >
              {text}
            </div>
          ) : null}
          <div
            className="absolute top-full right-0 z-10 mt-0.5 flex h-6 items-center justify-end gap-0.5 rounded-lg border px-1.5 opacity-0 shadow-sm transition group-hover:opacity-100 group-focus-within:opacity-100"
            style={{ background: "var(--panel)", borderColor: "var(--border)" }}
          >
            <span
              className="mr-1 text-[length:var(--fs-meta)] tabular-nums"
              style={{ color: "var(--muted)" }}
            >
              {formatMessageDateTime(message.createdAt)}
            </span>
            {text ? <CopyButton payload={() => ({ text })} /> : null}
            {!busy ? (
              <button
                type="button"
                onClick={() => setConfirmRevert(true)}
                className="focus-ring flex h-6 w-6 items-center justify-center rounded-md transition hover:bg-[var(--panel-2)] hover:text-[var(--fg)]"
                style={{ color: "var(--muted)" }}
                title="Revert to this message"
                aria-label="Revert message"
              >
                <Undo2 size={12} />
              </button>
            ) : null}
            </div>
          </div>
        </div>
        <Modal
          open={confirmRevert}
          onClose={() => setConfirmRevert(false)}
          width="sm"
          title="Revert to this message?"
          subtitle="This removes this message and everything after it."
          footer={
            <>
              <Button size="sm" variant="ghost" onClick={() => setConfirmRevert(false)}>
                Cancel
              </Button>
              <Button
                size="sm"
                variant="danger"
                onClick={() => {
                  setConfirmRevert(false);
                  void revertMessage(message.id);
                }}
              >
                Revert
              </Button>
            </>
          }
        >
          <p className="text-[length:var(--fs-status)] leading-relaxed" style={{ color: "var(--muted)" }}>
            The message text will be placed back in the composer so you can edit
            and send it again.
          </p>
        </Modal>
      </>
    );
  }

  const parts = partsOverride ?? message.parts;
  const streaming = message.status === "streaming";
  const textParts = parts.filter(
    (part) => part.kind === "text" && partText(part).trim().length > 0,
  );
  const copyText = textParts
    .map(partText)
    .join("\n\n")
    .trim();
  const copyPayload = () => {
    const nodes = copyRoot.current?.querySelectorAll<HTMLElement>(
      "[data-markdown-copy]",
    );
    if (!nodes || nodes.length === 0) return { text: copyText };
    const holder = document.createElement("div");
    holder.style.position = "fixed";
    holder.style.left = "-10000px";
    holder.style.top = "0";
    holder.style.width = "720px";
    holder.style.pointerEvents = "none";
    document.body.appendChild(holder);
    const htmlParts: string[] = [];
    try {
      for (const node of nodes) {
        const clone = node.cloneNode(true) as HTMLElement;
        clone
          .querySelectorAll("button, .stream-cursor")
          .forEach((element) => element.remove());
        htmlParts.push(clone.innerHTML);
        holder.appendChild(clone);
      }
      const plain = (holder.innerText || holder.textContent || "").trim();
      return {
        text: plain || copyText,
        html: htmlParts.join("\n"),
      };
    } finally {
      holder.remove();
    }
  };
  const lastTextId = textParts.at(-1)?.id ?? null;
  const hasVisible = parts.some((part) =>
    part.kind === "text"
      ? partText(part).trim().length > 0
      : ["reasoning", "tool_call", "error", "summary"].includes(part.kind),
  );

  return (
    <div ref={copyRoot} className="group relative animate-in py-(--message-py)">
      {!hasVisible && streaming && !hideThinking ? <Thinking /> : null}
      {parts.map((part) => {
        if (part.kind === "text") {
          const text = partText(part);
          if (!text.trim()) return null;
          return (
            <div key={part.id} className="relative" data-markdown-copy>
              <Markdown
                text={text}
                streaming={streaming && part.id === lastTextId}
              />
            </div>
          );
        }
        if (part.kind === "reasoning") {
          return <Reasoning key={part.id} part={part} streaming={streaming} />;
        }
        if (part.kind === "tool_call") {
          return <ToolCard key={part.id} part={part} />;
        }
        if (part.kind === "error") {
          const payload = parsePayload(part);
          const text = String(payload.message ?? message.error ?? "Something went wrong.");
          return (
            <div
              key={part.id}
              className="my-2.5 rounded-xl border px-3.5 py-3 text-[length:var(--fs-status)]"
              style={{
                borderColor: "color-mix(in srgb, var(--danger) 40%, var(--border))",
                background: "var(--danger-soft)",
                color: "var(--fg)",
              }}
            >
              <div className="flex items-start gap-2">
                <AlertTriangle
                  size={15}
                  className="mt-0.5 shrink-0"
                  style={{ color: "var(--danger)" }}
                />
                <div className="min-w-0 flex-1">
                  <div className="font-medium">The turn failed</div>
                  <div className="mt-0.5 whitespace-pre-wrap" style={{ color: "var(--muted)" }}>
                    {text}
                  </div>
                  {canRetry ? (
                    <div className="mt-2">
                      <Button
                        size="sm"
                        variant="secondary"
                        icon={<RotateCcw size={12} />}
                        onClick={() => void regenerate()}
                      >
                        Retry
                      </Button>
                    </div>
                  ) : null}
                </div>
              </div>
            </div>
          );
        }
        if (part.kind === "summary") {
          const payload = parsePayload(part);
          return (
            <details
              key={part.id}
              className="my-2 rounded-lg border px-3 py-2 text-[length:var(--fs-row)]"
              style={{ borderColor: "var(--border)", background: "var(--panel)" }}
            >
              <summary className="cursor-pointer select-none" style={{ color: "var(--muted)" }}>
                Earlier conversation summary
              </summary>
              <div className="mt-2 whitespace-pre-wrap" style={{ color: "var(--muted)" }}>
                {String(payload.text ?? "")}
              </div>
            </details>
          );
        }
        return null;
      })}

      {message.status === "interrupted" ? (
        <div className="mt-1 text-[length:var(--fs-mono)]" style={{ color: "var(--faint)" }}>
          Interrupted — the partial answer was kept.
        </div>
      ) : null}
      {message.status === "error" && !parts.some((part) => part.kind === "error") ? (
        <div className="mt-1 text-[length:var(--fs-row)]" style={{ color: "var(--danger)" }}>
          {message.error ?? "The turn failed."}
        </div>
      ) : null}
      {copyText ? (
        <div
          className="absolute right-0 -bottom-2 z-10 flex h-6 items-center rounded-lg border px-1 opacity-0 shadow-sm transition group-hover:opacity-100 group-focus-within:opacity-100"
          style={{ background: "var(--panel)", borderColor: "var(--border)" }}
        >
          <CopyButton payload={copyPayload} />
        </div>
      ) : null}
    </div>
  );
});

function Thinking() {
  return (
    <div
      className="flex items-center gap-2 py-1 text-[length:var(--fs-status)]"
      style={{ color: "var(--muted)" }}
    >
      <span className="pulse-dot inline-block h-1.5 w-1.5 rounded-full bg-[var(--accent)]" />
      <span className="pulse-dot inline-block h-1.5 w-1.5 rounded-full bg-[var(--accent)] [animation-delay:150ms]" />
      <span className="pulse-dot inline-block h-1.5 w-1.5 rounded-full bg-[var(--accent)] [animation-delay:300ms]" />
      <span className="ml-1">Thinking…</span>
    </div>
  );
}

function Reasoning({ part, streaming }: { part: Part; streaming: boolean }) {
  const payload = parsePayload(part);
  const text = String(payload.text ?? "");
  if (!text) return null;
  return <ThoughtRow text={text} duration={thoughtDuration(payload)} streaming={streaming} />;
}
