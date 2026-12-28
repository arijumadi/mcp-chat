import { memo, useEffect, useId, useRef, useState } from "react";
import { AlertCircle, ChevronDown, Loader2 } from "lucide-react";
import type { MessageWithParts, Part } from "@/lib/types";
import { parsePayload, partText } from "@/app/store";
import { formatDuration } from "@/lib/format";
import { MessageItem } from "./MessageItem";
import { ToolCard } from "./ToolCard";
import { ThoughtRow } from "./ThoughtRow";
import { thoughtDuration } from "./activity";

interface WorkItem {
  part: Part;
  message: MessageWithParts;
}

type TurnSegment =
  | {
      key: string;
      kind: "prose";
      parts: Part[];
      streaming: boolean;
    }
  | {
      key: string;
      kind: "work";
      items: WorkItem[];
    };

function buildSegments(messages: MessageWithParts[]): {
  segments: TurnSegment[];
  errorParts: Part[];
} {
  const segments: TurnSegment[] = [];
  const errorParts: Part[] = [];

  for (const message of messages) {
    for (const part of message.parts) {
      if (part.kind === "reasoning" || part.kind === "tool_call") {
        const tail = segments[segments.length - 1];
        if (tail?.kind === "work") {
          tail.items.push({ part, message });
        } else {
          segments.push({
            key: `work-${part.id}`,
            kind: "work",
            items: [{ part, message }],
          });
        }
      } else if (part.kind === "text") {
        if (!partText(part).trim()) continue;
        const tail = segments[segments.length - 1];
        if (tail?.kind === "prose") {
          tail.parts.push(part);
          tail.streaming = tail.streaming || message.status === "streaming";
        } else {
          segments.push({
            key: `prose-${part.id}`,
            kind: "prose",
            parts: [part],
            streaming: message.status === "streaming",
          });
        }
      } else if (part.kind === "error") {
        errorParts.push(part);
      }
    }
  }

  return { segments, errorParts };
}

function WorkSegment({
  items,
  isLastSegment,
  streamingTail,
  turnActive,
}: {
  items: WorkItem[];
  isLastSegment: boolean;
  streamingTail: MessageWithParts | undefined;
  turnActive: boolean;
}) {
  // Completed activity collapses to 1 summary line unless an error occurred.
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const listId = useId();

  const toolCount = items.reduce((count, item) => {
    if (item.part.kind !== "tool_call") return count;
    const payload = parsePayload(item.part);
    const name = payload.name;
    if (name === "mcp_search_tools" || name === "mcp_get_tool_schema") {
      return count;
    }
    if (name === "mcp_execute") {
      const args = payload.args as Record<string, unknown> | undefined;
      const calls = args?.calls;
      return count + (Array.isArray(calls) ? calls.length : 1);
    }
    return count + 1;
  }, 0);
  const thoughtCount = items.filter((item) => item.part.kind === "reasoning").length;
  const toolCalls = items
    .filter((item) => item.part.kind === "tool_call")
    .map((item) => parsePayload(item.part));
  const failedCount = toolCalls.filter((payload) =>
    ["error", "aborted"].includes(String(payload.state ?? "")),
  ).length;
  const runningTool = toolCalls.find((payload) =>
    ["streaming", "queued", "running"].includes(String(payload.state ?? "")),
  );
  const started = toolCalls
    .map((payload) => Number(payload.startedAt ?? 0))
    .filter((value) => value > 0);
  const ended = toolCalls
    .map((payload) => Number(payload.endedAt ?? 0))
    .filter((value) => Number.isFinite(value) && value > 0);
  const duration =
    started.length > 0 && ended.length > 0
      ? Math.max(0, Math.max(...ended) - Math.min(...started))
      : 0;

  const activeTail = turnActive || Boolean(streamingTail);
  const running =
    (isLastSegment && activeTail) ||
    items.some((item) => {
      if (item.part.kind !== "tool_call") return false;
      const payload = parsePayload(item.part);
      return (
        payload.approval === "pending" ||
        ["streaming", "queued", "running"].includes(String(payload.state ?? ""))
      );
    });

  const hasError = items.some((item) => {
    if (item.part.kind !== "tool_call") return false;
    return ["error", "aborted"].includes(
      String(parsePayload(item.part).state ?? ""),
    );
  });

  const prevRunning = useRef(running);
  useEffect(() => {
    if (prevRunning.current && !running) {
      setManualOpen(hasError);
    } else if (!prevRunning.current && running) {
      setManualOpen(null);
    }
    prevRunning.current = running;
  }, [running, hasError]);

  const open = manualOpen ?? (running || hasError);
  const summary =
    toolCount > 0
      ? `Used ${toolCount} tool${toolCount === 1 ? "" : "s"}${
          failedCount > 0 ? ` · ${failedCount} failed` : ""
        }${duration >= 1_000 ? ` · ${formatDuration(duration)}` : ""}`
      : thoughtCount > 0
        ? `${thoughtCount} thought${thoughtCount === 1 ? "" : "s"}`
        : "Activity";
  const activeKind = streamingTail?.parts.at(-1)?.kind;
  const thinking =
    isLastSegment &&
    activeTail &&
    !runningTool &&
    (!streamingTail || !activeKind || activeKind === "reasoning");

  return (
    <div>
      <button
        type="button"
        onClick={() => setManualOpen(!open)}
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        className="focus-ring mb-0.5 flex w-full items-center gap-2 rounded-lg px-2 py-(--row-py) text-left transition-colors hover:bg-[var(--panel-2)]"
        style={{ color: "var(--muted)", fontSize: "var(--chat-fs)" }}
      >
        <span className="font-medium">{summary}</span>
        {thinking ? (
          <span className="flex items-center gap-1 text-[length:var(--fs-meta)]">
            <Loader2
              size={12}
              className="animate-spin"
              style={{ color: "var(--warn)" }}
            />
            Thinking…
          </span>
        ) : runningTool ? (
          <span className="flex min-w-0 items-center gap-1 text-[length:var(--fs-meta)]">
            <Loader2
              size={12}
              className="animate-spin"
              style={{ color: "var(--warn)" }}
            />
            <span className="max-w-[180px] truncate">
              Running {String(runningTool.name ?? "tool")}
            </span>
          </span>
        ) : running ? (
          <Loader2
            size={12}
            className="animate-spin"
            style={{ color: "var(--warn)" }}
          />
        ) : null}
        {hasError ? (
          <AlertCircle size={12} style={{ color: "var(--danger)" }} />
        ) : null}
        <span
          className="ml-auto flex items-center gap-1 text-[length:var(--fs-meta)]"
          style={{ color: "var(--faint)" }}
        >
          {open ? "Hide" : "Show"}
          <ChevronDown
            size={12}
            aria-hidden
            className={open ? "transition" : "-rotate-90 transition"}
          />
        </span>
      </button>

      {open ? (
        <div
          id={listId}
          className="mt-0.5 mb-2 ml-2 border-l pl-2.5"
          style={{ borderColor: "var(--border)" }}
        >
          {items.map((item) =>
            item.part.kind === "reasoning" ? (
              <ThoughtRow
                key={item.part.id}
                text={partText(item.part)}
                duration={thoughtDuration(parsePayload(item.part))}
                streaming={item.message.status === "streaming"}
              />
            ) : (
              <ToolCard key={item.part.id} part={item.part} />
            ),
          )}
        </div>
      ) : null}
    </div>
  );
}

/**
 * Consecutive assistant messages, rendered as one turn.
 *
 * Prose segments (`text`) stay visible in chronological order around collapsible
 * `work` segments (`reasoning` + `tool_call`), so text streamed before or
 * between tool calls never vanishes when tools run or collapse.
 */
export const AssistantTurn = memo(
  function AssistantTurn({
    messages,
    canRetry,
    turnActive = false,
  }: {
    messages: MessageWithParts[];
    canRetry: boolean;
    turnActive?: boolean;
  }) {
    const last = messages[messages.length - 1];
    if (!last) return null;

    const { segments, errorParts } = buildSegments(messages);
    const streamingTail = [...messages]
      .reverse()
      .find((message) => message.status === "streaming");
    const lastSegment = segments[segments.length - 1];
    const attachErrorsToLastProse = lastSegment?.kind === "prose";
    const needsTrailingStatusItem =
      !attachErrorsToLastProse &&
      (errorParts.length > 0 ||
        last.status === "error" ||
        last.status === "interrupted");

    return (
      <div className="animate-in py-(--turn-py)">
        {segments.map((segment, index) => {
          const isLast = index === segments.length - 1;
          if (segment.kind === "work") {
            return (
              <WorkSegment
                key={segment.key}
                items={segment.items}
                isLastSegment={isLast}
                streamingTail={streamingTail}
                turnActive={turnActive}
              />
            );
          }

          const isFinalProse = isLast && attachErrorsToLastProse;
          const partsOverride = isFinalProse
            ? [...segment.parts, ...errorParts]
            : segment.parts;
          const syntheticMessage = isFinalProse
            ? last
            : {
                ...last,
                id: `${last.id}-${segment.key}`,
                status: segment.streaming ? "streaming" : "completed",
                error: null,
              };

          return (
            <MessageItem
              key={segment.key}
              message={syntheticMessage}
              partsOverride={partsOverride}
              canRetry={isFinalProse && canRetry}
              hideThinking
            />
          );
        })}

        {needsTrailingStatusItem ? (
          <MessageItem
            message={last}
            partsOverride={errorParts}
            canRetry={canRetry}
            hideThinking
          />
        ) : null}
      </div>
    );
  },
  // Shallow array comparison: same length, same message objects in the same
  // order. The store never mutates a message in place, it replaces it.
  (prev, next) =>
    prev.canRetry === next.canRetry &&
    prev.turnActive === next.turnActive &&
    prev.messages.length === next.messages.length &&
    prev.messages.every((message, index) => message === next.messages[index]),
);
