/**
 * OpenCode plugin for Barycenter's Local Harness Bridge.
 *
 * Drop this file into:
 *   - Project: .opencode/plugins/barycenter-companion.ts
 *   - Global:  ~/.config/opencode/plugins/barycenter-companion.ts
 *
 * Reads connection info automatically from Barycenter's app data directory
 * (or BARYCENTER_BRIDGE_URL / BARYCENTER_BRIDGE_TOKEN / BARYCENTER_DATA_DIR).
 * Fails silently if the companion app is closed or the bridge is disabled.
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";

interface BridgeConnection {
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
  let eventsUrl = process.env.BARYCENTER_EVENTS_URL || "";
  if (!eventsUrl && process.env.BARYCENTER_BRIDGE_URL) {
    eventsUrl = process.env.BARYCENTER_BRIDGE_URL.replace(/\/mcp\/?$/, "/events");
  }
  let token = process.env.BARYCENTER_BRIDGE_TOKEN || "";

  if (!eventsUrl) {
    try {
      const conn = JSON.parse(
        fs.readFileSync(path.join(dir, "harness_bridge.connection.json"), "utf8")
      );
      if (conn && typeof conn.events_url === "string") eventsUrl = conn.events_url;
    } catch {
      eventsUrl = "http://127.0.0.1:17321/events";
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
  return { eventsUrl, token };
}

async function postEvent(payload: Record<string, unknown>): Promise<Record<string, unknown> | null> {
  const bridge = loadBridge();
  if (!bridge) return null;
  try {
    const res = await fetch(bridge.eventsUrl, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + bridge.token,
      },
      body: JSON.stringify({ harness: "opencode", ...payload }),
    });
    if (!res.ok) return null;
    return (await res.json()) as Record<string, unknown>;
  } catch {
    return null;
  }
}

export const BarycenterCompanionPlugin = async () => {
  void postEvent({ event: "session.start", message: "OpenCode connected" });

  return {
    event: async ({ event }: { event: { type?: string; properties?: Record<string, unknown> } }) => {
      const t = event?.type || "";
      if (t === "session.created") {
        await postEvent({ event: "session.start", message: "OpenCode session started" });
      } else if (t === "session.idle") {
        await postEvent({ event: "idle", summary: "OpenCode ready" });
      } else if (t === "session.error") {
        const msg = String(event?.properties?.error || "OpenCode reported an error");
        await postEvent({ event: "error", message: msg });
      }
    },

    "tool.execute.before": async (input: { tool?: string }) => {
      const tool = input?.tool || "tool";
      await postEvent({
        event: "tool.start",
        tool,
        summary: "Running " + tool,
      });
    },

    "tool.execute.after": async (input: { tool?: string }) => {
      const tool = input?.tool || "tool";
      await postEvent({
        event: "tool.end",
        tool,
        summary: "Finished " + tool,
      });
    },

    "permission.ask": async (
      input: { type?: string; title?: string; pattern?: string },
      output: { status?: "ask" | "allow" | "deny" }
    ) => {
      const tool = input?.type || "action";
      const summary = input?.title || input?.pattern || "OpenCode requested permission";
      const waitForBridge = process.env.BARYCENTER_BRIDGE_APPROVALS === "1";
      const res = await postEvent({
        event: "permission.ask",
        tool,
        summary,
        wait: waitForBridge,
      });
      if (waitForBridge && res && typeof res.approved === "boolean") {
        output.status = res.approved ? "allow" : "deny";
      }
    },
  };
};

export default BarycenterCompanionPlugin;
