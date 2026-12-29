# Barycenter

**Barycenter** is a free, open-source, 100% local desktop AI companion built in native Rust and Tauri v2 for Windows, macOS, and Linux.

It gives you a fast desktop assistant that can chat, talk hands-free over speakers without echo loops, remember facts, run reusable skills and scheduled jobs, control desktop apps safely, author its own tools, recover interrupted multi-step runs, and walk across your monitors as a scalable 3D companion—all without telemetry, cloud accounts, or desktop GPU overhead.

---

## What Barycenter Does

### 1. Streaming Chat & Branching Sessions
- **Real-time streaming chat** with Markdown formatting, one-click Copy, Stop, and a **Thinking ON/OFF** toggle for reasoning models.
- **Branching JSONL conversations:** Fork any message into a new branch to explore a different direction without losing your original thread. Rewind or compact long threads into clean checkpoints.
- **Conversation history panel:** The **Conversations** button opens a slide-out list of every saved chat, newest first and grouped by Today, Yesterday, and Earlier, with readable titles and a search box. Click a conversation to reopen it with its full history. Conversations that have branches show an arrow that expands each version, and you click a version to switch to it. Empty chats are left out. A small **?** note explains conversations, branches, Compact, and hidden chats.
- **Hidden chats:** A locked **Hidden** section in the Conversations panel, protected by a PIN or passphrase (at least 4 characters). Hidden chats are encrypted on disk with a key derived from that PIN, and they never appear in the normal list, search, memory, project notes, or saved runs. The section locks again on restart, when the window is minimized, or after 10 minutes of inactivity.
- **Off-the-record chats:** A temporary chat that is never written to disk and disappears when you close it. A small lock or eye badge in the chat header shows when a hidden or off-the-record chat is active.
- **Longer memory and rolling compaction:** More conversation history fits in each model request, sized to the model's context window. When the active branch passes 120 entries, it is compacted automatically and the 60 most recent entries are kept, with a summary of the earlier part so plans and goals survive.

### 2. Hands-Free Voice, Wake Word & Speaker-Safe Echo Cancellation
- **Custom identity:** Set your own assistant name, wake word, and persisted personality sliders (including humor).
- **Works out of the box:** Uses your operating system's built-in voice by default, or connects to your own local Whisper speech-to-text and local text-to-speech servers.
- **Speaker Mode + Real-Time Acoustic Echo Cancellation (AEC):** Built-in pure-Rust 256-tap NLMS echo canceller with double-talk detection, paired with half-duplex Speaker Mode and a room-reverb cooldown. That means you can talk to Barycenter over desktop speakers without it hearing its own voice and cutting itself off.

### 3. Autonomous Tool Loop & Safe Desktop Control
- **Multi-step tool loop:** Read-only tools run automatically so the assistant can gather context and answer in one go; mutating or sensitive actions pause for inline **Approve / Deny** confirmation.
- **File uploads:** Attach files to a chat (paperclip button or drag and drop) and the assistant reads them with `read_attachment`. Text, code, PDF, Word, Excel, and CSV files are supported, and attachments in hidden or off-the-record chats are kept out of saved history.
- **Multiple tool calls per step:** The assistant can send up to 8 tool calls in one step. Independent read-only calls run at the same time; actions that change things run in order and still ask for approval, and a Deny stops the rest of that step.
- **Batch tool:** `batch` runs up to 20 tool calls in sequence as a single step, and `run_shell` accepts `commands: [...]` to run several commands in one call. Long batch output is trimmed, with a `get_batch_output` id to read the full text.
- **Auto-continue long tasks:** When a task reaches the step limit while still making progress, Barycenter saves its progress and keeps going, up to 5 auto-continues or 2 hours. It pauses with a Resume card only when it is stuck or reaches that cap, and the card says why. Turn this off with **Auto-continue long tasks** in **Tool Execution & Auto-Approvals** (on by default).
- **Repeat-loop detection:** If the same successful call keeps returning the same result, the assistant is nudged to change approach, and if it keeps repeating it pauses with the reason shown. Auto-continue never pushes past a detected loop.
- **Shell timeouts:** `run_shell` has a hard timeout (default 120 seconds, up to 900 with `timeout_sec`). On timeout the whole process tree is stopped and partial output is returned, so a background program left holding the shell can no longer hang a task.
- **Tool-step limit presets:** The default is 100 tool rounds (800 tool calls) per turn. Choose 25, 50, 100, 200, or Unlimited in **Personality & Models**.
- **Loop breaker:** Repeated identical failing or no-progress tool calls are detected and stopped, while normal edit-and-retest cycles are allowed to continue.
- **Automatic recovery from invalid tool calls:** Malformed or cut-off tool calls are retried automatically instead of ending the turn.
- **Silent tool narration:** Intermediate "let me check..." narration between tool steps is held back, so the chat and voice only show the final answer or a clean progress report. Tool step chips stay visible.
- **Auto-approve toggle and tip:** **Auto-Approve All Tools** in **Personality & Models** skips approval prompts, while guardrails still block catastrophic commands. After you choose **Always Allow** on an approval prompt, a small tip points out that you can turn on auto-approve in settings, with **Open Settings** and **Don't show again** buttons.
- **Desktop controls:** Launch installed apps, open allowlisted URIs, and focus windows cleanly across platforms.
- **Zero console popups & zero desktop GPU load:** Runs with `--disable-gpu` so your GPU stays free for games or creative work, and Windows builds use the GUI subsystem with `CREATE_NO_WINDOW` so background helpers never flash terminal windows.

### 4. Coordinator & Specialist Sub-Agents
- Your main assistant acts as a coordinator and can delegate focused work to built-in specialist sub-agents, keeping complex tasks organized without cluttering your main chat.

### 5. Hot-Loadable Self-Authored Tool Extensions
- Teach Barycenter new capabilities on the fly from chat or **Agent Hub → Extensions**.
- Supports three extension types: `command` (local scripts), `http_local` (local service calls), and `prompt_template` (reusable structured prompts).
- Enforces strict slug/path validation, configurable 1–60s timeouts, 4,000-character output caps, and zero secret exposure.

### 6. Durable Resumable Runs
- Multi-step tool runs automatically checkpoint progress to disk after each step.
- If the app restarts or crashes mid-run, Barycenter surfaces an inline recovery banner on next launch with one-click **Resume** or **Dismiss**, plus full history in **Agent Hub → Durable Runs**.
- Runs that finish are closed automatically, and sending a new message clears older waiting runs in that chat, so stale Resume cards do not pile up.

### 7. Agent Hub: Memory, Skills & Scheduled Jobs
- **Memory:** Durable local facts that persist across conversations.
- **Project memory and session search:** Project goals, plan steps, and milestones are saved automatically to small per-project files (up to 24 projects, 4 KB each) and a short **Active Projects & Plans** block is added to chat and scheduled-job prompts. The assistant can list, read, and update projects and search earlier conversations with `session_search`.
- **Skills:** Reusable Markdown playbooks (ships with three starter skills: `daily-brief.md`, `workspace-audit.md`, and `smart-home-helper.md`, and you can add your own or share them in [community-skills/](community-skills/)).
- **Scheduled Jobs:** Lightweight background routines that run on your schedule and store compact in-place results.
- **Strict small-file storage caps** so memory, skills, logs, sessions, and jobs stay fast and never eat RAM or disk space.

### 8. Scalable 3D Desktop Companion
- A floating, articulated 3D companion that walks along the bottom of your displays with multi-monitor floor grounding on Windows, Linux, and macOS.
- Scale it live from **50% to 200%** using the Settings slider, **Right-Click → Size** presets, or `Ctrl+Scroll`, with optional **Stay on Monitor** pinning and quick **Speaker Mode** toggle from the right-click menu.
- **Task-complete laser show:** When a chat turn, resumed run, scheduled job, or connected coding harness finishes successfully while the main window is minimized, the companion does a victory hop with a "TASK COMPLETE" caption and fires bouncing cyan and red laser beams with sparks across every monitor for about 3.5 seconds, plus a short "pew" unless muted. It never fires on errors, cancellations, or pauses, and plays at most once every 10 seconds. Choose **Full screen**, **Pet only**, or **Off** under **Task-complete laser show** in Settings; **Off** is completely silent. Try it with **Test laser show** in Settings or **Right-Click → Test laser show** on the companion. Windows uses a native click-through layered overlay drawn on the CPU. Linux X11 with a compositing manager and macOS use a transparent, click-through overlay window. On Linux with native Wayland or X11 without a compositor, the laser show falls back to Pet only. On all platforms, if the overlay cannot be created or made click-through, Barycenter falls back to Pet only.

### 9. Optional Local Integrations
Stay completely quiet (**Not configured**) until you add them in **Personality & Models**:
- **Home Assistant** (URL + long-lived token) for smart-home status and control
- **Local Whisper / Speech-to-Text** server
- **Local Text-to-Speech** server
- **Local Vision** server for screen understanding

---

## Quick Install (No Rust Required)

Download the latest installer from [Releases](https://github.com/CaptFlopsided/barycenter/releases):

- **Windows:** `.msi` or `.exe`
- **macOS:** `.dmg` (Universal Apple Silicon + Intel)
- **Linux:** `.AppImage` or `.deb`

Then:
1. Install and open Barycenter.
2. In the setup wizard, pick a detected local server (like Ollama) or paste an API key, then click **Test Connection**.
3. Save and start chatting.

---

## Quick Start & Model Providers

1. Install [Ollama](https://ollama.com/) and pull a model, for example `ollama pull llama3.2`.
2. Start Barycenter.
3. On first run, keep **Ollama (Local)** selected (`http://127.0.0.1:11434/v1`) and save.

| Provider | Base URL | API Key |
| --- | --- | --- |
| Ollama (Local) | `http://127.0.0.1:11434/v1` | Not required |
| OpenAI API | `https://api.openai.com/v1` | Required |
| Custom OpenAI-Compatible | Your server URL | Optional |

Custom mode works with LM Studio, llama.cpp, OpenRouter, Groq, vLLM, and any `/v1/chat/completions` endpoint. API keys are stored only in your local app data directory and are never sent back to the UI.

---

## Privacy & Bounded Storage

Barycenter is 100% local by default:
- No telemetry and no bundled cloud account.
- Chat, memory, skills, jobs, extensions, runs, and keys stay on your machine.
- Network calls happen only when you chat with a configured provider, run web search, or call an optional integration you turned on.

App data lives in:
- **Windows:** `%APPDATA%\Barycenter`
- **Linux:** `$XDG_DATA_HOME/Barycenter` or `~/.local/share/Barycenter`
- **macOS:** `~/Library/Application Support/Barycenter`

Hard storage caps keep the footprint tiny:

| Store | Limit |
| --- | --- |
| `sessions/*.jsonl` | 24 sessions, 300 entries, 256 KB per file |
| `extensions/*.json` | 64 extensions, 16 KB manifest / 32 KB script, 1–60s timeout, 4,000-char output cap |
| `runs/*.json` | 30 durable runs, 150 steps per run |
| `projects/*.json` | 24 projects, 4 KB each |
| `memory.json` | 500 entries, 500 chars each, oldest-entry eviction |
| `skills/*.md` | 100 skills, 16 KB each |
| `jobs.json` | 50 jobs, 2,000-char prompts, 1,600-char in-place `last_output` |
| `barycenter-ui.log` | 512 KB rotating UI log |

---

## Build from Source

Requirements for every platform:
- Rust stable
- Node.js (optional, only for `node --check ui/app.js`)

```bash
cd src-tauri
cargo test
cargo build --release
```

The UI is static HTML/CSS/JS in `ui/` bundled directly by Tauri—no separate frontend build step is required.

To build installers:

```bash
cargo install tauri-cli --locked
cd src-tauri
cargo tauri build
```

### Windows
- Visual Studio Build Tools with the MSVC toolchain + WebView2 runtime
- Release builds set `windows_subsystem = "windows"` and helper processes use `CREATE_NO_WINDOW`
- `cargo tauri build` produces NSIS (`.exe`) and `.msi` installers

### Linux
Install Tauri, WebKit, and audio development packages (Debian/Ubuntu):

```bash
sudo apt-get install -y \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
  librsvg2-dev libasound2-dev libpulse-dev
```

Runtime needs WebKitGTK 4.1 and ALSA, PulseAudio, or PipeWire. `cargo tauri build` produces `.deb` and `.AppImage` packages.

### macOS
- Xcode Command Line Tools (supports both Apple Silicon `aarch64-apple-darwin` and Intel `x86_64-apple-darwin`)
- Universal binary: `cargo tauri build --target universal-apple-darwin`
- Grant Microphone permission when macOS prompts
- `cargo tauri build` produces `.app` and `.dmg` bundles

---

## Community & License

- Report bugs or request features from **Personality & Models → Community & Feedback** (includes sanitized diagnostics copy).
- Contribute skills in [community-skills/](community-skills/) or see [CONTRIBUTING.md](CONTRIBUTING.md).
- Licensed under **MIT** (see [LICENSE](LICENSE)).

## Coding Harness Bridge (OpenCode, Pi, & MCP)

Barycenter can act as a local companion plugin for open-source coding harnesses — sharing your persistent memory, project notes, local TTS voice, floating companion animations, and approval popups with **OpenCode**, **Pi (`pi-mono`)**, **Codex CLI**, **Claude Code**, **Goose**, **Cline / Roo Code**, **Continue**, and any other MCP-capable client.

- **Off by default** — toggle it on in **Settings → Coding Harness Bridge (MCP & Plugins)**.
- **Loopback only** — binds strictly to `127.0.0.1` (default port `17321`) and rejects non-loopback `Host` headers.
- **Token-authenticated** — every request requires the random bearer token stored in your app data directory (`harness_bridge.token`).
- **Privacy-first** — hidden and off-the-record chats are never included in `session_search` or `memory_recall`, and write tools (`memory_remember`, `project_save`) follow your existing approval / auto-approve rules.
- **Ready-to-use adapters** — see [`integrations/`](./integrations/README.md) for the OpenCode plugin, Pi extension, zero-dependency stdio MCP shim, and paste-ready configs.
