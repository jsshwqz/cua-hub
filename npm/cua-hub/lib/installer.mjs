import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";

const DEFAULT_RELEASE_REPO = "https://github.com/jsshwqz/cua-hub";

/**
 * Map Node `process.platform` + `process.arch` to the cua-hub release target triple.
 */
export function resolveTarget(
  platform = process.platform,
  arch = process.arch,
) {
  if (platform === "win32" && arch === "x64") {
    return {
      target: "windows-x64",
      archiveExt: "zip",
      binaryName: "cua-hub.exe",
    };
  }
  if (platform === "linux" && arch === "x64") {
    return {
      target: "linux-x64",
      archiveExt: "tar.gz",
      binaryName: "cua-hub",
    };
  }
  if (platform === "darwin" && arch === "x64") {
    return {
      target: "macos-x64",
      archiveExt: "tar.gz",
      binaryName: "cua-hub",
    };
  }
  if (platform === "darwin" && arch === "arm64") {
    return {
      target: "macos-arm64",
      archiveExt: "tar.gz",
      binaryName: "cua-hub",
    };
  }
  throw new Error(
    `Unsupported platform/arch for cua-hub prebuilt binaries: ${platform}/${arch}. ` +
      `Supported targets: win32/x64, linux/x64, darwin/x64, darwin/arm64. ` +
      `Check ${DEFAULT_RELEASE_REPO}/releases or build from source via 'cargo build --release -p cua-cli --bin cua-hub'.`,
  );
}

/**
 * Build the exact GitHub Release archive filename for a given version and target.
 */
export function assetFileName(version, target, archiveExt) {
  return `cua-hub-${target}-${version}.${archiveExt}`;
}

/**
 * Parse a `SHA256SUMS.txt` file into a filename -> lowercase SHA-256 hex map.
 */
export function parseSha256Sums(text) {
  const sums = new Map();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const match = line.match(/^([a-fA-F0-9]{64})\s+\*?(.+)$/);
    if (match) {
      const hex = match[1].toLowerCase();
      const fileName = match[2].trim();
      sums.set(fileName, hex);
    }
  }
  return sums;
}

/**
 * Resolve version-pinned local cache directory for the native binary.
 */
export function resolveCacheDir(
  version,
  target,
  env = process.env,
  platform = process.platform,
) {
  if (env.CUA_HUB_CACHE_DIR && env.CUA_HUB_CACHE_DIR.trim() !== "") {
    return path.join(env.CUA_HUB_CACHE_DIR, `v${version}`, target);
  }
  if (platform === "win32") {
    const base =
      env.LOCALAPPDATA || path.join(os.homedir(), "AppData", "Local");
    return path.join(base, "cua-hub", "bin", `v${version}`, target);
  }
  const xdgCache =
    env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache");
  return path.join(xdgCache, "cua-hub", "bin", `v${version}`, target);
}

async function fetchBuffer(url) {
  const response = await fetch(url, { redirect: "follow" });
  if (!response.ok) {
    throw new Error(
      `Failed to download ${url}: HTTP ${response.status} ${response.statusText}`,
    );
  }
  return Buffer.from(await response.arrayBuffer());
}

function extractArchive(archivePath, archiveExt, destDir, platform) {
  if (archiveExt === "tar.gz") {
    execFileSync("tar", ["-xzf", archivePath, "-C", destDir], {
      stdio: "pipe",
    });
    return;
  }
  if (archiveExt === "zip") {
    try {
      execFileSync("tar", ["-xf", archivePath, "-C", destDir], {
        stdio: "pipe",
      });
      return;
    } catch (tarErr) {
      if (platform !== "win32") {
        throw tarErr;
      }
      const escapedArchive = archivePath.replace(/'/g, "''");
      const escapedDest = destDir.replace(/'/g, "''");
      execFileSync(
        "powershell.exe",
        [
          "-NoProfile",
          "-NonInteractive",
          "-Command",
          `Expand-Archive -LiteralPath '${escapedArchive}' -DestinationPath '${escapedDest}' -Force`,
        ],
        { stdio: "pipe" },
      );
      return;
    }
  }
  throw new Error(`Unsupported archive extension: ${archiveExt}`);
}

/**
 * Ensure the native `cua-hub` binary for `version` is cached locally, downloading
 * and SHA-256 verifying it from GitHub Releases on first run.
 * Progress messages are written strictly via `log` (defaults to stderr) so stdio
 * MCP stdout JSON-RPC streams remain untouched.
 */
export async function ensureBinary({
  version,
  env = process.env,
  platform = process.platform,
  arch = process.arch,
  log = (msg) => process.stderr.write(msg),
}) {
  if (env.CUA_HUB_BIN && env.CUA_HUB_BIN.trim() !== "") {
    if (!existsSync(env.CUA_HUB_BIN)) {
      throw new Error(
        `CUA_HUB_BIN points to a missing binary: ${env.CUA_HUB_BIN}`,
      );
    }
    return env.CUA_HUB_BIN;
  }

  const { target, archiveExt, binaryName } = resolveTarget(platform, arch);
  const cacheDir = resolveCacheDir(version, target, env, platform);
  const binaryPath = path.join(cacheDir, binaryName);

  if (existsSync(binaryPath)) {
    return binaryPath;
  }

  mkdirSync(cacheDir, { recursive: true });

  const baseUrl = (
    env.CUA_HUB_RELEASE_BASE_URL ||
    `${DEFAULT_RELEASE_REPO}/releases/download/v${version}`
  ).replace(/\/+$/, "");

  const fileName = assetFileName(version, target, archiveExt);
  const sumsUrl = `${baseUrl}/SHA256SUMS.txt`;
  const archiveUrl = `${baseUrl}/${fileName}`;

  log(
    `[cua-hub] Downloading native binary v${version} (${target}) from ${archiveUrl}...\n`,
  );

  const [sumsBuf, archiveBuf] = await Promise.all([
    fetchBuffer(sumsUrl),
    fetchBuffer(archiveUrl),
  ]);

  const sums = parseSha256Sums(sumsBuf.toString("utf8"));
  const expectedSha = sums.get(fileName);
  if (!expectedSha) {
    throw new Error(
      `SHA256SUMS.txt at ${sumsUrl} does not contain an entry for ${fileName}`,
    );
  }

  const actualSha = createHash("sha256").update(archiveBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(
      `SHA-256 verification failed for ${fileName}: expected ${expectedSha}, got ${actualSha}`,
    );
  }

  const tmpDir = path.join(
    cacheDir,
    `.tmp-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 8)}`,
  );
  mkdirSync(tmpDir, { recursive: true });

  try {
    const archivePath = path.join(tmpDir, fileName);
    writeFileSync(archivePath, archiveBuf);
    extractArchive(archivePath, archiveExt, tmpDir, platform);

    const extractedBin = path.join(tmpDir, binaryName);
    if (!existsSync(extractedBin)) {
      throw new Error(
        `Extracted archive ${fileName} did not contain expected binary ${binaryName}`,
      );
    }

    if (platform !== "win32") {
      chmodSync(extractedBin, 0o755);
    }

    if (!existsSync(binaryPath)) {
      try {
        renameSync(extractedBin, binaryPath);
      } catch (err) {
        if (!existsSync(binaryPath)) {
          throw err;
        }
      }
    }

    log(`[cua-hub] Verified SHA-256 and cached binary at ${binaryPath}\n`);
    return binaryPath;
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}
