import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, Folder, Loader2 } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import { useApp } from "@/app/store";
import type { Conversation } from "@/lib/types";

function baseName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
}

export function WorkspacePicker({
  conversation,
  disabled = false,
}: {
  conversation: Conversation | null;
  disabled?: boolean;
}) {
  const appInfo = useApp((state) => state.appInfo);
  const settings = useApp((state) => state.settings);
  const ensureConversation = useApp((state) => state.ensureConversation);
  const setWorkspace = useApp((state) => state.setConversationWorkspace);
  const toast = useApp((state) => state.toast);
  const [openPicker, setOpenPicker] = useState(false);
  const [manualPath, setManualPath] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const current = conversation?.workspaceRoot ?? appInfo?.workspaceDir ?? "";

  const recent = useMemo(() => {
    try {
      const parsed = JSON.parse(settings["workspace.recent"] ?? "[]") as unknown;
      return Array.isArray(parsed)
        ? parsed.filter((item): item is string => typeof item === "string")
        : [];
    } catch {
      return [];
    }
  }, [settings]);

  useEffect(() => {
    if (openPicker) setError(null);
  }, [openPicker]);

  useEffect(() => {
    if (!openPicker) return;
    const onClick = (event: MouseEvent) => {
      if (ref.current && !ref.current.contains(event.target as Node)) {
        setOpenPicker(false);
      }
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [openPicker]);

  const apply = async (path: string) => {
    const trimmed = path.trim();
    if (!trimmed) return;
    setSaving(true);
    setError(null);
    try {
      const id = conversation?.id ?? (await ensureConversation());
      if (!id) return;
      await setWorkspace(id, trimmed);
      setManualPath("");
      setOpenPicker(false);
      toast("Workspace updated for this chat.", "info");
    } catch (error) {
      const message = String(error);
      setError(message);
      toast(message, "error");
    } finally {
      setSaving(false);
    }
  };

  const browser = !window.__MCP_CHAT_MOCK__ && !("__TAURI_INTERNALS__" in window);

  const choose = async () => {
    if (window.__MCP_CHAT_MOCK__) {
      await apply(appInfo?.workspaceDir ?? "/home/you/project");
      return;
    }
    if (browser) {
      await apply(manualPath);
      return;
    }
    try {
      const selected = await open({
        directory: true,
        multiple: false,
        title: "Choose workspace folder",
      });
      if (typeof selected === "string") await apply(selected);
    } catch (error) {
      toast(String(error), "error");
    }
  };

  const choices = recent.filter((path) => path !== current);

  return (
    <div ref={ref} className="min-w-0 shrink sm:relative">
      <button
        type="button"
        onClick={() => setOpenPicker((value) => !value)}
        disabled={disabled}
        className="focus-ring flex h-7 max-w-[170px] items-center gap-1.5 rounded-lg border border-transparent px-2 text-[11px] transition hover:bg-[var(--panel-2)] disabled:cursor-not-allowed disabled:opacity-50"
        style={{ color: "var(--muted)" }}
        title={current || "Choose workspace"}
      >
        <Folder size={11} className="shrink-0" />
        <span className="truncate font-medium" style={{ color: "var(--fg)" }}>
          {current ? baseName(current) : "Workspace"}
        </span>
        <ChevronDown size={10} className="shrink-0" />
      </button>

      {openPicker ? (
        <div
          className="animate-in absolute inset-x-0 bottom-full z-30 mb-1.5 max-h-[min(55vh,420px)] overflow-y-auto overscroll-contain rounded-xl border p-3 shadow-xl sm:inset-x-auto sm:left-0 sm:w-[360px]"
          style={{ background: "var(--panel)", borderColor: "var(--border)" }}
        >
          <div className="text-[12.5px] font-medium">Workspace for this chat</div>
          <div
            className="mt-1 truncate font-mono text-[10.5px]"
            style={{ color: "var(--faint)" }}
            title={current}
          >
            {current || "No workspace selected"}
          </div>
          <div className="mt-2.5 grid gap-1">
            {current ? (
              <div
                className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-[12.5px]"
                style={{ background: "var(--panel-2)" }}
              >
                <Check size={12} className="shrink-0" style={{ color: "var(--accent)" }} />
                <span className="min-w-0 flex-1 truncate">{current}</span>
              </div>
            ) : null}
            {choices.map((path) => (
              <button
                key={path}
                type="button"
                onClick={() => void apply(path)}
                className="focus-ring flex min-w-0 items-center gap-2 rounded-lg px-2 py-1.5 text-left text-[12.5px] transition hover:bg-[var(--panel-2)]"
              >
                <Folder size={12} className="shrink-0" style={{ color: "var(--faint)" }} />
                <span className="min-w-0 flex-1 truncate">{path}</span>
              </button>
            ))}
          </div>
          {error ? (
            <div
              className="mt-2 rounded-lg px-2 py-1.5 text-[10.5px] leading-relaxed"
              style={{ background: "var(--danger-soft)", color: "var(--danger)" }}
              role="alert"
            >
              {error}
            </div>
          ) : null}
          <div className="mt-2.5 grid gap-1.5">
            <label
              className="text-[10.5px] font-medium"
              style={{ color: "var(--muted)" }}
              htmlFor="workspace-path"
            >
              {browser ? "Folder on the server" : "Folder path"}
            </label>
            <div className="flex items-center gap-1.5">
              <input
                id="workspace-path"
                value={manualPath}
                onChange={(event) => setManualPath(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    void apply(manualPath);
                  }
                }}
                placeholder={appInfo?.workspaceDir ?? "/srv/project"}
                spellCheck={false}
                className="focus-ring min-w-0 flex-1 rounded-lg border px-2 py-1.5 font-mono text-[11.5px] outline-none"
                style={{
                  background: "var(--panel-2)",
                  borderColor: "var(--border)",
                  color: "var(--fg)",
                }}
              />
              <button
                type="button"
                onClick={() => void apply(manualPath)}
                disabled={saving || !manualPath.trim()}
                className="focus-ring flex shrink-0 items-center gap-1 rounded-lg border px-2.5 py-1.5 text-[11.5px] font-medium transition hover:bg-[var(--panel-2)] disabled:cursor-not-allowed disabled:opacity-45"
                style={{ borderColor: "var(--border)", color: "var(--accent)" }}
              >
                {saving ? <Loader2 size={12} className="animate-spin" /> : "Use path"}
              </button>
            </div>
          </div>
          <div className="mt-3 flex flex-wrap items-center gap-1">
            {!browser ? (
              <button
                type="button"
                onClick={() => void choose()}
                disabled={saving}
                className="focus-ring flex items-center gap-1.5 rounded-lg px-2 py-1.5 text-[11.5px] font-medium transition hover:bg-[var(--panel-2)] disabled:opacity-50"
                style={{ color: "var(--accent)" }}
              >
                {saving ? <Loader2 size={12} className="animate-spin" /> : <Folder size={12} />}
                Choose folder…
              </button>
            ) : null}
            {appInfo?.workspaceDir && appInfo.workspaceDir !== current ? (
              <button
                type="button"
                onClick={() => void apply(appInfo.workspaceDir)}
                disabled={saving}
                className="focus-ring rounded-lg px-2 py-1.5 text-[11.5px] transition hover:bg-[var(--panel-2)] disabled:opacity-50"
                style={{ color: "var(--muted)" }}
              >
                Use app directory
              </button>
            ) : null}
            <button
              type="button"
              onClick={() => setOpenPicker(false)}
              className="focus-ring ml-auto rounded-lg px-2 py-1.5 text-[11.5px] transition hover:bg-[var(--panel-2)]"
              style={{ color: "var(--muted)" }}
            >
              Cancel
            </button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
