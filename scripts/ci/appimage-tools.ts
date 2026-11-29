// Puts the tools tauri-bundler downloads to build an AppImage (AppRun,
// linuxdeploy and its gtk, gstreamer and appimage plugins) in the cache
// directory it reads them from, pinned in appimage-tools.json and checked
// by SHA-256. tauri-bundler 2.7 (tauri-cli 2.9) downloads a tool only when
// the file is missing from $XDG_CACHE_HOME/tauri (or ~/.cache/tauri), and
// otherwise fetches the gtk and gstreamer plugins from their master branch
// on every build. See prepare_tools in crates/tauri-bundler/src/bundle/linux/appimage.rs.
//
// usage: bun scripts/ci/appimage-tools.ts [arch]   (default: uname -m)

import { createHash } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { arch as nodeArch } from "node:os";
import { isAbsolute, join, resolve } from "node:path";

export interface ToolPin {
  /** File name tauri-bundler looks for; "{arch}" is x86_64 or aarch64. */
  file: string;
  url: string;
  sha256: Record<string, string>;
}

export interface ToolPins {
  tools: ToolPin[];
}

export class AppImageToolsError extends Error {}

export type Fetch = (url: string) => Promise<Uint8Array>;

const sha256 = (data: Uint8Array) =>
  createHash("sha256").update(data).digest("hex");

/** The directory tauri-bundler reads its AppImage tools from on Linux
 *  (`dirs::cache_dir()` joined with "tauri"). */
export function tauriToolsDir(env: Record<string, string | undefined>): string {
  const xdg = env.XDG_CACHE_HOME;
  if (xdg && isAbsolute(xdg)) return join(xdg, "tauri");
  if (!env.HOME) throw new AppImageToolsError("HOME is not set");
  return join(env.HOME, ".cache", "tauri");
}

/** Writes every pinned tool for `arch` into `dir`. A file already there
 *  with the pinned digest is kept, any other is replaced. A download with
 *  another digest fails and writes nothing. */
export async function prefetchTools(
  pins: ToolPins,
  arch: string,
  dir: string,
  fetch: Fetch,
): Promise<void> {
  mkdirSync(dir, { recursive: true });
  for (const tool of pins.tools) {
    const expected = tool.sha256[arch];
    if (!expected) {
      throw new AppImageToolsError(`${tool.file}: no pin for ${arch}`);
    }
    const file = join(dir, tool.file.replaceAll("{arch}", arch));
    if (existsSync(file) && sha256(readFileSync(file)) === expected) {
      chmodSync(file, 0o755);
      continue;
    }
    const url = tool.url.replaceAll("{arch}", arch);
    const data = await fetch(url);
    const actual = sha256(data);
    if (actual !== expected) {
      throw new AppImageToolsError(
        `${url}: SHA-256 is ${actual}, the pinned one is ${expected}`,
      );
    }
    const partial = `${file}.partial`;
    writeFileSync(partial, data, { mode: 0o755 });
    chmodSync(partial, 0o755);
    rmSync(file, { force: true });
    renameSync(partial, file);
    console.log(`${tool.file.replaceAll("{arch}", arch)}: ${actual}`);
  }
}

const httpFetch: Fetch = async (url) => {
  const response = await fetch(url, { redirect: "follow" });
  if (!response.ok) {
    throw new AppImageToolsError(`${url}: HTTP ${response.status}`);
  }
  return new Uint8Array(await response.arrayBuffer());
};

if (import.meta.main) {
  const arch =
    process.argv[2] ??
    ({ x64: "x86_64", arm64: "aarch64" }[nodeArch()] || nodeArch());
  const pins: ToolPins = JSON.parse(
    readFileSync(resolve(import.meta.dir, "appimage-tools.json"), "utf8"),
  );
  const dir = tauriToolsDir(process.env);
  try {
    await prefetchTools(pins, arch, dir, httpFetch);
    console.log(`AppImage tools for ${arch} pinned in ${dir}`);
  } catch (error) {
    console.error(error instanceof Error ? error.message : error);
    process.exit(1);
  }
}
