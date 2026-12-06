import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { resolveBinary } from "../lib/installer.mjs";
import { McpBridge } from "../lib/mcp-client.mjs";
import { buildToolSpecs } from "../lib/tools.mjs";

const EXPECTED_TOOL_NAMES = [
  "cua_hub_list_windows",
  "cua_hub_window_state",
  "cua_hub_invoke_element",
  "cua_hub_set_element_value",
  "cua_hub_browser_open",
  "cua_hub_browser_navigate",
  "cua_hub_browser_state",
  "cua_hub_browser_click",
  "cua_hub_browser_type",
  "cua_hub_browser_close",
  "cua_hub_pointer_control",
  "cua_hub_run_flow",
  "cua_hub_skill",
  "cua_hub_call",
];

test("buildToolSpecs defines exact 14 tools with valid schemas and renderers", () => {
  const fakeBridge = {
    async callTool() {
      return { ok: true, text: "ok" };
    },
  };
  const specs = buildToolSpecs(fakeBridge, { timeoutMs: 5000 });
  assert.equal(specs.length, 14);
  assert.deepEqual(
    specs.map((s) => s.name),
    EXPECTED_TOOL_NAMES,
  );
  for (const spec of specs) {
    assert.equal(typeof spec.description, "string");
    assert.ok(spec.description.length > 10);
    assert.equal(typeof spec.execute, "function");
    assert.deepEqual(spec.output.render({}, { ok: true, result: "hello" }), [
      { type: "text", text: "hello" },
    ]);
  }
});

test("McpBridge initializes, dispatches tool calls, handles cua_hub_call JSON, and closes cleanly", async () => {
  const workDir = mkdtempSync(path.join(os.tmpdir(), "dsh-plugin-bridge-"));
  try {
    const mockServerPath = path.join(workDir, "mock-mcp.mjs");
    writeFileSync(
      mockServerPath,
      `
import readline from "node:readline";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "cua-hub", version: "0.2.1" } }
    }) + "\\n");
  } else if (msg.method === "tools/list") {
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: { tools: [{ name: "list_windows" }, { name: "browser_extract" }] }
    }) + "\\n");
  } else if (msg.method === "tools/call") {
    if (msg.params.name === "fail_tool") {
      process.stdout.write(JSON.stringify({
        jsonrpc: "2.0",
        id: msg.id,
        result: { isError: true, content: [{ type: "text", text: "simulated failure" }] }
      }) + "\\n");
      return;
    }
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: msg.id,
      result: {
        isError: false,
        content: [{ type: "text", text: JSON.stringify({ tool: msg.params.name, args: msg.params.arguments }) }]
      }
    }) + "\\n");
  }
});
`,
    );

    const bridge = new McpBridge({
      version: "0.2.1",
      binaryPath: process.execPath,
      spawnArgs: [mockServerPath],
      timeoutMs: 5000,
    });

    try {
      const specs = buildToolSpecs(bridge, { timeoutMs: 5000 });
      const byName = new Map(specs.map((s) => [s.name, s]));

      const listed = await bridge.listTools();
      assert.equal(listed.tools.length, 2);

      const r1 = await byName.get("cua_hub_list_windows").execute({});
      assert.equal(r1.ok, true);
      assert.deepEqual(JSON.parse(r1.result), {
        tool: "list_windows",
        args: {},
      });

      const r2 = await byName.get("cua_hub_call").execute({
        tool: "browser_extract",
        arguments_json: '{"mode":"tables"}',
      });
      assert.equal(r2.ok, true);
      assert.deepEqual(JSON.parse(r2.result), {
        tool: "browser_extract",
        args: { mode: "tables" },
      });

      const badJson = await byName.get("cua_hub_call").execute({
        tool: "browser_extract",
        arguments_json: "{not-json",
      });
      assert.equal(badJson.ok, false);
      assert.match(badJson.result, /Invalid arguments_json/);

      const toolErr = await byName.get("cua_hub_call").execute({
        tool: "fail_tool",
        arguments_json: "{}",
      });
      assert.equal(toolErr.ok, false);
      assert.equal(toolErr.result, "simulated failure");

      const ctrlRes = await byName.get("cua_hub_pointer_control").execute({
        action: "release",
        policy: "manual",
        motion: "smooth",
      });
      assert.equal(ctrlRes.ok, true);
      assert.deepEqual(JSON.parse(ctrlRes.result), {
        tool: "pointer_control",
        args: { action: "release", policy: "manual", motion: "smooth" },
      });

      const recStart = await byName.get("cua_hub_skill").execute({
        action: "record_start",
        name: "export_flow",
      });
      assert.equal(recStart.ok, true);
      assert.deepEqual(JSON.parse(recStart.result), {
        tool: "skill",
        args: { action: "record_start", name: "export_flow" },
      });

      const recStop = await byName.get("cua_hub_skill").execute({
        action: "record_stop",
        name: "export_flow",
        params_json: '{"report":"Q4"}',
        auto_parameterize: true,
      });
      assert.equal(recStop.ok, true);
      assert.deepEqual(JSON.parse(recStop.result), {
        tool: "skill",
        args: {
          action: "record_stop",
          name: "export_flow",
          params: { report: "Q4" },
          auto_parameterize: true,
        },
      });
    } finally {
      await bridge.close();
    }
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
});

test("resolveBinary prioritizes binaryPath/CUA_HUB_BIN and downloads+verifies SHA-256 fallback", async () => {
  const workDir = mkdtempSync(path.join(os.tmpdir(), "dsh-plugin-bin-"));
  try {
    const dummyBin = path.join(workDir, "dummy-cua-hub");
    writeFileSync(dummyBin, "#!/bin/sh\necho ok\n", { mode: 0o755 });

    const viaConfig = await resolveBinary({
      version: "0.2.1",
      binaryPath: dummyBin,
      platform: "linux",
      arch: "x64",
    });
    assert.equal(viaConfig, dummyBin);

    const viaEnv = await resolveBinary({
      version: "0.2.1",
      env: { CUA_HUB_BIN: dummyBin },
      platform: "linux",
      arch: "x64",
    });
    assert.equal(viaEnv, dummyBin);

    const pkgSrc = path.join(workDir, "pkg-src");
    execFileSync("mkdir", ["-p", pkgSrc]);
    writeFileSync(path.join(pkgSrc, "cua-hub"), "#!/bin/sh\necho v0.2.1\n", {
      mode: 0o755,
    });
    const archiveName = "cua-hub-linux-x64-0.2.1.tar.gz";
    const archivePath = path.join(workDir, archiveName);
    execFileSync("tar", ["-czf", archivePath, "-C", pkgSrc, "cua-hub"]);
    const archiveBytes = readFileSync(archivePath);
    const sha = createHash("sha256").update(archiveBytes).digest("hex");

    const server = http.createServer((req, res) => {
      if (req.url === "/SHA256SUMS.txt") {
        res.writeHead(200);
        res.end(`${sha}  ${archiveName}\n`);
        return;
      }
      if (req.url === `/${archiveName}`) {
        res.writeHead(200);
        res.end(archiveBytes);
        return;
      }
      res.writeHead(404);
      res.end();
    });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const baseUrl = `http://127.0.0.1:${server.address().port}`;
    try {
      const downloaded = await resolveBinary({
        version: "0.2.1",
        cacheDir: path.join(workDir, "cache"),
        skipPathLookup: true,
        platform: "linux",
        arch: "x64",
        env: { CUA_HUB_RELEASE_BASE_URL: baseUrl },
        log: () => {},
      });
      assert.equal(readFileSync(downloaded, "utf8"), "#!/bin/sh\necho v0.2.1\n");
    } finally {
      await new Promise((resolve) => server.close(resolve));
    }
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }
});
