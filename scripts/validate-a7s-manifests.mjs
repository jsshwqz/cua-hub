#!/usr/bin/env node
// Validate cua-hub release manifests before tagging / publishing.
//
// Zero dependencies, no network. Checks:
//   1. Version parity: Cargo.toml ([workspace.package] or [package]) vs
//      npm/cua-hub/package.json (incl. mcpName), .claude-plugin/plugin.json,
//      .claude-plugin/marketplace.json, root plugin.json, server.json
//      (top-level and per-package version).
//   2. Agent Plugins 1.0.0 / 1.1.0 closed-schema shape for the root
//      plugin.json and mcp.json (allowed top-level fields, matching
//      $schema versions, stdio-only cua-hub entry, no remote servers).
//   3. MCP Registry server.json basics: description <= 100 chars, stdio
//      transport, existing packageArguments preserved (serve positional).
//   4. Path-traversal rejection in manifest string values: ../, ..\\,
//      backslashes, Windows drive letters, and ${...} placeholders other
//      than ${PLUGIN_ROOT} / ${PLUGIN_DATA}; plugin-relative paths
//      (source, skills) must start with ./ and resolve inside the root.
//   5. Secret / private-endpoint residue scan over the manifest files:
//      a7s.ai endpoints, common API-key shapes, bearer tokens, private
//      keys, and RFC1918 / loopback addresses.
//
// Exit code 0 = all checks passed; 1 = at least one failure (listed).

import { readFileSync, existsSync } from "node:fs";
import { dirname, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const errors = [];
const fail = (msg) => errors.push(msg);

function readText(rel) {
  const p = resolve(root, rel);
  if (!existsSync(p)) {
    fail(`missing file: ${rel}`);
    return null;
  }
  return readFileSync(p, "utf8");
}

function readJson(rel) {
  const text = readText(rel);
  if (text === null) return null;
  try {
    return JSON.parse(text);
  } catch (e) {
    fail(`${rel}: invalid JSON (${e.message})`);
    return null;
  }
}

// --- 1. Cargo version -------------------------------------------------------
function cargoVersion() {
  const text = readText("Cargo.toml");
  if (text === null) return null;
  // Prefer [workspace.package], fall back to [package].
  for (const section of ["workspace.package", "package"]) {
    const re = new RegExp(
      `\\[${section.replace(".", "\\.")}\\][^[]*?^version\\s*=\\s*"([^"]+)"`,
      "ms",
    );
    const m = text.match(re);
    if (m) return m[1];
  }
  fail("Cargo.toml: no version found under [workspace.package] or [package]");
  return null;
}

const version = cargoVersion();
const checkVersion = (label, value) => {
  if (value === undefined || value === null) {
    fail(`${label}: version missing`);
  } else if (version !== null && value !== version) {
    fail(`${label}: version ${value} != Cargo.toml ${version}`);
  }
};

// --- Load manifests ---------------------------------------------------------
const npmPkg = readJson("npm/cua-hub/package.json");
const claudePlugin = readJson(".claude-plugin/plugin.json");
const marketplace = readJson(".claude-plugin/marketplace.json");
const plugin = readJson("plugin.json");
const mcp = readJson("mcp.json");
const server = readJson("server.json");

if (npmPkg) {
  checkVersion("npm/cua-hub/package.json", npmPkg.version);
  if (!npmPkg.mcpName) fail("npm/cua-hub/package.json: mcpName missing");
}
if (claudePlugin) checkVersion(".claude-plugin/plugin.json", claudePlugin.version);
if (marketplace) {
  checkVersion(".claude-plugin/marketplace.json metadata", marketplace.metadata?.version);
  for (const [i, p] of (marketplace.plugins ?? []).entries()) {
    checkVersion(`.claude-plugin/marketplace.json plugins[${i}]`, p.version);
  }
}
if (plugin) checkVersion("plugin.json", plugin.version);

// --- 2. Agent Plugins closed schema (1.0.0 and 1.1.0) -----------------------
const PLUGIN_FIELDS = new Set([
  "$schema", "name", "displayName", "version", "description", "author",
  "homepage", "repository", "license", "privacyPolicyUrl",
  "termsOfServiceUrl", "keywords", "extensions",
]);
const AUTHOR_FIELDS = new Set(["name", "email", "url"]);
const SCHEMA_RE =
  /^https:\/\/agent-plugins\.org\/schemas\/(1\.[01]\.0)\/(plugin|mcp)\.schema\.json$/;

let pluginSchemaVersion = null;
if (plugin) {
  for (const key of Object.keys(plugin)) {
    if (!PLUGIN_FIELDS.has(key)) fail(`plugin.json: undefined top-level field "${key}"`);
  }
  const m = String(plugin.$schema ?? "").match(SCHEMA_RE);
  if (!m || m[2] !== "plugin") {
    fail(`plugin.json: $schema must be an Agent Plugins 1.0.0/1.1.0 plugin schema URL`);
  } else {
    pluginSchemaVersion = m[1];
  }
  if (!/^[a-z0-9][a-z0-9.-]*$/.test(plugin.name ?? "") || /--|[.][.]|[.-]$/.test(plugin.name ?? "")) {
    fail(`plugin.json: name "${plugin.name}" violates the portable name pattern`);
  }
  if (plugin.author) {
    for (const key of Object.keys(plugin.author)) {
      if (!AUTHOR_FIELDS.has(key)) fail(`plugin.json: undefined author field "${key}"`);
    }
  }
}

if (mcp) {
  for (const key of Object.keys(mcp)) {
    if (key !== "$schema" && key !== "mcpServers") {
      fail(`mcp.json: undefined top-level field "${key}"`);
    }
  }
  const m = String(mcp.$schema ?? "").match(SCHEMA_RE);
  if (!m || m[2] !== "mcp") {
    fail("mcp.json: $schema must be an Agent Plugins 1.0.0/1.1.0 mcp schema URL");
  } else if (pluginSchemaVersion && m[1] !== pluginSchemaVersion) {
    fail(`mcp.json: $schema version ${m[1]} != plugin.json ${pluginSchemaVersion}`);
  }
  const servers = mcp.mcpServers ?? {};
  const names = Object.keys(servers);
  if (names.length !== 1 || names[0] !== "cua-hub") {
    fail(`mcp.json: must contain exactly the cua-hub server, found [${names.join(", ")}]`);
  }
  const entry = servers["cua-hub"];
  if (entry) {
    if (entry.type !== "stdio") fail("mcp.json: cua-hub must be a stdio server (no remote endpoints)");
    if (entry.url || entry.headers) fail("mcp.json: cua-hub must not carry url/headers");
    if (entry.env && Object.keys(entry.env).length > 0) {
      fail("mcp.json: cua-hub must not embed env values (secrets belong in the client)");
    }
  }
}

// --- 3. server.json (MCP Registry) ------------------------------------------
if (server) {
  checkVersion("server.json", server.version);
  if (npmPkg?.mcpName && server.name !== npmPkg.mcpName) {
    fail(`server.json: name ${server.name} != npm mcpName ${npmPkg.mcpName}`);
  }
  if ((server.description ?? "").length > 100) {
    fail(`server.json: description is ${server.description.length} chars (max 100)`);
  }
  for (const [i, pkg] of (server.packages ?? []).entries()) {
    checkVersion(`server.json packages[${i}]`, pkg.version);
    if (pkg.transport?.type !== "stdio") {
      fail(`server.json packages[${i}]: transport must stay stdio`);
    }
    const args = pkg.packageArguments ?? [];
    if (!args.some((a) => a.type === "positional" && a.value === "serve")) {
      fail(`server.json packages[${i}]: packageArguments lost the "serve" positional`);
    }
  }
}

// --- 4. Path traversal --------------------------------------------------------
function* strings(value, path) {
  if (typeof value === "string") yield [path, value];
  else if (Array.isArray(value)) {
    for (const [i, v] of value.entries()) yield* strings(v, `${path}[${i}]`);
  } else if (value && typeof value === "object") {
    for (const [k, v] of Object.entries(value)) yield* strings(v, `${path}.${k}`);
  }
}

const manifests = {
  "plugin.json": plugin,
  "mcp.json": mcp,
  "server.json": server,
  "npm/cua-hub/package.json": npmPkg,
  ".claude-plugin/plugin.json": claudePlugin,
  ".claude-plugin/marketplace.json": marketplace,
};

for (const [file, doc] of Object.entries(manifests)) {
  if (!doc) continue;
  for (const [path, value] of strings(doc, file)) {
    if (value.includes("../") || value.includes("..\\")) {
      fail(`${path}: path traversal "../" in "${value}"`);
    }
    if (value.includes("\\")) fail(`${path}: backslash in "${value}"`);
    if (/^[A-Za-z]:[\\/]/.test(value)) fail(`${path}: Windows drive path "${value}"`);
    for (const ph of value.matchAll(/\$\{([^}]+)\}/g)) {
      if (ph[1] !== "PLUGIN_ROOT" && ph[1] !== "PLUGIN_DATA") {
        fail(`${path}: disallowed placeholder \${${ph[1]}}`);
      }
    }
    // Plugin-relative path fields must stay inside the plugin root.
    if (/(^|\.)(source|skills)(\[\d+\])?$/.test(path) && value.startsWith(".")) {
      if (!value.startsWith("./")) fail(`${path}: relative path must start with ./`);
      const resolved = resolve(root, value);
      if (resolved !== root && !resolved.startsWith(root + sep)) {
        fail(`${path}: "${value}" resolves outside the plugin root`);
      }
    }
  }
}

// --- 5. Secret / private-endpoint residue -------------------------------------
const SECRET_PATTERNS = [
  [/a7s\.ai/i, "a7s.ai endpoint"],
  [/\bsk-[A-Za-z0-9_-]{16,}\b/, "API key (sk-...)"],
  [/\bghp_[A-Za-z0-9]{20,}\b/, "GitHub token"],
  [/\bAKIA[0-9A-Z]{16}\b/, "AWS access key"],
  [/\bBearer\s+[A-Za-z0-9._-]{16,}/, "bearer token"],
  [/-----BEGIN [A-Z ]*PRIVATE KEY-----/, "private key"],
  [/\b(?:10\.\d+\.\d+\.\d+|192\.168\.\d+\.\d+|172\.(?:1[6-9]|2\d|3[01])\.\d+\.\d+|127\.\d+\.\d+\.\d+)\b/, "private/loopback address"],
  [/\b(?:api[_-]?key|secret|password|token)\s*[:=]\s*["'][^"']{8,}["']/i, "inline credential"],
];

for (const file of Object.keys(manifests)) {
  const text = readText(file);
  if (text === null) continue;
  for (const [re, label] of SECRET_PATTERNS) {
    if (re.test(text)) fail(`${file}: possible ${label} residue`);
  }
}

// --- Report -------------------------------------------------------------------
if (errors.length > 0) {
  console.error(`validate-a7s-manifests: ${errors.length} failure(s)`);
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}
console.log(
  `validate-a7s-manifests: OK (version ${version}, Agent Plugins ${pluginSchemaVersion}, ` +
    `${Object.keys(manifests).length} manifests, no secrets, no traversal)`,
);
