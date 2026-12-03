import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { ChatView } from "./ChatView";
import { useApp } from "@/app/store";
import type { Conversation } from "@/lib/types";

const conversation: Conversation = {
  id: "c1",
  title: "Test chat",
  createdAt: 0,
  updatedAt: 0,
  providerId: "p1",
  model: "mock",
  reasoningEffort: "default",
  workspaceRoot: "/home/you/project",
  systemPrompt: null,
  archived: false,
  pinned: false,
  maxSteps: 25,
  toolMode: "lazy",
  serversConfigured: false,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  useApp.setState({ activeId: null, conversations: [], messages: [] });
});

describe("ChatView", () => {
  it("renders a mobile New chat SVG button to the left of Open workspace files", () => {
    const newChat = vi.fn().mockResolvedValue(undefined);
    useApp.setState({
      activeId: "c1",
      conversations: [conversation],
      messages: [],
      providers: [],
      servers: [],
      newChat,
    });

    render(<ChatView />);

    const newChatBtn = screen.getByRole("button", { name: "New chat" });
    const workspaceBtn = screen.getByRole("button", { name: "Open workspace files" });
    expect(newChatBtn.className).toContain("sm:hidden");
    expect(newChatBtn.querySelector("svg")).not.toBeNull();
    expect(
      newChatBtn.compareDocumentPosition(workspaceBtn) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    fireEvent.click(newChatBtn);
    expect(newChat).toHaveBeenCalledOnce();
  });
});
