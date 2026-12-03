import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { AppearanceSettings, ShortcutList } from "./AppearanceSettings";
import { useApp } from "@/app/store";
import { CLIENT_STORAGE_KEYS } from "@/lib/appearance";

const saved: Array<{ key: string; value: string }> = [];
let serverSettings: Record<string, string> = {};

beforeEach(() => {
  saved.length = 0;
  serverSettings = {};
  window.localStorage.clear();
  window.matchMedia ??= ((query: string) => ({
    matches: false,
    media: query,
    addEventListener: () => undefined,
    removeEventListener: () => undefined,
  })) as unknown as typeof window.matchMedia;
  window.__MCP_CHAT_MOCK__ = {
    invoke: async <T,>(command: string, args?: Record<string, unknown>) => {
      if (command === "set_setting") saved.push({ key: String(args?.key), value: String(args?.value) });
      if (command === "list_settings") return { ...serverSettings } as T;
      return null as T;
    },
    subscribe: () => () => undefined,
  };
  useApp.setState({ settings: {}, toasts: [] });
  const root = document.documentElement;
  root.removeAttribute("data-density");
  root.removeAttribute("data-theme");
  root.style.removeProperty("--chat-fs");
  root.style.removeProperty("--chat-width");
});

afterEach(() => {
  vi.restoreAllMocks();
  cleanup();
  window.localStorage.clear();
  delete window.__MCP_CHAT_MOCK__;
});

const checked = (name: string) =>
  screen.getByRole("radio", { name }).getAttribute("aria-checked");

describe("AppearanceSettings", () => {
  it("starts on the defaults", () => {
    render(<AppearanceSettings />);
    expect(checked("Comfortable")).toBe("true");
    expect(checked("Compact")).toBe("false");
    expect(checked("Default")).toBe("true");
    expect(screen.getByText("15px")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Reset to defaults" })).toBeDisabled();
  });

  it("groups choices so assistive technology reads them as one control", () => {
    render(<AppearanceSettings />);
    expect(screen.getByRole("radiogroup", { name: "Density" })).toBeInTheDocument();
    expect(screen.getByRole("radiogroup", { name: "Chat width" })).toBeInTheDocument();
    expect(screen.getByRole("slider", { name: "Chat text size" })).toHaveAttribute(
      "aria-valuetext",
      "15 pixels",
    );
  });

  it("applies density at once and saves it locally without calling set_setting", async () => {
    render(<AppearanceSettings />);
    fireEvent.click(screen.getByRole("radio", { name: "Compact" }));
    expect(document.documentElement.dataset.density).toBe("compact");
    expect(checked("Compact")).toBe("true");
    expect(window.localStorage.getItem(CLIENT_STORAGE_KEYS.density)).toBe("compact");
    expect(useApp.getState().settings["ui.density"]).toBe("compact");
    expect(saved).toEqual([]);
  });

  it("applies the text size and the width locally", async () => {
    render(<AppearanceSettings />);
    fireEvent.change(screen.getByRole("slider", { name: "Chat text size" }), { target: { value: "18" } });
    expect(document.documentElement.style.getPropertyValue("--chat-fs")).toBe("18px");
    expect(screen.getByText("18px")).toBeInTheDocument();

    fireEvent.click(screen.getByRole("radio", { name: "Wide" }));
    expect(document.documentElement.style.getPropertyValue("--chat-width")).toBe("960px");
    fireEvent.click(screen.getByRole("radio", { name: "Full" }));
    expect(document.documentElement.style.getPropertyValue("--chat-width")).toBe("100%");
    expect(window.localStorage.getItem(CLIENT_STORAGE_KEYS.fontSize)).toBe("18");
    expect(window.localStorage.getItem(CLIENT_STORAGE_KEYS.chatWidth)).toBe("full");
    expect(saved).toEqual([]);
  });

  it("saves theme locally without calling set_setting and preserves client appearance on refreshSettings", async () => {
    await useApp.getState().setTheme("dark");
    await useApp.getState().setAppearance({ fontSize: 17, density: "compact", chatWidth: "wide" });

    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(window.localStorage.getItem(CLIENT_STORAGE_KEYS.theme)).toBe("dark");
    expect(saved).toEqual([]);

    // Server returning different values must not overwrite this client's saved choices.
    serverSettings = {
      theme: "light",
      "ui.density": "comfortable",
      "ui.fontSize": "13",
      "ui.chatWidth": "narrow",
      "notifications.enabled": "1",
    };
    await useApp.getState().refreshSettings();

    expect(useApp.getState().settings.theme).toBe("dark");
    expect(useApp.getState().settings["ui.density"]).toBe("compact");
    expect(useApp.getState().settings["ui.fontSize"]).toBe("17");
    expect(useApp.getState().settings["ui.chatWidth"]).toBe("wide");
    expect(useApp.getState().settings["notifications.enabled"]).toBe("1");
  });

  it("never stores an out-of-range size", async () => {
    await useApp.getState().setAppearance({ fontSize: 400 });
    expect(useApp.getState().settings["ui.fontSize"]).toBe("19");
    expect(document.documentElement.style.getPropertyValue("--chat-fs")).toBe("19px");
    await useApp.getState().setAppearance({ fontSize: -3 });
    expect(useApp.getState().settings["ui.fontSize"]).toBe("13");
  });

  it("resets everything to the defaults", async () => {
    useApp.setState({ settings: { "ui.density": "compact", "ui.fontSize": "18", "ui.chatWidth": "full" } });
    render(<AppearanceSettings />);
    const reset = screen.getByRole("button", { name: "Reset to defaults" });
    expect(reset).toBeEnabled();
    fireEvent.click(reset);
    await waitFor(() => expect(useApp.getState().settings["ui.chatWidth"]).toBe("default"));
    expect(useApp.getState().settings["ui.fontSize"]).toBe("15");
    expect(document.documentElement.dataset.density).toBe("comfortable");
    expect(document.documentElement.style.getPropertyValue("--chat-width")).toBe("760px");
    expect(window.localStorage.getItem(CLIENT_STORAGE_KEYS.chatWidth)).toBe("default");
  });

  it("shows an error if saving fails, but keeps the change on screen", async () => {
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage quota exceeded");
    });
    await useApp.getState().setAppearance({ density: "compact" });
    expect(document.documentElement.dataset.density).toBe("compact");
    expect(useApp.getState().toasts.at(-1)?.kind).toBe("error");
  });
});

describe("ShortcutList", () => {
  it("lists the shortcuts of the command registry", () => {
    render(<ShortcutList />);
    expect(screen.getByText("Compact conversation")).toBeInTheDocument();
    expect(screen.getByText("Stop generating")).toBeInTheDocument();
    expect(screen.getByText("Allow this tool call once")).toBeInTheDocument();
    expect(screen.getAllByText(/Ctrl\+|⌘/).length).toBeGreaterThan(5);
  });
});
