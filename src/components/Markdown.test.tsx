import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Markdown } from "./Markdown";
import { useUi } from "@/app/ui";

afterEach(() => {
  cleanup();
  delete window.__MCP_CHAT_MOCK__;
  useUi.setState({ quickOpen: false, palette: null, filePreview: null });
});

describe("Markdown", () => {
  it("opens file:// links in the read-only preview modal instead of open_external", () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    window.__MCP_CHAT_MOCK__ = { invoke, subscribe: () => () => {} };

    render(
      <Markdown
        text={"See [learning_proposal.md](file:///home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md#L10-L20)."}
      />,
    );

    const link = screen.getByRole("link", { name: "learning_proposal.md" });
    expect(link).toHaveAttribute(
      "href",
      "file:///home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md#L10-L20",
    );

    fireEvent.click(link);

    expect(useUi.getState().filePreview).toEqual({
      url: "file:///home/ari/.gemini/antigravity-cli/brain/abc/learning_proposal.md#L10-L20",
    });
    expect(invoke).not.toHaveBeenCalled();
  });

  it("keeps https:// links routed through open_external", () => {
    const invoke = vi.fn().mockResolvedValue(undefined);
    window.__MCP_CHAT_MOCK__ = { invoke, subscribe: () => () => {} };

    render(<Markdown text={"Visit [Example](https://example.com/docs)."} />);

    const link = screen.getByRole("link", { name: "Example" });
    fireEvent.click(link);

    expect(invoke).toHaveBeenCalledWith("open_external", {
      url: "https://example.com/docs",
    });
    expect(useUi.getState().filePreview).toBeNull();
  });
});
