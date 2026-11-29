import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  compareSemver,
  isSemver,
} from "../../scripts/release/verify-updater.mjs";

const root = resolve(import.meta.dir, "../..");
const read = (path: string) => readFileSync(join(root, path), "utf8");

// fazer.ai reader has its own SemVer line, not Parrot's YY.MM.N: its first
// public release is 0.1.0 (see RELEASING.md).
describe("app version", () => {
  const tauri = JSON.parse(read("src-tauri/tauri.conf.json")).version;

  test("is the same SemVer version in every file that holds it", () => {
    expect(isSemver(tauri)).toBe(true);
    // Parrot's YY.MM.N line ("26.11.1"), which this app does not continue.
    expect(tauri).not.toMatch(/^2\d\.(?:[1-9]|1[0-2])\.\d+$/);
    expect(JSON.parse(read("package.json")).version).toBe(tauri);
    expect(read("src-tauri/Cargo.toml")).toMatch(
      new RegExp(`^version = "${tauri.replaceAll(".", "\\.")}"$`, "m"),
    );
    const lock = read("src-tauri/Cargo.lock");
    const crate = JSON.parse(read("package.json")).name;
    const entry = lock
      .split("\n[[package]]\n")
      .find((block) => /^name = "(parrot|fazer-ai-reader)"$/m.test(block));
    expect(entry, `no app crate in Cargo.lock (${crate})`).toBeDefined();
    expect(entry).toContain(`version = "${tauri}"`);
  });

  test("no release file still names Parrot's 26.11.1", () => {
    for (const file of [
      "RELEASING.md",
      "README.md",
      ".github/workflows/publish-release.yml",
      ".github/workflows/release.yml",
    ]) {
      expect(read(file), file).not.toContain("26.11.1");
    }
  });

  test("0.1.0 passes the SemVer gate and is newer than any 0.0.x", () => {
    expect(isSemver("0.1.0")).toBe(true);
    expect(compareSemver("0.1.0", "v0.0.9")).toBeGreaterThan(0);
    expect(compareSemver("0.1.0", "0.1.0-rc.1")).toBeGreaterThan(0);
    expect(compareSemver("0.1.1", "v0.1.0")).toBeGreaterThan(0);
  });

  // With no published release, GitHub answers /releases/latest with 404 and
  // the publish workflow lets the first version through.
  test("the publish gate lets the first release through on a 404", () => {
    const publish = read(".github/workflows/publish-release.yml");
    const step = publish.slice(
      publish.indexOf("- name: Refuse a version that is not newer"),
    );
    expect(step).toContain('elif grep -q "HTTP 404" latest.err; then');
    expect(step.indexOf("No published release yet")).toBeGreaterThan(0);
  });
});
