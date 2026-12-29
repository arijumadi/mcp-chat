import { useEffect, useRef, useState } from "react";
import { Check, Copy, FileText, Loader2 } from "lucide-react";
import { call } from "@/lib/ipc";
import { useApp } from "@/app/store";
import { useUi } from "@/app/ui";
import type { WorkspaceFile } from "@/lib/types";
import { Button } from "./Button";
import { Markdown } from "./Markdown";
import { Modal } from "./Modal";

function isMarkdownPath(path: string): boolean {
  return /\.mdx?$/i.test(path);
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function parseFileMeta(rawUrl: string): {
  name: string;
  pathLabel: string;
  lineLabel: string | null;
} {
  try {
    const parsed = new URL(rawUrl);
    let pathname = decodeURIComponent(parsed.pathname);
    if (/^\/[A-Za-z]:\//.test(pathname)) {
      pathname = pathname.slice(1);
    }
    const parts = pathname.split(/[/\\]/).filter(Boolean);
    const name = parts.at(-1) ?? pathname;
    const match = /^#L(\d+)(?:-L?(\d+))?$/i.exec(parsed.hash);
    const lineLabel = match
      ? match[2]
        ? `lines ${match[1]}–${match[2]}`
        : `line ${match[1]}`
      : null;
    return { name: name || rawUrl, pathLabel: pathname || rawUrl, lineLabel };
  } catch {
    return { name: rawUrl, pathLabel: rawUrl, lineLabel: null };
  }
}

export function FilePreviewModal() {
  const filePreview = useUi((state) => state.filePreview);
  const closeFilePreview = useUi((state) => state.closeFilePreview);
  const activeId = useApp((state) => state.activeId);
  const [file, setFile] = useState<WorkspaceFile | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState<"rendered" | "raw">("rendered");
  const [copied, setCopied] = useState(false);
  const requestRef = useRef(0);

  const url = filePreview?.url ?? null;
  const meta = url ? parseFileMeta(url) : null;
  const isMarkdown = meta ? isMarkdownPath(meta.pathLabel) : false;

  useEffect(() => {
    if (!url) {
      setFile(null);
      setError(null);
      setLoading(false);
      setCopied(false);
      return;
    }
    const request = ++requestRef.current;
    setFile(null);
    setError(null);
    setCopied(false);
    setLoading(true);
    setView(isMarkdownPath(parseFileMeta(url).pathLabel) ? "rendered" : "raw");
    void call<WorkspaceFile>("read_local_file", {
      url,
      conversationId: activeId,
    })
      .then((result) => {
        if (request !== requestRef.current) return;
        setFile(result);
      })
      .catch((reason) => {
        if (request !== requestRef.current) return;
        setError(String(reason));
      })
      .finally(() => {
        if (request === requestRef.current) setLoading(false);
      });
  }, [url, activeId]);

  const copyContent = async () => {
    if (!file || file.binary) return;
    try {
      await navigator.clipboard.writeText(file.content);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard access is optional in the webview.
    }
  };

  const subtitleParts = [
    meta?.pathLabel,
    meta?.lineLabel,
    file ? formatSize(file.size) : null,
  ].filter(Boolean);

  return (
    <Modal
      open={Boolean(filePreview)}
      onClose={closeFilePreview}
      width="xl"
      title={
        <span className="flex items-center gap-2">
          <FileText size={15} className="shrink-0" style={{ color: "var(--muted)" }} />
          <span className="truncate">{meta?.name ?? "File preview"}</span>
        </span>
      }
      subtitle={
        subtitleParts.length > 0 ? (
          <span className="block truncate font-mono text-[11px]">
            {subtitleParts.join(" · ")}
          </span>
        ) : undefined
      }
      footer={
        <>
          {file && !file.binary && isMarkdown ? (
            <div
              className="mr-auto flex items-center overflow-hidden rounded-lg border text-[11.5px]"
              style={{ borderColor: "var(--border)" }}
            >
              <button
                type="button"
                onClick={() => setView("rendered")}
                aria-pressed={view === "rendered"}
                className="focus-ring px-2.5 py-1 transition"
                style={{
                  background: view === "rendered" ? "var(--panel-2)" : "transparent",
                  color: view === "rendered" ? "var(--fg)" : "var(--muted)",
                }}
              >
                Rendered
              </button>
              <button
                type="button"
                onClick={() => setView("raw")}
                aria-pressed={view === "raw"}
                className="focus-ring border-l px-2.5 py-1 transition"
                style={{
                  borderColor: "var(--border)",
                  background: view === "raw" ? "var(--panel-2)" : "transparent",
                  color: view === "raw" ? "var(--fg)" : "var(--muted)",
                }}
              >
                Raw
              </button>
            </div>
          ) : null}
          {file && !file.binary ? (
            <Button size="sm" variant="ghost" onClick={() => void copyContent()}>
              {copied ? <Check size={13} /> : <Copy size={13} />}
              {copied ? "Copied" : "Copy"}
            </Button>
          ) : null}
          <Button size="sm" variant="secondary" onClick={closeFilePreview}>
            Close
          </Button>
        </>
      }
    >
      {loading ? (
        <div
          className="flex items-center gap-2 py-8 text-[13px]"
          style={{ color: "var(--muted)" }}
        >
          <Loader2 size={14} className="animate-spin" />
          Loading file…
        </div>
      ) : error ? (
        <div
          role="alert"
          className="rounded-xl border px-4 py-3 text-[13px]"
          style={{
            borderColor: "var(--danger)",
            background: "var(--danger-soft)",
            color: "var(--danger)",
          }}
        >
          {error}
        </div>
      ) : file?.dataUrl ? (
        <div className="flex justify-center">
          <img
            src={file.dataUrl}
            alt={meta?.name ?? file.path}
            className="max-h-[65vh] max-w-full rounded-lg border object-contain"
            style={{ borderColor: "var(--border)" }}
          />
        </div>
      ) : file?.binary ? (
        <div
          className="rounded-xl border px-4 py-3 text-[13px]"
          style={{ borderColor: "var(--border)", color: "var(--muted)" }}
        >
          {file.mime?.startsWith("image/")
            ? "This image is larger than 10 MB. Jarvis does not preview it here."
            : "Binary preview unavailable."}
        </div>
      ) : file ? (
        <div className="space-y-3">
          {file.truncated ? (
            <div
              className="rounded-lg border px-3 py-2 text-[12px]"
              style={{
                borderColor: "var(--border)",
                background: "var(--panel-2)",
                color: "var(--muted)",
              }}
            >
              Preview truncated at 512 KB.
            </div>
          ) : null}
          {isMarkdown && view === "rendered" ? (
            <Markdown text={file.content} />
          ) : (
            <pre
              className="overflow-x-auto rounded-xl border p-3.5 font-mono text-[12px] leading-relaxed whitespace-pre"
              style={{
                borderColor: "var(--border)",
                background: "var(--code)",
              }}
            >
              {file.content}
            </pre>
          )}
        </div>
      ) : null}
    </Modal>
  );
}
