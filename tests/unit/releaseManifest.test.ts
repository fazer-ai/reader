import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildManifest,
  checkRelease,
  EXPECTED_FORMATS,
  isManifest,
  type Asset,
  type Manifest,
} from "../../scripts/release/release-manifest";

const root = resolve(import.meta.dir, "../..");
const dirs: string[] = [];
afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true });
});

const sha = (s: string) => createHash("sha256").update(s).digest("hex");
const src = (target: string, kind: string, d: string) =>
  `fazer-ai-reader_1.0.0_${target}_${kind}-${d.repeat(12)}.tar`;

/** One build's installers on disk, and the manifest the build writes. */
function build(target: string, names: string[], tag = "v1") {
  const dir = mkdtempSync(join(tmpdir(), "manifest-"));
  dirs.push(dir);
  const files = names.map((n) => {
    const path = join(dir, n);
    writeFileSync(path, `${n} ${tag}`);
    return path;
  });
  const gpl = src(target, "gpl-sources", tag === "v1" ? "a" : "c");
  const appimage = src(target, "appimage-sources", tag === "v1" ? "b" : "d");
  writeFileSync(join(dir, gpl), `${gpl} bytes`);
  writeFileSync(join(dir, appimage), `${appimage} bytes`);
  const hasAppImage = names.some((n) => n.endsWith(".AppImage"));
  const manifest = buildManifest(
    target,
    files,
    join(dir, gpl),
    hasAppImage ? join(dir, appimage) : undefined,
  );
  const assets: Asset[] = [
    ...names.map((n) => ({
      name: n.replace(/ /g, "."),
      state: "uploaded",
      digest: `sha256:${sha(`${n} ${tag}`)}`,
    })),
    { name: gpl, state: "uploaded", digest: `sha256:${sha(`${gpl} bytes`)}` },
    ...(hasAppImage
      ? [
          {
            name: appimage,
            state: "uploaded",
            digest: `sha256:${sha(`${appimage} bytes`)}`,
          },
        ]
      : []),
    { name: `fazer-ai-reader_1.0.0_${target}_sources.json`, state: "uploaded" },
  ];
  return { manifest, assets, gpl, appimage };
}

const BUILDS: Record<string, string[]> = {
  "aarch64-apple-darwin": [
    "fazer.ai reader_1.0.0_aarch64.dmg",
    "fazer.ai reader_aarch64.app.tar.gz",
  ],
  "x86_64-apple-darwin": [
    "fazer.ai reader_1.0.0_x64.dmg",
    "fazer.ai reader_x86_64.app.tar.gz",
  ],
  "x86_64-unknown-linux-gnu": [
    "fazer.ai reader_1.0.0_amd64.deb",
    "fazer.ai reader-1.0.0-1.x86_64.rpm",
    "fazer.ai reader_1.0.0_amd64.AppImage",
  ],
  "aarch64-unknown-linux-gnu": [
    "fazer.ai reader_1.0.0_arm64.deb",
    "fazer.ai reader-1.0.0-1.aarch64.rpm",
    "fazer.ai reader_1.0.0_aarch64.AppImage",
  ],
  "x86_64-pc-windows-msvc": [
    "fazer.ai reader_1.0.0_x64_en-US.msi",
    "fazer.ai reader_1.0.0_x64-setup.exe",
  ],
  "aarch64-pc-windows-msvc": [
    "fazer.ai reader_1.0.0_arm64_en-US.msi",
    "fazer.ai reader_1.0.0_arm64-setup.exe",
  ],
};

function fullDraft() {
  const builds = Object.entries(BUILDS).map(([t, n]) => build(t, n));
  return {
    manifests: builds.map((b) => b.manifest),
    assets: [
      ...builds.flatMap((b) => b.assets),
      { name: "latest.json", state: "uploaded" },
      { name: "fazer.ai.reader_1.0.0_amd64.AppImage.sig", state: "uploaded" },
    ] as Asset[],
  };
}

describe("release manifest", () => {
  test("records the target and, per installer, its SHA-256 and sources", () => {
    const b = build(
      "x86_64-unknown-linux-gnu",
      BUILDS["x86_64-unknown-linux-gnu"],
    );
    expect(b.manifest.target).toBe("x86_64-unknown-linux-gnu");
    expect(
      b.manifest.installers["fazer.ai.reader_1.0.0_amd64.AppImage"],
    ).toEqual({
      sha256: sha("fazer.ai reader_1.0.0_amd64.AppImage v1"),
      sources: [b.gpl, b.appimage],
    });
    expect(
      b.manifest.installers["fazer.ai.reader_1.0.0_amd64.deb"].sources,
    ).toEqual([b.gpl]);
    // Each source archive with the SHA-256 of the verified tar.
    expect(b.manifest.sources).toEqual({
      [b.gpl]: sha(`${b.gpl} bytes`),
      [b.appimage]: sha(`${b.appimage} bytes`),
    });
    expect(isManifest("fazer-ai-reader_1.0.0_x_sources.json")).toBe(true);
  });

  // The download page links the Intel installer by this name.
  test("the Intel Mac installers keep the names the site links", () => {
    const intel = EXPECTED_FORMATS["x86_64-apple-darwin"];
    expect(intel).toBeDefined();
    const matches = (name: string) =>
      intel.filter((rule) => rule.pattern.test(name)).map((r) => r.label);
    expect(matches("fazer.ai.reader_0.1.4_x64.dmg")).toEqual(["DMG"]);
    // Any other name breaks the site's link.
    expect(matches("renamed_0.1.4_x64.dmg")).toEqual([]);
    expect(matches("fazer.ai.reader_0.2.0-rc.1_x64.dmg")).toEqual(["DMG"]);
    expect(matches("fazer.ai.reader_x86_64.app.tar.gz")).toEqual([
      "macOS app archive",
    ]);
    // Neither Mac target takes the other's installers.
    expect(matches("fazer.ai.reader_0.1.4_aarch64.dmg")).toEqual([]);
    const arm = EXPECTED_FORMATS["aarch64-apple-darwin"];
    expect(
      arm.some((r) => r.pattern.test("fazer.ai.reader_0.1.4_x64.dmg")),
    ).toBe(false);
  });

  test("the expected targets are the release matrix", () => {
    const release = Bun.YAML.parse(
      readFileSync(join(root, ".github/workflows/release.yml"), "utf8"),
    ) as {
      jobs: Record<
        string,
        { strategy?: { matrix: { include: Array<{ target: string }> } } }
      >;
    };
    const targets = release.jobs["publish-tauri"].strategy!.matrix.include.map(
      (m) => m.target,
    );
    expect(Object.keys(EXPECTED_FORMATS).sort()).toEqual([...targets].sort());
    expect(Object.keys(BUILDS).sort()).toEqual([...targets].sort());
  });

  test("a complete draft passes", () => {
    const d = fullDraft();
    expect(checkRelease(d.assets, d.manifests)).toEqual([]);
  });

  test("a retry stopped between the manifest and the installers fails", () => {
    // The first run uploaded everything. The retry built against a changed
    // package: new sources and a new manifest are up, the old AppImage is
    // still in the draft under the same name.
    const d = fullDraft();
    const target = "x86_64-unknown-linux-gnu";
    const retry = build(target, BUILDS[target], "v2");
    const manifests = d.manifests.map((m) =>
      m.target === target ? retry.manifest : m,
    );
    const assets = [
      ...d.assets,
      {
        name: retry.gpl,
        state: "uploaded",
        digest: `sha256:${sha(`${retry.gpl} bytes`)}`,
      },
      {
        name: retry.appimage,
        state: "uploaded",
        digest: `sha256:${sha(`${retry.appimage} bytes`)}`,
      },
    ];
    const problems = checkRelease(assets, manifests);
    expect(problems).toContain(
      "fazer.ai.reader_1.0.0_amd64.AppImage in the release is not the installer its manifest recorded (sha256 differs)",
    );
    expect(problems).toHaveLength(3);
  });

  test("an installer GitHub reports no digest for fails", () => {
    const d = fullDraft();
    const assets = d.assets.map((a) =>
      a.name.endsWith(".deb") ? { ...a, digest: undefined } : a,
    );
    expect(checkRelease(assets, d.manifests)).toEqual([
      "fazer.ai.reader_1.0.0_amd64.deb has no digest to compare",
      "fazer.ai.reader_1.0.0_arm64.deb has no digest to compare",
    ]);
  });

  test("a target of the matrix with no manifest fails", () => {
    const d = fullDraft();
    const manifests = d.manifests.filter(
      (m) => m.target !== "x86_64-pc-windows-msvc",
    );
    const assets = d.assets.filter(
      (a) =>
        // The Windows x64 installers, not the Intel Mac DMG (_x64.dmg).
        !/_x64[_-]/.test(a.name) && !a.name.includes("x86_64-pc-windows-msvc"),
    );
    expect(checkRelease(assets, manifests)).toEqual([
      "x86_64-pc-windows-msvc has no sources manifest in the release",
    ]);
  });

  test("a build missing one of its formats fails", () => {
    const d = fullDraft();
    const manifests = d.manifests.map((m) =>
      m.target === "aarch64-unknown-linux-gnu"
        ? {
            ...m,
            installers: Object.fromEntries(
              Object.entries(m.installers).filter(([n]) => !n.endsWith(".rpm")),
            ),
          }
        : m,
    );
    const assets = d.assets.filter((a) => !a.name.endsWith("aarch64.rpm"));
    expect(checkRelease(assets, manifests)).toEqual([
      "aarch64-unknown-linux-gnu has no RPM installer",
    ]);
  });

  test("an installer still uploading fails", () => {
    const d = fullDraft();
    const assets = d.assets.map((a) =>
      a.name.endsWith("x64-setup.exe") ? { ...a, state: "starter" } : a,
    );
    expect(checkRelease(assets, d.manifests)).toEqual([
      "fazer.ai.reader_1.0.0_x64-setup.exe is not fully uploaded (starter)",
    ]);
  });

  test("a missing or half-uploaded source fails", () => {
    const d = fullDraft();
    const gpl = src("x86_64-unknown-linux-gnu", "gpl-sources", "a");
    expect(
      checkRelease(
        d.assets.filter((a) => a.name !== gpl),
        d.manifests,
      ),
    ).toHaveLength(3);
    expect(
      checkRelease(
        d.assets.map((a) => (a.name === gpl ? { ...a, state: "starter" } : a)),
        d.manifests,
      ),
    ).toHaveLength(3);
  });

  test("an installer no manifest describes, or a listed one not in the draft, fails", () => {
    const d = fullDraft();
    expect(
      checkRelease(
        [...d.assets, { name: "extra-setup.exe", state: "uploaded" }],
        d.manifests,
      ),
    ).toEqual(["extra-setup.exe is not in any sources manifest"]);
    expect(
      checkRelease(
        d.assets.filter((a) => !a.name.endsWith("amd64.deb")),
        d.manifests,
      ),
    ).toEqual([
      "fazer.ai.reader_1.0.0_amd64.deb is in a sources manifest but not in the release",
    ]);
  });

  test("a draft with no manifest at all fails", () => {
    expect(checkRelease([], [])).toEqual([
      "the release has no sources manifest",
    ]);
  });

  test("a source archive with other bytes under its name fails", () => {
    const d = fullDraft();
    const gpl = src("aarch64-apple-darwin", "gpl-sources", "a");
    const assets = d.assets.map((a) =>
      a.name === gpl ? { ...a, digest: `sha256:${sha("another build")}` } : a,
    );
    expect(checkRelease(assets, d.manifests)).toEqual([
      `${gpl} in the release is not the archive its manifest recorded (sha256 differs)`,
    ]);
  });

  test("an ARM64 manifest pointing at the x64 MSI (its own MSI lost) fails", () => {
    const d = fullDraft();
    const arm = "aarch64-pc-windows-msvc";
    const manifests = d.manifests.map((m) => {
      if (m.target !== arm) return m;
      const x64 = d.manifests.find(
        (x) => x.target === "x86_64-pc-windows-msvc",
      )!;
      const installers = { ...m.installers };
      delete installers["fazer.ai.reader_1.0.0_arm64_en-US.msi"];
      installers["fazer.ai.reader_1.0.0_x64_en-US.msi"] =
        x64.installers["fazer.ai.reader_1.0.0_x64_en-US.msi"];
      return { ...m, installers };
    });
    const assets = d.assets.filter(
      (a) => a.name !== "fazer.ai.reader_1.0.0_arm64_en-US.msi",
    );
    const problems = checkRelease(assets, manifests);
    for (const message of [
      "fazer.ai.reader_1.0.0_x64_en-US.msi in the aarch64-pc-windows-msvc manifest is not an installer of that target",
      "aarch64-pc-windows-msvc has no MSI installer",
      "fazer.ai.reader_1.0.0_x64_en-US.msi is claimed by two manifests",
    ])
      expect(problems).toContain(message);
  });

  test("two manifests for one target fail", () => {
    const d = fullDraft();
    const dup = d.manifests.find((m) => m.target === "aarch64-apple-darwin")!;
    expect(checkRelease(d.assets, [...d.manifests, dup])).toContain(
      "aarch64-apple-darwin has 2 sources manifests in the release",
    );
  });

  test("a manifest for a target outside the matrix fails", () => {
    const d = fullDraft();
    expect(
      checkRelease(d.assets, [
        ...d.manifests,
        { target: "riscv64gc-unknown-linux-gnu", sources: {}, installers: {} },
      ]),
    ).toEqual([
      "riscv64gc-unknown-linux-gnu is not a target of the release matrix",
    ]);
  });

  test("installers with empty source lists, and no source assets, fail", () => {
    const d = fullDraft();
    const manifests = d.manifests.map((m) => ({
      ...m,
      sources: {},
      installers: Object.fromEntries(
        Object.entries(m.installers).map(([n, e]) => [
          n,
          { ...e, sources: [] },
        ]),
      ),
    }));
    const assets = d.assets.filter((a) => !a.name.endsWith(".tar"));
    const problems = checkRelease(assets, manifests);
    expect(problems).toContain(
      "fazer.ai.reader_1.0.0_amd64.deb points at no GPL sources archive of its manifest",
    );
    expect(problems).toContain(
      "fazer.ai.reader_1.0.0_amd64.AppImage points at no AppImage sources archive of its manifest",
    );
    // One per installer (14), plus the two AppImages' second archive.
    expect(problems).toHaveLength(14 + 2);
  });

  test("an installer must point at an archive its own manifest records", () => {
    const d = fullDraft();
    const mac = d.manifests.find((m) => m.target === "aarch64-apple-darwin")!;
    const manifests = d.manifests.map((m) =>
      m.target === "x86_64-pc-windows-msvc"
        ? {
            ...m,
            sources: mac.sources,
            installers: Object.fromEntries(
              Object.entries(m.installers).map(([n, e]) => [
                n,
                { ...e, sources: Object.keys(mac.sources) },
              ]),
            ),
          }
        : m,
    );
    expect(checkRelease(d.assets, manifests)).toEqual([]);
    // ...is fine when the archive is in its own manifest, but a list that
    // names an archive its manifest does not record fails:
    const broken = d.manifests.map((m) =>
      m.target === "x86_64-pc-windows-msvc"
        ? {
            ...m,
            installers: Object.fromEntries(
              Object.entries(m.installers).map(([n, e]) => [
                n,
                { ...e, sources: Object.keys(mac.sources) },
              ]),
            ),
          }
        : m,
    );
    expect(checkRelease(d.assets, broken)).toContain(
      "fazer.ai.reader_1.0.0_x64-setup.exe points at no GPL sources archive of its manifest",
    );
  });
});
