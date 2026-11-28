import { afterEach, describe, expect, test } from "bun:test";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  findResources,
  verifyResources,
  VerifyError,
} from "../../scripts/release/verify-bundle";

const root = resolve(import.meta.dir, "../..");
const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});

const source = {
  file: "espeak-ng-1.52.0.tar.gz",
  url: "https://example.invalid/espeak.tar.gz",
};
const sourceBytes = Buffer.from("source archive");

/** A fake unpacked installer: real espeak-ng-data, generated notices, and a
 *  fake espeak-ng with its license files and provenance. */
function fakeInstaller() {
  const dir = mkdtempSync(join(tmpdir(), "verify-"));
  dirs.push(dir);
  const resources = join(dir, "Contents/Resources/resources");
  mkdirSync(join(resources, "espeak-ng"), { recursive: true });
  cpSync(
    join(root, "src-tauri/resources/espeak-ng-data"),
    join(resources, "espeak-ng-data"),
    {
      recursive: true,
    },
  );
  writeFileSync(
    join(resources, "THIRD-PARTY-NOTICES.txt"),
    "eSpeak NG data\nMPL-2.0 crates\nONNX Runtime 1.23.2\nRust crates compiled\n",
  );
  const espeak = join(resources, "espeak-ng");
  for (const f of [
    "espeak-ng",
    "libespeak-ng.1.dylib",
    "COPYING",
    "SOURCE.txt",
  ]) {
    writeFileSync(join(espeak, f), "");
  }
  const digest = `sha256:${createHash("sha256").update(sourceBytes).digest("hex")}`;
  writeFileSync(
    join(espeak, "PROVENANCE.json"),
    JSON.stringify({
      origin: "homebrew",
      components: [
        {
          name: "eSpeak NG",
          license: "GPL-3.0-or-later",
          files: ["espeak-ng", "libespeak-ng.1.dylib"],
          origin: "homebrew",
          package: "espeak-ng",
          packageVersion: "1.52.0",
          upstreamVersion: "1.52.0",
          recipe: "r",
          sources: [{ ...source, digest }],
        },
      ],
    }),
  );
  const sources = join(dir, "gpl-sources");
  mkdirSync(sources);
  writeFileSync(join(sources, source.file), sourceBytes);
  return { dir, resources, sources };
}

const runs = { code: 0, out: "t'EstSy\n" };
const ok = { run: () => runs, resolvable: async () => true };

describe("verify-bundle", () => {
  test("a complete installer passes, with sources attached or reachable", async () => {
    const { dir, resources, sources } = fakeInstaller();
    expect(findResources(dir)).toBe(resources);
    await verifyResources(resources, { ...ok, sources });
    await verifyResources(resources, ok);
  });

  test("each missing piece fails", async () => {
    const cases: Array<
      [string, (f: ReturnType<typeof fakeInstaller>) => object | void]
    > = [
      ["notices", (f) => rmSync(join(f.resources, "THIRD-PARTY-NOTICES.txt"))],
      [
        "ONNX notices",
        (f) => writeFileSync(join(f.resources, "THIRD-PARTY-NOTICES.txt"), "x"),
      ],
      [
        "data",
        (f) =>
          writeFileSync(join(f.resources, "espeak-ng-data/pt_dict"), "changed"),
      ],
      ["COPYING", (f) => rmSync(join(f.resources, "espeak-ng/COPYING"))],
      [
        "uncovered lib",
        (f) => writeFileSync(join(f.resources, "espeak-ng/libx.dylib"), ""),
      ],
      ["source file", (f) => rmSync(join(f.sources, source.file))],
      [
        "source digest",
        (f) => writeFileSync(join(f.sources, source.file), "other"),
      ],
    ];
    for (const [name, breakIt] of cases) {
      const f = fakeInstaller();
      breakIt(f);
      await expect(
        verifyResources(f.resources, { ...ok, sources: f.sources }),
        name,
      ).rejects.toThrow();
    }
    const f = fakeInstaller();
    await expect(
      verifyResources(f.resources, { ...ok, resolvable: async () => false }),
    ).rejects.toThrow(VerifyError);
    await expect(
      verifyResources(f.resources, {
        ...ok,
        run: () => ({ code: 1, out: "" }),
      }),
    ).rejects.toThrow(VerifyError);
  });
});
