import { describe, expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";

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

  // SHA-256 of every image Parrot shipped (git show 9c8ad97^:<path>): the app
  // icon in each size, the tray icons, the window logo and the README art. A
  // tracked image with one of these hashes is the parrot back under a new name.
  const PARROT_ARTWORK = new Map([
    [
      "cdd5c9d2c18436b507b40a10b23ef0f070b87fe499f3643d8e6863a67ce45b95",
      "icon.icns",
    ],
    [
      "9d8fcd8d1a07ece791d021df1d728ec489c6152ddcc0ae2b04f1e13c1e92aea6",
      "128x128.png",
    ],
    [
      "215e45e1fff1d3e45b83f6333e1ba38509d858a759e67a97531289a4ee13de01",
      "128x128@2x.png",
    ],
    [
      "0cc35ba04ac3088dc45e360857eb1c85c99eb0942a11904c7808ac578c05f36b",
      "32x32.png",
    ],
    [
      "c26c61ca5ced53b779eb1844d9185a2ec483775ad63ecbd49be57e2525d3fac9",
      "icon.ico",
    ],
    [
      "5993a01f48f860b0a86560bd9cf1e9d39e79d528602f3cdc0b5b1962c62b9e0f",
      "parrot.png",
    ],
    [
      "6a5d9131f6a3ab0b53f2f8e05204cceee174f98057a7670417b229f21ddfab47",
      "tray_idle.png",
    ],
    [
      "b78353b75d18e0b5927fbdc14e94bd94af9637f39b547b5074285f9f7f2bc2ee",
      "tray_idle_dark.png",
    ],
    [
      "10f9c4f77928d29d46493b6105488a5bd430071e1a054dd1a6df97be7daa78fd",
      "parrot.webp",
    ],
  ]);

  test("no tracked image is one of Parrot's, whatever its name", () => {
    // Every tracked file, whatever its extension, NUL-separated so git does
    // not quote names with accents or spaces.
    const images = execFileSync("git", ["ls-files", "-z"], {
      cwd: root,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    })
      .split("\0")
      .filter((f) => f && existsSync(join(root, f)));
    expect(images.length).toBeGreaterThan(0);
    const hits = images.flatMap((f) => {
      const sha = createHash("sha256")
        .update(readFileSync(join(root, f)))
        .digest("hex");
      const was = PARROT_ARTWORK.get(sha);
      return was ? [`${f} is Parrot's ${was}`] : [];
    });
    expect(hits).toEqual([]);
  });

  // The fork credits on the About screen are the MIT attribution and stay.
  test("no UI string says Parrot outside the About credits", () => {
    const offenders: string[] = [];
    const walk = (node: unknown, path: string, file: string) => {
      // Only the attribution fields AboutSettings.tsx shows for the fork.
      if (
        /^settings\.about\.acknowledgments\.(parrot|handy)\.(title|description|details)$/.test(
          path,
        )
      )
        return;
      if (typeof node === "string") {
        if (/parrot/i.test(node)) offenders.push(`${file}: ${path}`);
      } else if (node && typeof node === "object") {
        for (const [k, v] of Object.entries(node)) {
          walk(v, path ? `${path}.${k}` : k, file);
        }
      }
    };
    const locales = execFileSync("git", ["ls-files", "src/i18n/locales"], {
      cwd: root,
      encoding: "utf8",
    })
      .split("\n")
      .filter((f) => f.endsWith(".json"));
    expect(locales.length).toBeGreaterThanOrEqual(17);
    for (const f of locales) walk(JSON.parse(read(f)), "", f);
    expect(offenders).toEqual([]);
    expect(read("index.html")).not.toMatch(/parrot/i);
    expect(JSON.parse(read("src-tauri/tauri.conf.json")).productName).toBe(
      "fazer.ai reader",
    );
  });

  test("no window title, hardcoded label or clipboard probe says Parrot", () => {
    const conf = JSON.parse(read("src-tauri/tauri.conf.json"));
    for (const w of conf.app.windows as { title?: string }[]) {
      expect(w.title ?? "").not.toMatch(/parrot/i);
    }
    // React and TypeScript outside the locales: a literal "Parrot" would reach
    // the screen untranslated. Translation keys are lowercase and allowed.
    const sources = execFileSync("git", ["ls-files", "-z", "src"], {
      cwd: root,
      encoding: "utf8",
    })
      .split("\0")
      .filter((f) => /\.(tsx?|html)$/.test(f) && !f.startsWith("src/i18n/"));
    const literal = sources.filter((f) => /Parrot|PARROT/.test(read(f)));
    expect(literal).toEqual([]);
    // Both copy paths in actions.rs build the probe with selection_probe.
    const actions = read("src-tauri/src/actions.rs");
    expect(actions).not.toContain("PARROT_SELECTION_PROBE");
    expect(actions.match(/= selection_probe\(/g)?.length).toBe(2);
  });
});
