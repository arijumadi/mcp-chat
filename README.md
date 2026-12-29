# Jarvis

**Your local-first AI command center — native desktop app and ~40 MB headless server in one Rust core.**

Bring any model. Orchestrate MCP tools and external coding agents (OpenCode, Codex, Gemini CLI, Antigravity CLI) over ACP. Keep every API key, transcript, workspace, and approval under your control.

[![Latest release](https://img.shields.io/github/v/release/arijumadi/mcp-chat?display_name=tag)](https://github.com/arijumadi/mcp-chat/releases/latest)
[![Build](https://github.com/arijumadi/mcp-chat/actions/workflows/build.yml/badge.svg)](https://github.com/arijumadi/mcp-chat/actions/workflows/build.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)

![Jarvis chat with a tool call](docs/screenshots/chat.png)

Most AI tools force a compromise: either a walled-garden cloud SaaS where your context and keys leave your machine, or a bloated Electron/Node wrapper eating hundreds of megabytes just to sit idle.

**Jarvis is different.** Built on a single Rust engine (`mcp-chat-core`) and a lightweight React UI, it ships in two forms with zero compromise:

- **Native Desktop App** — Tauri v2 for Windows and Linux (and macOS from source), with OS keychain secrets and signed auto-updates.
- **Headless Server (`jarvis-server`)** — A single ~14 MB binary using **~40 MB RAM** at runtime (no Node, no Electron, no Docker, no external database). Run it on your homelab, VPS, or dev box and control all your workspaces, MCP servers, and ACP agents from any browser over SSH or Tailscale.

---

## Why Jarvis

- **Any model, any endpoint** — Connect OpenAI-compatible APIs, Anthropic, Ollama, LM Studio, or your own gateway. All network calls happen in Rust; keys live in your OS keychain (desktop) or a `0600` secret file (server), never exposed to the UI.
- **One control plane for MCP & ACP agents** — Plug in remote HTTP/SSE or local `stdio`/`npx` MCP servers with lazy tool discovery, **plus** drive external coding agents (**OpenCode, Codex, Gemini CLI, Antigravity CLI**) over **ACP v1** — either owning a whole chat or working as background subagents.
- **Switch agents without losing your thread** — Moving from Antigravity to OpenCode mid-task? Jarvis summarizes objectives, decisions, and touched files into a structured handoff so the next agent picks up cleanly without leaking stale processes.
- **Approval-first safety** — Read-only calls can run smoothly; file edits preview unified diffs before approval; and dangerous shell commands always pause for confirmation even in Auto mode.
- **Zero telemetry, zero cloud lock-in** — Transcripts, tool outputs, and attachments live locally in SQLite (WAL mode). No accounts, no analytics, no crash reporters.
- **Built for real multi-step work** — Adjustable reasoning effort (Default → Max), context compaction, turn steering, background subagents, workspace file tree with inline line-range comments, read-only `file://` preview modal (confined to the chat workspace and Antigravity `brain/` artifact folders), and bundled office skills.

---

## What you can do

### Code & inspect in a real workspace
Open a project per conversation, browse files in a lazy resizable tree, view syntax-highlighted source or rendered markdown, preview images, and **select specific line ranges to attach comments directly to your next prompt** — sending path, range, and context chips without pasting whole files.

### Turn MCP into an orchestrated toolchain
Keep your context window clean with a compact catalog, batch independent calls, inspect tool schemas on demand, spill oversized tool outputs to disk with built-in pagination, and enforce per-server approval rules.

### Delegate to ACP agents & subagents
Add OpenCode, Codex, Gemini CLI, or Antigravity CLI in Settings, verify the command with **Test**, and pick it right in the composer — or spawn it via the `subagent` tool while Jarvis stays in charge. Configure per-agent policies (ask, read-only auto, or auto except deletes), switch models/thinking levels/modes inline, and trigger agent slash commands with `/`.

### Work with real office documents out of the box
Bundled skills create, inspect, and edit Word (`.docx`), PDF, Excel (`.xlsx`), and Excalidraw files — including tracked changes, form filling, PDF merging/stamping, spreadsheet formulas, and CSV interop.

### Self-host on a server in 30 seconds
Deploy `jarvis-server` on Linux x64 with one binary and a `dist/` folder. Processes, SQLite database, workspaces, MCP connections, and ACP sub-agents all stay on the host; only the browser view travels. See [Server mode](#server-mode).

---

## At a glance

| Area | Capabilities |
| :--- | :--- |
| **Models** | OpenAI-compatible `/chat/completions`, Anthropic `/v1/messages`, Ollama, LM Studio |
| **MCP transports** | Streamable HTTP (`2026-07-28`), legacy (`2025-11-25`), HTTP+SSE, local `stdio` |
| **MCP & runtime auth** | OAuth 2.0 + PKCE (dynamic registration + refresh tokens), static bearer, `X-API-Key` |
| **Built-in tools** | `shell`, `python`, `read`, `grep`, `glob`, `edit`, `apply_patch`, `write`, `webfetch`, `skills`, `question`, `subagent` |
| **ACP agents** | OpenCode, Codex, Gemini CLI, Antigravity CLI over ACP v1; whole-chat or background subagent + cross-agent context handoff |
| **Bundled skills** | `docx`, `pdf`, `spreadsheet`, `excalidraw`, `manage-skill` |
| **Safety** | Per-server policies, per-call approvals, diff previews, shell guard, workspace confinement |
| **Headless server** | `jarvis-server`: ~14 MB binary, ~40 MB RAM (`mimalloc`), HTTP + SSE, cookie token auth, zero GUI/Docker needed |
| **Platforms** | Windows (NSIS), Linux (AppImage, `.deb`, headless `jarvis-server`), macOS (from source) |
| **Privacy** | Local SQLite storage, OS keychain secrets, zero accounts, zero telemetry |

---

## Install

### Download prebuilt binaries

Get the latest desktop installers from **[GitHub Releases](https://github.com/arijumadi/mcp-chat/releases/latest)**:

- **Windows:** NSIS installer (0.3.24+ installs support signed in-app self-updates).
- **Linux Desktop:** AppImage (self-updating) or `.deb`.
- **Linux Headless Server (`x64`):** `jarvis-server-linux-x64.tar.gz` from **[GitHub Releases](https://github.com/arijumadi/mcp-chat/releases/latest)** or the **Server build** workflow artifact — one binary + `dist/` folder, no Node, WebKit, or X server required.
- **macOS:** Build from source using the steps below.

### Build from source

Requirements: Node.js 22+, pnpm 10+, Rust 1.90+, and the [Tauri v2 prerequisites](https://v2.tauri.app/start/prerequisites/).

```bash
pnpm install
pnpm tauri dev
```

On Debian/Ubuntu/Mint:

```bash
sudo apt update
sudo apt install libwebkit2gtk-4.1-dev build-essential curl wget file \
  libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev
```

Building on a headless machine? Follow **[RUN-ON-DESKTOP.md](RUN-ON-DESKTOP.md)**.

---

## First five minutes

1. **Add a provider.** Open **Settings → Add provider**. Use any OpenAI-compatible base URL or Anthropic (keys are optional for local Ollama/LM Studio).
2. **Connect tools or agents (optional).** Add remote/stdio MCP servers under **MCP servers** (including one-click OAuth 2.0), or register ACP agents like OpenCode / Antigravity CLI under **Settings**.
3. **Start working.** Pick a workspace in the composer, attach files or code line-comments, and run your first task.

---

## Screenshots

| Chat with activity and tools | Settings |
|---|---|
| ![Chat](docs/screenshots/chat.png) | ![Settings](docs/screenshots/settings.png) |

| MCP servers | Skills |
|---|---|
| ![MCP servers](docs/screenshots/servers.png) | ![Skills](docs/screenshots/skills.png) |

---

## Server mode

`jarvis-server` runs the exact same Rust engine and 20k-line web UI over HTTP + SSE instead of Tauri IPC — sitting at **~40 MB RSS** on Linux x64 thanks to `mimalloc` and a lean Tokio runtime.

```bash
JARVIS_DATA_DIR=/var/lib/jarvis \
JARVIS_WORKSPACE=/srv/jarvis/workspace \
JARVIS_STATIC_DIR=/opt/jarvis/dist \
JARVIS_BIND=127.0.0.1:8787 \
/opt/jarvis/jarvis-server
```

On first start it prints an access token. Open `http://<host>:8787/login/`, paste it once, and the browser stores an `HttpOnly` session cookie.

| | Desktop | Headless Server (`jarvis-server`) |
|---|---|---|
| **Transport** | Tauri IPC, in-process | HTTP `POST /api/invoke` + SSE `/api/events` |
| **UI** | WebView2 / WebKitGTK | Any modern browser |
| **Engine, prompts, tools** | Shared (`mcp-chat-core`) | Shared (`mcp-chat-core`) |
| **Memory footprint** | Native shell + WebView | ~40 MB RSS (`mimalloc` + SQLite WAL) |
| **Secrets** | OS keychain | `secrets.json`, mode `0600` |
| **Updates** | Signed in-app updater | Replace binary + `dist/` and restart service |

**Reach it safely.** Because `jarvis-server` can execute `bash` and write files as its OS user, bind it to loopback (`127.0.0.1:8787`) or a private interface like Tailscale, or place it behind a TLS reverse proxy. Never expose the raw port directly to the public internet.

Full deployment guide (systemd unit, Tailscale + reverse proxy setup, env vars, backup layout) is in **[SERVER.md](SERVER.md)**.

---

## Security model

- **No accounts, no cloud sync, no telemetry, no crash reporting.**
- **All network I/O stays in Rust** — the webview/browser never calls model APIs or MCP endpoints directly.
- **Scoped secret storage** — API keys, bearer tokens, and OAuth refresh tokens live in the OS keychain (`com.mcpchat.app`) on desktop, or a `0600` `secrets.json` on headless server ([SERVER.md](SERVER.md)).
- **Hardened server auth** — Cookie/Bearer token auth, `JARVIS_ALLOWED_HOST` check against DNS rebinding, and loopback bind by default.
- **Safe rendering & transport** — Raw HTML in markdown is disabled, external links open via the system browser, remote images are blocked, and MCP endpoints require HTTPS (except localhost dev).
- **Strict CSP** — Desktop builds lock `connect-src` to Tauri IPC; server deployments should add CSP headers at the reverse proxy.

Read the full [security architecture](ARCHITECTURE.md) and [feature reference](docs/FEATURES.md).

---

<details>
<summary><strong>Keyboard shortcuts</strong></summary>

`Ctrl` on Windows and Linux, `Cmd` on macOS.

| Shortcut | Action |
|---|---|
| `Ctrl/Cmd+Shift+P` | Command palette |
| `Ctrl/Cmd+K` | Search chats; type `>` for the palette |
| `Ctrl/Cmd+N` | New chat |
| `Ctrl/Cmd+Shift+K` | Compact the conversation |
| `Ctrl/Cmd+Shift+M` | Switch model |
| `Ctrl/Cmd+Shift+O` | Switch workspace |
| `Ctrl/Cmd+B` | Toggle the sidebar |
| `Ctrl/Cmd+,` | Settings |
| `Esc` | Stop the current turn from the message box |
| `Ctrl/Cmd+Enter` | Allow the pending tool call once |
| `Ctrl/Cmd+Shift+Enter` | Always allow the pending tool call |
| `Ctrl/Cmd+Backspace` | Reject the pending tool call |
| `Enter` / `Shift+Enter` | Send / newline |

Approval shortcuts never fire while typing in a text field.
</details>

---

## Development

```bash
pnpm install
pnpm check       # lint, typecheck, Vitest, build, fmt, Rust tests, clippy
pnpm test:e2e    # Playwright smoke, interaction and visual tests
pnpm tauri dev
```

Run the built-in mock MCP/LLM server for integration testing:

```bash
cargo run -p mcp-mock
```

Verified in CI across Ubuntu and Windows: **278 Vitest tests and 409 Rust tests** pass (`core.yml`), with Playwright covering browser flows locally and tag builds generating signed Windows/Linux bundles (`build.yml`).

---

## Documentation

| Document | What it covers |
| :--- | :--- |
| [Feature reference](docs/FEATURES.md) | Every user-facing capability and edge case |
| [Architecture](ARCHITECTURE.md) | Agent loop, MCP negotiation, storage, prompt, and security decisions |
| [Agent switch flow](docs/AGENT-SWITCH-FLOW.md) | Switching ACP agents, attaching external sessions, and context handoffs |
| [Server mode](SERVER.md) | Deployment, systemd unit, Tailscale/TLS, tokens, backups, and limits |
| [Packaging](PACKAGING.md) | Windows, macOS, and Linux installers, signing, and auto-updates |
| [Desktop setup](RUN-ON-DESKTOP.md) | Moving a headless build onto a desktop |
| [Releases](https://github.com/arijumadi/mcp-chat/releases) | Downloadable installers and release notes |

---

## License

MIT. See [LICENSE](LICENSE).
