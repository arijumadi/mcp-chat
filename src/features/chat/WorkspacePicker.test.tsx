import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn().mockResolvedValue(null),
}));

import { WorkspacePicker } from "./WorkspacePicker";
import { useApp } from "@/app/store";
import type { Conversation } from "@/lib/types";

const conversation: Conversation = {
  id: "c1",
  title: "Test",
  createdAt: 0,
  updatedAt: 0,
  providerId: "p1",
  model: "mock",
  reasoningEffort: "default",
  workspaceRoot: "/mnt/ssd",
  systemPrompt: null,
  archived: false,
  pinned: false,
  maxSteps: 25,
  toolMode: "lazy",
  serversConfigured: false,
};

const setConversationWorkspace = vi.fn().mockResolvedValue(undefined);
const toast = vi.fn();

beforeEach(() => {
  delete window.__MCP_CHAT_MOCK__;
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  setConversationWorkspace.mockClear();
  toast.mockClear();
  useApp.setState({
    appInfo: {
      name: "Jarvis",
      version: "0.14.4",
      dataDir: "/home/ari/jarvis-server/data",
      workspaceDir: "/home/ari/jarvis-server/workspace",
      platform: "linux",
      autoUpdate: false,
    },
    settings: {
      "workspace.recent": JSON.stringify(["/mnt/ssd", "/home/ari/jarvis-server/workspace"]),
    },
    setConversationWorkspace,
    toast,
  });
});

afterEach(() => {
  cleanup();
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  vi.restoreAllMocks();
});

describe("WorkspacePicker", () => {
  it("allows typing a workspace path even when __TAURI_INTERNALS__ is present", async () => {
    (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};

    render(<WorkspacePicker conversation={conversation} />);
    fireEvent.click(screen.getByRole("button", { name: /ssd/i }));

    const input = screen.getByLabelText("Folder path");
    expect(input).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Choose folder…" })).toBeInTheDocument();

    fireEvent.change(input, { target: { value: "  /mnt/ssd/mcp-chat  " } });
    fireEvent.click(screen.getByRole("button", { name: "Use path" }));

    await waitFor(() =>
      expect(setConversationWorkspace).toHaveBeenCalledWith("c1", "/mnt/ssd/mcp-chat"),
    );
  });

  it("allows submitting the server path with Enter in browser mode", async () => {
    render(<WorkspacePicker conversation={conversation} />);
    fireEvent.click(screen.getByRole("button", { name: /ssd/i }));

    const input = screen.getByLabelText("Folder on the server");
    expect(screen.queryByRole("button", { name: "Choose folder…" })).not.toBeInTheDocument();

    fireEvent.change(input, { target: { value: "/home/ari/project" } });
    fireEvent.keyDown(input, { key: "Enter" });

    await waitFor(() =>
      expect(setConversationWorkspace).toHaveBeenCalledWith("c1", "/home/ari/project"),
    );
  });
});
