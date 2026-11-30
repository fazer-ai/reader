import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import {
  checkPackage,
  libraryNames,
  OnnxRuntimeError,
  readPin,
} from "../../scripts/ci/onnxruntime-macos-x64";

const root = resolve(import.meta.dir, "../..");
const read = (path: string) => readFileSync(join(root, path), "utf8");
const json = (path: string) => JSON.parse(read(path));

type Matrix = Array<{ platform: string; target: string; args: string }>;
const matrix = (workflow: string, job: string): Matrix =>
  (
    Bun.YAML.parse(read(workflow)) as {
      jobs: Record<string, { strategy: { matrix: { include: Matrix } } }>;
    }
  ).jobs[job].strategy.matrix.include;

// Intel Macs get their own installer, built on an Intel runner so Homebrew
// gives x86_64 eSpeak NG and pcaudiolib and the smoke test runs natively.
describe("Intel Mac build", () => {
  test("the release and the test builds include it", () => {
    for (const [workflow, job] of [
      [".github/workflows/release.yml", "publish-tauri"],
      [".github/workflows/build-test.yml", "build-test"],
    ]) {
      const intel = matrix(workflow, job).find(
        (m) => m.target === "x86_64-apple-darwin",
      );
      expect(intel, workflow).toBeDefined();
      expect(intel!.platform).toBe("macos-15-intel");
      expect(intel!.args).toContain("--target x86_64-apple-darwin");
    }
  });

  // ort-sys has no prebuilt ONNX Runtime for x86_64-apple-darwin. Microsoft's
  // library comes from its NuGet package, pinned by SHA-256.
  test("ONNX Runtime comes from a pinned NuGet package", () => {
    const pin = json("scripts/ci/onnxruntime-macos-x64.json");
    expect(pin.version).toBe("1.23.2");
    expect(pin.url).toBe(
      "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.23.2/microsoft.ml.onnxruntime.1.23.2.nupkg",
    );
    expect(pin.sha256).toMatch(/^[0-9a-f]{64}$/);
    expect(pin.member).toBe("runtimes/osx-x64/native/libonnxruntime.dylib");
    // The library's own install name, which the app's rpath must find.
    expect(pin.installName).toBe("@rpath/libonnxruntime.1.23.2.dylib");
  });

  test("the Intel config ships the library and its minimum macOS", () => {
    const pin = json("scripts/ci/onnxruntime-macos-x64.json");
    const conf = json("src-tauri/tauri.macos-x64.conf.json");
    expect(conf.bundle.macOS.frameworks).toEqual([
      `onnxruntime/libonnxruntime.${pin.version}.dylib`,
    ]);
    // Microsoft builds the library for macOS 13.4 and later.
    expect(conf.bundle.macOS.minimumSystemVersion).toBe(pin.minimumMacos);
    expect(pin.minimumMacos).toBe("13.4");
  });

  // Ad hoc signed, the app and the library have no Team ID, and the
  // hardened runtime refuses to load the library. A Developer ID build keeps
  // library validation.
  test("only the ad hoc Intel build turns off library validation", () => {
    const adhoc = json("src-tauri/tauri.macos-x64-adhoc.conf.json");
    const entitlements = read(`src-tauri/${adhoc.bundle.macOS.entitlements}`);
    expect(entitlements).toContain(
      "<key>com.apple.security.cs.disable-library-validation</key>",
    );
    expect(read("src-tauri/Entitlements.plist")).not.toContain(
      "disable-library-validation",
    );
    expect(json("src-tauri/tauri.conf.json").bundle.macOS.entitlements).toBe(
      "Entitlements.plist",
    );
  });

  test("links libonnxruntime.dylib and ships it under its install name", () => {
    expect(libraryNames(readPin())).toEqual({
      link: "libonnxruntime.dylib",
      bundled: "libonnxruntime.1.23.2.dylib",
    });
    expect(() =>
      libraryNames({ ...readPin(), installName: "/usr/lib/libx.dylib" }),
    ).toThrow(OnnxRuntimeError);
  });

  test("a package with other bytes than the pinned ones is refused", () => {
    expect(() =>
      checkPackage(new TextEncoder().encode("not the package"), readPin()),
    ).toThrow(/pinned 25fe172f/);
  });

  // Homebrew's bottles for the runner's own macOS (arm64_tahoe on
  // macos-latest) need macOS 26: the build takes Ventura's on both Macs.
  test("eSpeak NG comes from the bottles for the app's minimum macOS", () => {
    const build = read(".github/workflows/build.yml");
    expect(build).toContain("arm64) TAG=arm64_ventura ;;");
    expect(build).toContain("x86_64) TAG=ventura ;;");
    expect(build).toContain(".bottle.stable.files[$t].url");
    expect(build).toContain('shasum -a 256 -c -');
    expect(build).not.toMatch(/^\s*brew install espeak-ng\s*$/m);
    expect(
      json("src-tauri/tauri.conf.json").bundle.macOS.minimumSystemVersion,
    ).toBe("13.0");
  });
});
