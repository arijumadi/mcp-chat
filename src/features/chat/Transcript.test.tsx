import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import { Transcript } from "./Transcript";
import { useApp } from "@/app/store";
import type { MessageWithParts, Part } from "@/lib/types";

function makePart(id: string, messageId: string, kind: string, payload: unknown): Part {
  return {
    id,
    messageId,
    idx: 0,
    kind,
    payloadJson: JSON.stringify(payload),
  };
}

function makeMessage(
  id: string,
  role: "user" | "assistant",
  parts: Part[],
  status = "completed",
): MessageWithParts {
  return {
    id,
    conversationId: "c1",
    role,
    status,
    createdAt: 0,
    error: null,
    parts,
  };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useApp.setState({
    activeId: null,
    messages: [],
    messageHasMore: false,
    status: "idle",
  });
});

describe("Transcript", () => {
  it("suppresses the Waiting for the first token banner and keeps the work group open between multi-step tool calls", () => {
    const userMsg = makeMessage("u1", "user", [
      makePart("up1", "u1", "text", { text: "Check two things" }),
    ]);
    const step1Msg = makeMessage(
      "m1",
      "assistant",
      [
        makePart("p1", "m1", "tool_call", {
          callId: "call1",
          name: "echo",
          server: "Mock",
          args: { text: "one" },
          state: "completed",
        }),
      ],
      "completed",
    );

    useApp.setState({
      activeId: "c1",
      messages: [userMsg, step1Msg],
      messageHasMore: false,
      status: "streaming",
    });

    render(<Transcript />);

    expect(screen.queryByText("Waiting for the first token…")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Used 1 tool/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(screen.getByText("Thinking…")).toBeInTheDocument();

    act(() => {
      useApp.setState({ status: "idle" });
    });

    expect(screen.getByRole("button", { name: /Used 1 tool/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    expect(screen.queryByText("Thinking…")).not.toBeInTheDocument();
  });
});
