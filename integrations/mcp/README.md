# Generic MCP Harness Configs

Any coding harness that speaks **Model Context Protocol (MCP)** over Streamable HTTP or stdio can connect to Barycenter's Local Harness Bridge.

## Exposed Tools
| Tool | Kind | Behavior |
| --- | --- | --- |
| `memory_recall` | Read-only | Searches persistent memory (no prompt; excludes hidden chats) |
| `memory_remember` | Write | Saves memory (follows app approval / auto-approve rules) |
| `project_list` | Read-only | Lists saved project memory entries |
| `project_get` | Read-only | Reads one project memory file |
| `project_save` | Write | Updates project memory (follows app approval / auto-approve rules) |
| `session_search` | Read-only | Searches normal past sessions, projects, and memory (excludes hidden chats) |
| `speak` | Action | Speaks text aloud via the app's local TTS & audio output |
| `notify` | Action | Shows a notification bubble on the desktop companion & app |
| `set_status` | Action | Animates the companion (`busy`, `idle`, `needs-attention`) |
| `request_approval` | Action | Pops up an Approve/Deny card in the app & companion and waits |

## Ready-to-Paste Configs
- **Codex CLI**: `codex-cli.toml` -> paste into `~/.codex/config.toml`
- **Claude Code**: `claude-code.json` -> paste into `.mcp.json` (or run `claude mcp add --transport http barycenter http://127.0.0.1:17321/mcp --header "Authorization: Bearer $BARYCENTER_BRIDGE_TOKEN"`)
- **Goose**: `goose.yaml` -> paste under `extensions:` in `~/.config/goose/config.yaml`
- **Cline / Roo Code**: `cline-roo.json` -> paste into `cline_mcp_settings.json`
- **Continue**: `continue.yaml` -> paste under `mcpServers:` in `~/.continue/config.yaml`
- **Aider**: see `aider.md`

## Zero-Dependency Stdio Shim
If your harness only supports stdio MCP servers (or you don't want to manage an env var), point it at:
```bash
node /path/to/barycenter/integrations/mcp/barycenter-mcp-stdio.mjs
```
It auto-reads the port and bearer token from Barycenter's app data directory. Set `BARYCENTER_DATA_DIR` if you use a custom data folder.
