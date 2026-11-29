import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { execFileSync } from "node:child_process";

const root = resolve(import.meta.dir, "../..");
const read = (path: string) => readFileSync(join(root, path), "utf8");

// Provisional brand: the fazer.ai mark replaces Parrot's parrot in the app
// icon, the tray and the README (see src-tauri/icons/source).
describe("brand assets", () => {
  test("no Parrot artwork is left in the repository", () => {
    const tracked = execFileSync("git", ["ls-files"], {
      cwd: root,
      encoding: "utf8",
    })
      .split("\n")
      .filter((f) => /\.(png|webp|svg|ico|icns|jpe?g)$/i.test(f));
    expect(tracked.filter((f) => /parrot/i.test(f))).toEqual([]);
    expect(read("README.md")).not.toContain("parrot.webp");
  });

  test("every tray icon tray.rs loads exists, and none is the parrot", () => {
    const tray = read("src-tauri/src/tray.rs");
    const icons = [...tray.matchAll(/"(resources\/[^"]+\.png)"/g)].map(
      (m) => m[1],
    );
    expect(icons.length).toBeGreaterThanOrEqual(3);
    for (const icon of icons) {
      expect(icon).not.toMatch(/parrot/i);
      expect(existsSync(join(root, "src-tauri", icon)), icon).toBe(true);
    }
  });

  test("the app icons tauri.conf.json lists exist and come from the fazer.ai source", () => {
    const conf = JSON.parse(read("src-tauri/tauri.conf.json"));
    for (const icon of conf.bundle.icon as string[]) {
      expect(existsSync(join(root, "src-tauri", icon)), icon).toBe(true);
    }
    for (const svg of ["app-icon.svg", "glyph.svg"]) {
      expect(read(`src-tauri/icons/source/${svg}`)).toContain("fazer.ai");
    }
  });
});
