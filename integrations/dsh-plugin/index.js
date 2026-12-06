import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import z from "@deepseek-ai/schemastery";
import { defineTool } from "@deepseek-ai/dsh-tools";
import { McpBridge } from "./lib/mcp-client.mjs";
import { buildToolSpecs } from "./lib/tools.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const pkg = JSON.parse(
  readFileSync(path.join(__dirname, "package.json"), "utf8"),
);

export const name = "dsh-plugin-cua-hub";

export const inject = ["tools"];

export const Config = z.object({
  binaryPath: z.string().default(""),
  toolset: z.union(["super", "core", "all"]).default("all"),
  timeoutMs: z.number().default(60000),
  cacheDir: z.string().default(""),
});

export function apply(ctx, config = {}) {
  const bridge = new McpBridge({
    version: pkg.version,
    binaryPath: config.binaryPath ?? "",
    toolset: config.toolset ?? "all",
    timeoutMs: config.timeoutMs ?? 60000,
    cacheDir: config.cacheDir ?? "",
  });

  const specs = buildToolSpecs(bridge, {
    timeoutMs: config.timeoutMs ?? 60000,
  });

  for (const spec of specs) {
    ctx.tools.register(defineTool(spec));
  }

  if (typeof ctx.on === "function") {
    ctx.on("dispose", () => bridge.close());
  }
}
