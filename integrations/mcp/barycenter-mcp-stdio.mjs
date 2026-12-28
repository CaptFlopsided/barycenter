#!/usr/bin/env node
/**
 * Zero-dependency MCP stdio <-> Streamable HTTP proxy for Barycenter.
 *
 * Connects any stdio-only MCP client (Codex CLI, Claude Code, Goose, Cline,
 * Continue, OpenCode local mode, etc.) to the local loopback Harness Bridge
 * on http://127.0.0.1:<port>/mcp.
 *
 * Environment overrides (optional):
 *   BARYCENTER_BRIDGE_URL   - e.g. http://127.0.0.1:17321/mcp
 *   BARYCENTER_BRIDGE_TOKEN - bearer token (otherwise read from app data dir)
 *   BARYCENTER_DATA_DIR     - custom app data dir containing harness_bridge.token
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";

function defaultDataDir() {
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

function loadConnection() {
  const dir = defaultDataDir();
  let url = process.env.BARYCENTER_BRIDGE_URL || "";
  let token = process.env.BARYCENTER_BRIDGE_TOKEN || "";

  if (!url) {
    try {
      const conn = JSON.parse(
        fs.readFileSync(path.join(dir, "harness_bridge.connection.json"), "utf8")
      );
      if (conn && typeof conn.mcp_url === "string") url = conn.mcp_url;
    } catch {
      url = "http://127.0.0.1:17321/mcp";
    }
  }

  if (!token) {
    try {
      token = fs.readFileSync(path.join(dir, "harness_bridge.token"), "utf8").trim();
    } catch {
      token = "";
    }
  }

  return { url, token };
}

function writeMessage(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

async function forwardJsonRpc(msg) {
  const { url, token } = loadConnection();
  if (!token) {
    if (msg && msg.id !== undefined) {
      writeMessage({
        jsonrpc: "2.0",
        id: msg.id,
        error: {
          code: -32001,
          message:
            "Barycenter Harness Bridge token not found. Enable the bridge in Settings -> Coding Harness Bridge.",
        },
      });
    }
    return;
  }

  try {
    const res = await fetch(url, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Authorization: "Bearer " + token,
      },
      body: JSON.stringify(msg),
    });

    if (res.status === 202) return;
    const text = await res.text();
    if (!text.trim()) return;
    const parsed = JSON.parse(text);
    if (parsed && typeof parsed === "object") {
      writeMessage(parsed);
    }
  } catch (err) {
    if (msg && msg.id !== undefined) {
      writeMessage({
        jsonrpc: "2.0",
        id: msg.id,
        error: {
          code: -32002,
          message: "Failed to reach Barycenter Harness Bridge at " + url + ": " + String(err),
        },
      });
    }
  }
}

let buffer = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  while (true) {
    const nl = buffer.indexOf("\n");
    if (nl === -1) break;
    const line = buffer.slice(0, nl).trim();
    buffer = buffer.slice(nl + 1);
    if (!line || line.startsWith("Content-Length:")) continue;
    try {
      const msg = JSON.parse(line);
      void forwardJsonRpc(msg);
    } catch {
      // Ignore partial or non-JSON framing lines
    }
  }
});
