import { afterEach, describe, expect, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");
const script = join(root, "scripts/ci/bundle-espeak-licenses.sh");
const workflow = readFileSync(
  join(root, ".github/workflows/build.yml"),
  "utf8",
);

const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});

const fakeBundle = (files: Record<string, string>) => {
  const dir = mkdtempSync(join(tmpdir(), "espeak-bundle-"));
  dirs.push(dir);
  for (const [name, body] of Object.entries(files)) {
    writeFileSync(join(dir, name), body);
    chmodSync(join(dir, name), 0o755);
  }
  return dir;
};

const run = (dest: string, packager: string, env: Record<string, string>) =>
  Bun.spawnSync(["bash", script, dest, packager], {
    env: { ...process.env, ...env },
  });

const gpl3 = readFileSync(join(root, "licenses/espeak-ng/COPYING"), "utf8");

describe("bundle-espeak-licenses.sh", () => {
  test("vendored texts are the GPL-3 that espeak-ng and pcaudiolib ship", () => {
    expect(gpl3).toContain("GNU GENERAL PUBLIC LICENSE");
    expect(gpl3).toContain("Version 3, 29 June 2007");
    expect(
      readFileSync(join(root, "licenses/pcaudiolib/COPYING"), "utf8"),
    ).toBe(gpl3);
  });

  test("macOS bundle gets COPYING, pcaudiolib license and versioned source", () => {
    const dest = fakeBundle({
      "espeak-ng":
        "#!/bin/sh\necho 'eSpeak NG text-to-speech: 1.52.0  Data at: /x'\n",
      "libespeak-ng.1.dylib": "",
      "libpcaudio.0.dylib": "",
    });
    const result = run(dest, "homebrew", { PCAUDIO_VERSION: "1.3" });
    expect(result.exitCode).toBe(0);

    expect(readFileSync(join(dest, "COPYING"), "utf8")).toBe(gpl3);
    for (const extra of ["COPYING.BSD2", "COPYING.UCD", "COPYING.APACHE"]) {
      expect(existsSync(join(dest, extra))).toBe(true);
    }
    expect(readFileSync(join(dest, "COPYING.pcaudiolib"), "utf8")).toBe(gpl3);

    const source = readFileSync(join(dest, "SOURCE.txt"), "utf8");
    expect(source).toContain("eSpeak NG 1.52.0");
    expect(source).toContain(
      "https://github.com/espeak-ng/espeak-ng/archive/refs/tags/1.52.0.tar.gz",
    );
    expect(source).toContain(
      "https://github.com/espeak-ng/pcaudiolib/archive/refs/tags/1.3.tar.gz",
    );
    expect(source).toContain("install_name_tool");
  });

  test("Windows bundle without pcaudiolib skips its license", () => {
    const dest = fakeBundle({
      "espeak-ng.exe": "",
      "libespeak-ng.dll": "",
    });
    const result = run(dest, "msi", { ESPEAK_VERSION: "1.51" });
    expect(result.exitCode).toBe(0);
    expect(readFileSync(join(dest, "COPYING"), "utf8")).toBe(gpl3);
    expect(existsSync(join(dest, "COPYING.pcaudiolib"))).toBe(false);
    const source = readFileSync(join(dest, "SOURCE.txt"), "utf8");
    expect(source).toContain("releases/tag/1.51");
    expect(source).not.toContain("pcaudiolib");
  });

  test("a bundle without the binary fails instead of shipping bare licenses", () => {
    const dest = fakeBundle({ "libespeak-ng.so.1": "" });
    const result = run(dest, "debian", { ESPEAK_VERSION: "1.51" });
    expect(result.exitCode).not.toBe(0);
    expect(existsSync(join(dest, "COPYING"))).toBe(false);
  });

  test("an unreadable version fails", () => {
    const dest = fakeBundle({ "espeak-ng": "#!/bin/sh\necho broken\n" });
    expect(run(dest, "debian", {}).exitCode).not.toBe(0);
  });

  test("every platform's espeak-ng bundle writes the licenses", () => {
    const steps = workflow.split(/\n(?= {6}- name: )/);
    const packagers = { macos: "homebrew", ubuntu: "debian", windows: "msi" };
    for (const [platform, packager] of Object.entries(packagers)) {
      const call = `scripts/ci/bundle-espeak-licenses.sh src-tauri/resources/espeak-ng ${packager}`;
      const matching = steps.filter(
        (step) =>
          step.includes(`if: contains(inputs.platform, '${platform}')`) &&
          step.includes(call),
      );
      expect(matching.length).toBe(1);
      // Runs after the binary is copied, before Tauri bundles resources.
      const index = steps.indexOf(matching[0]);
      const binaryStep = steps.findIndex(
        (step) =>
          step.includes("- name: Bundle espeak-ng binary") &&
          step.includes(`'${platform}'`),
      );
      const tauriStep = steps.findIndex((step) =>
        step.includes("- name: Build with Tauri"),
      );
      expect(binaryStep).toBeGreaterThanOrEqual(0);
      expect(index).toBeGreaterThanOrEqual(binaryStep);
      expect(index).toBeLessThan(tauriStep);
    }
  });
});
