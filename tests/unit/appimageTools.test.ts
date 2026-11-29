import { afterEach, describe, expect, test } from "bun:test";
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  AppImageToolsError,
  prefetchTools,
  tauriToolsDir,
  type ToolPins,
} from "../../scripts/ci/appimage-tools";

const root = resolve(import.meta.dir, "../..");
const dirs: string[] = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), "appimage-tools-"));
  dirs.push(d);
  return d;
};
const sha = (s: string) => createHash("sha256").update(s).digest("hex");

const pins: ToolPins = {
  tools: [
    {
      file: "linuxdeploy-{arch}.AppImage",
      url: "https://example.test/linuxdeploy-{arch}.AppImage",
      sha256: { x86_64: sha("ld-x86_64"), aarch64: sha("ld-aarch64") },
    },
    {
      file: "linuxdeploy-plugin-gtk.sh",
      url: "https://example.test/gtk.sh",
      sha256: { x86_64: sha("gtk"), aarch64: sha("gtk") },
    },
  ],
};
const served: Record<string, string> = {
  "https://example.test/linuxdeploy-x86_64.AppImage": "ld-x86_64",
  "https://example.test/linuxdeploy-aarch64.AppImage": "ld-aarch64",
  "https://example.test/gtk.sh": "gtk",
};
const fetcher =
  (calls: string[], body = served) =>
  async (url: string) => {
    calls.push(url);
    if (!(url in body)) throw new Error(`404 ${url}`);
    return new TextEncoder().encode(body[url]);
  };

describe("appimage-tools.ts", () => {
  test("puts each pinned tool where tauri-bundler looks, executable", async () => {
    const dir = tmp();
    const calls: string[] = [];
    await prefetchTools(pins, "aarch64", dir, fetcher(calls));
    expect(calls).toEqual([
      "https://example.test/linuxdeploy-aarch64.AppImage",
      "https://example.test/gtk.sh",
    ]);
    const ld = join(dir, "linuxdeploy-aarch64.AppImage");
    expect(readFileSync(ld, "utf8")).toBe("ld-aarch64");
    expect(statSync(ld).mode & 0o111).toBe(0o111);
  });

  test("a digest mismatch fails and leaves nothing for the bundler", async () => {
    const dir = tmp();
    const bad = { ...served, "https://example.test/gtk.sh": "tampered" };
    await expect(
      prefetchTools(pins, "x86_64", dir, fetcher([], bad)),
    ).rejects.toThrow(AppImageToolsError);
    expect(existsSync(join(dir, "linuxdeploy-plugin-gtk.sh"))).toBe(false);
  });

  test("a tool already there with the pinned digest is kept, another is replaced", async () => {
    const dir = tmp();
    writeFileSync(join(dir, "linuxdeploy-x86_64.AppImage"), "ld-x86_64");
    writeFileSync(join(dir, "linuxdeploy-plugin-gtk.sh"), "an older master");
    const calls: string[] = [];
    await prefetchTools(pins, "x86_64", dir, fetcher(calls));
    expect(calls).toEqual(["https://example.test/gtk.sh"]);
    expect(readFileSync(join(dir, "linuxdeploy-plugin-gtk.sh"), "utf8")).toBe(
      "gtk",
    );
  });

  test("an architecture without pins fails", async () => {
    await expect(
      prefetchTools(pins, "riscv64", tmp(), fetcher([])),
    ).rejects.toThrow(AppImageToolsError);
  });

  test("the cache directory is the one tauri-bundler reads", () => {
    expect(tauriToolsDir({ XDG_CACHE_HOME: "/c", HOME: "/h" })).toBe(
      "/c/tauri",
    );
    expect(tauriToolsDir({ HOME: "/h" })).toBe("/h/.cache/tauri");
    expect(tauriToolsDir({ XDG_CACHE_HOME: "relative", HOME: "/h" })).toBe(
      "/h/.cache/tauri",
    );
  });
});

describe("appimage-tools.json", () => {
  const real: ToolPins = JSON.parse(
    readFileSync(join(root, "scripts/ci/appimage-tools.json"), "utf8"),
  );

  test("pins every tool tauri-bundler 2.7 downloads, by digest, never a moving branch", () => {
    expect(real.tools.map((t) => t.file).sort()).toEqual(
      [
        "AppRun-{arch}",
        "linuxdeploy-{arch}.AppImage",
        "linuxdeploy-plugin-appimage.AppImage",
        "linuxdeploy-plugin-gstreamer.sh",
        "linuxdeploy-plugin-gtk.sh",
      ].sort(),
    );
    for (const t of real.tools) {
      expect(t.url).not.toMatch(/\/(master|main|continuous)\//);
      for (const arch of ["x86_64", "aarch64"]) {
        expect(t.sha256[arch]).toMatch(/^[0-9a-f]{64}$/);
      }
    }
  });

  // The cache file names and the download fallback come from the bundler of
  // this CLI. A CLI upgrade has to recheck prepare_tools before this passes.
  test("the tauri CLI is the one whose bundler the pins were checked against", () => {
    const lock = readFileSync(join(root, "bun.lock"), "utf8");
    expect(lock).toContain('"@tauri-apps/cli": ["@tauri-apps/cli@2.9.1"');
  });

  test("tauri-linux.sh fetches the pinned tools before the tauri build", () => {
    const script = readFileSync(
      join(root, "scripts/ci/tauri-linux.sh"),
      "utf8",
    );
    const prefetch = script.indexOf("scripts/ci/appimage-tools.ts");
    expect(prefetch).toBeGreaterThan(0);
    expect(prefetch).toBeLessThan(script.indexOf('bun tauri "$@"'));
  });
});
