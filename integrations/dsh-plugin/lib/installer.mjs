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
    `Unsupported platform/arch for cua-hub prebuilt binaries: ${platform}/${arch}.`,
  );
}

export function assetFileName(version, target, archiveExt) {
  return `cua-hub-${target}-${version}.${archiveExt}`;
}

export function parseSha256Sums(text) {
  const sums = new Map();
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const match = line.match(/^([a-fA-F0-9]{64})\s+\*?(.+)$/);
    if (match) {
      sums.set(match[2].trim(), match[1].toLowerCase());
    }
  }
  return sums;
}

export function resolveCacheDir(
  version,
  target,
  { cacheDir = "", env = process.env, platform = process.platform } = {},
) {
  const customDir = (cacheDir || env.CUA_HUB_CACHE_DIR || "").trim();
  if (customDir) {
    return path.join(customDir, `v${version}`, target);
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

export function findBinaryOnPath(
  binaryName,
  { platform = process.platform, env = process.env } = {},
) {
  const cmd = platform === "win32" ? "where" : "which";
  try {
    const out = execFileSync(cmd, [binaryName], {
      env,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    const first = out
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find(Boolean);
    if (first && existsSync(first)) {
      return first;
    }
  } catch {
    return null;
  }
  return null;
}

async function fetchBuffer(url) {
  const res = await fetch(url, { redirect: "follow" });
  if (!res.ok) {
    throw new Error(`HTTP ${res.status} downloading ${url}`);
  }
  return Buffer.from(await res.arrayBuffer());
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
 * Resolve `cua-hub` binary in order:
 * 1. Explicit `binaryPath` config override
 * 2. `env.CUA_HUB_BIN`
 * 3. `PATH` lookup (`which` / `where`) unless `skipPathLookup` is set
 * 4. Cached `v<version>` binary
 * 5. SHA-256 verified download from official GitHub Releases
 */
export async function resolveBinary({
  version,
  binaryPath = "",
  cacheDir = "",
  skipPathLookup = false,
  env = process.env,
  platform = process.platform,
  arch = process.arch,
  log = (msg) => process.stderr.write(msg),
}) {
  const explicitPath = (binaryPath || "").trim();
  if (explicitPath) {
    if (!existsSync(explicitPath)) {
      throw new Error(`Configured binaryPath does not exist: ${explicitPath}`);
    }
    return explicitPath;
  }

  const envBin = (env.CUA_HUB_BIN || "").trim();
  if (envBin) {
    if (!existsSync(envBin)) {
      throw new Error(`CUA_HUB_BIN points to a missing binary: ${envBin}`);
    }
    return envBin;
  }

  const { target, archiveExt, binaryName } = resolveTarget(platform, arch);

  if (!skipPathLookup) {
    const onPath = findBinaryOnPath(binaryName, { platform, env });
    if (onPath) {
      return onPath;
    }
  }

  const resolvedCache = resolveCacheDir(version, target, {
    cacheDir,
    env,
    platform,
  });
  const cachedBinary = path.join(resolvedCache, binaryName);
  if (existsSync(cachedBinary)) {
    return cachedBinary;
  }

  mkdirSync(resolvedCache, { recursive: true });

  const baseUrl = (
    env.CUA_HUB_RELEASE_BASE_URL ||
    `${DEFAULT_RELEASE_REPO}/releases/download/v${version}`
  ).replace(/\/+$/, "");

  const fileName = assetFileName(version, target, archiveExt);
  const sumsUrl = `${baseUrl}/SHA256SUMS.txt`;
  const archiveUrl = `${baseUrl}/${fileName}`;

  log(`[dsh-plugin-cua-hub] Downloading ${fileName} from ${archiveUrl}...\n`);

  const [sumsBuf, archiveBuf] = await Promise.all([
    fetchBuffer(sumsUrl),
    fetchBuffer(archiveUrl),
  ]);

  const sums = parseSha256Sums(sumsBuf.toString("utf8"));
  const expectedSha = sums.get(fileName);
  if (!expectedSha) {
    throw new Error(`Missing SHA-256 entry for ${fileName} in ${sumsUrl}`);
  }

  const actualSha = createHash("sha256").update(archiveBuf).digest("hex");
  if (actualSha !== expectedSha) {
    throw new Error(
      `SHA-256 verification failed for ${fileName}: expected ${expectedSha}, got ${actualSha}`,
    );
  }

  const tmpDir = path.join(
    resolvedCache,
    `.tmp-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 8)}`,
  );
  mkdirSync(tmpDir, { recursive: true });

  try {
    const archivePath = path.join(tmpDir, fileName);
    writeFileSync(archivePath, archiveBuf);
    extractArchive(archivePath, archiveExt, tmpDir, platform);

    const extracted = path.join(tmpDir, binaryName);
    if (!existsSync(extracted)) {
      throw new Error(`Archive ${fileName} did not contain ${binaryName}`);
    }
    if (platform !== "win32") {
      chmodSync(extracted, 0o755);
    }
    if (!existsSync(cachedBinary)) {
      try {
        renameSync(extracted, cachedBinary);
      } catch (err) {
        if (!existsSync(cachedBinary)) {
          throw err;
        }
      }
    }
    log(`[dsh-plugin-cua-hub] Verified SHA-256 and cached ${cachedBinary}\n`);
    return cachedBinary;
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}
