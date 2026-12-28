# OpenCode Integration

Connect OpenCode to Barycenter for shared memory, project notes, voice TTS, companion animations, and approval popups.

## 1. Enable the Local Harness Bridge
1. Open Barycenter -> **Settings** -> **Coding Harness Bridge (MCP & Plugins)**.
2. Toggle **Enable Local Harness Bridge (127.0.0.1 only)** on.
3. Click **Copy Token** (or let the plugin auto-read it from the app data folder).

## 2. Install the Lifecycle Plugin (Companion Animations + Approvals)
Copy `barycenter-companion.ts` into either:
- Project-local: `.opencode/plugins/barycenter-companion.ts`
- Global: `~/.config/opencode/plugins/barycenter-companion.ts`

Optional environment variables:
- `BARYCENTER_BRIDGE_APPROVALS=1` — route OpenCode `permission.ask` prompts through Barycenter's approval card (off by default, which shows a non-blocking companion notification instead).
- `BARYCENTER_DATA_DIR` — override the app data directory if you run a custom build.

## 3. Add the MCP Server (Memory, Project Notes, Voice, Status, Approvals)
Set `BARYCENTER_BRIDGE_TOKEN` in your shell environment, then add the snippet from `opencode.json` to your project `opencode.json` or `~/.config/opencode/opencode.json`:

```bash
opencode mcp add barycenter --url http://127.0.0.1:17321/mcp --header 'Authorization=Bearer {env:BARYCENTER_BRIDGE_TOKEN}'
opencode mcp list
```

Prefer auto-discovering the token without an env var? Use the stdio shim in `../mcp/barycenter-mcp-stdio.mjs` as a `"type": "local"` server:
```json
{
  "mcp": {
    "servers": {
      "barycenter": {
        "type": "local",
        "command": ["node", "/path/to/barycenter/integrations/mcp/barycenter-mcp-stdio.mjs"]
      }
    }
  }
}
```
