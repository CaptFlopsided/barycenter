# Aider Notes

Aider does not ship a built-in native MCP client yet (see Aider-AI/aider#3314). You can still pair Aider with Barycenter in two lightweight ways:

1. **Community MCP wrappers** (e.g. LiteLLM / MCP tool bridges): point them at `http://127.0.0.1:17321/mcp` with `Authorization: Bearer $BARYCENTER_BRIDGE_TOKEN` or the stdio shim `barycenter-mcp-stdio.mjs`.
2. **Shell wrapper / git hook notifications** using `POST /events`:
   ```bash
   TOKEN="$(cat ~/.local/share/Barycenter/harness_bridge.token)"
   curl -s -X POST http://127.0.0.1:17321/events \
     -H "Authorization: Bearer $TOKEN" \
     -H "Content-Type: application/json" \
     -d '{"harness":"aider","event":"idle","message":"Aider finished editing","speak":true}'
   ```
