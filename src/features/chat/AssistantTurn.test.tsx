import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { installFakeScroll, removeFakeScroll } from "@/test/fakeScroll";
import { AssistantTurn } from "./AssistantTurn";
import type { MessageWithParts, Part } from "@/lib/types";

function part(id: string, kind: string, payload: unknown): Part {
  return {
    id,
    messageId: "unused",
    idx: 0,
    kind,
    payloadJson: JSON.stringify(payload),
  };
}

function assistant(
  id: string,
  parts: Part[],
  status = "completed",
): MessageWithParts {
  return {
    id,
    conversationId: "c1",
    role: "assistant",
    createdAt: Date.now(),
    status,
    error: null,
    parts,
  };
}

beforeEach(installFakeScroll);

afterEach(() => {
  cleanup();
  removeFakeScroll();
});

describe("AssistantTurn", () => {
  it("collapses completed activity to one summary row by default and keeps pre-tool text visible", () => {
    const messages = [
      assistant("m1", [
        part("p1-note", "text", { text: "A pre-tool narration." }),
        part("p1", "reasoning", { text: "think one" }),
        part("p2", "tool_call", {
          callId: "call1",
          name: "echo",
          server: "Mock",
          args: { text: "hi" },
          state: "completed",
        }),
      ]),
      assistant("m2", [
        part("p3", "reasoning", { text: "think two" }),
        part("p4", "tool_call", {
          callId: "call2",
          name: "add",
          server: "Mock",
          args: { a: 1, b: 2 },
          state: "completed",
        }),
      ]),
      assistant("m3", [part("p5", "text", { text: "Final answer is here." })]),
    ];

    render(<AssistantTurn messages={messages} canRetry={false} />);

    // Completed turns collapse consecutive tools/thoughts to one summary header,
    // while both pre-tool text and the final answer remain visible in order.
    const summary = screen.getByRole("button", { name: /Used 2 tools/ });
    expect(summary).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /echo/ })).not.toBeInTheDocument();
    expect(screen.getByText("A pre-tool narration.")).toBeInTheDocument();
    expect(screen.getByText("Final answer is here.")).toBeInTheDocument();

    fireEvent.click(summary);
    expect(summary).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: /echo/ })).toHaveTextContent("text=hi");
    expect(screen.getByRole("button", { name: /add/ })).toHaveTextContent("a=1 b=2");
    expect(screen.getAllByRole("button", { name: /Thought/ })).toHaveLength(2);

    // Every row inside still starts collapsed: no thought text, arguments or results.
    expect(screen.queryByText("think one")).not.toBeInTheDocument();
    expect(screen.queryByText("think two")).not.toBeInTheDocument();
    expect(screen.queryByText("Arguments")).not.toBeInTheDocument();
  });

  it("keeps streamed text visible even when a tool call runs afterwards with no follow-up text", () => {
    const streaming = [
      assistant(
        "m1",
        [
          part("p1", "text", { text: "Here is my analysis before saving." }),
          part("p2", "tool_call", {
            callId: "call1",
            name: "echo",
            server: "Mock",
            args: { text: "save" },
            state: "running",
          }),
        ],
        "streaming",
      ),
    ];
    const completed = [
      assistant("m1", [
        part("p1", "text", { text: "Here is my analysis before saving." }),
        part("p2", "tool_call", {
          callId: "call1",
          name: "echo",
          server: "Mock",
          args: { text: "save" },
          state: "completed",
        }),
      ]),
    ];

    const { rerender } = render(<AssistantTurn messages={streaming} canRetry={false} />);
    expect(screen.getByText("Here is my analysis before saving.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Used 1 tool/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );

    rerender(<AssistantTurn messages={completed} canRetry={false} />);
    expect(screen.getByText("Here is my analysis before saving.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Used 1 tool/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
  });

  it("expands a thought and a tool independently", () => {
    render(
      <AssistantTurn
        messages={[
          assistant("m1", [
            part("p1", "reasoning", { text: "think one" }),
            part("p2", "tool_call", {
              callId: "call1",
              name: "echo",
              server: "Mock",
              args: { text: "hi" },
              state: "completed",
            }),
          ]),
        ]}
        canRetry={false}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /Used 1 tool/ }));
    fireEvent.click(screen.getByRole("button", { name: /Thought/ }));
    expect(screen.getByText("think one")).toBeInTheDocument();
    expect(screen.queryByText("Arguments")).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: /echo/ }));
    expect(screen.getByText("Arguments")).toBeInTheDocument();
    expect(screen.getByText("think one")).toBeInTheDocument();
  });

  it("lets the header hide and show the whole list of rows", () => {
    render(
      <AssistantTurn
        messages={[
          assistant("m1", [
            part("p1", "tool_call", {
              callId: "call1",
              name: "echo",
              server: "Mock",
              args: { text: "hi" },
              state: "completed",
            }),
            part("p2", "text", { text: "Done." }),
          ]),
        ]}
        canRetry={false}
      />,
    );
    const header = screen.getByRole("button", { name: /Used 1 tool/ });
    expect(header).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /echo/ })).not.toBeInTheDocument();
    expect(screen.getByText("Done.")).toBeInTheDocument();
    fireEvent.click(header);
    expect(header).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: /echo/ })).toBeInTheDocument();
    fireEvent.click(header);
    expect(header).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /echo/ })).not.toBeInTheDocument();
  });

  it("shows an edit row with change counts and opens its diff in one click", () => {
    render(
      <AssistantTurn
        messages={[
          assistant("m1", [
            part("p1", "tool_call", {
              callId: "call1",
              name: "edit",
              server: "mcp-chat",
              args: { filePath: "src/app.ts" },
              state: "completed",
              diff: "--- a/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1 @@\n-old\n+new\n",
            }),
          ]),
        ]}
        canRetry={false}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: /Used 1 tool/ }));
    const row = screen.getByRole("button", { name: /Edit/ });
    expect(row).toHaveTextContent("src/app.ts");
    expect(row).toHaveTextContent("+1 \u22121");
    expect(screen.queryByText("-old")).not.toBeInTheDocument();
    // One click on the row shows the colored diff; there is no second toggle.
    fireEvent.click(row);
    expect(screen.getByText("-old")).toHaveClass("diff-line-removed");
    expect(screen.getByText("+new")).toHaveClass("diff-line-added");
    expect(screen.queryByText("Arguments")).not.toBeInTheDocument();
  });

  it("reports failed tool calls and total duration", () => {
    render(
      <AssistantTurn
        messages={[
          assistant("m1", [
            part("p1", "tool_call", {
              callId: "call1",
              name: "echo",
              server: "Mock",
              args: { text: "hi" },
              state: "error",
              startedAt: 1_000,
              endedAt: 2_500,
            }),
            part("p2", "tool_call", {
              callId: "call2",
              name: "add",
              server: "Mock",
              args: { a: 1, b: 2 },
              state: "completed",
              startedAt: 1_000,
              endedAt: 2_500,
            }),
          ]),
        ]}
        canRetry={false}
      />,
    );
    const summary = screen.getByRole("button", {
      name: /Used 2 tools · 1 failed · 1.5s/,
    });
    expect(summary).toBeInTheDocument();
    // Errors stay open so the failure is immediately visible.
    expect(summary).toHaveAttribute("aria-expanded", "true");
  });

  it("stays open while running and auto-collapses when the turn finishes cleanly", () => {
    const running = [
      assistant(
        "m1",
        [
          part("p1", "tool_call", {
            callId: "call1",
            name: "echo",
            server: "Mock",
            args: { text: "hi" },
            state: "running",
          }),
        ],
        "streaming",
      ),
    ];
    const completed = [
      assistant("m1", [
        part("p1", "tool_call", {
          callId: "call1",
          name: "echo",
          server: "Mock",
          args: { text: "hi" },
          state: "completed",
        }),
        part("p2", "text", { text: "Done." }),
      ]),
    ];

    const { rerender } = render(<AssistantTurn messages={running} canRetry={false} />);
    const header = screen.getByRole("button", { name: /Used 1 tool/ });
    expect(header).toHaveAttribute("aria-expanded", "true");
    expect(screen.getByRole("button", { name: /Mock\/echo/ })).toBeInTheDocument();

    rerender(<AssistantTurn messages={completed} canRetry={false} />);
    expect(header).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /Mock\/echo/ })).not.toBeInTheDocument();
    expect(screen.getByText("Done.")).toBeInTheDocument();
  });

  it("names the tool that is currently running", () => {
    render(
      <AssistantTurn
        messages={[
          assistant(
            "m1",
            [
              part("p1", "tool_call", {
                callId: "call1",
                name: "echo",
                server: "Mock",
                args: { text: "hi" },
                state: "running",
              }),
            ],
            "streaming",
          ),
        ]}
        canRetry={false}
      />,
    );
    expect(screen.getByText("Running echo")).toBeInTheDocument();
  });

  it("shows thoughts when there are no tool calls", () => {
    render(
      <AssistantTurn
        messages={[
          assistant("m1", [
            part("p1", "reasoning", { text: "think one" }),
            part("p2", "reasoning", { text: "think two" }),
          ]),
        ]}
        canRetry={false}
      />,
    );
    const header = screen.getByRole("button", { name: /2 thoughts/ });
    expect(header).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(header);
    expect(screen.getAllByRole("button", { name: /^Thought/ })).toHaveLength(2);
    expect(screen.queryByText("think one")).not.toBeInTheDocument();
    expect(screen.queryByText(/Used .* tools/)).not.toBeInTheDocument();
  });

  it("shows Thinking while reasoning is streaming", () => {
    render(
      <AssistantTurn
        messages={[
          assistant(
            "m1",
            [part("p1", "reasoning", { text: "working..." })],
            "streaming",
          ),
        ]}
        canRetry={false}
      />,
    );
    expect(screen.getByText("Thinking…")).toBeInTheDocument();
  });

  it("makes a thought follow its text only while its own message is streaming", () => {
    const text = "x".repeat(400);
    const turn = (status: string) => (
      <AssistantTurn
        messages={[assistant("m1", [part("p1", "reasoning", { text })], status)]}
        canRetry={false}
      />
    );
    const { unmount } = render(turn("streaming"));
    fireEvent.click(screen.getByRole("button", { name: /^Thought/ }));
    expect(screen.getByRole("region", { name: "Thought text" }).scrollTop).toBe(300);
    unmount();

    // A finished message opens at the top.
    render(turn("completed"));
    fireEvent.click(screen.getByRole("button", { name: /1 thought/ }));
    fireEvent.click(screen.getByRole("button", { name: /^Thought/ }));
    expect(screen.getByRole("region", { name: "Thought text" }).scrollTop).toBe(0);
  });

  it("keeps the work group open with Thinking… across consecutive completed tool steps while the turn is active", () => {
    const step1Gap = [
      assistant(
        "m1",
        [
          part("p1", "tool_call", {
            callId: "call1",
            name: "echo",
            server: "Mock",
            args: { text: "one" },
            state: "completed",
          }),
        ],
        "completed",
      ),
    ];

    const { rerender } = render(
      <AssistantTurn messages={step1Gap} canRetry={false} turnActive />,
    );
    expect(screen.getByRole("button", { name: /Used 1 tool/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(screen.getByText("Thinking…")).toBeInTheDocument();

    // When step 2 streams another tool call, the group stays open without flashing closed.
    const step2Running = [
      ...step1Gap,
      assistant(
        "m2",
        [
          part("p2", "tool_call", {
            callId: "call2",
            name: "add",
            server: "Mock",
            args: { a: 1, b: 2 },
            state: "running",
          }),
        ],
        "streaming",
      ),
    ];
    rerender(<AssistantTurn messages={step2Running} canRetry={false} turnActive />);
    expect(screen.getByRole("button", { name: /Used 2 tools/ })).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(screen.getByText("Running add")).toBeInTheDocument();

    // Once the final answer starts or the turn finishes, the work group collapses.
    const finished = [
      ...step1Gap,
      assistant(
        "m2",
        [
          part("p2", "tool_call", {
            callId: "call2",
            name: "add",
            server: "Mock",
            args: { a: 1, b: 2 },
            state: "completed",
          }),
          part("p3", "text", { text: "Result is 3." }),
        ],
        "completed",
      ),
    ];
    rerender(<AssistantTurn messages={finished} canRetry={false} turnActive={false} />);
    expect(screen.getByRole("button", { name: /Used 2 tools/ })).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    expect(screen.getByText("Result is 3.")).toBeInTheDocument();
  });

  it("ignores whitespace-only text parts so reasoning and tool calls stay in one work group", () => {
    const messages = [
      assistant("m1", [
        part("r1", "reasoning", { text: "step one thought" }),
        part("ws1", "text", { text: "\n\n" }),
        part("t1", "tool_call", {
          callId: "call1",
          name: "echo",
          server: "Mock",
          args: { text: "one" },
          state: "completed",
        }),
      ]),
      assistant("m2", [
        part("r2", "reasoning", { text: "step two thought" }),
        part("ws2", "text", { text: "   \n  " }),
        part("t2", "tool_call", {
          callId: "call2",
          name: "add",
          server: "Mock",
          args: { a: 1, b: 2 },
          state: "completed",
        }),
      ]),
      assistant("m3", [part("final", "text", { text: "Final answer." })]),
    ];

    const { container } = render(<AssistantTurn messages={messages} canRetry={false} />);

    const summary = screen.getByRole("button", { name: /Used 2 tools/ });
    expect(summary).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("button", { name: /thought/i })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Used 1 tool/ })).not.toBeInTheDocument();
    expect(container.querySelectorAll("[data-markdown-copy]")).toHaveLength(1);
    expect(screen.getByText("Final answer.")).toBeInTheDocument();

    fireEvent.click(summary);
    const rows = Array.from(
      container.querySelectorAll("button"),
    )
      .slice(1)
      .map((button) => button.textContent ?? "");
    expect(rows[0]).toContain("Thought");
    expect(rows[1]).toContain("echo");
    expect(rows[2]).toContain("Thought");
    expect(rows[3]).toContain("add");
  });
});
