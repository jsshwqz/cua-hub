import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { resolveBinary } from "./installer.mjs";

export class McpBridge {
  constructor({
    version,
    binaryPath = "",
    toolset = "all",
    timeoutMs = 60000,
    cacheDir = "",
    spawnArgs = null,
    skipPathLookup = false,
    env = process.env,
    log = () => {},
  }) {
    this.version = version;
    this.binaryPath = binaryPath;
    this.toolset = toolset;
    this.timeoutMs = timeoutMs;
    this.cacheDir = cacheDir;
    this.spawnArgs = spawnArgs;
    this.skipPathLookup = skipPathLookup;
    this.env = env;
    this.log = log;

    this.child = null;
    this.rl = null;
    this.nextId = 1;
    this.pending = new Map();
    this.startPromise = null;
    this.initialized = false;
    this.stderrTail = [];
  }

  _rejectAllPending(err) {
    for (const [, entry] of this.pending) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  _handleLine(line) {
    const trimmed = line.trim();
    if (!trimmed) {
      return;
    }
    let msg;
    try {
      msg = JSON.parse(trimmed);
    } catch {
      return;
    }
    if (msg.id === undefined || msg.id === null) {
      return;
    }
    const entry = this.pending.get(msg.id);
    if (!entry) {
      return;
    }
    this.pending.delete(msg.id);
    clearTimeout(entry.timer);
    if (msg.error) {
      entry.reject(
        new Error(
          `MCP error (${msg.error.code ?? "unknown"}): ${msg.error.message ?? JSON.stringify(msg.error)}`,
        ),
      );
      return;
    }
    entry.resolve(msg.result);
  }

  _request(method, params, timeoutMs = this.timeoutMs) {
    if (!this.child || !this.child.stdin || this.child.killed) {
      return Promise.reject(new Error("cua-hub MCP process is not running"));
    }
    const id = this.nextId++;
    const payload = JSON.stringify({
      jsonrpc: "2.0",
      id,
      method,
      params,
    });
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`MCP request ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.child.stdin.write(`${payload}\n`, "utf8", (err) => {
        if (err) {
          this.pending.delete(id);
          clearTimeout(timer);
          reject(err);
        }
      });
    });
  }

  _notify(method, params) {
    if (!this.child || !this.child.stdin || this.child.killed) {
      return;
    }
    const payload = JSON.stringify({
      jsonrpc: "2.0",
      method,
      ...(params === undefined ? {} : { params }),
    });
    this.child.stdin.write(`${payload}\n`, "utf8");
  }

  async ensureStarted() {
    if (this.initialized && this.child && !this.child.killed) {
      return;
    }
    if (this.startPromise) {
      return this.startPromise;
    }
    this.startPromise = (async () => {
      try {
        const resolved = await resolveBinary({
          version: this.version,
          binaryPath: this.binaryPath,
          cacheDir: this.cacheDir,
          skipPathLookup: this.skipPathLookup,
          env: this.env,
          log: this.log,
        });
        const args =
          this.spawnArgs ?? ["serve", "--tools", this.toolset || "all"];
        const child = spawn(resolved, args, {
          env: this.env,
          stdio: ["pipe", "pipe", "pipe"],
          windowsHide: true,
        });
        this.child = child;
        this.stderrTail = [];

        this.rl = createInterface({ input: child.stdout });
        this.rl.on("line", (line) => this._handleLine(line));

        child.stderr.on("data", (chunk) => {
          const text = chunk.toString("utf8");
          this.stderrTail.push(text);
          if (this.stderrTail.length > 20) {
            this.stderrTail.shift();
          }
        });

        child.on("error", (err) => {
          this.initialized = false;
          this.child = null;
          this._rejectAllPending(err);
        });

        child.on("exit", (code, signal) => {
          const tail = this.stderrTail.join("").slice(-500);
          this.initialized = false;
          this.child = null;
          if (this.rl) {
            this.rl.close();
            this.rl = null;
          }
          this._rejectAllPending(
            new Error(
              `cua-hub MCP exited (code=${code}, signal=${signal})${tail ? `: ${tail}` : ""}`,
            ),
          );
        });

        await this._request("initialize", {
          protocolVersion: "2024-11-05",
          capabilities: {},
          clientInfo: {
            name: "dsh-plugin-cua-hub",
            version: this.version,
          },
        });
        this._notify("notifications/initialized", {});
        this.initialized = true;
      } catch (err) {
        await this.close();
        throw err;
      } finally {
        this.startPromise = null;
      }
    })();
    return this.startPromise;
  }

  async listTools(timeoutMs = this.timeoutMs) {
    await this.ensureStarted();
    return this._request("tools/list", {}, timeoutMs);
  }

  async callTool(toolName, args = {}, timeoutMs = this.timeoutMs) {
    await this.ensureStarted();
    const result = await this._request(
      "tools/call",
      {
        name: toolName,
        arguments: args,
      },
      timeoutMs,
    );
    const content = Array.isArray(result?.content) ? result.content : [];
    const texts = content
      .map((item) => {
        if (item?.type === "text" && typeof item.text === "string") {
          return item.text;
        }
        return JSON.stringify(item);
      })
      .filter(Boolean);
    const text = texts.join("\n") || JSON.stringify(result);
    return {
      ok: result?.isError !== true,
      text,
      raw: result,
    };
  }

  async close() {
    this.initialized = false;
    this._rejectAllPending(new Error("cua-hub MCP bridge closed"));
    if (this.rl) {
      this.rl.close();
      this.rl = null;
    }
    const child = this.child;
    this.child = null;
    if (child && !child.killed) {
      try {
        child.kill();
      } catch {
        // ignore if already exited
      }
    }
  }
}
