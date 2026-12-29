import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { FilePreviewModal } from "./FilePreviewModal";
import { useApp } from "@/app/store";
import { useUi } from "@/app/ui";

afterEach(() => {
  cleanup();
  delete window.__MCP_CHAT_MOCK__;
  useUi.setState({ quickOpen: false, palette: null, filePreview: null });
  useApp.setState({ activeId: null });
});

describe("FilePreviewModal", () => {
  it("loads and renders a markdown file:// artifact with a Rendered/Raw toggle", async () => {
    const invoke = vi.fn().mockResolvedValue({
      path: "/home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md",
      content: "# Proposal\n\n**Keep it short.**",
      size: 32,
      truncated: false,
      binary: false,
      mime: null,
      dataUrl: null,
    });
    window.__MCP_CHAT_MOCK__ = { invoke, subscribe: () => () => {} };
    useApp.setState({ activeId: "conv-1" });
    useUi.setState({
      filePreview: {
        url: "file:///home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md#L1-L2",
      },
    });

    render(<FilePreviewModal />);

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith("read_local_file", {
        url: "file:///home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md#L1-L2",
        conversationId: "conv-1",
      }),
    );

    expect(await screen.findByText("Keep it short.")).toBeInTheDocument();
    expect(screen.getByText(/lines 1–2/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Rendered" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );

    fireEvent.click(screen.getByRole("button", { name: "Raw" }));
    expect(screen.getByText(/# Proposal/)).toBeInTheDocument();

    const closeButtons = screen.getAllByRole("button", { name: "Close" });
    const footerClose = closeButtons[closeButtons.length - 1];
    expect(footerClose).toBeDefined();
    if (footerClose) fireEvent.click(footerClose);
    expect(useUi.getState().filePreview).toBeNull();
  });

  it("shows an error alert when read_local_file rejects", async () => {
    const invoke = vi
      .fn()
      .mockRejectedValue("File path is outside the allowed preview folders.");
    window.__MCP_CHAT_MOCK__ = { invoke, subscribe: () => () => {} };
    useUi.setState({
      filePreview: { url: "file:///etc/passwd" },
    });

    render(<FilePreviewModal />);

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "File path is outside the allowed preview folders.",
    );
  });

  it("renders non-markdown text files in a preformatted block", async () => {
    const invoke = vi.fn().mockResolvedValue({
      path: "/mnt/ssd/mcp-chat/src/index.ts",
      content: "export const ok = true;\n",
      size: 24,
      truncated: false,
      binary: false,
      mime: null,
      dataUrl: null,
    });
    window.__MCP_CHAT_MOCK__ = { invoke, subscribe: () => () => {} };
    useUi.setState({
      filePreview: { url: "file:///mnt/ssd/mcp-chat/src/index.ts" },
    });

    render(<FilePreviewModal />);

    expect(await screen.findByText("export const ok = true;")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Rendered" })).not.toBeInTheDocument();
  });
});
