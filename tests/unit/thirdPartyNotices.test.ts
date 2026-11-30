import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import {
  generate,
  isMpl,
  onnxRuntimeFor,
  onnxRuntimeVersion,
  shippedCrates,
  type CratePackage,
} from "../../scripts/licenses/third-party-notices";

const root = resolve(import.meta.dir, "../..");
const RELEASE_TARGETS = [
  "aarch64-apple-darwin",
  "x86_64-apple-darwin",
  "x86_64-unknown-linux-gnu",
  "aarch64-unknown-linux-gnu",
  "x86_64-pc-windows-msvc",
  "aarch64-pc-windows-msvc",
];

const pkg = (
  name: string,
  extra: Partial<CratePackage> = {},
): CratePackage => ({
  id: name,
  name,
  version: "1.0.0",
  license: "MIT",
  license_file: null,
  repository: null,
  source: "registry+https://github.com/rust-lang/crates.io-index",
  manifest_path: `/x/${name}/Cargo.toml`,
  targets: [{ kind: ["lib"] }],
  ...extra,
});

describe("third-party notices", () => {
  test("ships normal dependencies only, not build, dev or proc-macro ones", () => {
    const normal = [{ kind: null }];
    const metadata = {
      packages: [
        pkg("app"),
        pkg("runtime"),
        pkg("deep"),
        pkg("builder"),
        pkg("tester"),
        pkg("derive", { targets: [{ kind: ["proc-macro"] }] }),
        pkg("syn-only"),
      ],
      workspace_members: ["app"],
      resolve: {
        root: "app",
        nodes: [
          {
            id: "app",
            deps: [
              { pkg: "runtime", dep_kinds: normal },
              { pkg: "builder", dep_kinds: [{ kind: "build" }] },
              { pkg: "tester", dep_kinds: [{ kind: "dev" }] },
              { pkg: "derive", dep_kinds: normal },
            ],
          },
          { id: "runtime", deps: [{ pkg: "deep", dep_kinds: normal }] },
          { id: "derive", deps: [{ pkg: "syn-only", dep_kinds: normal }] },
        ],
      },
    };
    expect(shippedCrates(metadata, "app").map((c) => c.name)).toEqual([
      "deep",
      "runtime",
    ]);
  });

  test("reads the ONNX Runtime version ort-sys links per target", () => {
    const table = [
      "cu12\tx86_64-unknown-linux-gnu\thttps://cdn/ms@1.23.2/x+cu12.tar.lzma2\tab",
      "none\tx86_64-unknown-linux-gnu\thttps://cdn/ms@1.23.2/x.tar.lzma2\tcd",
      "none\taarch64-apple-darwin\thttps://cdn/ms@1.24.0/a.tar.lzma2\tef",
    ].join("\n");
    expect(onnxRuntimeVersion(table, "x86_64-unknown-linux-gnu")).toBe(
      "1.23.2",
    );
    expect(onnxRuntimeVersion(table, "aarch64-apple-darwin")).toBe("1.24.0");
    expect(onnxRuntimeVersion(table, "riscv64gc-unknown-linux-gnu")).toBeNull();
  });

  // ort-sys has no prebuilt ONNX Runtime for Intel Macs: that build links
  // Microsoft's own library, pinned in scripts/ci/onnxruntime-macos-x64.json.
  test("the Intel Mac build names the ONNX Runtime it links dynamically", () => {
    const table =
      "none\taarch64-apple-darwin\thttps://cdn/ms@1.23.2/a.tar.lzma2\tef";
    expect(onnxRuntimeFor(table, "aarch64-apple-darwin")).toEqual({
      version: "1.23.2",
      linking: "static",
    });
    expect(onnxRuntimeFor(table, "x86_64-apple-darwin")).toEqual({
      version: "1.23.2",
      linking: "dynamic",
      package: "Microsoft.ML.OnnxRuntime 1.23.2 from NuGet",
    });
    expect(onnxRuntimeFor(table, "riscv64gc-unknown-linux-gnu")).toBeNull();
  });

  test("an MPL-only crate is listed, a dual-licensed one is not", () => {
    expect(isMpl("MPL-2.0")).toBe(true);
    expect(isMpl("MIT OR Apache-2.0 OR MPL-2.0")).toBe(false);
    expect(isMpl("MIT")).toBe(false);
  });

  // Needs cargo (for `cargo metadata`), which every build job has.
  test.skipIf(!Bun.which("cargo"))(
    "every release target gets the ONNX Runtime notices, the MPL list and the crate licenses",
    () => {
      for (const target of RELEASE_TARGETS) {
        const text = generate(target);
        expect(text).toContain(`Generated for ${target}`);
        // The app's own MIT notice (Parrot and Handy), in full.
        expect(text).toContain(readFileSync(join(root, "LICENSE"), "utf8"));
        expect(text).toMatch(
          target === "x86_64-apple-darwin"
            ? /ONNX Runtime 1\.23\.2 \(dynamically linked, Microsoft\.ML\.OnnxRuntime 1\.23\.2 from NuGet/
            : /ONNX Runtime 1\.\d+\.\d+ \(statically linked/,
        );
        expect(text).toContain("Copyright (c) Microsoft Corporation");
        expect(text).toContain("THIRD PARTY SOFTWARE NOTICES AND INFORMATION");
        expect(text).toMatch(
          /symphonia-core 0\.5\.\d+: https:\/\/static\.crates\.io\/crates\/symphonia-core\/symphonia-core-0\.5\.\d+\.crate/,
        );
        expect(text).toContain("eSpeak NG 1.52.0 data");
        expect(text).toContain("GNU GENERAL PUBLIC LICENSE");
        expect(text).toMatch(/npm packages bundled into the interface \(\d+\)/);
        expect(text).toMatch(/\nreact \d+\.\d+\.\d+ {2}MIT\n/);
        // Canora Portuguese: its G2P rules are ported into tts-rs and its
        // weights are downloaded, both under Apache-2.0 with this NOTICE.
        expect(text).toContain("Canora Portuguese (Apache-2.0)");
        expect(text).toContain("Modifications by EmpirioLabs.ai LLC.");
        expect(text).toContain(
          "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION",
        );
      }
    },
    120_000,
  );

  test("the tauri build generates the notices, so local builds ship them too", () => {
    const conf = JSON.parse(
      readFileSync(join(root, "src-tauri/tauri.conf.json"), "utf8"),
    );
    expect(conf.build.beforeBuildCommand).toContain("bun run notices");
    const manifest = JSON.parse(
      readFileSync(join(root, "package.json"), "utf8"),
    );
    expect(manifest.scripts.notices).toBe(
      "bun scripts/licenses/third-party-notices.ts",
    );
  });
});

describe("eSpeak NG data provenance", () => {
  const data = join(root, "src-tauri/resources/espeak-ng-data");
  const files = (dir: string): string[] =>
    readdirSync(dir).flatMap((name) => {
      const path = join(dir, name);
      return statSync(path).isDirectory() ? files(path) : [path];
    });

  test("every tracked data file matches licenses/espeak-ng-data/SHA256SUMS", () => {
    const sums = new Map(
      readFileSync(join(root, "licenses/espeak-ng-data/SHA256SUMS"), "utf8")
        .trim()
        .split("\n")
        .map((line) => [line.slice(66), line.slice(0, 64)] as const),
    );
    const tracked = files(data).map((p) =>
      relative(data, p).split("\\").join("/"),
    );
    expect(tracked.sort()).toEqual([...sums.keys()].sort());
    for (const file of tracked) {
      const sum = createHash("sha256")
        .update(readFileSync(join(data, file)))
        .digest("hex");
      expect(sum, file).toBe(sums.get(file));
    }
    expect(
      readFileSync(join(root, "licenses/espeak-ng-data/SOURCE.txt"), "utf8"),
    ).toContain(
      "bb4338102ff3b49a81423da8a1a158b420124b055b60fa76cfb4b18677130a23",
    );
  });

  test("the vendored ONNX Runtime notices exist for the version in the lockfile", () => {
    const lock = readFileSync(join(root, "src-tauri/Cargo.lock"), "utf8");
    expect(lock).toContain('name = "ort-sys"');
    const dirs = readdirSync(join(root, "licenses/onnxruntime"));
    for (const dir of dirs) {
      for (const f of ["LICENSE", "ThirdPartyNotices.txt", "SOURCE.txt"]) {
        expect(existsSync(join(root, "licenses/onnxruntime", dir, f))).toBe(
          true,
        );
      }
    }
    expect(dirname(join(root, "x"))).toBe(root);
  });
});
