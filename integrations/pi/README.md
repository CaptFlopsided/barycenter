# Pi (pi-mono) Integration

Pi is extension-native: one extension file wires both lifecycle hooks (`session_start`, `tool_execution_start`, `tool_execution_end`, `agent_settled`) and custom tools (`memory_recall`, `memory_remember`, `project_*`, `session_search`, `speak`, `notify`, `request_approval`).

## 1. Enable the Local Harness Bridge
Open Barycenter -> **Settings** -> **Coding Harness Bridge (MCP & Plugins)** and toggle **Enable Local Harness Bridge (127.0.0.1 only)** on.

## 2. Install the Extension
Copy `barycenter-companion.ts` to:
- Global: `~/.pi/agent/extensions/barycenter-companion.ts`
- Project: `.pi/extensions/barycenter-companion.ts`

Or test immediately without copying:
```bash
pi -e /path/to/barycenter/integrations/pi/barycenter-companion.ts
```

The extension auto-discovers the loopback URL and bearer token from Barycenter's app data directory (or `BARYCENTER_DATA_DIR` / `BARYCENTER_BRIDGE_TOKEN`).

## Optional: Using Pi with an MCP Adapter
If you use a community MCP adapter for Pi (such as `pi-mcp-adapter`), point it at `http://127.0.0.1:17321/mcp` with `Authorization: Bearer <token>`, or run `node /path/to/integrations/mcp/barycenter-mcp-stdio.mjs`.
