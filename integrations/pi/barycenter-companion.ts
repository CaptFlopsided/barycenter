/**
 * Pi (pi-mono coding-agent) extension for Barycenter's Local Harness Bridge.
 *
 * Install into:
 *   - Global:  ~/.pi/agent/extensions/barycenter-companion.ts
 *   - Project: .pi/extensions/barycenter-companion.ts
 *   - Ad-hoc:  pi -e /path/to/barycenter-companion.ts
 *
 * Hooks Pi's lifecycle events so the desktop companion animates live, and
 * registers Barycenter's memory, project, search, voice, notify, and approval
 * tools directly with pi.registerTool(...).
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";

interface BridgeConnection {
  mcpUrl: string;
  eventsUrl: string;
  token: string;
}

function defaultDataDir(): string {
  if (process.env.BARYCENTER_DATA_DIR) return process.env.BARYCENTER_DATA_DIR;
  if (process.platform === "win32" && process.env.APPDATA) {
    return path.join(process.env.APPDATA, "Barycenter");
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Application Support", "Barycenter");
  }
  const xdg = process.env.XDG_DATA_HOME;
  if (xdg && xdg.trim()) return path.join(xdg, "Barycenter");
  return path.join(os.homedir(), ".local", "share", "Barycenter");
}

function loadBridge(): BridgeConnection | null {
  const dir = defaultDataDir();
  let mcpUrl = process.env.BARYCENTER_BRIDGE_URL || "";
  let eventsUrl = process.env.BARYCENTER_EVENTS_URL || "";
  let token = process.env.BARYCENTER_BRIDGE_TOKEN || "";

  if (!mcpUrl || !eventsUrl) {
    try {
      const conn = JSON.parse(
        fs.readFileSync(path.join(dir, "harness_bridge.connection.json"), "utf8")
      );
      if (!mcpUrl && typeof conn.mcp_url === "string") mcpUrl = conn.mcp_url;
      if (!eventsUrl && typeof conn.events_url === "string") eventsUrl = conn.events_url;
    } catch {
      if (!mcpUrl) mcpUrl = "http://127.0.0.1:17321/mcp";
      if (!eventsUrl) eventsUrl = "http://127.0.0.1:17321/events";
    }
  }

  if (!token) {
    try {
      token = fs.readFileSync(path.join(dir, "harness_bridge.token"), "utf8").trim();
    } catch {
      return null;
    }
  }

  if (!token) return null;
  return { mcpUrl, eventsUrl, token };
}

async function postEvent(payload: Record<string, unknown>): Promise<void> {
  const bridge = loadBridge();
  if (!bridge) return;
  try {
    await fetch(bridge.eventsUrl, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + bridge.token,
      },
      body: JSON.stringify({ harness: "pi", ...payload }),
    });
  } catch {
    // Fail silently if companion is closed
  }
}

async function callMcpTool(name: string, args: Record<string, unknown>): Promise<string> {
  const bridge = loadBridge();
  if (!bridge) {
    return JSON.stringify({
      error: "Barycenter Harness Bridge is not enabled or token not found.",
    });
  }
  const res = await fetch(bridge.mcpUrl, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Authorization: "Bearer " + bridge.token,
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: Date.now(),
      method: "tools/call",
      params: { name, arguments: args },
    }),
  });
  const body = (await res.json()) as {
    result?: { content?: Array<{ text?: string }> };
    error?: { message?: string };
  };
  if (body.error) return JSON.stringify({ error: body.error.message || "Bridge error" });
  return body.result?.content?.[0]?.text || JSON.stringify(body.result || {});
}

// Structural types so this extension has zero build-time coupling to a specific Pi version
interface PiExtensionAPI {
  on(event: string, handler: (event: Record<string, unknown>, ctx: unknown) => unknown): void;
  registerTool(def: {
    name: string;
    label: string;
    description: string;
    parameters: Record<string, unknown>;
    execute: (
      toolCallId: string,
      params: Record<string, unknown>
    ) => Promise<{ content: Array<{ type: "text"; text: string }>; details: Record<string, unknown> }>;
  }): void;
}

export default function barycenterPiExtension(pi: PiExtensionAPI) {
  pi.on("session_start", async () => {
    await postEvent({ event: "session.start", message: "Pi session connected" });
  });

  pi.on("before_agent_start", async () => {
    await postEvent({ event: "tool.start", summary: "Pi thinking…" });
  });

  pi.on("tool_execution_start", async (ev) => {
    const tool = String(ev?.toolName || ev?.tool || "tool");
    await postEvent({ event: "tool.start", tool, summary: "Running " + tool });
  });

  pi.on("tool_execution_end", async (ev) => {
    const tool = String(ev?.toolName || ev?.tool || "tool");
    const isErr = Boolean(ev?.isError);
    await postEvent({
      event: isErr ? "error" : "tool.end",
      tool,
      summary: (isErr ? "Error in " : "Finished ") + tool,
    });
  });

  pi.on("agent_settled", async () => {
    await postEvent({ event: "idle", summary: "Pi ready" });
  });

  pi.on("session_shutdown", async () => {
    await postEvent({ event: "idle", summary: "Pi disconnected" });
  });

  const tools: Array<{
    name: string;
    mcpName: string;
    label: string;
    description: string;
    parameters: Record<string, unknown>;
  }> = [
    {
      name: "barycenter_memory_recall",
      mcpName: "memory_recall",
      label: "Barycenter Memory Recall",
      description: "Search Barycenter's persistent user memory (read-only; excludes hidden chats).",
      parameters: {
        type: "object",
        properties: {
          query: { type: "string" },
          limit: { type: "integer" },
        },
        required: ["query"],
      },
    },
    {
      name: "barycenter_memory_remember",
      mcpName: "memory_remember",
      label: "Barycenter Memory Remember",
      description: "Save a durable fact or preference to Barycenter memory (follows app approval rules).",
      parameters: {
        type: "object",
        properties: {
          category: { type: "string" },
          content: { type: "string" },
        },
        required: ["content"],
      },
    },
    {
      name: "barycenter_project_list",
      mcpName: "project_list",
      label: "Barycenter Project List",
      description: "List saved project memory files (read-only).",
      parameters: { type: "object", properties: {} },
    },
    {
      name: "barycenter_project_get",
      mcpName: "project_get",
      label: "Barycenter Project Get",
      description: "Read a project memory file by slug or query (read-only).",
      parameters: {
        type: "object",
        properties: { slug_or_query: { type: "string" } },
        required: ["slug_or_query"],
      },
    },
    {
      name: "barycenter_project_save",
      mcpName: "project_save",
      label: "Barycenter Project Save",
      description: "Create or update a project memory entry (follows app approval rules).",
      parameters: {
        type: "object",
        properties: {
          slug: { type: "string" },
          title: { type: "string" },
          goal: { type: "string" },
          status: { type: "string" },
          next_step: { type: "string" },
        },
        required: ["title"],
      },
    },
    {
      name: "barycenter_session_search",
      mcpName: "session_search",
      label: "Barycenter Session Search",
      description: "Search normal past sessions, projects, and memory (excludes hidden chats).",
      parameters: {
        type: "object",
        properties: {
          query: { type: "string" },
          limit: { type: "integer" },
        },
        required: ["query"],
      },
    },
    {
      name: "barycenter_speak",
      mcpName: "speak",
      label: "Barycenter Speak",
      description: "Speak a short message aloud using Barycenter's local TTS.",
      parameters: {
        type: "object",
        properties: { text: { type: "string" } },
        required: ["text"],
      },
    },
    {
      name: "barycenter_notify",
      mcpName: "notify",
      label: "Barycenter Notify",
      description: "Show a notification bubble on the desktop companion.",
      parameters: {
        type: "object",
        properties: {
          title: { type: "string" },
          message: { type: "string" },
          level: { type: "string" },
        },
        required: ["message"],
      },
    },
    {
      name: "barycenter_set_status",
      mcpName: "set_status",
      label: "Barycenter Set Status",
      description: "Update the desktop companion animation and status (busy, idle, or needs-attention).",
      parameters: {
        type: "object",
        properties: {
          status: { type: "string", enum: ["busy", "idle", "needs-attention"] },
          label: { type: "string" },
        },
        required: ["status"],
      },
    },
    {
      name: "barycenter_request_approval",
      mcpName: "request_approval",
      label: "Barycenter Request Approval",
      description: "Show an Approve/Deny popup on Barycenter and wait for the user's answer.",
      parameters: {
        type: "object",
        properties: {
          tool: { type: "string" },
          summary: { type: "string" },
          details: { type: "string" },
          timeout_sec: { type: "integer" },
        },
        required: ["tool", "summary"],
      },
    },
  ];

  for (const t of tools) {
    pi.registerTool({
      name: t.name,
      label: t.label,
      description: t.description,
      parameters: t.parameters,
      async execute(_toolCallId, params) {
        const text = await callMcpTool(t.mcpName, { harness: "pi", ...(params || {}) });
        return {
          content: [{ type: "text", text }],
          details: {},
        };
      },
    });
  }
}
