import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { WorkspacePanel } from "./WorkspacePanel";
import { useApp } from "@/app/store";
import type { Conversation } from "@/lib/types";

afterEach(() => {
  cleanup();
  delete window.__MCP_CHAT_MOCK__;
  vi.restoreAllMocks();
});

const conversation = {
  id: "c1",
  title: "Chat",
  workspaceRoot: "/home/you/project",
} as unknown as Conversation;

function installMock() {
  const invoke = vi.fn(async (command: string) => {
    if (command === "list_workspace_dir") {
      return [{ name: "README.md", path: "README.md", kind: "file" }];
    }
    return null;
  });
  useApp.setState({
    addContext: vi.fn(),
    toast: vi.fn(),
  });
  window.__MCP_CHAT_MOCK__ = { invoke } as never;
  return invoke;
}

describe("WorkspacePanel", () => {
  it("stays inert and skips loading while closed, then loads when opened", async () => {
    const invoke = installMock();
    const { container, rerender } = render(
      <WorkspacePanel open={false} conversation={conversation} onClose={vi.fn()} />,
    );

    const shell = container.querySelector(".workspace-shell") as HTMLElement;
    expect(shell).toHaveAttribute("data-open", "false");
    expect(shell).toHaveAttribute("aria-hidden", "true");
    expect(shell).toHaveAttribute("inert");
    expect(invoke).not.toHaveBeenCalled();

    rerender(<WorkspacePanel open conversation={conversation} onClose={vi.fn()} />);

    expect(shell).toHaveAttribute("data-open", "true");
    expect(shell).toHaveAttribute("aria-hidden", "false");
    expect(shell).not.toHaveAttribute("inert");
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("list_workspace_dir", {
        conversationId: "c1",
        path: null,
      }),
    );
    expect(await screen.findByRole("button", { name: "README.md" })).toBeInTheDocument();
  });

  it("disables shell width transition while dragging the resize handle", async () => {
    installMock();
    const { container } = render(
      <WorkspacePanel open conversation={conversation} onClose={vi.fn()} />,
    );

    const shell = container.querySelector(".workspace-shell") as HTMLElement;
    const handle = screen.getByRole("separator", { name: "Resize workspace panel" });
    handle.setPointerCapture = vi.fn();
    handle.releasePointerCapture = vi.fn();
    handle.hasPointerCapture = vi.fn(() => true);

    expect(shell.style.transition).toBe("");
    fireEvent.pointerDown(handle, { button: 0, clientX: 600, pointerId: 1 });
    expect(shell.style.transition).toBe("none");

    fireEvent.pointerUp(handle, { pointerId: 1 });
    expect(shell.style.transition).toBe("");
  });
});
