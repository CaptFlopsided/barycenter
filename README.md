# Barycenter

Barycenter is a native Rust + Tauri v2 desktop assistant with streaming chat, a local tool loop, durable memory, skills, scheduled jobs, and a 3D desktop companion.

It is local-first. Model calls go only to the provider you configure. There is no telemetry.

## Quick Install (No Rust Required)

Download the latest installer from [Releases](https://github.com/CaptFlopsided/barycenter/releases):

- Windows: `.msi` or `.exe`
- macOS: `.dmg`
- Linux: `.AppImage` or `.deb`

Then:

1. Install and open Barycenter.
2. In the setup wizard, pick a detected local server or paste an API key, then click **Test Connection**.
3. Save and start chatting. If no custom TTS server is configured, Barycenter speaks with the built-in OS voice.

## Features

- Token-by-token streaming chat with Markdown, Copy, Fork, and Stop
- **Branching JSONL sessions:** fork any conversation turn into a new branch, switch sessions/branches in the chat bar, rewind, or compact long threads into checkpoints
- **Hot-loadable self-authored tool extensions:** create `command`, `http_local`, or `prompt_template` tools via chat or **Agent Hub → Extensions** with strict path validation, timeouts, and zero secret exposure
- **Durable resumable runs:** multi-step tool runs checkpoint automatically and surface an inline recovery banner after restarts with one-click **Resume** or **Dismiss**
- **Speaker Mode + Real-Time Acoustic Echo Cancellation (AEC):** pure-Rust 256-tap NLMS echo canceller with double-talk detection plus half-duplex Speaker Mode and room-reverb cooldown so voice mode works cleanly on desktop speakers without self-interruption
- Six-step autonomous tool loop (read-only tools run automatically; mutating tools pause for inline Approve / Deny)
- Thinking ON/OFF toggle, custom assistant name, and custom wake word
- Agent Hub for Memory, Skills, Scheduled Jobs, Extensions, and Durable Runs
- Specialist sub-agents coordinated by the named assistant
- Safe desktop controls for installed apps, allowlisted URIs, and window focus
- Hard storage caps:
  - `sessions/*.jsonl`: 24 sessions, 300 entries, 256 KB per file
  - `extensions/*.json`: 64 extensions, 16 KB manifest / 32 KB script, 1–60s timeout, 4,000-char output cap
  - `runs/*.json`: 30 durable runs, 40 steps per run
  - `memory.json`: 500 entries, 500 characters each, oldest-entry eviction, compact JSON
  - `skills/*.md`: 100 skills, 16 KB each
  - `jobs.json`: 50 jobs, 2,000-character prompts, 1,600-character in-place `last_output`, compact JSON
  - `barycenter-ui.log`: 512 KB rotating UI log
- Optional Home Assistant, speech-to-text, text-to-speech, and screen vision
- **Scalable 3D articulated desktop companion** (50%–200% live scaling via Settings slider, Right-Click → Size, or Ctrl+Scroll) with multi-monitor floor grounding on Windows, Linux, and macOS
- Desktop GPU disabled (`--disable-gpu`)
- Windows builds use a GUI subsystem and `CREATE_NO_WINDOW` so helper processes do not flash consoles

## Quick start

1. Install [Ollama](https://ollama.com/) and pull a model, for example `ollama pull llama3.2`.
2. Start Barycenter.
3. On first run, keep **Ollama (Local)** selected (`http://127.0.0.1:11434/v1`) and save.

You can also paste an OpenAI API key or point Barycenter at any OpenAI-compatible server.

## Providers

| Provider | Base URL | API key |
| --- | --- | --- |
| Ollama (Local) | `http://127.0.0.1:11434/v1` | Not required |
| OpenAI API | `https://api.openai.com/v1` | Required |
| Custom OpenAI-Compatible | Your server URL | Optional |

Custom mode works with LM Studio, llama.cpp, OpenRouter, Groq, vLLM, and similar `/v1/chat/completions` servers.

API keys are stored in the local app data directory and are never returned to the UI.

## Optional integrations

These stay in a **Not configured** state until you add them in **Personality & Models**:

- Home Assistant URL + token
- Local Whisper / speech-to-text URL
- Local text-to-speech URL
- Local vision URL

Unconfigured integrations do not probe private hosts or show connection errors.

## Privacy

Barycenter is 100% local by default:

- No telemetry
- No bundled cloud account
- Chat, memory, skills, jobs, and keys stay on your machine
- Network calls happen only when you chat with a configured provider, run web search, or use an optional integration you configured

App data lives in `Barycenter` under the platform data directory:

- Windows: `%APPDATA%\Barycenter`
- Linux: `$XDG_DATA_HOME/Barycenter` or `~/.local/share/Barycenter`
- macOS: `~/Library/Application Support/Barycenter`

## Build from source

Requirements for every platform:

- Rust stable
- Node.js only if you want `node --check ui/app.js`

```bash
cd src-tauri
cargo test
cargo build --release
```

The UI is static HTML/CSS/JS in `ui/` and is bundled by Tauri. No separate frontend build step is required.

Installers are produced with the Tauri CLI:

```bash
cargo install tauri-cli --locked
cd src-tauri
cargo tauri build
```

### Windows

- Visual Studio Build Tools with the MSVC toolchain
- WebView2 runtime
- Release builds set `windows_subsystem = "windows"` so the app does not open a console window
- Process helpers that must run on Windows use `CREATE_NO_WINDOW`
- `cargo tauri build` produces NSIS (`.exe`) and MSI installers

### Linux

Install the Tauri, WebKit, and audio development packages. On Debian/Ubuntu:

```bash
sudo apt-get install -y \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev \
  librsvg2-dev libasound2-dev libpulse-dev
```

Runtime needs WebKitGTK 4.1 and a working ALSA, PulseAudio, or PipeWire stack. The companion pet uses a transparent Tauri overlay with software canvas rendering. `cargo tauri build` produces `.deb` and AppImage packages.

### macOS

- Xcode Command Line Tools
- Apple Silicon (`aarch64-apple-darwin`) and Intel (`x86_64-apple-darwin`) are both supported
- Universal binary: `cargo tauri build --target universal-apple-darwin`
- Microphone access requires the usage description in `Info.plist`; grant Microphone permission when macOS prompts
- `cargo tauri build` produces `.app` and `.dmg` bundles
- Transparent companion windows use the macOS private API flag required by Tauri

## Starter skills

On first launch Barycenter writes three generic skills:

- `daily-brief.md`
- `workspace-audit.md`
- `smart-home-helper.md`

## Community

- Report bugs or request features from **Personality & Models → Community & Feedback**
- Copy sanitized diagnostics before sharing logs
- Contribute skills from [community-skills/](community-skills/)
- See [CONTRIBUTING.md](CONTRIBUTING.md) for local development and pull requests

## License

MIT. See [LICENSE](LICENSE).
