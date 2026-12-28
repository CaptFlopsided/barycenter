# Coding Harness Integrations

Turn Barycenter into a shared memory, voice, companion-animation, and approval plugin for your open-source coding agents.

## Security & Privacy
- **Off by default**: Enable it in **Settings -> Coding Harness Bridge (MCP & Plugins)**.
- **Loopback only**: Binds strictly to `127.0.0.1` and rejects non-loopback `Host` headers.
- **Bearer token required**: Every request to `/mcp`, `/events`, and `/health` requires the random 256-bit token stored in your app data directory (`harness_bridge.token`).
- **Hidden & off-the-record chats stay private**: Hidden chats are never included in `session_search` or `memory_recall`, and the bridge never logs tokens or chat contents.
- **Safe writes**: Read-only tools run immediately; write tools (`memory_remember`, `project_save`) respect your app's approval and auto-approve settings.

## Choose Your Harness
- **[OpenCode](./opencode/README.md)** — TypeScript lifecycle plugin (`.opencode/plugins/barycenter-companion.ts`) + Streamable HTTP / local MCP config
- **[Pi (pi-mono)](./pi/README.md)** — Native Pi extension (`barycenter-companion.ts`) with lifecycle hooks and `pi.registerTool` bindings
- **[Codex CLI, Claude Code, Goose, Cline/Roo, Continue, Aider](./mcp/README.md)** — Ready-to-paste MCP configs + zero-dependency stdio shim (`barycenter-mcp-stdio.mjs`)
